//! Baritone's pathing on top of Azalea's pathfinder: the moves Azalea lacks, Baritone's settings
//! (`[pathing]`) applied to every move, mob avoidance, backtrack favouring and planning ahead.
//!
//! [`bot_moves`] is the successor function every search runs. It takes Azalea's own moves,
//! drops or reprices them as the settings say, adds the extra moves from the submodules, then
//! applies what holds for every move: no breaking `avoid_breaking` blocks, no walking into
//! `avoid` blocks, Baritone's favouring (mobs, spawners, the previous path), and one edge per
//! target (the cheapest, so replaying a found path picks the same move the search used).

mod climb;
mod doors;
mod fall;
mod place_moves;
mod plan;
mod search;
#[cfg(test)]
mod sim;
mod walk;

pub use place_moves::{PlaceMovesPlugin, allow_building};
pub use plan::PathingPlugin;

use std::f32::consts::SQRT_2;

use azalea::{
    app::{App, Plugin},
    ecs::prelude::*,
    entity::{Jumping, LocalEntity, Physics},
    pathfinder::{
        costs::{BLOCK_BREAK_ADDITIONAL_PENALTY, JUMP_PENALTY, SPRINT_ONE_BLOCK_COST, WALK_ONE_BLOCK_COST},
        moves::{MovesCtx, default_move, should_mine_block_state},
        positions::RelBlockPos,
    },
    physics::{ai_step, fluids::update_in_water_state_and_do_fluid_pushing},
    prelude::*,
    registry::builtin::BlockKind,
};

use search::SearchSettings;

/// Capture what the next search of this bot should know (call right before starting it):
/// `[pathing]`, hostile mobs and spawners around (when `avoid_mobs`), and, when
/// `favor_previous`, the nodes of the bot's last path, which re-planning toward the same
/// target favours. Not favouring also forgets the last path.
pub fn prepare_search(bot: &Client, favor_previous: bool, avoid_mobs: bool) {
    let previous = if favor_previous { plan::last_path(bot) } else {
        plan::forget_path(bot);
        Vec::new()
    };
    search::prepare(bot, avoid_mobs, &previous);
}

/// Every move a search considers from `node`.
pub fn bot_moves(ctx: &mut MovesCtx, node: RelBlockPos) {
    let settings = search::settings(ctx);
    let s = &*settings;
    // Standing in a doorway: only straight walks out through it, as Baritone does (a diagonal
    // would catch on the door).
    let in_doorway = (0..2).any(|y| !ctx.world.is_block_passable(node.up(y)) && doors::openable(ctx.world.get_block_state(node.up(y))));
    if !in_doorway {
        // Hanging on a ladder or vine: Baritone neither drops, jumps nor cuts corners from one.
        let hanging = !ctx.world.is_block_standable(node.down(1))
            && (climb::is_climbable(ctx.world.get_block_state(node)) || climb::is_climbable(ctx.world.get_block_state(node.down(1))));
        default_move(ctx, node);
        adjust_defaults(ctx, node, s, hanging);
        if !hanging {
            fall::fall_moves(ctx, node, s);
        }
        place_moves::place_moves(ctx, node, s);
        check_breaking(ctx, node, s);
        // These never break anything they shouldn't (climbing checks for itself).
        climb::climb_moves(ctx, node, s);
        walk::walk_moves(ctx, node, s);
    }
    doors::door_moves(ctx, node, s);
    finish(ctx, node, s);
}

/// The offset of an edge: horizontal distance (in blocks, the larger axis) and height change.
fn shape(node: RelBlockPos, target: RelBlockPos) -> (i32, i32, i32, i32) {
    let (dx, dy, dz) = (target.x as i32 - node.x as i32, target.y - node.y, target.z as i32 - node.z as i32);
    (dx, dy, dz, dx.abs().max(dz.abs()))
}

/// Azalea's moves under Baritone's settings: parkour and digging straight down only when
/// allowed, the configured jump penalty, and walking prices when sprinting is off.
fn adjust_defaults(ctx: &mut MovesCtx, node: RelBlockPos, s: &SearchSettings, hanging: bool) {
    let in_water = ctx.world.is_block_water(node);
    ctx.edges.retain_mut(|edge| {
        let (dx, dy, dz, horizontal) = shape(node, edge.movement.target);
        let parkour = horizontal >= 2 && dy >= 0;
        if parkour && !s.allow_parkour {
            return false;
        }
        if hanging && (parkour || (horizontal >= 1 && dy < 0) || (dx != 0 && dz != 0)) {
            return false;
        }
        if horizontal == 0 && dy < 0 && !s.allow_downward {
            return false;
        }
        if parkour || (dy == 1 && horizontal == 1) {
            edge.cost += s.jump_penalty - JUMP_PENALTY;
        }
        if !s.allow_sprint && !in_water && dy == 0 && horizontal == 1 {
            let length = if dx != 0 && dz != 0 { SQRT_2 } else { 1. };
            edge.cost += (WALK_ONE_BLOCK_COST - SPRINT_ONE_BLOCK_COST) * length;
        }
        true
    });
}

/// The blocks a move made by Azalea's mining moves (and pillars, bridges and drops) digs out:
/// the target column up to head height of the higher end, and the start column above the head
/// when stepping up.
fn dug_blocks(node: RelBlockPos, target: RelBlockPos) -> impl Iterator<Item = RelBlockPos> {
    let top = node.y.max(target.y) + 1;
    let at_target = (target.y..=top).map(move |y| RelBlockPos::new(target.x, y, target.z));
    let at_node = (node.y + 2..=target.y + 1).map(move |y| RelBlockPos::new(node.x, y, node.z));
    at_target.chain(at_node)
}

/// Drop moves that would break a block on `avoid_breaking` (or a ladder, vine, door or gate:
/// those are walked through, see climb.rs and doors.rs), and charge the configured penalty for
/// each block broken instead of Azalea's fixed one.
fn check_breaking(ctx: &mut MovesCtx, node: RelBlockPos, s: &SearchSettings) {
    // Trips that don't dig never price a block finitely, so there's nothing to check.
    if !ctx.mining_cache.cost_for(BlockKind::Dirt.into()).is_finite() {
        return;
    }
    let world = ctx.world;
    let extra = s.break_penalty - BLOCK_BREAK_ADDITIONAL_PENALTY;
    ctx.edges.retain_mut(|edge| {
        let mut broken = 0;
        for pos in dug_blocks(node, edge.movement.target) {
            if world.is_block_passable(pos) {
                continue;
            }
            let state = world.get_block_state(pos);
            if !should_mine_block_state(state) || BlockKind::from(state) == BlockKind::Lava {
                continue;
            }
            if s.avoid_breaking.contains(&BlockKind::from(state)) || climb::is_climbable(state) || doors::openable(state) {
                return false;
            }
            broken += 1;
        }
        edge.cost += extra * broken as f32;
        true
    });
}

/// Blocks no move walks into whatever `avoid` says (Baritone's canWalkThrough refuses them):
/// cobwebs hold the bot for seconds and an end portal takes it to another dimension.
const NEVER_WALK_INTO: [BlockKind; 2] = [BlockKind::Cobweb, BlockKind::EndPortal];

/// What holds for every move: leaving soul sand is slow, `avoid` blocks are never walked
/// into, favouring multiplies the price, and only the cheapest edge to each target stays.
fn finish(ctx: &mut MovesCtx, node: RelBlockPos, s: &SearchSettings) {
    let leaving_soul_sand = walk::soft_floor(ctx, node) == Some(walk::SoftFloor::SoulSand);
    let world = ctx.world;
    let origin = world.origin();
    ctx.edges.retain_mut(|edge| {
        let target = edge.movement.target;
        for pos in [target, target.up(1)] {
            let kind = BlockKind::from(world.get_block_state(pos));
            if NEVER_WALK_INTO.contains(&kind) || s.avoid.contains(&kind) {
                return false;
            }
        }
        let (dx, _, dz, horizontal) = shape(node, target);
        if leaving_soul_sand && horizontal == 1 {
            edge.cost += walk::SOUL_SAND_HALF_PENALTY * if dx != 0 && dz != 0 { SQRT_2 } else { 1. };
        }
        if s.has_favoring() {
            edge.cost *= s.favoring(target.apply(origin));
        }
        edge.cost.is_finite() && edge.cost >= 0.
    });
    dedupe(ctx);
}

/// Keep only the cheapest edge to each target. Azalea replays a found path by taking the first
/// edge to each node, which must be the one the search priced.
fn dedupe(ctx: &mut MovesCtx) {
    let edges = &mut *ctx.edges;
    let mut i = 0;
    while i < edges.len() {
        let target = edges[i].movement.target;
        if let Some(j) = (0..i).find(|&j| edges[j].movement.target == target) {
            if edges[i].cost < edges[j].cost {
                edges.swap(i, j);
            }
            edges.remove(i);
        } else {
            i += 1;
        }
    }
}

/// Hold swim-up while in water, like a player holding space. Azalea's pathfinder only taps
/// jump during some moves, so an idle bot, or one between moves or just after a big drop
/// into deep water, would otherwise sink to the bottom and drown.
pub struct SwimPlugin;

impl Plugin for SwimPlugin {
    fn build(&self, app: &mut App) {
        // After the game works out whether we're in water this tick, so stepping onto land
        // doesn't use last tick's value and cause a stray jump.
        app.add_systems(GameTick, hold_swim_up.after(update_in_water_state_and_do_fluid_pushing).before(ai_step));
    }
}

/// Marks bots this system is holding jump for, so it only lets go of jumps it started.
#[derive(Component)]
struct HoldingSwimUp;

fn hold_swim_up(
    mut query: Query<(Entity, &Physics, &mut Jumping, Option<&HoldingSwimUp>), With<LocalEntity>>,
    mut commands: Commands,
) {
    for (entity, physics, mut jumping, holding) in &mut query {
        if physics.is_in_water() {
            **jumping = true;
            if holding.is_none() {
                commands.entity(entity).insert(HoldingSwimUp);
            }
        } else if holding.is_some() {
            **jumping = false;
            commands.entity(entity).remove::<HoldingSwimUp>();
        }
    }
}

#[cfg(test)]
mod tests {
    use azalea::{BlockPos, pathfinder::goals::BlockPosGoal};

    use super::{sim::World, *};

    #[test]
    fn pathing_dug_blocks_cover_each_move_shape() {
        let n = RelBlockPos::new(0, 64, 0);
        let set = |t: RelBlockPos| dug_blocks(n, t).map(|p| (p.x, p.y, p.z)).collect::<Vec<_>>();
        // A walk digs the target's feet and head.
        assert_eq!(set(RelBlockPos::new(1, 64, 0)), vec![(1, 64, 0), (1, 65, 0)]);
        // A step up also digs above the bot's head.
        assert_eq!(set(RelBlockPos::new(1, 65, 0)), vec![(1, 65, 0), (1, 66, 0), (0, 66, 0)]);
        // A drop digs the whole column it falls down.
        assert_eq!(set(RelBlockPos::new(1, 62, 0)), vec![(1, 62, 0), (1, 63, 0), (1, 64, 0), (1, 65, 0)]);
        // Straight down: just the block underfoot (the bot's own blocks are open).
        assert_eq!(set(RelBlockPos::new(0, 63, 0)).first(), Some(&(0, 63, 0)));
    }

    #[test]
    fn pathing_never_breaks_avoided_blocks() {
        // A corridor walled off by a chest wall, two high: with mining allowed, the bot must go
        // the long way round (through a gap at x = 4) instead of breaking a chest.
        let mut world = World::floor(-2..=5, 70, -1..=6);
        for x in -2..=5 {
            for y in 71..=72 {
                if x != 4 {
                    world.set(BlockPos::new(x, y, 2), BlockKind::Chest.into());
                }
            }
        }
        let goal = BlockPos::new(0, 71, 5);
        let mut sim = world.simulate(BlockPos::new(0, 71, 0), &[], true, BlockPosGoal(goal));
        assert!(sim.reaches(goal, 600), "ended at {}", sim.position());
        for x in -2..=3 {
            assert_eq!(BlockKind::from(sim.block(BlockPos::new(x, 71, 2))), BlockKind::Chest, "broke the chest at x={x}");
        }
    }

    #[test]
    fn pathing_no_way_through_a_closed_chest_wall() {
        // With no gap at all and nothing but chests in the way, there's no path: never a broken
        // chest.
        let mut world = World::floor(-2..=2, 70, -1..=4);
        for x in -2..=2 {
            for y in 71..=74 {
                world.set(BlockPos::new(x, y, 2), BlockKind::Chest.into());
            }
        }
        let goal = BlockPos::new(0, 71, 4);
        let mut sim = world.simulate(BlockPos::new(0, 71, 0), &[], true, BlockPosGoal(goal));
        for _ in 0..200 {
            sim.simulation.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_ne!(BlockPos::from(sim.position()), goal);
        for x in -2..=2 {
            assert_eq!(BlockKind::from(sim.block(BlockPos::new(x, 71, 2))), BlockKind::Chest, "broke the chest at x={x}");
        }
    }
}
