//! Drops off ledges taller than Azalea's 3 blocks (its descend move), Baritone's MovementFall:
//! onto ground up to `max_fall_height_no_water` (28 with no-fall, see search.rs), into water
//! from any height up to 28, and, with a water bucket, up to `max_fall_height_bucket` by
//! emptying it just before landing and picking the water back up (the "MLG" landing).

use azalea::{
    BlockPos, Vec3, WalkDirection,
    core::direction::CardinalDirection,
    ecs::{prelude::*, world::EntityWorldMut},
    prelude::*,
    entity::{LookDirection, Physics, Position, inventory::Inventory},
    interact::{BlockStatePredictionHandler, SwingArmEvent},
    local_player::WorldHolder,
    packet::game::SendGamePacketEvent,
    pathfinder::{
        astar::{Edge, Movement},
        costs::{ENTER_WATER_PENALTY, FALL_N_BLOCKS_COST, WALK_OFF_BLOCK_COST},
        moves::{
            ExecuteCtx, IsReachedCtx, MoveData, MovesCtx,
            basic::{descend_is_reached, execute_descend_move},
        },
        player_pos_to_block_pos,
        positions::RelBlockPos,
    },
    protocol::packets::game::{ServerboundUseItem, s_interact::InteractionHand},
    registry::{
        builtin::{BlockKind, ItemKind},
        item::ItemStack,
        tags::blocks::CLIMBABLE,
    },
};
use azalea_inventory::Player;

use super::{place_moves::Scaffolding, search::SearchSettings};

/// Drops taller than Azalea's own descend move.
pub fn fall_moves(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    let bucket = settings.allow_water_bucket_fall && ctx.custom_state.get::<Scaffolding>().is_some_and(|s| s.water_bucket);
    for dir in CardinalDirection::iter() {
        let edge = pos + RelBlockPos::new(dir.x(), 0, dir.z());
        // Room to step off the ledge without digging.
        if !ctx.world.is_block_passable(edge) || !ctx.world.is_block_passable(edge.up(1)) {
            continue;
        }
        // Air blocks below the ledge; u32::MAX means a drop into the void.
        let fall = ctx.world.fall_distance(edge);
        if fall <= 3 || fall > super::search::MAX_DROP {
            continue;
        }
        // Vines, ladders and cobwebs count as passable but slow the fall to a crawl, which would
        // blow the move's time limit mid-air. Only take clean drops.
        let slows_fall = (1..=fall as i32).any(|d| {
            let kind = BlockKind::from(ctx.world.get_block_state(edge.down(d)));
            kind == BlockKind::Cobweb || CLIMBABLE.contains(&kind)
        });
        if slows_fall {
            continue;
        }
        let feet = edge.down(fall as i32);
        let below = feet.down(1);
        let cost = WALK_OFF_BLOCK_COST + FALL_N_BLOCKS_COST[fall as usize];
        let (target, data, cost) = if ctx.world.is_block_water(below) {
            (below, DESCEND, cost + ENTER_WATER_PENALTY)
        } else if !ctx.world.is_standable(feet) {
            continue;
        } else if fall <= settings.max_fall_no_water {
            (feet, DESCEND, cost)
        } else if bucket && fall <= settings.max_fall_bucket && ctx.world.is_block_solid(below) {
            // Water needs a full top to sit on.
            (feet, BUCKET_FALL, cost)
        } else {
            continue;
        };
        ctx.edges.push(Edge { movement: Movement { target, data }, cost });
    }
}

const DESCEND: MoveData = MoveData { execute: &execute_descend_move, is_reached: &descend_is_reached };
const BUCKET_FALL: MoveData = MoveData { execute: &execute_bucket_fall, is_reached: &bucket_fall_is_reached };

/// Baritone places the water once the landing is within reach (4.5 blocks).
const BUCKET_REACH: f64 = 4.5;

/// Walk off like a descend; on the way down, hold the water bucket, look straight down and
/// empty it onto the landing. Scooping it back up is [`pick_up_fall_water`]'s job, so it
/// happens whatever the path does next.
fn execute_bucket_fall(mut ctx: ExecuteCtx) {
    let ExecuteCtx { target, position, physics, .. } = ctx;
    let landing_water = BlockKind::from(ctx.get_block_state(target)) == BlockKind::Water;
    let horizontal = (target.center() - position).horizontal_distance_squared().sqrt();
    let falling = !physics.on_ground() && position.y > target.y as f64 + 0.5;
    // Get the bucket out and aim a little early: the click itself waits until the landing is
    // within reach (use_bucket checks).
    if !landing_water && falling && position.y - (target.y as f64) < BUCKET_REACH + 8. && horizontal < 0.8 {
        super::place_moves::hold(&mut ctx, |k| k == ItemKind::WaterBucket);
        // Looking at the landing's floor from almost straight above keeps the yaw on the
        // landing, so walking forward still steers onto it.
        ctx.look_at_exact(Vec3::new(target.x as f64 + 0.5, target.y as f64, target.z as f64 + 0.5));
        ctx.walk(if horizontal > 0.15 { WalkDirection::Forward } else { WalkDirection::None });
        ctx.commands.entity(ctx.entity).queue(move |entity: EntityWorldMut<'_>| use_bucket(entity, target, ItemKind::WaterBucket));
        return;
    }
    execute_descend_move(ctx);
}

fn bucket_fall_is_reached(IsReachedCtx { target, position, physics, .. }: IsReachedCtx) -> bool {
    player_pos_to_block_pos(position) == target && (physics.on_ground() || physics.is_in_water())
}

/// Water a bucket fall left, to scoop back up.
#[derive(Component)]
pub(super) struct FallWater(BlockPos);

/// Pick up the water a bucket fall landed in, once the fall is spent (Baritone waits for the
/// bot to stop sinking; swimming up gets it there within a few ticks). Gives up on water the
/// bot has left, or that's gone.
pub(super) fn pick_up_fall_water(
    mut query: Query<(Entity, &FallWater, &Position, &Physics, &WorldHolder, &mut LookDirection)>,
    mut commands: Commands,
) {
    for (entity, water, position, physics, world, mut look) in &mut query {
        let pos = water.0;
        let state = world.shared.read().get_block_state(pos).unwrap_or_default();
        let still_there = BlockKind::from(state) == BlockKind::Water && state.get_property("level") == Some("0");
        // Still falling toward it is fine; walking away from it is giving up.
        if !still_there || ((pos.center() - **position).horizontal_distance_squared() > 9. || position.y < pos.y as f64 - 1.) {
            commands.entity(entity).remove::<FallWater>();
            continue;
        }
        if player_pos_to_block_pos(**position) != pos || physics.velocity.y < -0.1 {
            continue;
        }
        super::place_moves::hold_with(&mut commands, entity, |k| k == ItemKind::Bucket);
        *look = LookDirection::new(look.y_rot(), 90.);
        commands.entity(entity).queue(move |entity: EntityWorldMut<'_>| use_bucket(entity, pos, ItemKind::Bucket));
    }
}

/// Use the held bucket (`held`: full or empty) on the landing block while looking down at it,
/// predicting the water appearing or vanishing and the bucket filling or emptying, the way the
/// vanilla client shows it before the server answers.
fn use_bucket(mut entity: EntityWorldMut<'_>, target: BlockPos, held: ItemKind) {
    let id = entity.id();
    let (Some(inventory), Some(look), Some(world_holder), Some(position), Some(physics)) = (
        entity.get::<Inventory>(),
        entity.get::<LookDirection>(),
        entity.get::<WorldHolder>(),
        entity.get::<Position>(),
        entity.get::<Physics>(),
    ) else {
        return;
    };
    if inventory.held_item().kind() != held || look.x_rot() < 80. {
        return;
    }
    // The server's ray only reaches 4.5 blocks, and must still find the block to fill.
    if position.y - target.y as f64 > BUCKET_REACH || (held == ItemKind::WaterBucket && physics.on_ground()) {
        return;
    }
    let look = *look;
    let player_pos = **position;
    let world = world_holder.shared.clone();
    let slot = *Player::HOTBAR_SLOTS.start() + inventory.selected_hotbar_slot as usize;
    let current = world.read().get_block_state(target).unwrap_or_default();
    let (new_block, new_item) = match held {
        ItemKind::WaterBucket if current.is_air() => (BlockKind::Water.into(), ItemKind::Bucket),
        ItemKind::Bucket if BlockKind::from(current) == BlockKind::Water && current.get_property("level") == Some("0") => {
            (azalea::block::BlockState::AIR, ItemKind::WaterBucket)
        }
        _ => return,
    };
    let creative = entity.get::<azalea::core::game_type::GameMode>() == Some(&azalea::core::game_type::GameMode::Creative);
    let Some(mut prediction) = entity.get_mut::<BlockStatePredictionHandler>() else { return };
    let seq = prediction.start_predicting();
    let old = world.read().set_block_state(target, new_block).unwrap_or_default();
    prediction.retain_known_server_state(target, old, player_pos);
    if !creative && let Some(mut inventory) = entity.get_mut::<Inventory>() {
        let menu = &mut inventory.inventory_menu;
        let count = menu.slot(slot).map_or(0, |s| s.count());
        if count <= 1 {
            if let Some(item) = menu.slot_mut(slot) {
                *item = ItemStack::new(new_item, 1);
            }
        } else if let Some(item) = menu.slot_mut(slot) {
            // A stack of empty buckets: one leaves it, the full one goes to the first free slot.
            item.split(1);
            let free = (*Player::INVENTORY_WITHOUT_HOTBAR_SLOTS.start()..=*Player::HOTBAR_SLOTS.end())
                .find(|&i| menu.slot(i).is_some_and(|s| s.is_empty()));
            if let Some(free) = free.and_then(|i| menu.slot_mut(i)) {
                *free = ItemStack::new(new_item, 1);
            }
        }
    }
    if held == ItemKind::WaterBucket {
        entity.insert(FallWater(target));
    } else {
        entity.remove::<FallWater>();
    }
    entity.world_scope(|world| {
        world.trigger(SendGamePacketEvent::new(id, ServerboundUseItem { hand: InteractionHand::MainHand, seq, y_rot: look.y_rot(), x_rot: look.x_rot() }));
        world.trigger(SwingArmEvent { entity: id });
    });
}

#[cfg(test)]
mod tests {
    use azalea::pathfinder::goals::BlockPosGoal;

    use super::{super::sim::World, *};
    use crate::config::Config;

    #[test]
    fn lands_a_twenty_block_fall_in_a_water_bucket() {
        let mut config = Config::default();
        config.pathing.no_fall_damage = false;
        let settings = SearchSettings::from_config(&config);
        // A one-block perch 20 blocks above a stone floor.
        let mut world = World::floor(-1..=4, 63, -1..=1);
        world.set(BlockPos::new(0, 83, 0), BlockKind::Stone.into());
        let goal = BlockPos::new(3, 64, 0);
        let mut sim = world.simulate_with(BlockPos::new(0, 84, 0), &[(ItemKind::WaterBucket, 1)], false, BlockPosGoal(goal), Some(settings));
        let mut watered = false;
        let reached = sim.reaches_with(goal, 400, |s| {
            watered |= (-1..=1).any(|x| (-1..=1).any(|z| BlockKind::from(s.block(BlockPos::new(x, 64, z))) == BlockKind::Water))
                || BlockKind::from(s.block(BlockPos::new(1, 64, 0))) == BlockKind::Water;
        });
        assert!(reached, "ended at {}", sim.position());
        assert!(watered, "never emptied the bucket");
        assert_eq!(sim.count(ItemKind::WaterBucket), 1, "didn't pick the water back up");
        for x in -1..=4 {
            assert_ne!(BlockKind::from(sim.block(BlockPos::new(x, 64, 0))), BlockKind::Water, "water left at x={x}");
        }
    }
}
