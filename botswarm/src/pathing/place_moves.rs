//! Baritone's two scaffolding moves, using "throwaway" blocks from the bot's inventory:
//!
//! - Pillar: jump, and while airborne place a block where the bot was standing, landing on it
//!   one block higher.
//! - Bridge: sneak to the edge of the block the bot stands on, look back down at its side face
//!   and place the floor of the next block, then step onto it.
//!
//! The planner only offers them when the bot carries throwaway blocks (kept up to date in the
//! custom pathfinder state by [`PlaceMovesPlugin`]) and the trip allows mining, so plain
//! `come`/`follow` trips never leave dirt behind.
//!
//! Each node of a path is just a block position, so the planner can't remember which blocks an
//! earlier move of the same path placed. A node standing on air must have been reached by a
//! placement move (falls and walks need ground, swimming nodes are excluded), so that air counts
//! as a placed block. The placements a node already relies on are estimated from that air (the
//! air column under it for pillars, the run of air floors behind it for bridges) and capped at
//! the blocks the bot carries. Once a block really is placed it stops counting and the bot's
//! block count drops by one, so re-checks of the path while it runs stay consistent.

use std::ops::RangeInclusive;

use azalea::{
    BlockPos, SprintDirection, Vec3, WalkDirection,
    app::{App, Plugin},
    block::BlockState,
    client_inventory::{ContainerClickEvent, LastSentSelectedHotbarSlot, SetSelectedHotbarSlotEvent},
    core::{
        direction::{CardinalDirection, Direction},
        game_type::GameMode,
        hit_result::{BlockHitResult, HitResult},
    },
    ecs::{prelude::*, world::EntityWorldMut},
    entity::{
        LocalEntity, LookDirection, Position, dimensions::EntityDimensions, inventory::Inventory,
        view_vector,
    },
    interact::{BlockStatePredictionHandler, SwingArmEvent, pick::HitResultComponent},
    local_player::WorldHolder,
    packet::game::SendGamePacketEvent,
    pathfinder::{
        astar::{Edge, Movement},
        costs::{JUMP_ONE_BLOCK_COST, SPRINT_ONE_BLOCK_COST, WALK_ONE_BLOCK_COST},
        custom_state::CustomPathfinderState,
        moves::{ExecuteCtx, IsReachedCtx, MoveData, MovesCtx},
        player_pos_to_block_pos,
        positions::RelBlockPos,
    },
    physics::collision::BlockWithShape,
    prelude::*,
    protocol::packets::game::{ServerboundUseItemOn, s_interact::InteractionHand},
    registry::{
        builtin::{BlockKind, ItemKind},
        item::{
            ItemStack,
            components::{Food, Tool, Weapon},
        },
        tags::blocks::REPLACEABLE,
    },
};
use azalea_inventory::{Menu, Player, operations::PickupClick};

use super::search::SearchSettings;

/// Blocks the bots may use as scaffolding, and the block each one places.
const THROWAWAY: [(ItemKind, BlockKind); 12] = [
    (ItemKind::Dirt, BlockKind::Dirt),
    (ItemKind::Cobblestone, BlockKind::Cobblestone),
    (ItemKind::CobbledDeepslate, BlockKind::CobbledDeepslate),
    (ItemKind::Netherrack, BlockKind::Netherrack),
    (ItemKind::Stone, BlockKind::Stone),
    (ItemKind::Andesite, BlockKind::Andesite),
    (ItemKind::Diorite, BlockKind::Diorite),
    (ItemKind::Granite, BlockKind::Granite),
    (ItemKind::Tuff, BlockKind::Tuff),
    (ItemKind::Blackstone, BlockKind::Blackstone),
    (ItemKind::EndStone, BlockKind::EndStone),
    (ItemKind::Basalt, BlockKind::Basalt),
];

/// Baritone's `SNEAK_ONE_BLOCK_COST`.
const SNEAK_ONE_BLOCK_COST: f32 = 20. / 1.3;
/// Most placements one path may rely on in a row, whatever the bot carries. Also bounds the
/// planner's scans for earlier placements.
const MAX_CHAIN: u32 = 64;

/// The main inventory and the hotbar, as slots of the player's inventory menu.
const INVENTORY_SLOTS: RangeInclusive<usize> =
    *Player::INVENTORY_WITHOUT_HOTBAR_SLOTS.start()..=*Player::HOTBAR_SLOTS.end();
const HOTBAR_START: usize = *Player::HOTBAR_SLOTS.start();

/// What the planner knows about the bot's inventory, kept in the custom pathfinder state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scaffolding {
    /// Throwaway blocks in the inventory; 0 while building is disabled.
    pub blocks: u32,
    /// A water bucket to land long falls in (fall.rs).
    pub water_bucket: bool,
}

/// Keeps the pathfinder told how many throwaway blocks each bot carries, which the pillar and
/// bridge moves need, and whether it has a water bucket. The bot's `CustomPathfinderState`
/// component belongs to this plugin and search.rs.
pub struct PlaceMovesPlugin;

impl Plugin for PlaceMovesPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(GameTick, update_scaffolding_state);
    }
}

/// Marks bots that must not pillar or bridge even on trips that allow mining.
#[derive(Component)]
pub(super) struct BuildingDisabled;

/// Allow or forbid pillaring and bridging for this bot (allowed by default). Either way they're
/// only used on trips that allow mining. Takes effect immediately, so it can be called right
/// before starting a trip.
pub fn allow_building(bot: &Client, allow: bool) {
    let mut ecs = bot.ecs.write();
    let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return };
    if allow {
        entity.remove::<BuildingDisabled>();
    } else {
        entity.insert(BuildingDisabled);
    }
    // Update the pathfinder's view now rather than next tick: a goto sent right after this is
    // searched before the next tick.
    let Some(inventory) = entity.get::<Inventory>() else { return };
    let wanted = scaffolding(inventory, !allow);
    if let Some(state) = changed_state(entity.get::<CustomPathfinderState>(), wanted) {
        entity.insert(state);
    }
}

pub(super) fn update_scaffolding_state(
    query: Query<(Entity, &Inventory, Option<&CustomPathfinderState>, Has<BuildingDisabled>), With<LocalEntity>>,
    mut commands: Commands,
) {
    for (entity, inventory, state, disabled) in &query {
        if let Some(state) = changed_state(state, scaffolding(inventory, disabled)) {
            commands.entity(entity).insert(state);
        }
    }
}

fn scaffolding(inventory: &Inventory, disabled: bool) -> Scaffolding {
    let menu = &inventory.inventory_menu;
    Scaffolding {
        blocks: if disabled { 0 } else { count_throwaway(menu) },
        water_bucket: INVENTORY_SLOTS.filter_map(|i| menu.slot(i)).any(|item| item.kind() == ItemKind::WaterBucket),
    }
}

/// A new pathfinder state holding `wanted` (and the current search settings), unless the
/// current one already does.
fn changed_state(current: Option<&CustomPathfinderState>, wanted: Scaffolding) -> Option<CustomPathfinderState> {
    if current.and_then(|s| s.0.read().get::<Scaffolding>().copied()) == Some(wanted) {
        return None;
    }
    Some(super::search::state_with(current, wanted))
}

fn count_throwaway(menu: &Menu) -> u32 {
    INVENTORY_SLOTS
        .filter_map(|i| menu.slot(i))
        .filter(|item| throwaway_block(item.kind()).is_some())
        .map(|item| item.count().max(0) as u32)
        .sum()
}

fn throwaway_block(item: ItemKind) -> Option<BlockKind> {
    THROWAWAY.iter().find(|(i, _)| *i == item).map(|&(_, block)| block)
}

/// Whether placing a block here would replace what's there. Lava and fire are left out: the
/// bot shouldn't be reaching into them.
fn is_replaceable(state: BlockState) -> bool {
    let kind = BlockKind::from(state);
    REPLACEABLE.contains(&kind)
        && !matches!(kind, BlockKind::Lava | BlockKind::Fire | BlockKind::SoulFire | BlockKind::Snow)
}

// --- Planning ---

/// Pillar, bridge and parkour-place moves from this node, if the bot can build on this trip.
pub fn place_moves(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    let Some(&Scaffolding { blocks, .. }) = ctx.custom_state.get::<Scaffolding>() else { return };
    if blocks == 0 {
        return;
    }
    // Trips with mining disabled get a mining cache without an inventory, which prices every
    // block at infinity. That's the only way a move can tell.
    if !ctx.mining_cache.cost_for(BlockKind::Dirt.into()).is_finite() {
        return;
    }
    if ctx.world.is_block_water(pos) {
        return;
    }
    let limit = blocks.min(MAX_CHAIN);
    let floor_placed = !ctx.world.is_block_standable(pos.down(1));
    pillar_move(ctx, pos, limit, floor_placed, settings);
    bridge_move(ctx, pos, limit, settings);
    if settings.allow_parkour && settings.allow_parkour_place && !floor_placed {
        parkour_place_move(ctx, pos, settings);
    }
}

fn pillar_move(ctx: &mut MovesCtx, pos: RelBlockPos, limit: u32, floor_placed: bool, settings: &SearchSettings) {
    // Jumping off a slab doesn't get the feet above the block being placed.
    if !floor_placed && !ctx.world.is_block_solid(pos.down(1)) {
        return;
    }
    if !is_replaceable(ctx.world.get_block_state(pos)) {
        return;
    }
    let target = pos.up(1);
    let head = ctx.world.cost_for_breaking_block(target, ctx.mining_cache);
    let headroom = ctx.world.cost_for_breaking_block(target.up(1), ctx.mining_cache);
    if head == f32::INFINITY || headroom == f32::INFINITY {
        return;
    }
    // Digging out the headroom under sand or gravel just drops it on the bot.
    if headroom > 0. && ctx.mining_cache.is_falling_block(ctx.world.get_block_state(target.up(2))) {
        return;
    }
    // Each air block under this node is a block an earlier pillar move of this path placed.
    let mut placed = 0;
    let mut below = pos.down(1);
    while placed < limit && ctx.world.is_block_passable(below) && !ctx.world.is_block_standable(below) {
        placed += 1;
        below = below.down(1);
    }
    if placed + 1 > limit {
        return;
    }
    ctx.edges.push(Edge {
        movement: Movement { target, data: MoveData { execute: &execute_pillar, is_reached: &placed_is_reached } },
        cost: *JUMP_ONE_BLOCK_COST + settings.jump_penalty + settings.place_penalty + head + headroom,
    });
}

fn bridge_move(ctx: &mut MovesCtx, pos: RelBlockPos, limit: u32, settings: &SearchSettings) {
    for dir in CardinalDirection::iter() {
        let step = RelBlockPos::new(dir.x(), 0, dir.z());
        let target = pos + step;
        let floor = target.down(1);
        // A floor that's already there is a normal walk.
        if ctx.world.is_block_standable(floor) {
            continue;
        }
        // Everything replaceable is passable or water, so most blocks are ruled out cheaply.
        if !ctx.world.is_block_passable(floor) && !ctx.world.is_block_water(floor) {
            continue;
        }
        if !is_replaceable(ctx.world.get_block_state(floor)) {
            continue;
        }
        let passing = ctx.world.cost_for_passing(target, ctx.mining_cache);
        if passing == f32::INFINITY {
            continue;
        }
        // Air floors behind this node, in a straight line: blocks earlier bridge moves placed.
        let back = RelBlockPos::new(-dir.x(), 0, -dir.z());
        let mut placed = 0;
        let mut node = pos;
        while placed < limit && !ctx.world.is_block_standable(node.down(1)) {
            placed += 1;
            node = node + back;
        }
        if placed + 1 > limit {
            continue;
        }
        ctx.edges.push(Edge {
            movement: Movement { target, data: MoveData { execute: &execute_bridge, is_reached: &placed_is_reached } },
            cost: SNEAK_ONE_BLOCK_COST + settings.place_penalty + passing,
        });
    }
}

/// Baritone's parkour place: jump a gap whose far side has no floor, placing the landing
/// block mid-jump against a block next to it (below it, beyond it, or beside it: never the
/// one behind, the bot can't turn around that fast).
fn parkour_place_move(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    // Jumps need a solid floor to push off and headroom above.
    if !ctx.world.is_block_solid(pos.down(1)) || !ctx.world.is_block_passable(pos.up(2)) {
        return;
    }
    let max_jump = if settings.allow_sprint { 4 } else { 3 };
    for dir in CardinalDirection::iter() {
        let step = RelBlockPos::new(dir.x(), 0, dir.z());
        let adjacent = pos + step;
        // A floor next to the bot is a walk, not a jump.
        if ctx.world.is_block_standable(adjacent.down(1))
            || !(0..3).all(|y| ctx.world.is_block_passable(adjacent.up(y)))
        {
            continue;
        }
        // The farthest landing the jump can reach over open air, as Baritone checks it.
        let mut verified = 1;
        for i in 2..=max_jump {
            let dest = pos + step * i as i16;
            if !(0..4).all(|y| ctx.world.is_block_passable(dest.up(y))) || ctx.world.is_block_standable(dest.down(1)) {
                break;
            }
            verified = i;
        }
        for i in (2..=verified).rev() {
            let dest = pos + step * i as i16;
            let fill = dest.down(1);
            if !is_replaceable(ctx.world.get_block_state(fill)) {
                continue;
            }
            let back = fill + RelBlockPos::new(-dir.x(), 0, -dir.z());
            let supported = [fill.down(1), fill + step, fill + RelBlockPos::new(dir.z(), 0, dir.x()), fill + RelBlockPos::new(-dir.z(), 0, -dir.x())]
                .into_iter()
                .any(|n| n != back && ctx.world.is_block_solid(n));
            if !supported {
                continue;
            }
            let walk = match i {
                2 => WALK_ONE_BLOCK_COST * 2.,
                3 => WALK_ONE_BLOCK_COST * 3.,
                _ => SPRINT_ONE_BLOCK_COST * 4.,
            };
            ctx.edges.push(Edge {
                movement: Movement { target: dest, data: MoveData { execute: &execute_parkour_place, is_reached: &parkour_place_is_reached } },
                cost: walk + settings.place_penalty + settings.jump_penalty,
            });
            break;
        }
    }
}

// --- Execution ---

/// Standing on the target, centered enough that the bot's whole hitbox is over the target's
/// floor. Anything looser could count a bot still standing on the edge of the old block before
/// the new one is in, and the next move would then step off into the gap.
fn placed_is_reached(IsReachedCtx { target, position, physics, .. }: IsReachedCtx) -> bool {
    player_pos_to_block_pos(position) == target
        && physics.on_ground()
        && (position.x - (target.x as f64 + 0.5)).abs() < 0.2
        && (position.z - (target.z as f64 + 0.5)).abs() < 0.2
}

fn execute_pillar(mut ctx: ExecuteCtx) {
    let target = ctx.target;
    let fill = target.down(1);
    if ctx.mine_while_at_start(target.up(1)) || ctx.mine_while_at_start(target) {
        return;
    }
    // Sneaking all the way: the server won't open a chest or door the block is placed against
    // while the player sneaks, and the bot can't walk off the top of the pillar.
    ctx.sneak();
    hold_throwaway(&mut ctx);
    if !is_replaceable(ctx.get_block_state(fill)) {
        settle(&mut ctx, target);
        return;
    }
    let Some((support, face)) = find_support(&ctx, fill, &[Direction::Down, Direction::North, Direction::South, Direction::West, Direction::East]) else {
        ctx.walk(WalkDirection::None);
        return;
    };
    let aim = face_center(support, face);
    let feet = ctx.position;
    if ctx.physics.on_ground() && feet.y < fill.y as f64 + 0.5 {
        if horizontal_offset(feet, fill) > 0.15 {
            ctx.look_at(fill.center());
            ctx.walk(WalkDirection::Forward);
            return;
        }
        ctx.walk(WalkDirection::None);
        ctx.look_at_exact(aim);
        ctx.jump();
        return;
    }
    ctx.walk(WalkDirection::None);
    ctx.look_at_exact(aim);
    // The server refuses to place a block inside the player, so wait until the feet are above it.
    if feet.y > fill.y as f64 + 1.02 {
        request_place(&mut ctx, support, face);
    }
}

fn execute_bridge(mut ctx: ExecuteCtx) {
    let ExecuteCtx { target, start, position, .. } = ctx;
    let fill = target.down(1);
    if ctx.mine_while_at_start(target.up(1)) || ctx.mine_while_at_start(target) {
        return;
    }
    // Sneaking keeps the bot from walking off the edge, and stops the server from opening a
    // container the block is placed against.
    ctx.sneak();
    hold_throwaway(&mut ctx);
    if !is_replaceable(ctx.get_block_state(fill)) {
        settle(&mut ctx, target);
        return;
    }
    let dir = travel_direction(start, target, position);
    let forward = Vec3::new(dir.x() as f64, 0., dir.z() as f64);
    // How far the bot's center is past the edge it's bridging from.
    let past_edge = (position - target.center()).dot(forward) + 0.5;
    if past_edge < 0.1 {
        // Lean out over the edge first, like a player: only from there is the side face of the
        // block underfoot in view.
        if ctx.physics.on_ground() {
            ctx.look_at(target.center());
            ctx.walk(WalkDirection::Forward);
        } else {
            ctx.walk(WalkDirection::None);
        }
        return;
    }
    ctx.walk(WalkDirection::None);
    let back = Direction::from(dir).opposite();
    let sides = [Direction::from(dir.left()), Direction::from(dir.right())];
    let Some((support, face)) = find_support(&ctx, fill, &[back, Direction::Down, sides[0], sides[1]]) else { return };
    ctx.look_at_exact(face_center(support, face));
    request_place(&mut ctx, support, face);
}

/// Like Azalea's parkour move, plus putting the landing block in while airborne: past the
/// take-off block, look at the support's face and place as soon as the feet are above it.
fn execute_parkour_place(mut ctx: ExecuteCtx) {
    let ExecuteCtx { target, start, position, .. } = ctx;
    let fill = target.down(1);
    let distance = (target.x - start.x).abs().max((target.z - start.z).abs());
    let dir = travel_direction(start, start + BlockPos::new((target.x - start.x).signum(), 0, (target.z - start.z).signum()), position);
    let take_off = start + BlockPos::new(dir.x() as i32, 0, dir.z() as i32);
    let feet = player_pos_to_block_pos(position);
    hold_throwaway(&mut ctx);
    if distance >= 4 {
        ctx.sprint(SprintDirection::Forward);
    } else {
        ctx.walk(WalkDirection::Forward);
    }
    let from_start = (position.x - start.center().x).abs().max((position.z - start.center().z).abs());
    if feet != start && feet != take_off && position.y - (start.y as f64) < 0.094 && from_start < 0.85 && ctx.physics.on_ground() {
        // Back on the start block's edge without having jumped: line up again.
        ctx.look_at(start.center());
        return;
    }
    let airborne = !ctx.physics.on_ground() && feet != start;
    let placed = !is_replaceable(ctx.get_block_state(fill));
    if airborne && !placed {
        let forward = Direction::from(dir);
        let back = forward.opposite();
        let order = [Direction::Down, forward, Direction::from(dir.left()), Direction::from(dir.right())];
        if let Some((support, face)) = find_support(&ctx, fill, &order).filter(|(s, _)| *s != fill.offset_with_direction(back)) {
            let aim = face_center(support, face);
            // Keep the yaw on the landing so the jump flies straight, and only pitch down.
            let eye = position.up(1.62);
            let toward = target.center();
            let flat = Vec3::new(toward.x - eye.x, 0., toward.z - eye.z);
            let flat_len = flat.horizontal_distance_squared().sqrt().max(0.01);
            let aim_flat = Vec3::new(aim.x - eye.x, 0., aim.z - eye.z).horizontal_distance_squared().sqrt();
            ctx.look_at_exact(eye + flat * (aim_flat.max(0.3) / flat_len) + Vec3::new(0., aim.y - eye.y, 0.));
            if position.y > fill.y as f64 + 1.02 {
                request_place(&mut ctx, support, face);
            }
            return;
        }
    }
    ctx.look_at(target.center());
    let required = if distance <= 2 { 0. } else { 0.6 };
    if feet == take_off && from_start > required && ctx.physics.on_ground() {
        ctx.jump();
    }
}

fn parkour_place_is_reached(IsReachedCtx { target, position, physics, .. }: IsReachedCtx) -> bool {
    player_pos_to_block_pos(position) == target && (physics.on_ground() || (position.y - target.y as f64) < 0.094)
}

/// The direction of a bridge move. A patched path can start the move from somewhere that isn't
/// the neighboring block, so fall back to the direction from the bot to the target.
fn travel_direction(start: BlockPos, target: BlockPos, position: Vec3) -> CardinalDirection {
    let (dx, dz) = if (target.x - start.x).abs() + (target.z - start.z).abs() == 1 {
        ((target.x - start.x) as f64, (target.z - start.z) as f64)
    } else {
        let center = target.center();
        (center.x - position.x, center.z - position.z)
    };
    if dx.abs() >= dz.abs() {
        if dx > 0. { CardinalDirection::East } else { CardinalDirection::West }
    } else if dz > 0. {
        CardinalDirection::South
    } else {
        CardinalDirection::North
    }
}

/// Walk to the middle of the target once its floor is in. The bot is still sneaking, so it
/// can't overshoot into the next gap.
fn settle(ctx: &mut ExecuteCtx, target: BlockPos) {
    if horizontal_offset(ctx.position, target) > 0.1 {
        ctx.look_at(target.center());
        ctx.walk(WalkDirection::Forward);
    } else {
        ctx.walk(WalkDirection::None);
    }
}

fn horizontal_offset(position: Vec3, block: BlockPos) -> f64 {
    (block.center() - position).horizontal_distance_squared().sqrt()
}

/// The first of the given neighbors of `fill` that a block can be placed against, as the
/// neighbor and the face of it to click.
fn find_support(ctx: &ExecuteCtx, fill: BlockPos, order: &[Direction]) -> Option<(BlockPos, Direction)> {
    order.iter().find_map(|&dir| {
        let neighbor = fill.offset_with_direction(dir);
        let state = ctx.get_block_state(neighbor);
        (!state.is_collision_shape_empty() && !is_replaceable(state)).then_some((neighbor, dir.opposite()))
    })
}

fn face_center(block: BlockPos, face: Direction) -> Vec3 {
    block.center() + face.normal_vec3() * 0.5
}

/// Get a throwaway block into the selected hotbar slot.
fn hold_throwaway(ctx: &mut ExecuteCtx) {
    hold(ctx, |item| throwaway_block(item).is_some());
}

/// Get an item `wanted` accepts into the selected hotbar slot: select one already in the hotbar,
/// or move one in from the main inventory (into an empty slot, or one not holding gear, whose
/// item goes back where the wanted one was).
pub(super) fn hold(ctx: &mut ExecuteCtx, wanted: fn(ItemKind) -> bool) {
    let entity = ctx.entity;
    hold_with(ctx.commands, entity, wanted);
}

/// [`hold`] from any system.
pub(super) fn hold_with(commands: &mut Commands, entity: Entity, wanted: fn(ItemKind) -> bool) {
    commands.entity(entity).queue(move |mut entity: EntityWorldMut<'_>| {
        let id = entity.id();
        let Some(inventory) = entity.get::<Inventory>() else { return };
        let menu = &inventory.inventory_menu;
        let hotbar = |i: usize| menu.slot(HOTBAR_START + i).cloned().unwrap_or_default();
        let selected = inventory.selected_hotbar_slot as usize;
        if wanted(hotbar(selected).kind()) {
            return;
        }
        let (move_from, slot) = if let Some(slot) = (0..9).find(|&i| wanted(hotbar(i).kind())) {
            (None, slot)
        } else {
            // Inventory clicks only work with no container open and nothing on the cursor.
            if inventory.id != 0 || inventory.carried.is_present() {
                return;
            }
            let Some(from) = Player::INVENTORY_WITHOUT_HOTBAR_SLOTS
                .clone()
                .find(|&i| menu.slot(i).is_some_and(|item| wanted(item.kind())))
            else {
                return;
            };
            let is_gear = |item: &ItemStack| {
                item.get_component::<Tool>().is_some()
                    || item.get_component::<Weapon>().is_some()
                    || item.get_component::<Food>().is_some()
            };
            let slot = (0..9)
                .find(|&i| hotbar(i).is_empty())
                .or_else(|| (0..9).find(|&i| !is_gear(&hotbar(i))))
                .unwrap_or(selected);
            (Some((from, hotbar(slot).is_present())), slot)
        };
        entity.world_scope(|world| {
            if let Some((from, swapping)) = move_from {
                // Pickup clicks rather than one swap ("number key") click: Azalea's local
                // simulation of swap clicks treats the hotbar number as a menu slot and gets the
                // inventory wrong, while pickups simulate exactly.
                let mut clicks = vec![from, HOTBAR_START + slot];
                if swapping {
                    clicks.push(from);
                }
                for click in clicks {
                    world.trigger(ContainerClickEvent {
                        entity: id,
                        window_id: 0,
                        operation: PickupClick::Left { slot: Some(click as u16) }.into(),
                    });
                }
            }
            world.trigger(SetSelectedHotbarSlotEvent { entity: id, slot: slot as u8 });
        });
    });
}

fn request_place(ctx: &mut ExecuteCtx, support: BlockPos, face: Direction) {
    ctx.commands
        .entity(ctx.entity)
        .queue(move |entity: EntityWorldMut<'_>| place_block(entity, support, face));
}

/// Right-click `face` of `support` with the held throwaway block, the way the vanilla client
/// does: predict the new block locally (so the bot can stand on it before the server answers;
/// Azalea rolls it back if the server refuses), use up one item, send the click and swing.
fn place_block(mut entity: EntityWorldMut<'_>, support: BlockPos, face: Direction) {
    let id = entity.id();
    let target = support.offset_with_direction(face);
    let aim = face_center(support, face);
    let (block, slot, world, player_pos, hit) = {
        let (Some(inventory), Some(last_sent), Some(world_holder), Some(position), Some(dimensions), Some(look)) = (
            entity.get::<Inventory>(),
            entity.get::<LastSentSelectedHotbarSlot>(),
            entity.get::<WorldHolder>(),
            entity.get::<Position>(),
            entity.get::<EntityDimensions>(),
            entity.get::<LookDirection>(),
        ) else {
            return;
        };
        // The server has to know which slot is selected before the click arrives.
        if last_sent.slot != inventory.selected_hotbar_slot {
            return;
        }
        let Some(block) = throwaway_block(inventory.held_item().kind()) else { return };
        // Wait for the look the move asked for, so the click matches where the bot faces.
        let eye = position.up(dimensions.eye_height as f64);
        let to_aim = aim - eye;
        if view_vector(*look).dot(to_aim) < 0.97 * to_aim.length() {
            return;
        }
        let world = world_holder.shared.clone();
        if !is_replaceable(world.read().get_block_state(target).unwrap_or_default()) {
            return;
        }
        // Use the crosshair if it's on the right face; otherwise (the aim point is right on an
        // edge, say) click the face's center, which the server accepts all the same.
        let hit = match entity.get::<HitResultComponent>().map(|h| (**h).clone()) {
            Some(HitResult::Block(hit)) if !hit.miss && hit.block_pos == support && hit.direction == face => hit,
            _ => BlockHitResult { location: aim, direction: face, block_pos: support, inside: false, world_border: false, miss: false },
        };
        (block, HOTBAR_START + inventory.selected_hotbar_slot as usize, world, **position, hit)
    };
    let creative = entity.get::<GameMode>() == Some(&GameMode::Creative);

    let Some(mut prediction) = entity.get_mut::<BlockStatePredictionHandler>() else { return };
    let seq = prediction.start_predicting();
    let old = world.read().set_block_state(target, block.into()).unwrap_or_default();
    prediction.retain_known_server_state(target, old, player_pos);
    if !creative
        && let Some(mut inventory) = entity.get_mut::<Inventory>()
        && let Some(item) = inventory.inventory_menu.slot_mut(slot)
    {
        item.split(1);
    }
    entity.world_scope(|world| {
        world.trigger(SendGamePacketEvent::new(
            id,
            ServerboundUseItemOn { hand: InteractionHand::MainHand, block_hit: (&hit).into(), seq },
        ));
        world.trigger(SwingArmEvent { entity: id });
    });
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        thread,
        time::{Duration, Instant},
    };

    use azalea::{
        core::position::ChunkPos,
        pathfinder::{
            ExecutingPath, GotoEvent, PathfinderOpts,
            astar::PathfinderTimeout,
            goals::BlockPosGoal,
            simulation::{SimulatedPlayerBundle, Simulation},
        },
        world::{Chunk, ChunkStorage, PartialChunkStorage},
    };

    use super::*;

    /// A headless world with stone at the given spots, and a bot holding `dirt` dirt in its main
    /// inventory (not the hotbar, so the moves also have to move it in), sent toward `goal`. No
    /// server: the blocks appear through the client's own prediction of its placements.
    fn simulation(
        partial_chunks: &mut PartialChunkStorage,
        start: BlockPos,
        goal: BlockPos,
        stone: &[BlockPos],
        dirt: i32,
        allow_mining: bool,
    ) -> Simulation {
        let mut chunks = ChunkStorage::default();
        let chunk_positions: HashSet<ChunkPos> =
            stone.iter().chain([&start]).map(ChunkPos::from).collect();
        for chunk_pos in chunk_positions {
            partial_chunks.set(&chunk_pos, Some(Chunk::default()), &mut chunks);
        }
        for pos in stone {
            chunks.set_block_state(*pos, BlockKind::Stone.into());
        }
        let mut player = SimulatedPlayerBundle::new(start.center_bottom());
        *player.inventory.inventory_menu.slot_mut(9).unwrap() = ItemStack::new(ItemKind::Dirt, dirt);
        let mut simulation = Simulation::new(chunks, player);
        simulation.app.add_systems(GameTick, update_scaffolding_state);
        // Let the scaffolding state appear before the first path search.
        simulation.tick();
        simulation.app.world_mut().write_message(GotoEvent::new(
            simulation.entity,
            BlockPosGoal(goal),
            PathfinderOpts::new()
                .successors_fn(crate::pathing::bot_moves)
                .allow_mining(allow_mining)
                .retry_on_no_path(false)
                .min_timeout(PathfinderTimeout::Nodes(100_000))
                .max_timeout(PathfinderTimeout::Nodes(1_000_000)),
        ));
        simulation
    }

    /// Whether the bot ends up standing at `goal`, done with its path, within `ticks` ticks of
    /// starting to move.
    fn reaches(simulation: &mut Simulation, goal: BlockPos, ticks: usize) -> bool {
        // The path is searched on another thread.
        let started = Instant::now();
        while simulation.get_component::<ExecutingPath>().is_none() && started.elapsed() < Duration::from_secs(10) {
            simulation.tick();
            thread::yield_now();
        }
        for _ in 0..ticks {
            simulation.tick();
            if BlockPos::from(simulation.position()) == goal
                && simulation.physics().on_ground()
                && simulation.get_component::<ExecutingPath>().is_none()
            {
                return true;
            }
        }
        false
    }

    fn block_at(simulation: &Simulation, pos: BlockPos) -> BlockKind {
        BlockKind::from(simulation.world.read().get_block_state(pos).unwrap_or_default())
    }

    fn held_dirt(simulation: &Simulation) -> i32 {
        let inventory = simulation.component::<Inventory>();
        INVENTORY_SLOTS
            .filter_map(|i| inventory.inventory_menu.slot(i).cloned())
            .filter(|item| item.kind() == ItemKind::Dirt)
            .map(|item| item.count())
            .sum()
    }

    #[test]
    fn pillars_up_three_blocks() {
        let mut partial_chunks = PartialChunkStorage::default();
        let start = BlockPos::new(0, 71, 0);
        let goal = BlockPos::new(0, 74, 0);
        let mut simulation = simulation(&mut partial_chunks, start, goal, &[BlockPos::new(0, 70, 0)], 64, true);
        assert!(reaches(&mut simulation, goal, 200), "ended at {}", simulation.position());
        for y in 71..=73 {
            assert_eq!(block_at(&simulation, BlockPos::new(0, y, 0)), BlockKind::Dirt);
        }
        assert_eq!(held_dirt(&simulation), 61);
    }

    #[test]
    fn bridges_a_three_wide_gap() {
        let mut partial_chunks = PartialChunkStorage::default();
        let start = BlockPos::new(0, 71, 0);
        let goal = BlockPos::new(4, 71, 0);
        // Two pillars of ground with a gap over the void between them. A block over the bot's
        // head stops it from jumping the gap (a 3-wide gap is a parkour move otherwise) or
        // pillaring up and over.
        let stone = [BlockPos::new(0, 70, 0), BlockPos::new(4, 70, 0), BlockPos::new(0, 73, 0)];
        let mut simulation = simulation(&mut partial_chunks, start, goal, &stone, 64, true);
        assert!(reaches(&mut simulation, goal, 300), "ended at {}", simulation.position());
        for x in 1..=3 {
            assert_eq!(block_at(&simulation, BlockPos::new(x, 70, 0)), BlockKind::Dirt);
        }
        assert_eq!(held_dirt(&simulation), 61);
    }

    #[test]
    fn no_scaffolding_without_mining() {
        let mut partial_chunks = PartialChunkStorage::default();
        let start = BlockPos::new(0, 71, 0);
        // A trip that doesn't allow mining: no path, and nothing placed.
        let mut simulation = simulation(&mut partial_chunks, start, BlockPos::new(0, 74, 0), &[BlockPos::new(0, 70, 0)], 64, false);
        for _ in 0..100 {
            simulation.tick();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(block_at(&simulation, start), BlockKind::Air);
        assert_eq!(held_dirt(&simulation), 64);
    }

    #[test]
    fn parkour_place_lands_a_jump_with_no_floor() {
        use azalea::pathfinder::goals::BlockPosGoal;

        use crate::{config::Config, pathing::sim::World};
        let mut config = Config::default();
        config.pathing.allow_parkour_place = true;
        // A two-block gap whose far side has no floor, just a block lower down to place on.
        let mut world = World::floor(0..=0, 70, 0..=0);
        world.set(BlockPos::new(3, 69, 0), BlockKind::Stone.into());
        let goal = BlockPos::new(3, 71, 0);
        let mut sim = world.simulate_with(BlockPos::new(0, 71, 0), &[(ItemKind::Dirt, 64)], true, BlockPosGoal(goal), Some(SearchSettings::from_config(&config)));
        assert!(sim.reaches(goal, 300), "ended at {}", sim.position());
        assert_eq!(BlockKind::from(sim.block(BlockPos::new(3, 70, 0))), BlockKind::Dirt);
        // One block, mid-jump: no bridge across.
        assert_eq!(sim.count(ItemKind::Dirt), 63);
    }
}
