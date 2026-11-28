//! Extra pathfinder moves for these bots.

mod place_moves;

pub use place_moves::{PlaceMovesPlugin, allow_building};

use azalea::{
    app::{App, Plugin},
    ecs::prelude::*,
    entity::{Jumping, LocalEntity, Physics},
    physics::{ai_step, fluids::update_in_water_state_and_do_fluid_pushing},
    prelude::*,
    core::direction::CardinalDirection,
    pathfinder::{
        astar::{Edge, Movement},
        costs::{ENTER_WATER_PENALTY, FALL_N_BLOCKS_COST, WALK_OFF_BLOCK_COST},
        moves::{
            MoveData, MovesCtx,
            basic::{descend_is_reached, execute_descend_move},
            default_move,
        },
        positions::RelBlockPos,
    },
    registry::{builtin::BlockKind, tags::blocks::CLIMBABLE},
};

/// Tallest drop worth taking. Fall damage doesn't matter (cheats.rs), but Azalea abandons a move
/// after 40 ticks, counted from the previous node: walking off the ledge (~5+ ticks) plus a
/// 28-block fall (~30 ticks) leaves some margin. Longer falls are also usually a ravine or cave
/// the bot would just have to climb back out of.
const MAX_DROP: u32 = 28;

/// Azalea's normal moves, plus dropping off ledges higher than 3 blocks, and pillaring and
/// bridging with throwaway blocks on trips that allow mining (see place_moves.rs).
pub fn bot_moves(ctx: &mut MovesCtx, node: RelBlockPos) {
    default_move(ctx, node);
    big_drop_move(ctx, node);
    place_moves::place_moves(ctx, node);
}

/// Azalea never drops more than 3 blocks because it assumes fall damage. These bots have
/// no-fall, so any drop onto solid ground or into water is safe. Lava, fire and the void
/// aren't standable, so they're never chosen as a landing.
fn big_drop_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    for dir in CardinalDirection::iter() {
        let edge = pos + RelBlockPos::new(dir.x(), 0, dir.z());
        // Room to step off the ledge without digging.
        if !ctx.world.is_block_passable(edge) || !ctx.world.is_block_passable(edge.up(1)) {
            continue;
        }
        // Air blocks below the ledge; u32::MAX means a drop into the void.
        let fall = ctx.world.fall_distance(edge);
        if fall <= 3 || fall > MAX_DROP {
            continue; // Small drops are Azalea's own descend move.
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
        let (target, water_penalty) = if ctx.world.is_block_water(below) {
            (below, ENTER_WATER_PENALTY)
        } else if ctx.world.is_standable(feet) {
            (feet, 0.)
        } else {
            continue;
        };
        ctx.edges.push(Edge {
            movement: Movement {
                target,
                data: MoveData { execute: &execute_descend_move, is_reached: &descend_is_reached },
            },
            cost: WALK_OFF_BLOCK_COST + FALL_N_BLOCKS_COST[fall as usize] + water_penalty,
        });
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
