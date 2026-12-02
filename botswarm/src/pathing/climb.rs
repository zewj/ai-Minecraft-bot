//! Ladders and vines, as Baritone climbs them: up one block at a time while in one (its
//! MovementPillar on a ladder), down one at a time onto the next (MovementDownward), and in and
//! out sideways. Azalea sees a ladder's thin plate as a wall, and vines are open air it would
//! fall straight through, so none of this comes from its own moves.

use azalea::{
    Vec3, WalkDirection,
    block::BlockState,
    core::direction::CardinalDirection,
    pathfinder::{
        astar::{Edge, Movement},
        costs::WALK_ONE_BLOCK_COST,
        moves::{ExecuteCtx, MoveData, MovesCtx, default_is_reached},
        positions::RelBlockPos,
    },
    registry::{builtin::BlockKind, tags::blocks::CLIMBABLE},
};

use super::search::SearchSettings;

/// Baritone's LADDER_UP_ONE_COST.
pub const LADDER_UP_ONE_COST: f32 = 20. / 2.35;
/// Baritone's LADDER_DOWN_ONE_COST.
pub const LADDER_DOWN_ONE_COST: f32 = 20. / 3.;

/// Ladders and vines. Scaffolding is climbable too but has a solid top, so it isn't one here.
pub fn is_climbable(state: BlockState) -> bool {
    let kind = BlockKind::from(state);
    kind != BlockKind::Scaffolding && CLIMBABLE.contains(&kind)
}

/// A block a climbing bot can be in: open, or a ladder or vine.
fn climb_passable(ctx: &MovesCtx, pos: RelBlockPos) -> bool {
    ctx.world.is_block_passable(pos) || is_climbable(ctx.world.get_block_state(pos))
}

/// Ladders and vines only ever matter next to non-air, so the cheap passable check comes first.
fn climbable_at(ctx: &MovesCtx, pos: RelBlockPos) -> bool {
    is_climbable(ctx.world.get_block_state(pos))
}

pub fn climb_moves(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    let in_climbable = climbable_at(ctx, pos);
    if in_climbable {
        climb_up(ctx, pos, settings);
    }
    if settings.allow_downward {
        climb_down(ctx, pos);
    }
    walk_in(ctx, pos);
}

fn push(ctx: &mut MovesCtx, target: RelBlockPos, execute: &'static (dyn Fn(ExecuteCtx) + Send + Sync), cost: f32) {
    ctx.edges.push(Edge { movement: Movement { target, data: MoveData { execute, is_reached: &default_is_reached } }, cost });
}

/// Up one block while holding a ladder or vine. The block above the head may need breaking
/// (five times the price, as Baritone has it: digging while hanging is slow), unless it's more
/// ladder.
fn climb_up(ctx: &mut MovesCtx, pos: RelBlockPos, settings: &SearchSettings) {
    let target = pos.up(1);
    if !climb_passable(ctx, target) {
        return;
    }
    let head = target.up(1);
    let dig = if climb_passable(ctx, head) {
        0.
    } else {
        let state = ctx.world.get_block_state(head);
        if settings.avoid_breaking.contains(&BlockKind::from(state)) {
            return;
        }
        let cost = ctx.world.cost_for_breaking_block(head, ctx.mining_cache);
        if cost == f32::INFINITY {
            return;
        }
        cost * 5.
    };
    push(ctx, target, &execute_climb_up, LADDER_UP_ONE_COST + dig);
}

/// Down one block onto the ladder or vine below, which has to lead somewhere: more of it, or
/// ground.
fn climb_down(ctx: &mut MovesCtx, pos: RelBlockPos) {
    let target = pos.down(1);
    if !climbable_at(ctx, target) {
        return;
    }
    let below = target.down(1);
    if !(ctx.world.is_block_standable(below) || climbable_at(ctx, below)) {
        return;
    }
    push(ctx, target, &execute_climb_down, LADDER_DOWN_ONE_COST);
}

/// Sideways into a ladder or vine, onto the top of one, or off one onto ground: walks Azalea
/// doesn't make because a ladder looks solid to it or the floor is a vine.
fn walk_in(ctx: &mut MovesCtx, pos: RelBlockPos) {
    for dir in CardinalDirection::iter() {
        let target = pos + RelBlockPos::new(dir.x(), 0, dir.z());
        let (feet_passable, head_passable) = (ctx.world.is_block_passable(target), ctx.world.is_block_passable(target.up(1)));
        let feet_climbable = !feet_passable && climbable_at(ctx, target);
        let head_climbable = !head_passable && climbable_at(ctx, target.up(1));
        if !(feet_passable || feet_climbable) || !(head_passable || head_climbable) {
            continue;
        }
        let floor_standable = ctx.world.is_block_standable(target.down(1));
        let floor_climbable = !floor_standable && climbable_at(ctx, target.down(1));
        // Feet in a vine (passable to Azalea) or on top of a ladder also hold the bot.
        let feet_vine = feet_passable && climbable_at(ctx, target);
        let holds = floor_standable || feet_climbable || feet_vine || floor_climbable;
        // A plain walk onto ground is Azalea's forward move.
        let anything_climbable = feet_climbable || head_climbable || floor_climbable || feet_vine;
        if !holds || !anything_climbable {
            continue;
        }
        push(ctx, target, &execute_walk_in, WALK_ONE_BLOCK_COST);
    }
}

// --- Execution ---

/// Hold jump while centred in the ladder: climbing goes 0.2 blocks a tick while jump is held.
fn execute_climb_up(mut ctx: ExecuteCtx) {
    let head = ctx.target.up(1);
    // More ladder overhead is climbed, not dug.
    if !is_climbable(ctx.get_block_state(head)) && ctx.mine_while_at_start(head) {
        return;
    }
    center(&mut ctx);
    ctx.jump();
}

/// Let go of everything: a climbing bot slides down at 0.15 blocks a tick.
fn execute_climb_down(mut ctx: ExecuteCtx) {
    center(&mut ctx);
}

/// Walk to the middle of the target block, and stop there.
fn execute_walk_in(mut ctx: ExecuteCtx) {
    center(&mut ctx);
    ctx.jump_if_in_water();
}

/// Steer to the middle of the target block and stop there, allowing for the bot's momentum
/// (walking onto a ladder top at speed would carry it off the far side).
fn center(ctx: &mut ExecuteCtx) {
    let mut center = ctx.target.center();
    // A ladder's plate is solid enough to stand on: keep to the open side of the block, or the
    // bot ends up perched on top of the ladder instead of climbing down it.
    for pos in [ctx.target, ctx.target.down(1)] {
        let state = ctx.get_block_state(pos);
        if BlockKind::from(state) == BlockKind::Ladder {
            let away = match state.get_property("facing") {
                Some("north") => (0., -1.),
                Some("south") => (0., 1.),
                Some("west") => (-1., 0.),
                Some("east") => (1., 0.),
                _ => (0., 0.),
            };
            center = Vec3::new(center.x + away.0 * 0.15, center.y, center.z + away.1 * 0.15);
            break;
        }
    }
    let velocity = ctx.physics.velocity;
    let aim = Vec3::new(center.x - velocity.x * 3., center.y, center.z - velocity.z * 3.);
    let offset = (aim - ctx.position).horizontal_distance_squared().sqrt();
    if offset > 0.1 {
        ctx.look_at(aim);
        ctx.walk(WalkDirection::Forward);
    } else {
        ctx.walk(WalkDirection::None);
    }
}

#[cfg(test)]
mod tests {
    use azalea::{BlockPos, pathfinder::goals::BlockPosGoal};

    use super::{super::sim::*, *};
    use crate::config::Config;

    /// A 4-high stone wall along x = 1 (z = 0 only) on a stone floor at y = 63, with a ladder up
    /// its west face.
    fn ladder_wall() -> World {
        let mut world = World::floor(-4..=4, 63, -4..=4);
        let mut ladder = BlockState::from(BlockKind::Ladder).to_trait().boxed();
        ladder.set_property("facing", "west").unwrap();
        let ladder = ladder.as_block_state();
        for y in 64..=67 {
            world.set(BlockPos::new(1, y, 0), BlockKind::Stone.into());
            world.set(BlockPos::new(0, y, 0), ladder);
        }
        world
    }

    /// Falls taller than 3 blocks aren't allowed, so jumping off the wall isn't a way down.
    fn no_big_falls() -> super::super::search::SearchSettings {
        let mut config = Config::default();
        config.pathing.no_fall_damage = false;
        config.pathing.allow_water_bucket_fall = false;
        super::super::search::SearchSettings::from_config(&config)
    }

    #[test]
    fn climbs_a_ladder_up_four() {
        let goal = BlockPos::new(1, 68, 0);
        let mut sim = ladder_wall().simulate(BlockPos::new(-1, 64, 0), &[], false, BlockPosGoal(goal));
        assert!(sim.reaches(goal, 400), "ended at {}", sim.position());
        // Climbed, not dug: the ladder is all still there.
        for y in 64..=67 {
            assert_eq!(sim.block(BlockPos::new(0, y, 0)).as_block_kind(), BlockKind::Ladder);
        }
    }

    #[test]
    fn climbs_a_ladder_down_four() {
        let goal = BlockPos::new(-1, 64, 0);
        let mut sim = ladder_wall().simulate_with(BlockPos::new(1, 68, 0), &[], false, BlockPosGoal(goal), Some(no_big_falls()));
        // Above the floor the bot is always on the ladder or the wall top: it climbed down.
        let mut left_the_column = None;
        let reached = sim.reaches_with(goal, 400, |s| {
            let p = s.position();
            if p.y > 64.5 && !(-0.05..2.05).contains(&p.x) {
                left_the_column.get_or_insert(p);
            }
        });
        assert!(reached, "ended at {}", sim.position());
        assert_eq!(left_the_column, None);
        assert_eq!(sim.block(BlockPos::new(0, 66, 0)).as_block_kind(), BlockKind::Ladder);
    }
}
