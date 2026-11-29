//! Placing a block in the exact state a schematic asks for: facing, axis, top or bottom
//! half, wall or floor, sign rotation...
//!
//! Vanilla decides those from how the player places the block: which face they click,
//! where on it, and which way they look. Each kind of block has its own rule (stairs face the
//! way you look, furnaces face you, torches face away from the wall...). A short table covers
//! the common cases ([`rules`]). For anything it gets wrong, the bot notices the wrong result,
//! breaks the block and tries the next rule. What works is remembered in
//! placement_rules.txt, so each kind is learned once.
//!
//! - [`rules`]: orientation rules and what was learned
//! - [`compare`]: whether a block counts as right
//! - [`plan`]: the click that places a block
//! - this file: carrying the click out and checking the result

mod compare;
mod plan;
mod rules;

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    core::direction::Direction,
    interact::BlockStatePredictionHandler,
    physics::collision::BlockWithShape,
    prelude::*,
    protocol::packets::game::{ServerboundUseItemOn, s_interact::InteractionHand, s_use_item_on::BlockHit},
};
pub use compare::{first_difference, matches, needs_toggle};
pub use plan::has_support;
use plan::{Click, plan};
pub use rules::{Rules, block_id};

use crate::gamemode;

/// Reach for placing, a little under vanilla's 4.5 so packets are never rejected.
pub const REACH: f64 = 4.3;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Outcome {
    Placed,
    /// Placed, but this property came out wrong; the rule for this kind has been advanced.
    Wrong(&'static str),
    /// Nothing to click against with the needed orientation.
    NoSupport,
    TooFar,
    /// The bot (or someone) is standing where the block goes.
    InTheWay,
    /// The server didn't place it (protection, lag, wrong item).
    Failed,
}

impl Outcome {
    /// A short reason for logs and `buildinfo`.
    pub fn reason(self) -> &'static str {
        match self {
            Outcome::Placed => "placed",
            Outcome::Wrong(_) => "wrong orientation",
            Outcome::NoSupport => "nothing to place against",
            Outcome::TooFar => "out of reach",
            Outcome::InTheWay => "someone in the way",
            Outcome::Failed => "server refused",
        }
    }
}

pub fn eye_pos(bot: &Client) -> Option<Vec3> {
    bot.position().ok().map(|p| p.up(1.62))
}

/// Whether the bot's own hitbox overlaps the block space.
fn bot_inside(bot: &Client, pos: BlockPos) -> bool {
    bot.position().is_ok_and(|p| {
        let overlap = |lo: f64, hi: f64, b: i32| lo < b as f64 + 1. && hi > b as f64;
        overlap(p.x - 0.3, p.x + 0.3, pos.x) && overlap(p.y, p.y + 1.8, pos.y) && overlap(p.z - 0.3, p.z + 0.3, pos.z)
    })
}

/// Right-click: send the look, then the click packet, the way a real client does.
async fn click(bot: &Client, c: Click, sneak: bool) {
    // Already looking that way and crouched right (consecutive blocks along a wall, a lone bot
    // working steadily): the server has this rotation already, so no tick to wait.
    let aligned = bot.crouching() == sneak
        && bot.direction().is_ok_and(|d| {
            let yaw = (d.y_rot() - c.yaw).rem_euclid(360.);
            yaw.min(360. - yaw) < 0.5 && (d.x_rot() - c.pitch).abs() < 0.5
        });
    if !aligned {
        let _ = bot.set_crouching(sneak);
        let _ = bot.set_direction(c.yaw, c.pitch);
        // The rotation and sneak state go out with the next tick's movement packets, and the
        // server uses them when it handles the click.
        bot.wait_ticks(1).await;
    }
    let seq = bot
        .ecs
        .write()
        .get_mut::<BlockStatePredictionHandler>(bot.entity)
        .map(|mut h| h.start_predicting())
        .unwrap_or(0);
    bot.write_packet(ServerboundUseItemOn {
        hand: InteractionHand::MainHand,
        block_hit: BlockHit { block_pos: c.block, direction: c.face, location: c.hit, inside: false, world_border: false },
        seq,
    });
    bot.ecs.write().trigger(azalea::interact::SwingArmEvent { entity: bot.entity });
    // Stay crouched: the next placement usually wants it too, and the pathfinder stands the
    // bot up by itself as soon as it walks.
}

/// Wait (up to ~half a second) for the server to report the block at `pos` changed.
async fn wait_change(bot: &Client, pos: BlockPos, before: BlockState) -> BlockState {
    for _ in 0..10 {
        bot.wait_ticks(1).await;
        if let Some(now) = bot.world().ok().and_then(|w| w.read().get_block_state(pos))
            && now != before
        {
            return now;
        }
    }
    before
}

/// Place `target` at `pos` with the item already in the hand.
pub async fn place(bot: &Client, pos: BlockPos, target: BlockState, rules: &parking_lot::Mutex<Rules>) -> Outcome {
    let Ok(world) = bot.world() else { return Outcome::Failed };
    let Some(eye) = eye_pos(bot) else { return Outcome::Failed };
    let current = world.read().get_block_state(pos).unwrap_or_default();
    let rule = rules.lock().get(target);
    let Some(c) = plan(&world.read(), pos, target, current, rule, eye, gamemode::airplace(bot)) else { return Outcome::NoSupport };
    if c.hit.distance_to(eye) > REACH {
        return Outcome::TooFar;
    }
    if !target.is_collision_shape_empty() && bot_inside(bot, pos) {
        return Outcome::InTheWay;
    }
    if c.airplace {
        tracing::debug!(x = pos.x, y = pos.y, z = pos.z, block = block_id(target), "placing against air");
    }
    click(bot, c, true).await;
    let now = wait_change(bot, pos, current).await;
    if matches(now, target) {
        Outcome::Placed
    } else if now.as_block_kind() == target.as_block_kind()
        && !compare::completes_double_slab(now, target)
        && !needs_toggle(now, target)
    {
        let what = first_difference(now, target).unwrap_or("state");
        rules.lock().advance(target);
        Outcome::Wrong(what)
    } else if now != current {
        // A slab waiting for its second half, or a trapdoor that only needs opening.
        Outcome::Placed
    } else {
        Outcome::Failed
    }
}

/// Right-click a placed block once to cycle a toggle (open a trapdoor, set repeater delay).
pub async fn toggle(bot: &Client, pos: BlockPos) -> bool {
    let Some(eye) = eye_pos(bot) else { return false };
    if pos.center().distance_to(eye) > REACH {
        return false;
    }
    let Ok(world) = bot.world() else { return false };
    let before = world.read().get_block_state(pos).unwrap_or_default();
    let (dx, dz) = (pos.x as f64 + 0.5 - eye.x, pos.z as f64 + 0.5 - eye.z);
    let yaw = (-dx.atan2(dz).to_degrees()) as f32;
    let hit = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    // Empty-handed is safest: holding a block would place it if the click didn't toggle.
    click(bot, Click { block: pos, face: Direction::Up, hit, yaw, pitch: 30., airplace: false }, false).await;
    wait_change(bot, pos, before).await != before
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::schematic::{Transform, block_state};

    pub fn state(name: &str, props: &[(&str, &str)]) -> BlockState {
        let props: Vec<(String, String)> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        block_state(name, &props, Transform::default()).unwrap()
    }
}
