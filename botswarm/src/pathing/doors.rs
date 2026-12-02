//! Walking through wooden doors and fence gates, as Baritone does: the planner treats them as
//! open space (they're never broken: doors are on `avoid_breaking`), and the move right-clicks
//! any that's in the way when it gets there. Iron doors need redstone, so they stay walls, and
//! trapdoors are never walked through (Baritone's choice too: they're usually hatches).
//!
//! The click is predicted the way the vanilla client does it: the door swings open locally at
//! once (Azalea rolls it back if the server refuses), so the bot doesn't click it twice.

use std::time::{Duration, Instant};

use azalea::{
    BlockPos, WalkDirection,
    block::BlockState,
    core::direction::{CardinalDirection, Direction},
    ecs::{prelude::*, world::EntityWorldMut},
    entity::{LookDirection, Position, dimensions::EntityDimensions, view_vector},
    interact::{BlockStatePredictionHandler, SwingArmEvent},
    local_player::WorldHolder,
    packet::game::SendGamePacketEvent,
    pathfinder::{
        astar::{Edge, Movement},
        costs::{SPRINT_ONE_BLOCK_COST, WALK_ONE_BLOCK_COST},
        moves::{ExecuteCtx, MoveData, MovesCtx, default_is_reached},
        positions::RelBlockPos,
    },
    prelude::*,
    protocol::packets::game::{ServerboundUseItemOn, s_interact::InteractionHand},
    registry::{
        builtin::BlockKind,
        tags::blocks::{FENCE_GATES, WOODEN_DOORS},
    },
};

use super::search::SearchSettings;

/// A wooden door or a fence gate: opened by hand, so walked through.
pub fn openable(state: BlockState) -> bool {
    let kind = BlockKind::from(state);
    WOODEN_DOORS.contains(&kind) || FENCE_GATES.contains(&kind)
}

fn is_door(state: BlockState) -> bool {
    WOODEN_DOORS.contains(&BlockKind::from(state))
}

fn is_gate(state: BlockState) -> bool {
    FENCE_GATES.contains(&BlockKind::from(state))
}

fn cardinal(name: Option<&str>) -> Option<CardinalDirection> {
    Some(match name? {
        "north" => CardinalDirection::North,
        "south" => CardinalDirection::South,
        "west" => CardinalDirection::West,
        "east" => CardinalDirection::East,
        _ => return None,
    })
}

fn is_open(state: BlockState) -> bool {
    state.get_property("open") == Some("true")
}

/// Baritone's isDoorPassable: whether a door lets the bot through on `side` (the direction it
/// moves, for the door it walks into; the opposite, for the door it walks out of).
pub fn door_passable(state: BlockState, side: CardinalDirection) -> bool {
    let Some(facing) = cardinal(state.get_property("facing")) else { return true };
    let open_facing = if state.get_property("hinge") == Some("left") { facing.right() } else { facing.left() };
    side != if is_open(state) { open_facing } else { facing }
}

/// `state` with its `open` property set.
fn with_open(state: BlockState, open: bool) -> BlockState {
    let mut block = state.to_trait().boxed();
    if block.set_property("open", if open { "true" } else { "false" }).is_err() {
        return state;
    }
    block.as_block_state()
}

// --- Planning ---

/// A walk to a neighbouring block through doors and gates. Plain walks are Azalea's.
pub fn door_moves(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    let cost = if settings.allow_sprint { SPRINT_ONE_BLOCK_COST } else { WALK_ONE_BLOCK_COST };
    // The bot stands here, so a door here is fine whatever its state; anything else solid
    // (water, say) is some other move's business.
    let mut doors_here = false;
    for y in 0..2 {
        if !ctx.world.is_block_passable(pos.up(y)) {
            if !openable(ctx.world.get_block_state(pos.up(y))) {
                return;
            }
            doors_here = true;
        }
    }
    for dir in CardinalDirection::iter() {
        let target = pos + RelBlockPos::new(dir.x(), 0, dir.z());
        if !ctx.world.is_block_standable(target.down(1)) {
            continue;
        }
        let mut doors_there = false;
        let mut blocked = false;
        for y in 0..2 {
            if ctx.world.is_block_passable(target.up(y)) {
                continue;
            }
            if openable(ctx.world.get_block_state(target.up(y))) {
                doors_there = true;
            } else {
                blocked = true;
            }
        }
        if blocked || !(doors_here || doors_there) {
            continue;
        }
        ctx.edges.push(Edge {
            movement: Movement { target, data: MoveData { execute: &execute_door_move, is_reached: &default_is_reached } },
            cost,
        });
    }
}

// --- Execution ---

/// Open whatever door or gate is in the way (Baritone's openDoors), then walk to the target.
fn execute_door_move(mut ctx: ExecuteCtx) {
    let ExecuteCtx { start, target, .. } = ctx;
    let Some(dir) = direction(start, target) else {
        ctx.look_at(target.center());
        ctx.walk(WalkDirection::Forward);
        return;
    };
    for (pos, side) in [(start, dir.left().left()), (target, dir), (start.up(1), dir.left().left()), (target.up(1), dir)] {
        let state = ctx.get_block_state(pos);
        let in_the_way = (is_door(state) && !door_passable(state, side)) || (is_gate(state) && !is_open(state) && pos != start && pos != start.up(1));
        if in_the_way {
            ctx.walk(WalkDirection::None);
            ctx.look_at_exact(pos.center());
            let face = Direction::from(dir).opposite();
            ctx.commands.entity(ctx.entity).queue(move |entity: EntityWorldMut<'_>| open(entity, pos, face, dir));
            return;
        }
    }
    ctx.look_at(target.center());
    ctx.walk(WalkDirection::Forward);
}

/// The direction from one block to its neighbour.
fn direction(from: BlockPos, to: BlockPos) -> Option<CardinalDirection> {
    Some(match (to.x - from.x, to.z - from.z) {
        (0, -1) => CardinalDirection::North,
        (0, 1) => CardinalDirection::South,
        (-1, 0) => CardinalDirection::West,
        (1, 0) => CardinalDirection::East,
        _ => return None,
    })
}

/// When this bot last clicked which door, so a click the server hasn't answered yet isn't
/// repeated every tick (a second click would close it again).
#[derive(Component)]
struct LastDoorClick(BlockPos, Instant);

const CLICK_COOLDOWN: Duration = Duration::from_millis(400);

/// Right-click a door or gate the bot is looking at, predicting the result like the vanilla
/// client: the door (both halves) toggles; a gate opening away from the player swings to face
/// the way the player walks.
fn open(mut entity: EntityWorldMut<'_>, pos: BlockPos, face: Direction, walking: CardinalDirection) {
    let id = entity.id();
    if entity.get::<LastDoorClick>().is_some_and(|c| c.0 == pos && c.1.elapsed() < CLICK_COOLDOWN) {
        return;
    }
    let (Some(world_holder), Some(position), Some(dimensions), Some(look)) =
        (entity.get::<WorldHolder>(), entity.get::<Position>(), entity.get::<EntityDimensions>(), entity.get::<LookDirection>())
    else {
        return;
    };
    let eye = position.up(dimensions.eye_height as f64);
    let player_pos = **position;
    let aim = pos.center();
    let to_aim = aim - eye;
    // Wait for the look the move asked for, so the click matches where the bot faces.
    if view_vector(*look).dot(to_aim) < 0.9 * to_aim.length() {
        return;
    }
    let world = world_holder.shared.clone();
    let state = world.read().get_block_state(pos).unwrap_or_default();
    let mut changes = Vec::new();
    if is_door(state) {
        let open = !is_open(state);
        let other = if state.get_property("half") == Some("upper") { pos.down(1) } else { pos.up(1) };
        changes.push((pos, with_open(state, open)));
        let other_state = world.read().get_block_state(other).unwrap_or_default();
        if is_door(other_state) {
            changes.push((other, with_open(other_state, open)));
        }
    } else if is_gate(state) {
        let mut block = state.to_trait().boxed();
        if is_open(state) {
            let _ = block.set_property("open", "false");
        } else {
            if cardinal(block.get_property("facing")) == Some(walking.left().left()) {
                let _ = block.set_property("facing", direction_name(walking));
            }
            let _ = block.set_property("open", "true");
        }
        changes.push((pos, block.as_block_state()));
    } else {
        return;
    }
    let Some(mut prediction) = entity.get_mut::<BlockStatePredictionHandler>() else { return };
    let seq = prediction.start_predicting();
    for (at, new) in changes {
        let old = world.read().set_block_state(at, new).unwrap_or_default();
        prediction.retain_known_server_state(at, old, player_pos);
    }
    entity.insert(LastDoorClick(pos, Instant::now()));
    let hit = azalea::core::hit_result::BlockHitResult {
        location: pos.center() + face.normal_vec3() * 0.5,
        direction: face,
        block_pos: pos,
        inside: false,
        world_border: false,
        miss: false,
    };
    entity.world_scope(|world| {
        world.trigger(SendGamePacketEvent::new(id, ServerboundUseItemOn { hand: InteractionHand::MainHand, block_hit: (&hit).into(), seq }));
        world.trigger(SwingArmEvent { entity: id });
    });
}

fn direction_name(dir: CardinalDirection) -> &'static str {
    match dir {
        CardinalDirection::North => "north",
        CardinalDirection::South => "south",
        CardinalDirection::West => "west",
        CardinalDirection::East => "east",
    }
}

#[cfg(test)]
mod tests {
    use azalea::pathfinder::goals::BlockPosGoal;

    use super::{super::sim::World, *};

    fn door(facing: &str, half: &str, open: bool) -> BlockState {
        let mut block = BlockState::from(BlockKind::OakDoor).to_trait().boxed();
        block.set_property("facing", facing).unwrap();
        block.set_property("half", half).unwrap();
        block.set_property("open", if open { "true" } else { "false" }).unwrap();
        block.as_block_state()
    }

    #[test]
    fn door_sides_follow_baritone() {
        // A closed door facing north has its panel on the south side of its block.
        let closed = door("north", "lower", false);
        assert!(!door_passable(closed, CardinalDirection::North));
        assert!(door_passable(closed, CardinalDirection::South));
        assert!(door_passable(closed, CardinalDirection::East));
        let open = door("north", "lower", true);
        // Left hinge (the default): the open panel lies on the east side.
        assert!(!door_passable(open, CardinalDirection::East));
        assert!(door_passable(open, CardinalDirection::North));
    }

    /// Two rooms split by a stone wall along z = 2, with a closed door in it at x = 0.
    fn wall_with(door_lower: BlockState, door_upper: BlockState) -> World {
        let mut world = World::floor(-4..=4, 70, -4..=8);
        for x in -4..=4 {
            for y in 71..=73 {
                world.set(BlockPos::new(x, y, 2), BlockKind::Stone.into());
            }
        }
        world.set(BlockPos::new(0, 71, 2), door_lower);
        world.set(BlockPos::new(0, 72, 2), door_upper);
        world
    }

    #[test]
    fn walks_through_a_closed_oak_door() {
        let world = wall_with(door("north", "lower", false), door("north", "upper", false));
        let goal = BlockPos::new(0, 71, 5);
        // Mining allowed: the door must still be opened, not broken.
        let mut sim = world.simulate(BlockPos::new(0, 71, -1), &[], true, BlockPosGoal(goal));
        assert!(sim.reaches(goal, 300), "ended at {}", sim.position());
        let lower = sim.block(BlockPos::new(0, 71, 2));
        assert_eq!(BlockKind::from(lower), BlockKind::OakDoor);
        assert!(is_open(lower), "door left closed: {lower:?}");
    }

    #[test]
    fn walks_through_a_fence_gate() {
        let mut gate = BlockState::from(BlockKind::OakFenceGate).to_trait().boxed();
        gate.set_property("facing", "north").unwrap();
        let world = wall_with(gate.as_block_state(), BlockState::AIR);
        let goal = BlockPos::new(0, 71, 5);
        let mut sim = world.simulate(BlockPos::new(0, 71, -1), &[], false, BlockPosGoal(goal));
        assert!(sim.reaches(goal, 300), "ended at {}", sim.position());
        let gate = sim.block(BlockPos::new(0, 71, 2));
        assert!(is_open(gate), "gate left closed: {gate:?}");
    }
}
