//! Walking moves Baritone has and Azalea doesn't: diagonal ascends and descends, walking on
//! soul sand and chests (Baritone walks on both; their tops are a little low, so Azalea won't
//! stand on them), and walking on still water or lava for clients with a mod that allows it.

use std::f32::consts::SQRT_2;

use azalea::{
    SprintDirection, WalkDirection,
    core::direction::CardinalDirection,
    pathfinder::{
        astar::{Edge, Movement},
        costs::{
            CENTER_AFTER_FALL_COST, FALL_N_BLOCKS_COST, JUMP_ONE_BLOCK_COST, SPRINT_MULTIPLIER, WALK_OFF_BLOCK_COST, WALK_ONE_BLOCK_COST,
            WALK_ONE_IN_WATER_COST,
        },
        moves::{
            ExecuteCtx, MoveData, MovesCtx,
            basic::{ascend_is_reached, descend_is_reached, execute_descend_move},
            default_is_reached,
        },
        player_pos_to_block_pos,
        positions::RelBlockPos,
    },
    registry::{
        builtin::BlockKind,
        tags::blocks::COPPER_CHESTS,
    },
};

use super::search::SearchSettings;

/// Baritone's WALK_ONE_OVER_SOUL_SAND_COST.
pub const WALK_ONE_OVER_SOUL_SAND_COST: f32 = WALK_ONE_BLOCK_COST * 2.;
/// What a soul sand floor adds to a one-block walk at each end (Baritone charges half the slow
/// down for the block left and half for the block entered).
pub const SOUL_SAND_HALF_PENALTY: f32 = (WALK_ONE_OVER_SOUL_SAND_COST - WALK_ONE_BLOCK_COST) / 2.;

/// A floor Baritone walks on that sits too low for Azalea to call it standable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftFloor {
    SoulSand,
    Chest,
}

/// The soft floor under `feet`, if that's what it is. Most floors are ruled out by the cheap
/// checks first.
pub fn soft_floor(ctx: &MovesCtx, feet: RelBlockPos) -> Option<SoftFloor> {
    let floor = feet.down(1);
    if ctx.world.is_block_standable(floor) || ctx.world.is_block_passable(floor) {
        return None;
    }
    let kind = BlockKind::from(ctx.world.get_block_state(floor));
    match kind {
        BlockKind::SoulSand => Some(SoftFloor::SoulSand),
        BlockKind::Chest | BlockKind::TrappedChest | BlockKind::EnderChest => Some(SoftFloor::Chest),
        _ if COPPER_CHESTS.contains(&kind) => Some(SoftFloor::Chest),
        _ => None,
    }
}

/// Whether a move may end at `feet`: solid ground, or a soft floor.
fn floor_ok(ctx: &MovesCtx, feet: RelBlockPos) -> bool {
    ctx.world.is_block_standable(feet.down(1)) || soft_floor(ctx, feet).is_some()
}

fn soul_sand_penalty(floor: Option<SoftFloor>) -> f32 {
    if floor == Some(SoftFloor::SoulSand) { SOUL_SAND_HALF_PENALTY } else { 0. }
}

fn walk_cost(settings: &SearchSettings, sprint_ok: bool) -> f32 {
    if settings.allow_sprint && sprint_ok { WALK_ONE_BLOCK_COST * SPRINT_MULTIPLIER } else { WALK_ONE_BLOCK_COST }
}

fn push(ctx: &mut MovesCtx, target: RelBlockPos, data: MoveData, cost: f32) {
    ctx.edges.push(Edge { movement: Movement { target, data }, cost });
}

const WALK: MoveData = MoveData { execute: &execute_walk, is_reached: &default_is_reached };
const STEP_UP: MoveData = MoveData { execute: &execute_step_up, is_reached: &ascend_is_reached };
const DESCEND: MoveData = MoveData { execute: &execute_descend_move, is_reached: &descend_is_reached };

pub fn walk_moves(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    let here = soft_floor(ctx, pos);
    let in_water = ctx.world.is_block_water(pos);
    // Shallow water with a floor: Azalea only swims on to more water or jumps out a block up.
    let wading = in_water && ctx.world.is_block_standable(pos.down(1));
    for dir in CardinalDirection::iter() {
        if !in_water {
            soft_floor_moves(ctx, pos, here, dir, settings);
        }
        if wading {
            wade_out(ctx, pos, dir);
        }
        if settings.assume_walk_on_water || settings.assume_walk_on_lava {
            liquid_walk(ctx, pos, dir, settings);
        }
        if settings.allow_diagonal_ascend && !in_water {
            diagonal_ascend(ctx, pos, here, dir, settings);
        }
        if settings.allow_diagonal_descend && !in_water {
            diagonal_descend(ctx, pos, dir, settings);
        }
    }
}

/// Walk out of shallow water onto dry ground at the same height (Baritone's traverse out of
/// water, at its water walking price).
fn wade_out(ctx: &mut MovesCtx, pos: RelBlockPos, dir: CardinalDirection) {
    let next = pos + RelBlockPos::new(dir.x(), 0, dir.z());
    if ctx.world.is_passable(next) && floor_ok(ctx, next) {
        push(ctx, next, WALK, WALK_ONE_IN_WATER_COST);
    }
}

/// Walks, steps up and drops onto soul sand and chests, and steps up off them.
fn soft_floor_moves(ctx: &mut MovesCtx, pos: RelBlockPos, here: Option<SoftFloor>, dir: CardinalDirection, settings: &SearchSettings) {
    let step = RelBlockPos::new(dir.x(), 0, dir.z());
    let next = pos + step;
    // Walk onto a soft floor. (Walking off one is Azalea's own move: it doesn't check the floor
    // it leaves.)
    if ctx.world.is_passable(next)
        && let Some(floor) = soft_floor(ctx, next)
    {
        push(ctx, next, WALK, walk_cost(settings, true) + soul_sand_penalty(floor.into()));
    }
    // Diagonally onto one, past at least one open side.
    let side = pos + RelBlockPos::new(dir.right().x(), 0, dir.right().z());
    let diagonal = next + RelBlockPos::new(dir.right().x(), 0, dir.right().z());
    if ctx.world.is_passable(diagonal)
        && (ctx.world.is_passable(next) || ctx.world.is_passable(side))
        && let Some(floor) = soft_floor(ctx, diagonal)
    {
        push(ctx, diagonal, WALK, walk_cost(settings, true) * SQRT_2 + soul_sand_penalty(floor.into()) * SQRT_2);
    }
    // Step up onto one, or off one onto anything. Azalea only jumps off solid floors, but soul
    // sand and chests are high enough to jump a block from.
    let up = next.up(1);
    let jump_from_here = here.is_some() || ctx.world.is_block_solid(pos.down(1));
    if jump_from_here && ctx.world.is_block_passable(pos.up(2)) && ctx.world.is_passable(up) {
        let onto_soft = soft_floor(ctx, up);
        if onto_soft.is_some() || (here.is_some() && ctx.world.is_block_standable(next)) {
            push(ctx, up, STEP_UP, WALK_ONE_BLOCK_COST.max(*JUMP_ONE_BLOCK_COST) + settings.jump_penalty + soul_sand_penalty(onto_soft));
        }
    }
    // Drop onto one.
    if ctx.world.is_passable(next) {
        let fall = ctx.world.fall_distance(next);
        if (1..=settings.max_fall_no_water.min(3)).contains(&fall) {
            let landing = next.down(fall as i32);
            if soft_floor(ctx, landing).is_some() {
                push(ctx, landing, DESCEND, WALK_OFF_BLOCK_COST + FALL_N_BLOCKS_COST[fall as usize].max(CENTER_AFTER_FALL_COST));
            }
        }
    }
}

/// Walking on still water or lava, with `assume_walk_on_water`/`assume_walk_on_lava`.
fn liquid_walk(ctx: &mut MovesCtx, pos: RelBlockPos, dir: CardinalDirection, settings: &SearchSettings) {
    let next = pos + RelBlockPos::new(dir.x(), 0, dir.z());
    let diagonal = next + RelBlockPos::new(dir.right().x(), 0, dir.right().z());
    let side = pos + RelBlockPos::new(dir.right().x(), 0, dir.right().z());
    for (target, factor) in [(next, 1.), (diagonal, SQRT_2)] {
        if !ctx.world.is_passable(target) || (factor > 1. && !ctx.world.is_passable(next) && !ctx.world.is_passable(side)) {
            continue;
        }
        let floor = target.down(1);
        let walkable = if ctx.world.is_block_water(floor) {
            settings.assume_walk_on_water
        } else {
            let state = ctx.world.get_block_state(floor);
            settings.assume_walk_on_lava && BlockKind::from(state) == BlockKind::Lava && state.get_property("level") == Some("0")
        };
        if walkable {
            push(ctx, target, WALK, (WALK_ONE_BLOCK_COST + settings.walk_on_water_penalty) * factor);
        }
    }
}

/// Baritone's diagonal ascend: up a block diagonally, past a side column that's open all the
/// way up (and isn't itself a step, or a plain ascend would do).
fn diagonal_ascend(ctx: &mut MovesCtx, pos: RelBlockPos, here: Option<SoftFloor>, dir: CardinalDirection, settings: &SearchSettings) {
    if here.is_none() && !ctx.world.is_block_solid(pos.down(1)) {
        return;
    }
    if !ctx.world.is_block_passable(pos.up(2)) {
        return;
    }
    let right = dir.right();
    let a = pos + RelBlockPos::new(dir.x(), 0, dir.z());
    let b = pos + RelBlockPos::new(right.x(), 0, right.z());
    let dest = pos + RelBlockPos::new(dir.x() + right.x(), 0, dir.z() + right.z());
    let target = dest.up(1);
    if !ctx.world.is_block_standable(dest) || !ctx.world.is_passable(target) {
        return;
    }
    let column = |c: RelBlockPos| [0, 1, 2].map(|y| ctx.world.is_block_passable(c.up(y)));
    let [a_low, a_mid, a_top] = column(a);
    let [b_low, b_mid, b_top] = column(b);
    let a_clear = a_low && a_mid && a_top;
    let b_clear = b_low && b_mid && b_top;
    if !a_clear && !b_clear {
        return;
    }
    // A plain ascend onto the side block would do; or the side would bonk the bot's head.
    if (a_top && a_mid && ctx.world.is_block_standable(a)) || (b_top && b_mid && ctx.world.is_block_standable(b)) {
        return;
    }
    if (!a_top && a_mid && a_low) || (!b_top && b_mid && b_low) {
        return;
    }
    push(ctx, target, STEP_UP, WALK_ONE_BLOCK_COST * SQRT_2 + *JUMP_ONE_BLOCK_COST + settings.jump_penalty);
}

/// Baritone's diagonal descend: down a block diagonally, past at least one open side.
fn diagonal_descend(ctx: &mut MovesCtx, pos: RelBlockPos, dir: CardinalDirection, settings: &SearchSettings) {
    let right = dir.right();
    let a = pos + RelBlockPos::new(dir.x(), 0, dir.z());
    let b = pos + RelBlockPos::new(right.x(), 0, right.z());
    let dest = pos + RelBlockPos::new(dir.x() + right.x(), 0, dir.z() + right.z());
    let target = dest.down(1);
    if !ctx.world.is_passable(dest) || !ctx.world.is_block_passable(target) || !floor_ok(ctx, target) {
        return;
    }
    let a_clear = ctx.world.is_passable(a);
    let b_clear = ctx.world.is_passable(b);
    if !a_clear && !b_clear {
        return;
    }
    let walk = walk_cost(settings, a_clear && b_clear) * if a_clear && b_clear { SQRT_2 } else { SQRT_2 - 0.001 };
    let landing = soul_sand_penalty(soft_floor(ctx, target));
    push(ctx, target, DESCEND, walk + landing + FALL_N_BLOCKS_COST[1].max(CENTER_AFTER_FALL_COST));
}

// --- Execution ---

fn execute_walk(mut ctx: ExecuteCtx) {
    ctx.jump_if_in_water();
    ctx.look_at(ctx.target.center());
    ctx.sprint(SprintDirection::Forward);
}

/// Walk at the higher block and jump once the bot is lined up and close, like Azalea's ascend.
fn execute_step_up(mut ctx: ExecuteCtx) {
    let ExecuteCtx { target, start, position, .. } = ctx;
    ctx.jump_if_in_water();
    ctx.look_at(target.center());
    ctx.walk(WalkDirection::Forward);
    let flat = (target.center() - position).horizontal_distance_squared().sqrt();
    if player_pos_to_block_pos(position) == start && ctx.physics.on_ground() && target.y as f64 - position.y > 0.5 && flat < 1.6 {
        ctx.jump();
    }
}

#[cfg(test)]
mod tests {
    use azalea::{BlockPos, pathfinder::goals::BlockPosGoal};

    use super::{super::sim::*, *};
    use crate::config::Config;

    fn diagonals() -> SearchSettings {
        let mut config = Config::default();
        config.pathing.allow_diagonal_ascend = true;
        config.pathing.allow_diagonal_descend = true;
        SearchSettings::from_config(&config)
    }

    #[test]
    fn walks_across_soul_sand() {
        // A soul sand strip the bot has to cross: Azalea alone sees a hole.
        let mut world = World::floor(0..=0, 70, 0..=6);
        for z in 2..=4 {
            world.set(BlockPos::new(0, 70, z), BlockKind::SoulSand.into());
        }
        let goal = BlockPos::new(0, 71, 6);
        let mut sim = world.simulate(BlockPos::new(0, 71, 0), &[], false, BlockPosGoal(goal));
        assert!(sim.reaches(goal, 300), "ended at {}", sim.position());
    }

    #[test]
    fn steps_diagonally_up_and_down() {
        // A one-wide staircase going up and back down diagonally, with nothing beside it.
        let mut world = World::floor(0..=0, 70, 0..=0);
        world.set(BlockPos::new(1, 71, 1), BlockKind::Stone.into());
        world.set(BlockPos::new(1, 70, 1), BlockKind::Stone.into());
        world.set(BlockPos::new(2, 70, 2), BlockKind::Stone.into());
        let goal = BlockPos::new(2, 71, 2);
        let mut sim = world.simulate_with(BlockPos::new(0, 71, 0), &[], false, BlockPosGoal(goal), Some(diagonals()));
        assert!(sim.reaches(goal, 300), "ended at {}", sim.position());
    }
}
