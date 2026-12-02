//! Path upkeep Azalea's executor doesn't do the way Baritone does:
//!
//! - Planning ahead: Azalea only looks for the next stretch of a partial path once fewer than
//!   5 moves are left, and the bot often stands still at the end waiting for it. Baritone
//!   starts once the rest of the path is worth less than `planning_tick_lookahead` ticks
//!   (150: about 40 blocks of sprinting). The new stretch is searched from the end of the
//!   current path and spliced on by Azalea when it arrives.
//! - Remembering the path, for backtrack favouring when re-planning (search.rs).
//! - `allow_sprint = false`: Azalea's walking moves always sprint; this holds it back.

use std::sync::Arc;

use azalea::{
    BlockPos,
    app::{App, Plugin},
    ecs::prelude::*,
    entity::LocalEntity,
    pathfinder::{
        ExecutingPath, GotoEvent, Pathfinder, execute::recalculate_near_end_of_path, goals::Goal,
    },
    physics::PhysicsSystems,
    prelude::*,
    ClientMovementState,
};

use crate::config;

/// Planning ahead, path memory and sprint control. Add once.
pub struct PathingPlugin;

impl Plugin for PathingPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(GameTick, (plan_ahead.before(recalculate_near_end_of_path), remember_path, super::fall::pick_up_fall_water))
            .add_systems(GameTick, hold_back_sprint.before(PhysicsSystems));
    }
}

/// Where the last plan-ahead search started from, so each path end is planned from once.
#[derive(Component)]
struct PlannedFrom(BlockPos);

/// A goal shared with the running search, to hand to a new one.
#[derive(Debug)]
struct SameGoal(Arc<dyn Goal>);

impl Goal for SameGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        self.0.heuristic(n)
    }

    fn success(&self, n: BlockPos) -> bool {
        self.0.success(n)
    }
}

#[allow(clippy::type_complexity)]
fn plan_ahead(
    mut query: Query<(Entity, &Pathfinder, &ExecutingPath, Option<&PlannedFrom>), With<LocalEntity>>,
    mut goto_events: MessageWriter<GotoEvent>,
    mut commands: Commands,
) {
    let lookahead = config::get().pathing.planning_tick_lookahead as f32;
    for (entity, pathfinder, path, planned) in &mut query {
        if !path.is_path_partial || pathfinder.is_calculating || path.queued_path.is_some() {
            continue;
        }
        let (Some(goal), Some(opts), Some(last)) = (pathfinder.goal.clone(), pathfinder.opts.clone(), path.path.back()) else {
            continue;
        };
        let end = last.movement.target;
        if planned.is_some_and(|p| p.0 == end) {
            continue;
        }
        let remaining: f32 = path.path.iter().map(|edge| edge.cost).sum();
        if remaining >= lookahead {
            continue;
        }
        goto_events.write(GotoEvent::new(entity, SameGoal(goal), opts));
        commands.entity(entity).insert(PlannedFrom(end));
    }
}

/// Baritone keeps up to 300 movements of path history.
const MAX_REMEMBERED: usize = 300;

/// The nodes of the bot's recent path, oldest first.
#[derive(Component, Default)]
struct PathMemory {
    nodes: Vec<BlockPos>,
    /// The path's length and ends when last copied, to skip the copy while it's unchanged.
    seen: Option<(usize, BlockPos, BlockPos)>,
}

fn remember_path(query: Query<(Entity, Ref<ExecutingPath>, Option<&PathMemory>), With<LocalEntity>>, mut commands: Commands) {
    for (entity, path, memory) in &query {
        if !path.is_changed() {
            continue;
        }
        let (Some(first), Some(last)) = (path.path.front(), path.path.back()) else { continue };
        let seen = (path.path.len(), first.movement.target, last.movement.target);
        if memory.is_some_and(|m| m.seen == Some(seen)) {
            continue;
        }
        let mut nodes = memory.map(|m| m.nodes.clone()).unwrap_or_default();
        for node in std::iter::once(path.last_reached_node).chain(path.path.iter().map(|e| e.movement.target)) {
            if !nodes.contains(&node) {
                nodes.push(node);
            }
        }
        if nodes.len() > MAX_REMEMBERED {
            nodes.drain(..nodes.len() - MAX_REMEMBERED);
        }
        commands.entity(entity).insert(PathMemory { nodes, seen: Some(seen) });
    }
}

/// The nodes of this bot's recent path.
pub fn last_path(bot: &Client) -> Vec<BlockPos> {
    bot.component::<PathMemory>().map(|m| m.nodes.clone()).unwrap_or_default()
}

/// Forget the recent path (a new target: nothing to favour).
pub fn forget_path(bot: &Client) {
    let mut ecs = bot.ecs.write();
    if let Ok(mut entity) = ecs.get_entity_mut(bot.entity) {
        entity.remove::<PathMemory>();
    }
}

/// Azalea's walking moves sprint; with `allow_sprint` off, walk instead while following a path.
fn hold_back_sprint(mut query: Query<&mut ClientMovementState, (With<ExecutingPath>, With<LocalEntity>)>) {
    if config::get().pathing.allow_sprint {
        return;
    }
    for mut movement in &mut query {
        if movement.trying_to_sprint {
            movement.trying_to_sprint = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use azalea::pathfinder::goals::BlockPosGoal;

    use super::*;

    #[test]
    fn pathing_shared_goal_delegates() {
        let goal = SameGoal(Arc::new(BlockPosGoal(BlockPos::new(1, 2, 3))));
        assert!(goal.success(BlockPos::new(1, 2, 3)));
        assert_eq!(goal.heuristic(BlockPos::new(1, 2, 3)), 0.);
    }
}
