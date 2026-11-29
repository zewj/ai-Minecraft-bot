//! Placing a block in the exact state a schematic asks for: facing, axis, top or bottom
//! half, wall or floor, sign rotation... and pouring planned water and lava from buckets.
//!
//! Vanilla decides those from how the player places the block: which face they click,
//! where on it, and which way they look. Each kind of block has its own rule (stairs face the
//! way you look, furnaces face you, torches face away from the wall...). A short table covers
//! the common cases ([`rules`]). For anything it gets wrong, the bot notices the wrong result,
//! breaks the block and tries the next rule. What works is remembered in
//! placement_rules.txt, so each kind is learned once.
//!
//! Several blocks can be placed in one tick: each click is preceded by its own rotation
//! packet, and the server handles packets in order, so every block sees the aim meant for it.
//! Vanilla doesn't limit clicks per tick or check them against the look direction.
//!
//! Nothing here needs the bot on the ground: a creative builder hovering in the air clicks
//! the same way. Sneaking while flying doesn't make it sink, since fly.rs sets the position
//! itself every tick, and the server treats a flying player as standing (eye height 1.62).
//!
//! - [`rules`]: orientation rules and what was learned
//! - [`compare`]: whether a block counts as right
//! - [`plan`]: the click that places a block
//! - this file: carrying the clicks out and checking the results

mod compare;
mod plan;
mod rules;

use std::{
    collections::HashSet,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    core::direction::Direction,
    entity::{LookDirection, Physics},
    interact::BlockStatePredictionHandler,
    movement::LastSentLookDirection,
    physics::{
        clip::{BlockShapeType, ClipContext, FluidPickType, clip},
        collision::BlockWithShape,
    },
    prelude::*,
    protocol::{
        common::movements::MoveFlags,
        packets::game::{ServerboundMovePlayerRot, ServerboundUseItem, ServerboundUseItemOn, s_interact::InteractionHand, s_use_item_on::BlockHit},
    },
    world::World,
};
pub use compare::{completes_double_slab, first_difference, matches, needs_toggle, needs_water};
pub use plan::{chest_partner, has_support, offset, opposite, parse_dir};
use plan::{Click, hit_point, plan};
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
    /// Nothing changed before the wait ran out: the server refused (protection, wrong item),
    /// or its answer is later than usual.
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

/// Whether a player standing (or hovering) with feet at `feet` overlaps the block space.
pub fn overlaps_player(feet: Vec3, pos: BlockPos) -> bool {
    let overlap = |lo: f64, hi: f64, b: i32| lo < b as f64 + 1. && hi > b as f64;
    overlap(feet.x - 0.3, feet.x + 0.3, pos.x) && overlap(feet.y, feet.y + 1.8, pos.y) && overlap(feet.z - 0.3, feet.z + 0.3, pos.z)
}

/// Whether the bot's own hitbox overlaps the block space.
pub fn bot_inside(bot: &Client, pos: BlockPos) -> bool {
    bot.position().is_ok_and(|p| overlaps_player(p, pos))
}

/// How long the server takes to answer a click, in sixteenths of a tick: a running average
/// over clicks that changed something. Shared by all bots, since they're on one server.
static LATENCY_X16: AtomicU32 = AtomicU32::new(2 * 16);

/// The running average after one more answer that took `ticks`.
fn next_latency(avg_x16: u32, ticks: u32) -> u32 {
    (avg_x16 * 7 + ticks.min(200) * 16) / 8
}

/// Ticks to wait for an answer before deciding a click did nothing: three round trips plus a
/// margin, at least half a second (the old fixed wait) and at most five.
fn answer_limit(avg_x16: u32) -> u32 {
    (avg_x16 * 3 / 16 + 4).clamp(10, 100)
}

/// Ticks to let a block that came out wrong settle before believing it: a late update for the
/// same spot (an earlier click answered slowly) may still be on its way.
fn settle_ticks(avg_x16: u32) -> u32 {
    (avg_x16 / 16 + 2).clamp(2, 40)
}

/// Look this way for the next click. The rotation goes out in its own packet right away, so
/// several clicks in one tick can each have their own aim; azalea's copy of the rotation and
/// of what it last sent are set to match, so its next movement packet doesn't undo it.
fn aim(bot: &Client, yaw: f32, pitch: f32) {
    let packet = {
        let mut ecs = bot.ecs.write();
        let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return };
        let look = {
            let Some(mut dir) = entity.get_mut::<LookDirection>() else { return };
            // Rounded to what a mouse could do, like every other rotation azalea sends.
            dir.update(LookDirection::new(yaw, pitch));
            *dir
        };
        if let Some(mut last) = entity.get_mut::<LastSentLookDirection>() {
            if last.y_rot == look.y_rot() && last.x_rot == look.x_rot() {
                return;
            }
            last.y_rot = look.y_rot();
            last.x_rot = look.x_rot();
        }
        let flags = entity
            .get::<Physics>()
            .map(|p| MoveFlags { on_ground: p.on_ground(), horizontal_collision: p.horizontal_collision })
            .unwrap_or_default();
        ServerboundMovePlayerRot { look_direction: look, flags }
    };
    // Outside the ECS lock: sending a packet takes it again.
    bot.write_packet(packet);
}

/// Aim and right-click, the way a real client does: rotation, then the click, then a swing.
fn send_click(bot: &Client, c: Click) {
    aim(bot, c.yaw, c.pitch);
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
}

/// Set the sneak state; it reaches the server with the next tick's input packet.
async fn set_sneak(bot: &Client, sneak: bool) {
    if bot.crouching() != sneak {
        let _ = bot.set_crouching(sneak);
        bot.wait_ticks(1).await;
    }
}

/// Wait for the server's answers to clicks at `sent` (position, state before, tick of the
/// click, counted from the first click). The wait adapts to how fast the server has been
/// answering, so a lagging server gets more time. Returns each block's state at the end
/// (the old one where no answer came).
async fn wait_changes(bot: &Client, sent: &[(BlockPos, BlockState, u32)], mut tick: u32) -> Vec<BlockState> {
    let mut states: Vec<Option<BlockState>> = vec![None; sent.len()];
    let last_click = sent.iter().map(|s| s.2).max().unwrap_or(tick);
    let limit = answer_limit(LATENCY_X16.load(Relaxed));
    while states.iter().any(Option::is_none) && tick.saturating_sub(last_click) < limit {
        bot.wait_ticks(1).await;
        tick += 1;
        let Ok(world) = bot.world() else { break };
        let world = world.read();
        for (i, &(pos, before, at)) in sent.iter().enumerate() {
            if states[i].is_none()
                && let Some(now) = world.get_block_state(pos)
                && now != before
            {
                states[i] = Some(now);
                // Races between bots only blur an estimate.
                LATENCY_X16.store(next_latency(LATENCY_X16.load(Relaxed), tick - at), Relaxed);
            }
        }
    }
    states.iter().zip(sent).map(|(s, (_, before, _))| s.unwrap_or(*before)).collect()
}

/// What a click did, from the block before and after it.
fn judge(before: BlockState, now: BlockState, target: BlockState) -> Outcome {
    if matches(now, target) {
        Outcome::Placed
    } else if now == before {
        Outcome::Failed
    } else if now.as_block_kind() == target.as_block_kind()
        && !compare::completes_double_slab(now, target)
        && !needs_toggle(now, target)
    {
        Outcome::Wrong(first_difference(now, target).unwrap_or("state"))
    } else {
        // A slab waiting for its second half, or a trapdoor that only needs opening.
        Outcome::Placed
    }
}

/// Place `target` at `pos` with the item already in the hand.
pub async fn place(bot: &Client, pos: BlockPos, target: BlockState, rules: &parking_lot::Mutex<Rules>) -> Outcome {
    place_many(bot, &[(pos, target)], rules, 1).await[0]
}

/// Place each block with the item already in the hand, up to `per_tick` clicks a tick, then
/// wait once for all the answers. Returns one outcome per block, in order. Blocks that came
/// out wrong get a moment to settle first, and the rule for a kind is advanced at most once
/// per call (one bad rule shouldn't skip the right one).
pub async fn place_many(bot: &Client, blocks: &[(BlockPos, BlockState)], rules: &parking_lot::Mutex<Rules>, per_tick: u32) -> Vec<Outcome> {
    let mut outcomes = vec![Outcome::Failed; blocks.len()];
    let Ok(world) = bot.world() else { return outcomes };
    let airplace = gamemode::airplace(bot);
    // Sneak, so clicking a chest or door places against it instead of opening it. It stays on:
    // the next placement usually wants it too, and the pathfinder stands the bot up to walk.
    set_sneak(bot, true).await;
    let mut sent: Vec<(usize, BlockPos, BlockState, u32)> = Vec::new();
    let (mut tick, mut this_tick) = (0, 0);
    for (i, &(pos, target)) in blocks.iter().enumerate() {
        let Some(eye) = eye_pos(bot) else { break };
        let current = world.read().get_block_state(pos).unwrap_or_default();
        let rule = rules.lock().get(target);
        let Some(c) = plan(&world.read(), pos, target, current, rule, eye, airplace) else {
            outcomes[i] = Outcome::NoSupport;
            continue;
        };
        if c.hit.distance_to(eye) > REACH {
            outcomes[i] = Outcome::TooFar;
            continue;
        }
        if !target.is_collision_shape_empty() && bot_inside(bot, pos) {
            outcomes[i] = Outcome::InTheWay;
            continue;
        }
        if this_tick >= per_tick.max(1) {
            bot.wait_ticks(1).await;
            tick += 1;
            this_tick = 0;
        }
        if c.airplace {
            tracing::debug!(x = pos.x, y = pos.y, z = pos.z, block = block_id(target), "placing against air");
        }
        send_click(bot, c);
        this_tick += 1;
        sent.push((i, pos, current, tick));
    }
    if sent.is_empty() {
        return outcomes;
    }
    let waits: Vec<(BlockPos, BlockState, u32)> = sent.iter().map(|&(_, pos, before, at)| (pos, before, at)).collect();
    let answers = wait_changes(bot, &waits, tick).await;
    let mut wrong = Vec::new();
    for (&(i, _, before, _), now) in sent.iter().zip(answers) {
        outcomes[i] = judge(before, now, blocks[i].1);
        if matches!(outcomes[i], Outcome::Wrong(_)) {
            wrong.push((i, before));
        }
    }
    if !wrong.is_empty() {
        bot.wait_ticks(settle_ticks(LATENCY_X16.load(Relaxed)) as usize).await;
        let mut advanced = HashSet::new();
        for (i, before) in wrong {
            let (pos, target) = blocks[i];
            let now = world.read().get_block_state(pos).unwrap_or(before);
            outcomes[i] = judge(before, now, target);
            if matches!(outcomes[i], Outcome::Wrong(_)) && advanced.insert(target.as_block_kind()) {
                rules.lock().advance(target);
            }
        }
    }
    outcomes
}

/// Right-click a placed block once to cycle a toggle (open a trapdoor, set repeater delay).
pub async fn toggle(bot: &Client, pos: BlockPos) -> bool {
    let Some(eye) = eye_pos(bot) else { return false };
    if pos.center().distance_to(eye) > REACH {
        return false;
    }
    let Ok(world) = bot.world() else { return false };
    // Standing up: a sneaking click would place the held item instead of using the block.
    set_sneak(bot, false).await;
    let before = world.read().get_block_state(pos).unwrap_or_default();
    let (dx, dz) = (pos.x as f64 + 0.5 - eye.x, pos.z as f64 + 0.5 - eye.z);
    let yaw = (-dx.atan2(dz).to_degrees()) as f32;
    let hit = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    // Empty-handed is safest: holding a block would place it if the click didn't toggle.
    send_click(bot, Click { block: pos, face: Direction::Up, hit, yaw, pitch: 30., airplace: false });
    wait_changes(bot, &[(pos, before, 0)], 0).await[0] != before
}

/// Empty the bucket in hand into `pos`: into the block there (`into`: waterlogging it), or
/// into the empty space there. A bucket goes where the player looks, not where it clicks, so
/// the aim is checked with a ray first: at the block itself, or at a face of a solid
/// neighbour that touches `pos` (one that can't hold water itself, or the water would go into
/// it instead). Returns whether the block changed.
pub async fn pour(bot: &Client, pos: BlockPos, into: bool) -> bool {
    // Standing up: the server casts the ray from a sneaking player's lower eyes.
    set_sneak(bot, false).await;
    let (Some(eye), Ok(world)) = (eye_pos(bot), bot.world()) else { return false };
    let Some(point) = pour_aim(&world.read(), pos, into, eye) else { return false };
    let before = world.read().get_block_state(pos).unwrap_or_default();
    let (dx, dy, dz) = (point.x - eye.x, point.y - eye.y, point.z - eye.z);
    let yaw = (-dx.atan2(dz).to_degrees()) as f32;
    let pitch = (-dy.atan2((dx * dx + dz * dz).sqrt()).to_degrees()) as f32;
    aim(bot, yaw, pitch);
    let look = bot.ecs.read().get::<LookDirection>(bot.entity).copied().unwrap_or_else(|| LookDirection::new(yaw, pitch));
    let seq = bot
        .ecs
        .write()
        .get_mut::<BlockStatePredictionHandler>(bot.entity)
        .map(|mut h| h.start_predicting())
        .unwrap_or(0);
    bot.write_packet(ServerboundUseItem { hand: InteractionHand::MainHand, seq, y_rot: look.y_rot(), x_rot: look.x_rot() });
    bot.ecs.write().trigger(azalea::interact::SwingArmEvent { entity: bot.entity });
    wait_changes(bot, &[(pos, before, 0)], 0).await[0] != before
}

/// The point to look at so a bucket empties into `pos`, if there is one within reach.
fn pour_aim(world: &World, pos: BlockPos, into: bool, eye: Vec3) -> Option<Vec3> {
    let ray_hits = |point: Vec3, block: BlockPos, face: Option<Direction>| {
        let distance = point.distance_to(eye);
        if distance > REACH || distance < 0.01 {
            return false;
        }
        // A little past the point, so the ray surely reaches the face.
        let k = (distance + 0.3) / distance;
        let to = Vec3::new(eye.x + (point.x - eye.x) * k, eye.y + (point.y - eye.y) * k, eye.z + (point.z - eye.z) * k);
        let hit = clip(&world.chunks, ClipContext {
            from: eye,
            to,
            block_shape_type: BlockShapeType::Outline,
            fluid_pick_type: FluidPickType::None,
        });
        !hit.miss && hit.block_pos == block && face.is_none_or(|f| hit.direction == f)
    };
    if into {
        let center = pos.center();
        return ray_hits(center, pos, None).then_some(center);
    }
    [Direction::Up, Direction::North, Direction::East, Direction::South, Direction::West, Direction::Down].into_iter().find_map(|face| {
        let block = offset(pos, opposite(face));
        let state = world.get_block_state(block)?;
        let solid = !state.is_collision_shape_empty() && state.get_property("waterlogged").is_none();
        let point = hit_point(pos, face, 0.5);
        (solid && ray_hits(point, block, Some(face))).then_some(point)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::schematic::{Transform, block_state};

    pub fn state(name: &str, props: &[(&str, &str)]) -> BlockState {
        let props: Vec<(String, String)> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        block_state(name, &props, Transform::default()).unwrap()
    }

    #[test]
    fn waits_grow_with_lag_within_bounds() {
        let mut avg = 2 * 16;
        assert_eq!(answer_limit(avg), 10, "a quick server keeps the old half-second wait");
        for _ in 0..30 {
            avg = next_latency(avg, 20);
        }
        assert!((18 * 16..=20 * 16).contains(&avg), "{avg}");
        assert_eq!(answer_limit(avg), avg * 3 / 16 + 4);
        assert!(answer_limit(avg) > 50);
        for _ in 0..60 {
            avg = next_latency(avg, 1000);
        }
        assert_eq!(answer_limit(avg), 100, "never more than five seconds");
        assert!(settle_ticks(avg) <= 40 && settle_ticks(0) == 2);
    }

    #[test]
    fn judging_a_click() {
        let air = BlockState::AIR;
        let north = state("oak_stairs", &[("facing", "north")]);
        let east = state("oak_stairs", &[("facing", "east")]);
        assert_eq!(judge(air, north, north), Outcome::Placed);
        assert_eq!(judge(air, east, north), Outcome::Wrong("facing"));
        assert_eq!(judge(air, air, north), Outcome::Failed, "no answer yet is not a wrong block");
        assert_eq!(judge(east, east, north), Outcome::Failed, "an old wrong block isn't this click's fault");
        let bottom = state("stone_slab", &[("type", "bottom")]);
        assert_eq!(judge(air, bottom, state("stone_slab", &[("type", "double")])), Outcome::Placed);
    }

    #[test]
    fn player_overlap() {
        let feet = Vec3::new(0.5, 64., 0.5);
        assert!(overlaps_player(feet, BlockPos::new(0, 64, 0)));
        assert!(overlaps_player(feet, BlockPos::new(0, 65, 0)));
        assert!(!overlaps_player(feet, BlockPos::new(0, 66, 0)));
        assert!(!overlaps_player(feet, BlockPos::new(1, 64, 0)));
        assert!(overlaps_player(Vec3::new(0.9, 64.5, 0.5), BlockPos::new(1, 66, 0)), "hovering between blocks");
    }
}
