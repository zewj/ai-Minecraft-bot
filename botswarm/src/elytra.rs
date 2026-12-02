//! Elytra flight for survival trips, after Baritone's ElytraProcess and ElytraBehavior.
//!
//! Azalea's physics already glides a bot that is fall flying; what it lacks is the firework
//! push, which vanilla applies on the client: the rocket entity the server spawns, attached to
//! the player, adds to the player's velocity every tick it lives. [`ElytraPlugin`] does the
//! same from the rocket entities the server sends.
//!
//! Steering works like Baritone's: every tick a set of pitches around the line to the next
//! point is tried by simulating the glide for a second, and the one whose path stays clear of
//! blocks and heads closest to the point wins. Rockets go off when the speed drops. The next
//! point is ahead toward the target at a cruising height, raised whenever the straight line to
//! it runs into terrain. Near the target the bot picks a flat landing spot (Baritone's rules:
//! a full block with the eight around it at the same height) and glides down onto it without
//! rockets, looking level once above it, which caps the sink rate well under what hurts.
//! At the edge of the loaded world it circles until chunks arrive.
//!
//! The pure parts ([`Pilot`] and the functions it uses) work over a [`Terrain`], so tests can
//! fly them over a hand-built world, and the end-to-end test glides azalea's own physics.

use std::sync::atomic::Ordering::SeqCst;

use azalea::{
    BlockPos, Client, Vec3,
    app::{App, Plugin},
    block::{BlockState, fluid_state::FluidState},
    bot::direction_looking_at,
    core::{entity_id::MinecraftEntityId, heightmap_kind::HeightmapKind, position::ChunkPos, tick::GameTick},
    ecs::prelude::*,
    entity::{
        Dead, EntityUuid, LocalEntity, LookDirection, Physics,
        metadata::{AttachedToTarget, FallFlying, FireworkRocket},
        view_vector,
    },
    pathfinder::PathfinderClientExt,
    physics::{PhysicsSystems, collision::BlockWithShape},
    prelude::*,
    protocol::packets::game::{ServerboundUseItem, s_interact::InteractionHand},
    registry::{
        builtin::{BlockKind, ItemKind},
        item::{
            ItemStack,
            components::{Damage, Glider, MaxDamage, Unbreakable},
        },
    },
    world::World,
};

use crate::{
    combat, config,
    fly::{self, Border},
    outbox::say,
    state::State,
};

/// The chest armor slot of the player's inventory menu.
const CHEST_SLOT: usize = 6;
/// Elytra gravity (blocks per tick, per tick).
const GRAVITY: f64 = 0.08;
/// The gliding player's box: 0.6 wide and 0.6 tall.
const GLIDE_HALF_WIDTH: f64 = 0.3;
const GLIDE_HEIGHT: f64 = 0.6;
/// Pitch while taking off, so the first rocket climbs (negative is up).
const TAKEOFF_PITCH: f32 = -30.;
/// Ticks to wait for the top of the take-off jump.
const JUMP_TICKS: u32 = 12;

/// Horizontal distance from the target at which landing starts (Baritone's 48).
const LAND_RANGE: f64 = 48.;
/// How far from the target (or, landing early, from the bot) to look for a landing spot.
const LANDING_RADIUS: i32 = 24;
/// A landing counts as arriving within this horizontal distance of the target.
const ARRIVE_RADIUS: f64 = LANDING_RADIUS as f64 + 8.;
/// The next point steered for is at most this far ahead, and the line to it is checked.
const LOOK_AHEAD: f64 = 40.;
/// Spacing of the points checked along that line.
const RAY_STEP: f64 = 0.5;
/// Blocks kept over terrain the line to the next point runs into.
const CLIMB_CLEARANCE: i32 = 3;
/// Terrain this far ahead sets the cruising height (when `elytra.cruise_y` is 0).
const CRUISE_SCAN: f64 = 64.;
/// Spacing of the columns sampled for it.
const CRUISE_SAMPLE: usize = 4;
/// A bot already higher than the cruising height keeps up to this much of it, rather than
/// diving into every valley and burning rockets to climb out.
const CRUISE_SLACK: f64 = 16.;
/// While circling at the edge of the loaded world, the bot steers for a point this many
/// degrees off its heading, this far away.
const CIRCLE_TURN_DEG: f64 = 60.;
const CIRCLE_REACH: f64 = 20.;
/// Ticks to circle at the edge of the loaded world before landing.
const CHUNK_WAIT_TICKS: u32 = 400;
/// Ticks of cruising without getting closer before landing.
const STALL_TICKS: u32 = 600;
/// Progress smaller than this doesn't count against [`STALL_TICKS`].
const PROGRESS_STEP: f64 = 4.;
/// Fastest sink allowed while landing: vanilla keeps the fall distance of a glider sinking
/// slower than this at one block, so touching down this slowly doesn't hurt.
const MAX_LANDING_SINK: f64 = 0.5;
/// Closer than this (horizontally) above the landing spot, look level and sink onto it.
const OVER_SPOT: f64 = 1.5;
/// Ticks simulated per pitch when nothing better is found (Baritone's desperate mode).
const DESPERATE_TICKS: u32 = 3;
/// Ticks a rocket is assumed to push for when deciding whether one would help.
const ROCKET_TICKS: u32 = 10;
/// Give up after this long in the air (30 minutes), and this long trying to land.
const MAX_FLIGHT_TICKS: u32 = 20 * 60 * 30;
const MAX_LANDING_TICKS: u32 = 6000;
/// Ticks to wait for the bot to stop sliding after touching down.
const SETTLE_TICKS: u32 = 40;

pub struct ElytraPlugin;

impl Plugin for ElytraPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(GameTick, apply_firework_boost.before(PhysicsSystems));
    }
}

/// Present on a bot while a firework rocket is attached to it.
#[derive(Component, Clone, Copy, Debug)]
pub struct Boosted;

/// Push each gliding bot along its look direction for every rocket attached to it, as the
/// vanilla client's rocket entity does (FireworkRocketEntity.tick). Runs before physics, so
/// the glide that tick starts from the pushed velocity.
#[allow(clippy::type_complexity)]
fn apply_firework_boost(
    mut commands: Commands,
    rockets: Query<(&AttachedToTarget, Option<&EntityUuid>), With<FireworkRocket>>,
    mut players: Query<
        (Entity, &MinecraftEntityId, &FallFlying, &LookDirection, &mut Physics, Option<&Boosted>),
        With<LocalEntity>,
    >,
) {
    for (entity, id, fall_flying, look, mut physics, was_boosted) in &mut players {
        // Each rocket counts once even if several clients each hold a copy of it.
        let mut seen: Vec<EntityUuid> = Vec::new();
        let mut count = 0;
        for (attached, uuid) in &rockets {
            if attached.0.0 != Some(id.0 as u32) {
                continue;
            }
            if let Some(uuid) = uuid {
                if seen.contains(uuid) {
                    continue;
                }
                seen.push(*uuid);
            }
            count += 1;
        }
        if count > 0 && **fall_flying {
            let look = view_vector(*look);
            for _ in 0..count {
                physics.velocity = boost_step(physics.velocity, look);
            }
        }
        match (count > 0, was_boosted.is_some()) {
            (true, false) => {
                commands.entity(entity).insert(Boosted);
            }
            (false, true) => {
                commands.entity(entity).remove::<Boosted>();
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Flight physics

/// One tick of elytra gliding: LivingEntity.travelFallFlying, as azalea's physics runs it
/// (collisions aside).
fn glide_step(motion: Vec3, look: LookDirection) -> Vec3 {
    let v = view_vector(look);
    let lean = look.x_rot().to_radians();
    let look_h = (v.x * v.x + v.z * v.z).sqrt();
    let move_h = motion.horizontal_distance();
    let lift = f64::from(lean).cos().powi(2);
    let mut m = motion;
    m.y += GRAVITY * (-1.0 + lift * 0.75);
    if m.y < 0.0 && look_h > 0.0 {
        let convert = m.y * -0.1 * lift;
        m += Vec3::new(v.x * convert / look_h, convert, v.z * convert / look_h);
    }
    if lean < 0.0 && look_h > 0.0 {
        let convert = move_h * -f64::from(lean.sin()) * 0.04;
        m += Vec3::new(-v.x * convert / look_h, convert * 3.2, -v.z * convert / look_h);
    }
    if look_h > 0.0 {
        m.x += (v.x / look_h * move_h - m.x) * 0.1;
        m.z += (v.z / look_h * move_h - m.z) * 0.1;
    }
    Vec3::new(m.x * 0.99f32 as f64, m.y * 0.98f32 as f64, m.z * 0.99f32 as f64)
}

/// One tick of a firework rocket's push toward 1.5 blocks per tick along `look`.
fn boost_step(motion: Vec3, look: Vec3) -> Vec3 {
    motion
        + Vec3::new(
            look.x * 0.1 + (look.x * 1.5 - motion.x) * 0.5,
            look.y * 0.1 + (look.y * 1.5 - motion.y) * 0.5,
            look.z * 0.1 + (look.z * 1.5 - motion.z) * 0.5,
        )
}

// ---------------------------------------------------------------------------------------------
// Terrain

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Open,
    /// Blocks a glider: anything with a collision shape, fluids, and blocks that trap.
    Solid,
    Unloaded,
}

/// What steering needs to know about the world.
trait Terrain {
    fn cell(&self, pos: BlockPos) -> Cell;
    /// The highest block that stops movement in a loaded column.
    fn top(&self, x: i32, z: i32) -> Option<i32>;
    /// Whether standing on the block at `pos` is safe: a full block that doesn't hurt, with
    /// room for the player above.
    fn landable(&self, pos: BlockPos) -> bool;
}

/// The bot's world, with everything outside the world border solid.
struct WorldTerrain<'a> {
    world: &'a World,
    border: Border,
    min_y: i32,
    /// The build limit: the first height with no blocks.
    top: i32,
    /// Columns without heightmaps are searched down from here.
    scan_from: i32,
}

impl<'a> WorldTerrain<'a> {
    fn new(world: &'a World, border: Border, bot_y: f64) -> Self {
        let min_y = world.chunks.min_y();
        let top = min_y + world.chunks.height() as i32;
        Self { world, border, min_y, top, scan_from: (bot_y as i32 + 64).min(top - 1) }
    }
}

fn blocks_glide(state: BlockState) -> bool {
    !state.is_collision_shape_empty()
        || !FluidState::from(state).is_empty()
        || matches!(
            BlockKind::from(state),
            BlockKind::Cobweb | BlockKind::SweetBerryBush | BlockKind::PowderSnow | BlockKind::Fire | BlockKind::SoulFire
        )
}

impl Terrain for WorldTerrain<'_> {
    fn cell(&self, pos: BlockPos) -> Cell {
        if pos.y < self.min_y || !self.border.holds(Vec3::new(pos.x as f64 + 0.5, 0., pos.z as f64 + 0.5)) {
            return Cell::Solid;
        }
        if pos.y >= self.top {
            return if self.world.chunks.get(&ChunkPos::from(&pos)).is_some() { Cell::Open } else { Cell::Unloaded };
        }
        match self.world.get_block_state(pos) {
            None => Cell::Unloaded,
            Some(state) if blocks_glide(state) => Cell::Solid,
            Some(_) => Cell::Open,
        }
    }

    fn top(&self, x: i32, z: i32) -> Option<i32> {
        let chunk = self.world.chunks.get(&ChunkPos::new(x >> 4, z >> 4))?;
        if let Some(map) = chunk.read().heightmaps.get(&HeightmapKind::MotionBlocking) {
            let y = map.get_highest_taken((x & 15) as u8, (z & 15) as u8);
            return (y >= self.min_y).then_some(y);
        }
        // Chunks without heightmaps (built by hand, as in tests): look down the column.
        (self.min_y..=self.scan_from)
            .rev()
            .find(|&y| self.world.get_block_state(BlockPos::new(x, y, z)).is_some_and(blocks_glide))
    }

    fn landable(&self, pos: BlockPos) -> bool {
        self.world.get_block_state(pos).is_some_and(|s| {
            s.is_collision_shape_full() && BlockKind::from(s) != BlockKind::MagmaBlock
        }) && self.cell(pos.up(1)) == Cell::Open
            && self.cell(pos.up(2)) == Cell::Open
    }
}

/// Run `f` on the bot's world. The world stays locked meanwhile: `f` must not touch the bot.
fn with_terrain<R>(bot: &Client, f: impl FnOnce(&WorldTerrain) -> R) -> Option<R> {
    let border = bot.component::<Border>().map_or_else(|_| Border::default(), |b| *b);
    let pos = bot.position().ok()?;
    let world = bot.world().ok()?;
    let world = world.read();
    Some(f(&WorldTerrain::new(&world, border, pos.y)))
}

/// The first cell that isn't open near the straight line from `from` to `to` (feet
/// positions), checking the gliding box with some room around it.
fn first_obstacle(t: &impl Terrain, from: Vec3, to: Vec3) -> Option<(BlockPos, Cell)> {
    const SIDE: f64 = GLIDE_HALF_WIDTH + 0.5;
    const BELOW: f64 = 0.25;
    const ABOVE: f64 = GLIDE_HEIGHT + 0.25;
    let steps = (from.distance_to(to) / RAY_STEP).ceil().max(1.) as usize;
    for i in 1..=steps {
        let p = from + (to - from) * (i as f64 / steps as f64);
        for x in (p.x - SIDE).floor() as i32..=(p.x + SIDE).floor() as i32 {
            for z in (p.z - SIDE).floor() as i32..=(p.z + SIDE).floor() as i32 {
                for y in (p.y - BELOW).floor() as i32..=(p.y + ABOVE).floor() as i32 {
                    let cell = BlockPos::new(x, y, z);
                    match t.cell(cell) {
                        Cell::Open => {}
                        other => return Some((cell, other)),
                    }
                }
            }
        }
    }
    None
}

/// Whether the gliding box at feet `pos`, swept along `motion`, touches nothing but open cells.
fn sweep_clear(t: &impl Terrain, pos: Vec3, motion: Vec3) -> bool {
    const PAD: f64 = 0.01;
    let min = Vec3::new(pos.x - GLIDE_HALF_WIDTH, pos.y, pos.z - GLIDE_HALF_WIDTH) + motion.min(Vec3::ZERO);
    let max = Vec3::new(pos.x + GLIDE_HALF_WIDTH, pos.y + GLIDE_HEIGHT, pos.z + GLIDE_HALF_WIDTH) + motion.max(Vec3::ZERO);
    for x in (min.x - PAD).floor() as i32..(max.x + PAD).ceil() as i32 {
        for y in (min.y - PAD).floor() as i32..(max.y + PAD).ceil() as i32 {
            for z in (min.z - PAD).floor() as i32..(max.z + PAD).ceil() as i32 {
                if t.cell(BlockPos::new(x, y, z)) != Cell::Open {
                    return false;
                }
            }
        }
    }
    true
}

/// The block nearest `around` (horizontally, within `radius`) that is safe to land on: on top
/// of its column, landable, and with the eight columns around it topped by landable blocks at
/// the same height, so the bot doesn't land on an edge (Baritone's checkLandingSpot).
fn find_landing_spot(t: &impl Terrain, around: BlockPos, radius: i32) -> Option<BlockPos> {
    let mut best: Option<(i32, BlockPos)> = None;
    for ring in 0..=radius {
        for dx in -ring..=ring {
            for dz in -ring..=ring {
                if dx.abs().max(dz.abs()) != ring {
                    continue;
                }
                let (x, z) = (around.x + dx, around.z + dz);
                let Some(y) = t.top(x, z) else { continue };
                let spot = BlockPos::new(x, y, z);
                let d = dx * dx + dz * dz;
                if best.is_some_and(|(b, _)| b <= d) || !safe_spot(t, spot) {
                    continue;
                }
                best = Some((d, spot));
            }
        }
        // Every spot in a later ring is at least `ring + 1` away.
        if best.is_some_and(|(b, _)| b <= (ring + 1) * (ring + 1)) {
            break;
        }
    }
    best.map(|(_, spot)| spot)
}

fn safe_spot(t: &impl Terrain, spot: BlockPos) -> bool {
    t.landable(spot)
        && (-1..=1).all(|dx| {
            (-1..=1).all(|dz| {
                let n = BlockPos::new(spot.x + dx, spot.y, spot.z + dz);
                (dx == 0 && dz == 0) || (t.top(n.x, n.z) == Some(spot.y) && t.landable(n))
            })
        })
}

// ---------------------------------------------------------------------------------------------
// Steering

#[derive(Clone, Copy, Debug, PartialEq)]
struct Solution {
    pitch: f32,
    /// Only a rocket gets the bot out of where it is.
    boost: bool,
}

/// Pitches to try: `good` first, then up to `range` degrees below and above it.
fn pitches(good: f32, range: f32) -> Vec<f32> {
    let (min, max) = ((good - range).max(-89.), (good + range).min(89.));
    let good = good.clamp(min, max);
    let mut out = Vec::with_capacity(range as usize * 2 + 2);
    let mut p = good;
    while p <= max {
        out.push(p);
        p += 1.;
    }
    let mut p = good - 1.;
    while p >= min {
        out.push(p);
        p -= 1.;
    }
    out
}

/// Glide from feet `start` with `motion` for `ticks` ticks at `pitch`, yaw toward `goal`, with
/// a rocket pushing for `boost_ticks` ticks after `boost_delay`. Returns the displacement, or
/// None if the bot would hit something or (with `max_sink`) sink faster than that.
#[allow(clippy::too_many_arguments)]
fn simulate(
    t: &impl Terrain,
    start: Vec3,
    motion: Vec3,
    goal: Vec3,
    pitch: f32,
    ticks: u32,
    boost_ticks: u32,
    boost_delay: u32,
    max_sink: Option<f64>,
) -> Option<Vec3> {
    let mut pos = start;
    let mut m = motion;
    for i in 0..ticks {
        if (goal - pos).length_squared() < 1. {
            break;
        }
        let look = LookDirection::new(direction_looking_at(pos, goal).y_rot(), pitch);
        if i >= boost_delay && i - boost_delay < boost_ticks {
            m = boost_step(m, view_vector(look));
        }
        m = glide_step(m, look);
        if max_sink.is_some_and(|s| m.y < -s) || !sweep_clear(t, pos, m) {
            return None;
        }
        pos += m;
    }
    Some(pos - start)
}

/// The pitch for the next tick (Baritone's solvePitch). Cruising, the best pitch is the one
/// whose simulated path heads most nearly at `goal`; landing, the one ending nearest it while
/// sinking slowly. Falls back to any pitch that survives the next few ticks, and then (not
/// landing) to one that needs a rocket.
fn solve_pitch(
    t: &impl Terrain,
    pos: Vec3,
    motion: Vec3,
    goal: Vec3,
    boosted: bool,
    landing: bool,
    cfg: &config::Elytra,
) -> Option<Solution> {
    let good = direction_looking_at(pos, goal).x_rot();
    let delta = goal - pos;
    let goal_dir = delta * (1. / delta.length().max(1e-9));
    let goodness = |d: Vec3| {
        if landing { -(delta - d).length() } else { goal_dir.dot(d * (1. / d.length().max(1e-9))) }
    };
    let best = |pitches: &[f32], ticks: u32, boost_ticks: u32, boost_delay: u32, max_sink: Option<f64>| {
        pitches
            .iter()
            .filter_map(|&p| {
                simulate(t, pos, motion, goal, p, ticks, boost_ticks, boost_delay, max_sink).map(|d| (p, goodness(d)))
            })
            .fold(None, |best: Option<(f32, f64)>, (p, g)| if best.is_some_and(|(_, b)| b >= g) { best } else { Some((p, g)) })
            .map(|(p, _)| p)
    };
    let normal = pitches(good, cfg.pitch_range);
    let ticks = cfg.simulation_ticks.max(1);
    let sink = landing.then_some(MAX_LANDING_SINK);
    let mut tests = Vec::with_capacity(2);
    if boosted {
        // How long the rocket has left isn't known: try it running out soon, then lasting.
        tests.push((ROCKET_TICKS, 1));
        tests.push((ROCKET_TICKS / 2, ROCKET_TICKS / 2));
    } else {
        tests.push((ticks, 0));
    }
    for (ticks, boost) in tests {
        if let Some(pitch) = best(&normal, ticks, boost, 0, sink) {
            return Some(Solution { pitch, boost: false });
        }
    }
    let desperate = pitches(good, 180.);
    let boost = if boosted { DESPERATE_TICKS } else { 0 };
    if let Some(pitch) = best(&desperate, DESPERATE_TICKS, boost, 0, None) {
        return Some(Solution { pitch, boost: false });
    }
    if landing {
        return None;
    }
    // A rocket going off in a few ticks (the server spawns it after the click).
    (1..=3).rev().find_map(|delay| best(&desperate, ticks, ROCKET_TICKS, delay, None)).map(|pitch| Solution { pitch, boost: true })
}

/// What the bot knows about itself each tick.
#[derive(Clone, Copy, Debug)]
struct Sense {
    pos: Vec3,
    motion: Vec3,
    boosted: bool,
    fall_flying: bool,
    on_ground: bool,
    in_water: bool,
    rockets: u32,
    /// Uses left on the worn elytra (0 without one).
    uses_left: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Control {
    yaw: f32,
    pitch: f32,
    /// Use a rocket this tick.
    fire: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Fly(Control),
    /// On the ground (or in water): the glide is over.
    Landed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Cruise,
    Land,
}

/// The steering of one flight, tick by tick.
struct Pilot {
    target: BlockPos,
    cfg: config::Elytra,
    phase: Phase,
    /// Why the flight is landing early, if it is.
    aborted: Option<&'static str>,
    /// Ticks until another rocket may go off.
    cooldown: u32,
    pitch: f32,
    yaw: f32,
    /// Closest horizontal distance to the target so far, and ticks since it last improved.
    best: f64,
    since_progress: u32,
    /// Ticks spent circling at the edge of the loaded world.
    edge_ticks: u32,
    land_ticks: u32,
    spot: Option<BlockPos>,
    /// The landing spot is still to be picked; near the bot rather than the target.
    search: bool,
    search_here: bool,
}

impl Pilot {
    fn new(target: BlockPos, cfg: config::Elytra) -> Self {
        Self {
            target,
            cfg,
            phase: Phase::Cruise,
            aborted: None,
            cooldown: 0,
            pitch: 0.,
            yaw: 0.,
            best: f64::INFINITY,
            since_progress: 0,
            edge_ticks: 0,
            land_ticks: 0,
            spot: None,
            search: false,
            search_here: false,
        }
    }

    fn target_center(&self) -> Vec3 {
        Vec3::new(self.target.x as f64 + 0.5, self.target.y as f64, self.target.z as f64 + 0.5)
    }

    /// Land as soon as safely possible, near where the bot is.
    fn abort(&mut self, reason: &'static str) {
        if self.aborted.is_some() {
            return;
        }
        self.aborted = Some(reason);
        // Already coming down at the target: carry on.
        if self.phase == Phase::Land {
            return;
        }
        self.phase = Phase::Land;
        self.search = true;
        self.search_here = true;
    }

    /// The rocket asked for couldn't be used (none in hand yet): ask again next tick.
    fn rocket_failed(&mut self) {
        self.cooldown = 0;
    }

    fn tick(&mut self, t: &impl Terrain, s: &Sense) -> Step {
        if s.on_ground || s.in_water {
            return Step::Landed;
        }
        self.cooldown = self.cooldown.saturating_sub(1);
        if s.uses_left <= self.cfg.min_durability {
            self.abort("the elytra is nearly broken");
        } else if self.cfg.require_fireworks && s.rockets < self.cfg.min_fireworks {
            self.abort("running out of rockets");
        }
        let target = self.target_center();
        let dist = s.pos.horizontal_distance_to(target);
        if self.phase == Phase::Cruise {
            if dist + PROGRESS_STEP < self.best {
                self.best = dist;
                self.since_progress = 0;
            } else {
                self.since_progress += 1;
            }
            if dist < LAND_RANGE {
                self.phase = Phase::Land;
                self.search = true;
            } else if self.since_progress > STALL_TICKS {
                self.abort("not getting any closer");
            }
        }
        let control = match self.phase {
            Phase::Cruise => self.cruise(t, s, target, dist),
            Phase::Land => {
                self.land_ticks += 1;
                self.land(t, s)
            }
        };
        self.yaw = control.yaw;
        self.pitch = control.pitch;
        Step::Fly(control)
    }

    fn cruise(&mut self, t: &impl Terrain, s: &Sense, target: Vec3, dist: f64) -> Control {
        let goal = match self.cruise_goal(t, s.pos, target, dist) {
            Some(goal) => {
                self.edge_ticks = 0;
                goal
            }
            None => {
                self.edge_ticks += 1;
                self.since_progress = 0;
                if self.edge_ticks > CHUNK_WAIT_TICKS {
                    self.abort("the chunks ahead never loaded");
                }
                self.circle_goal(s, target)
            }
        };
        let solution = solve_pitch(t, s.pos, s.motion, goal, s.boosted, false, &self.cfg);
        let yaw = direction_looking_at(s.pos, goal).y_rot();
        let pitch = solution.map_or(self.pitch, |x| x.pitch);
        let fire = self.wants_rocket(s, goal, solution.is_some_and(|x| x.boost));
        if fire {
            self.cooldown = self.cfg.firework_interval_ticks;
        }
        Control { yaw, pitch, fire }
    }

    /// Baritone's rule (tickUseFireworks): a rocket when the last one is done and the bot is
    /// slower than `elytra.firework_speed` (not counting falling while below the point), or
    /// when only a rocket clears what's ahead.
    fn wants_rocket(&self, s: &Sense, goal: Vec3, forced: bool) -> bool {
        if self.cooldown > 0 || s.rockets == 0 || self.phase != Phase::Cruise {
            return false;
        }
        let below = s.pos.y < goal.y;
        let speed = Vec3::new(s.motion.x, if below { s.motion.y.max(0.) } else { s.motion.y }, s.motion.z);
        forced
            || (!s.boosted
                && (s.pos.y < goal.y - 5. || s.pos.horizontal_distance_to(goal) > 5.)
                && speed.length_squared() < self.cfg.firework_speed * self.cfg.firework_speed)
    }

    /// Feet height to cruise at over the stretch ahead.
    fn cruise_height(&self, t: &impl Terrain, pos: Vec3, dir: (f64, f64), dist: f64) -> f64 {
        if self.cfg.cruise_y != 0 {
            return self.cfg.cruise_y as f64;
        }
        let ground = (0..=dist.min(CRUISE_SCAN) as usize)
            .step_by(CRUISE_SAMPLE)
            .filter_map(|d| t.top((pos.x + dir.0 * d as f64).floor() as i32, (pos.z + dir.1 * d as f64).floor() as i32))
            .max();
        let want = ground.map_or(pos.y, |g| (g + 1 + self.cfg.cruise_above) as f64);
        want.max(pos.y.min(want + CRUISE_SLACK))
    }

    /// The point to steer for: up to [`LOOK_AHEAD`] toward the target at the cruising height,
    /// raised over whatever the line to it runs into. None if that line reaches unloaded
    /// chunks.
    fn cruise_goal(&self, t: &impl Terrain, pos: Vec3, target: Vec3, dist: f64) -> Option<Vec3> {
        let dir = if dist > 1e-6 { ((target.x - pos.x) / dist, (target.z - pos.z) / dist) } else { (0., 0.) };
        let reach = dist.min(LOOK_AHEAD);
        let mut goal = Vec3::new(pos.x + dir.0 * reach, self.cruise_height(t, pos, dir, dist), pos.z + dir.1 * reach);
        for _ in 0..4 {
            match first_obstacle(t, pos, goal) {
                None => break,
                Some((_, Cell::Unloaded)) => return None,
                Some((cell, _)) => {
                    let top = t.top(cell.x, cell.z).unwrap_or(cell.y).max(cell.y);
                    let over = (top + 1 + CLIMB_CLEARANCE) as f64;
                    if over <= goal.y {
                        // Something the climb already clears (the ground under a take-off).
                        break;
                    }
                    goal.y = over;
                }
            }
        }
        Some(goal)
    }

    /// A point off to the side of the heading, so the bot circles where it is.
    fn circle_goal(&self, s: &Sense, target: Vec3) -> Vec3 {
        let (mut hx, mut hz) = (s.motion.x, s.motion.z);
        let len = (hx * hx + hz * hz).sqrt();
        if len < 0.05 {
            (hx, hz) = (target.x - s.pos.x, target.z - s.pos.z);
        }
        let len = (hx * hx + hz * hz).sqrt().max(1e-9);
        let (hx, hz) = (hx / len, hz / len);
        let (sin, cos) = CIRCLE_TURN_DEG.to_radians().sin_cos();
        Vec3::new(s.pos.x + (hx * cos - hz * sin) * CIRCLE_REACH, s.pos.y, s.pos.z + (hx * sin + hz * cos) * CIRCLE_REACH)
    }

    fn land(&mut self, t: &impl Terrain, s: &Sense) -> Control {
        if self.search {
            self.search = false;
            let here = BlockPos::from(s.pos);
            self.spot = if self.search_here {
                find_landing_spot(t, here, LANDING_RADIUS)
            } else {
                find_landing_spot(t, self.target, LANDING_RADIUS)
                    .or_else(|| t.top(self.target.x, self.target.z).map(|y| BlockPos::new(self.target.x, y, self.target.z)))
            };
        }
        let heading = if s.motion.horizontal_distance() > 0.05 {
            direction_looking_at(s.pos, s.pos + s.motion).y_rot()
        } else {
            self.yaw
        };
        // No spot: look level and sink slowly onto whatever is below.
        let Some(spot) = self.spot else { return Control { yaw: heading, pitch: 0., fire: false } };
        let goal = Vec3::new(spot.x as f64 + 0.5, spot.y as f64 + 1., spot.z as f64 + 0.5);
        if s.pos.y < goal.y - 1. {
            // Below the spot already: find one under the bot.
            self.search = true;
            self.search_here = true;
        }
        if s.pos.horizontal_distance_to(goal) < OVER_SPOT {
            return Control { yaw: heading, pitch: 0., fire: false };
        }
        let yaw = direction_looking_at(s.pos, goal).y_rot();
        let pitch = solve_pitch(t, s.pos, s.motion, goal, s.boosted, true, &self.cfg).map_or(0., |x| x.pitch);
        Control { yaw, pitch, fire: false }
    }
}

// ---------------------------------------------------------------------------------------------
// The bot

fn rockets_in(slots: &[ItemStack]) -> u32 {
    slots.iter().skip(9).filter(|i| i.kind() == ItemKind::FireworkRocket).map(|i| i.count().max(0) as u32).sum()
}

/// Uses left on the elytra worn in the chest slot (`i32::MAX` if it doesn't wear), or None
/// without one.
fn elytra_uses_left(slots: &[ItemStack]) -> Option<i32> {
    let chest = slots.get(CHEST_SLOT)?;
    chest.get_component::<Glider>()?;
    if chest.get_component::<Unbreakable>().is_some() {
        return Some(i32::MAX);
    }
    let Some(max) = chest.get_component::<MaxDamage>() else { return Some(i32::MAX) };
    Some(max.amount - chest.get_component::<Damage>().map_or(0, |d| d.amount))
}

/// Whether the bot can fly with an elytra: it's wearing one with more than
/// `elytra.min_durability` uses left, it can't fly in creative (that's fly.rs), and it has at
/// least `elytra.min_fireworks` rockets (unless `elytra.require_fireworks` is off).
pub fn can_elytra(bot: &Client) -> bool {
    if fly::can_fly(bot) {
        return false;
    }
    let Some(menu) = combat::player_menu(bot) else { return false };
    let slots = menu.slots();
    let cfg = &config::get().elytra;
    elytra_uses_left(&slots).is_some_and(|uses| uses > cfg.min_durability)
        && (!cfg.require_fireworks || rockets_in(&slots) >= cfg.min_fireworks.max(1))
}

/// Whether a trip to `target` should fly: `elytra.enabled`, farther than
/// `elytra.min_distance` horizontally, and [`can_elytra`].
pub fn worth_it(bot: &Client, target: BlockPos) -> bool {
    let cfg = &config::get().elytra;
    cfg.enabled
        && bot.position().is_ok_and(|p| p.horizontal_distance_to(target.center()) > cfg.min_distance)
        && can_elytra(bot)
}

/// Put rockets in the main hand. Some(true) if they already are, Some(false) if they were
/// just moved there (the server needs a tick to see it), None without rockets.
fn hold_rockets(bot: &Client) -> Option<bool> {
    let menu = combat::player_menu(bot)?;
    let slots = menu.slots();
    let selected = 36 + bot.selected_hotbar_slot().ok()? as usize;
    let is_rocket = |i: usize| slots[i].kind() == ItemKind::FireworkRocket;
    if is_rocket(selected) {
        return Some(true);
    }
    if let Some(i) = (36..=44).find(|&i| is_rocket(i)) {
        bot.set_selected_hotbar_slot((i - 36) as u8);
        return Some(false);
    }
    let from = (9..=35).find(|&i| is_rocket(i))?;
    let to = (36..=44).find(|&i| slots[i].is_empty()).unwrap_or(selected);
    combat::swap_slots(bot, from, to).then(|| {
        bot.set_selected_hotbar_slot((to - 36) as u8);
        false
    })
}

/// Use the held rocket. The plain "use item" packet, so a block in view isn't clicked instead;
/// it carries the facing, which the server applies first.
fn fire_rocket(bot: &Client, yaw: f32, pitch: f32) {
    bot.write_packet(ServerboundUseItem { hand: InteractionHand::MainHand, seq: 0, y_rot: yaw, x_rot: pitch });
}

fn sense(bot: &Client) -> Option<Sense> {
    let pos = bot.position().ok()?;
    let (motion, on_ground, in_water) = {
        let physics = bot.component::<Physics>().ok()?;
        (physics.velocity, physics.on_ground(), physics.is_in_water() || physics.is_in_lava())
    };
    let fall_flying = bot.component::<FallFlying>().is_ok_and(|f| **f);
    let boosted = bot.component::<Boosted>().is_ok();
    let menu = combat::player_menu(bot)?;
    let slots = menu.slots();
    Some(Sense {
        pos,
        motion,
        boosted,
        fall_flying,
        on_ground,
        in_water,
        rockets: rockets_in(&slots),
        uses_left: elytra_uses_left(&slots).unwrap_or(0),
    })
}

/// Jump and start gliding. Azalea sends the start packet itself when the jump key goes down
/// while airborne with an elytra on, so this is two presses: the jump, then one past its top.
async fn take_off(bot: &Client) -> bool {
    let Some(s) = sense(bot) else { return false };
    if s.fall_flying && !s.on_ground {
        return true;
    }
    if s.on_ground {
        let feet = BlockPos::from(s.pos);
        let headroom = with_terrain(bot, |t| (2..=3).all(|dy| t.cell(feet.up(dy)) == Cell::Open));
        if headroom != Some(true) {
            return false;
        }
        let _ = bot.set_jumping(true);
        bot.wait_ticks(1).await;
        let _ = bot.set_jumping(false);
        let mut airborne = false;
        for _ in 0..JUMP_TICKS {
            bot.wait_ticks(1).await;
            let Some(s) = sense(bot) else { return false };
            if s.on_ground && airborne {
                return false;
            }
            airborne |= !s.on_ground;
            if airborne && s.motion.y < 0. {
                break;
            }
        }
        if !airborne {
            return false;
        }
    }
    let _ = bot.set_jumping(true);
    bot.wait_ticks(1).await;
    let _ = bot.set_jumping(false);
    bot.wait_ticks(1).await;
    sense(bot).is_some_and(|s| s.fall_flying && !s.on_ground)
}

/// After touching down: stop pressing anything and let the slide die out.
async fn settle(bot: &Client) {
    let _ = bot.set_jumping(false);
    if let Ok(dir) = bot.direction() {
        let _ = bot.set_direction(dir.y_rot(), 0.);
    }
    for _ in 0..SETTLE_TICKS {
        bot.wait_ticks(1).await;
        if bot.component::<Physics>().is_ok_and(|p| p.on_ground() && p.velocity.horizontal_distance() < 0.05) {
            break;
        }
    }
}

/// Fly to `target` with the elytra: take off (jump, glide, rockets), cruise toward it at
/// `elytra.cruise_y` (or `elytra.cruise_above` over the terrain), steering around terrain and
/// circling at the edge of the loaded world, then land on a flat spot near it.
///
/// Returns true once landed within about 32 blocks of the target (walk the rest). Returns
/// false without leaving the ground if the bot can't fly ([`can_elytra`]) or has no room to
/// jump; once airborne, failing (worn elytra, rockets running out, chunks not loading, no
/// progress), `keep_going()` turning false or `state.paused` lands the bot at the nearest safe
/// spot first and then returns false. A dead or disconnected bot returns false at once.
pub async fn elytra_to(bot: &Client, state: &State, target: BlockPos, keep_going: &impl Fn() -> bool) -> bool {
    if !can_elytra(bot) {
        return false;
    }
    bot.force_stop_pathfinding();
    let border = bot.component::<Border>().map_or_else(|_| Border::default(), |b| *b);
    let (x, z) = border.clamp(target.x as f64 + 0.5, target.z as f64 + 0.5);
    let target = BlockPos::new(x.floor() as i32, target.y, z.floor() as i32);
    let center = Vec3::new(target.x as f64 + 0.5, target.y as f64, target.z as f64 + 0.5);
    if hold_rockets(bot) == Some(false) {
        bot.wait_ticks(1).await;
    }
    if let Ok(pos) = bot.position() {
        let _ = bot.set_direction(direction_looking_at(pos, center).y_rot(), TAKEOFF_PITCH);
    }
    if !take_off(bot).await {
        let _ = bot.set_jumping(false);
        tracing::info!(bot = %bot.username(), "couldn't take off with the elytra");
        return false;
    }
    tracing::info!(bot = %bot.username(), %target, "elytra flight");
    let mut pilot = Pilot::new(target, config::get().elytra.clone());
    let mut announced = false;
    let mut ticks = 0u32;
    let landed = loop {
        bot.wait_ticks(1).await;
        ticks += 1;
        if bot.component::<Dead>().is_ok() {
            return false;
        }
        if !keep_going() {
            pilot.abort("stopped");
        } else if state.paused.load(SeqCst) {
            pilot.abort("paused");
        } else if ticks > MAX_FLIGHT_TICKS {
            pilot.abort("flying for too long");
        }
        let Some(sense) = sense(bot) else { return false };
        // A glide the server ended (or never started) while airborne: tap jump to start again.
        let redeploy = !sense.fall_flying && !sense.on_ground && !sense.in_water;
        let _ = bot.set_jumping(redeploy && ticks % 2 == 0);
        let Some(step) = with_terrain(bot, |t| pilot.tick(t, &sense)) else { return false };
        if let Some(reason) = pilot.aborted
            && !announced
            && reason != "stopped"
        {
            announced = true;
            say(state, format!("Landing early: {reason}."));
        }
        match step {
            Step::Landed => break true,
            Step::Fly(control) => {
                let _ = bot.set_direction(control.yaw, control.pitch);
                if control.fire {
                    match hold_rockets(bot) {
                        Some(true) => fire_rocket(bot, control.yaw, control.pitch),
                        _ => pilot.rocket_failed(),
                    }
                }
            }
        }
        if pilot.land_ticks > MAX_LANDING_TICKS {
            break false;
        }
    };
    settle(bot).await;
    let near = bot.position().is_ok_and(|p| p.horizontal_distance_to(center) <= ARRIVE_RADIUS);
    tracing::info!(bot = %bot.username(), landed, near, aborted = ?pilot.aborted, "elytra flight over");
    landed && near && pilot.aborted.is_none()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use azalea::{
        entity::OptionalUnsignedInt,
        pathfinder::simulation::{SimulatedPlayerBundle, Simulation},
        world::{Chunk, ChunkStorage, PartialChunkStorage},
    };

    use super::*;

    /// A hand-built world: solid blocks, loaded where |x| and |z| are at most `loaded`.
    struct Blocks {
        solid: HashSet<BlockPos>,
        loaded: i32,
    }

    impl Blocks {
        fn new(loaded: i32) -> Self {
            Self { solid: HashSet::new(), loaded }
        }
        fn fill(&mut self, from: BlockPos, to: BlockPos) {
            for x in from.x..=to.x {
                for y in from.y..=to.y {
                    for z in from.z..=to.z {
                        self.solid.insert(BlockPos::new(x, y, z));
                    }
                }
            }
        }
        fn is_loaded(&self, x: i32, z: i32) -> bool {
            x.abs() <= self.loaded && z.abs() <= self.loaded
        }
    }

    impl Terrain for Blocks {
        fn cell(&self, pos: BlockPos) -> Cell {
            if !self.is_loaded(pos.x, pos.z) {
                Cell::Unloaded
            } else if self.solid.contains(&pos) {
                Cell::Solid
            } else {
                Cell::Open
            }
        }
        fn top(&self, x: i32, z: i32) -> Option<i32> {
            if !self.is_loaded(x, z) {
                return None;
            }
            (0..256).rev().find(|&y| self.solid.contains(&BlockPos::new(x, y, z)))
        }
        fn landable(&self, pos: BlockPos) -> bool {
            self.solid.contains(&pos) && self.cell(pos.up(1)) == Cell::Open && self.cell(pos.up(2)) == Cell::Open
        }
    }

    fn sense(pos: Vec3, motion: Vec3) -> Sense {
        Sense { pos, motion, boosted: false, fall_flying: true, on_ground: false, in_water: false, rockets: 64, uses_left: 400 }
    }

    #[test]
    fn level_glide_sinks_slowly_and_diving_speeds_up() {
        let mut level = Vec3::new(1., 0., 0.);
        let mut dive = level;
        for _ in 0..200 {
            level = glide_step(level, LookDirection::new(-90., 0.));
            dive = glide_step(dive, LookDirection::new(-90., 40.));
        }
        // Looking level, gliding settles at a sink rate a touchdown survives.
        assert!(level.y < 0. && level.y > -MAX_LANDING_SINK, "level sink {}", level.y);
        assert!(dive.length() > level.length(), "dive {dive:?} level {level:?}");
        assert!(dive.y < level.y);
    }

    #[test]
    fn glide_turns_toward_the_look_direction() {
        // Flying +x, looking +z (yaw 0).
        let mut m = Vec3::new(1.5, 0., 0.);
        for _ in 0..40 {
            m = glide_step(m, LookDirection::new(0., 0.));
        }
        assert!(m.z > m.x.abs() * 5., "{m:?}");
    }

    #[test]
    fn rockets_push_toward_one_and_a_half_blocks_per_tick() {
        let look = view_vector(LookDirection::new(-90., -20.));
        let mut m = Vec3::ZERO;
        for _ in 0..20 {
            m = glide_step(boost_step(m, look), LookDirection::new(-90., -20.));
        }
        assert!(m.length() > 1.4 && m.length() < 2.2, "{m:?}");
        assert!(m.x > 0. && m.y > 0., "climbs along the look: {m:?}");
    }

    #[test]
    fn pitch_follows_the_goal_and_clears_a_wall() {
        let cfg = config::Elytra::default();
        let open = Blocks::new(1000);
        let pos = Vec3::new(0.5, 100., 0.5);
        let motion = Vec3::new(1.5, -0.1, 0.);
        let up = solve_pitch(&open, pos, motion, Vec3::new(40.5, 120., 0.5), false, false, &cfg).unwrap();
        let down = solve_pitch(&open, pos, motion, Vec3::new(40.5, 80., 0.5), false, false, &cfg).unwrap();
        assert!(up.pitch < 0. && down.pitch > 0., "up {up:?} down {down:?}");

        // A wall 24 blocks ahead, its top 3 blocks above the bot: the glide toward the point
        // behind it that is best in the open would hit it, so the pitch picked must climb more.
        let mut wall = Blocks::new(1000);
        wall.fill(BlockPos::new(24, 0, -10), BlockPos::new(25, 103, 10));
        let goal = Vec3::new(40.5, 100., 0.5);
        let level = solve_pitch(&open, pos, motion, goal, false, false, &cfg).unwrap();
        assert!(simulate(&wall, pos, motion, goal, level.pitch, cfg.simulation_ticks, 0, 0, None).is_none());
        let s = solve_pitch(&wall, pos, motion, goal, false, false, &cfg).unwrap();
        assert!(s.pitch < level.pitch, "wall {s:?} open {level:?}");
        assert!(simulate(&wall, pos, motion, goal, s.pitch, cfg.simulation_ticks, 0, 0, None).is_some());
    }

    #[test]
    fn look_ahead_finds_walls_and_the_unloaded_edge() {
        let mut t = Blocks::new(50);
        t.fill(BlockPos::new(20, 60, -5), BlockPos::new(20, 90, 5));
        let from = Vec3::new(0.5, 80., 0.5);
        let (cell, kind) = first_obstacle(&t, from, Vec3::new(40.5, 80., 0.5)).unwrap();
        assert_eq!((cell.x, kind), (20, Cell::Solid));
        assert_eq!(first_obstacle(&t, from, Vec3::new(40.5, 95., 0.5)).map(|(c, _)| c.x), Some(20), "the line rises through it");
        assert_eq!(first_obstacle(&t, Vec3::new(0.5, 95., 0.5), Vec3::new(40.5, 95., 0.5)), None);
        let (_, kind) = first_obstacle(&t, Vec3::new(30.5, 95., 0.5), Vec3::new(70.5, 95., 0.5)).unwrap();
        assert_eq!(kind, Cell::Unloaded);
    }

    #[test]
    fn cruise_climbs_over_terrain_and_circles_at_the_edge() {
        let mut t = Blocks::new(60);
        t.fill(BlockPos::new(-60, 63, -60), BlockPos::new(60, 63, 60));
        t.fill(BlockPos::new(25, 64, -8), BlockPos::new(28, 120, 8));
        let pilot = Pilot::new(BlockPos::new(500, 64, 0), config::Elytra { cruise_y: 100, ..Default::default() });
        let pos = Vec3::new(0.5, 100., 0.5);
        let goal = pilot.cruise_goal(&t, pos, pilot.target_center(), 500.).unwrap();
        assert!(goal.y >= (120 + 1 + CLIMB_CLEARANCE) as f64, "{goal:?}");
        // Terrain-following height: `cruise_above` over the highest ground ahead.
        let follow = Pilot::new(BlockPos::new(-500, 64, 0), config::Elytra::default());
        let goal = follow.cruise_goal(&t, Vec3::new(0.5, 70., 0.5), follow.target_center(), 500.).unwrap();
        assert_eq!(goal.y, (63 + 1 + 30) as f64);
        // 40 blocks ahead is past the loaded area.
        assert_eq!(pilot.cruise_goal(&t, Vec3::new(40.5, 130., 0.5), pilot.target_center(), 460.), None);
    }

    #[test]
    fn landing_spots_are_flat_and_safe() {
        let mut t = Blocks::new(100);
        // A plain at y 64 east of x = 10, a pit with a pillar west of it.
        t.fill(BlockPos::new(10, 64, -20), BlockPos::new(40, 64, 20));
        t.fill(BlockPos::new(0, 70, 0), BlockPos::new(0, 70, 0));
        t.fill(BlockPos::new(-20, 50, -20), BlockPos::new(9, 50, 20));
        t.solid.remove(&BlockPos::new(1, 50, 0));
        t.solid.remove(&BlockPos::new(-1, 50, 0));
        // Not the pillar, nor the floor next to a hole or the pillar, nor the plain's edge.
        let spot = find_landing_spot(&t, BlockPos::new(0, 70, 0), 24).unwrap();
        assert_eq!(spot.y, 50, "the pit floor is nearer than the plain: {spot}");
        for (x, z) in [(1, 0), (-1, 0), (0, 0)] {
            assert!((spot.x - x).abs() > 1 || (spot.z - z).abs() > 1, "{spot} is next to ({x}, {z})");
        }
        assert!(spot.x < 9);
        assert!(safe_spot(&t, spot));
        // The nearest of them.
        let near = find_landing_spot(&t, BlockPos::new(25, 64, 0), 24).unwrap();
        assert_eq!(near, BlockPos::new(25, 64, 0));
        assert_eq!(find_landing_spot(&Blocks::new(100), BlockPos::new(0, 0, 0), 5), None);
    }

    #[test]
    fn landing_starts_near_the_target_and_ends_on_the_ground() {
        let mut t = Blocks::new(200);
        t.fill(BlockPos::new(-100, 63, -100), BlockPos::new(150, 63, 100));
        let mut pilot = Pilot::new(BlockPos::new(100, 64, 0), config::Elytra::default());
        let far = pilot.tick(&t, &sense(Vec3::new(0.5, 95., 0.5), Vec3::new(1.5, 0., 0.)));
        assert!(matches!(far, Step::Fly(_)));
        assert_eq!(pilot.phase, Phase::Cruise);
        let Step::Fly(near) = pilot.tick(&t, &sense(Vec3::new(60.5, 95., 0.5), Vec3::new(1.5, 0., 0.))) else { panic!() };
        assert_eq!(pilot.phase, Phase::Land);
        assert!(!near.fire, "no rockets while landing");
        assert!(pilot.spot.is_some_and(|s| s.y == 63 && (s.x - 100).abs() <= 1));
        // Right above the spot: level, so it sinks slowly.
        let Step::Fly(over) = pilot.tick(&t, &sense(Vec3::new(100.5, 80., 0.5), Vec3::new(0.1, -0.1, 0.))) else { panic!() };
        assert_eq!(over.pitch, 0.);
        let mut down = sense(Vec3::new(100.5, 64., 0.5), Vec3::ZERO);
        down.on_ground = true;
        assert_eq!(pilot.tick(&t, &down), Step::Landed);
    }

    #[test]
    fn rockets_when_slow_and_landing_early_when_short() {
        let t = Blocks::new(1000);
        let cfg = config::Elytra { cruise_y: 100, ..Default::default() };
        let mut pilot = Pilot::new(BlockPos::new(900, 64, 0), cfg.clone());
        let Step::Fly(slow) = pilot.tick(&t, &sense(Vec3::new(0.5, 100., 0.5), Vec3::new(0.5, 0., 0.))) else { panic!() };
        assert!(slow.fire);
        // Not again right away, nor while a rocket pushes, nor when fast.
        let Step::Fly(again) = pilot.tick(&t, &sense(Vec3::new(1.5, 100., 0.5), Vec3::new(0.5, 0., 0.))) else { panic!() };
        assert!(!again.fire);
        let mut fresh = Pilot::new(BlockPos::new(900, 64, 0), cfg.clone());
        let mut boosted = sense(Vec3::new(0.5, 100., 0.5), Vec3::new(0.5, 0., 0.));
        boosted.boosted = true;
        assert!(matches!(fresh.tick(&t, &boosted), Step::Fly(Control { fire: false, .. })));
        let mut fast = Pilot::new(BlockPos::new(900, 64, 0), cfg.clone());
        assert!(matches!(fast.tick(&t, &sense(Vec3::new(0.5, 100., 0.5), Vec3::new(1.6, 0., 0.))), Step::Fly(Control { fire: false, .. })));

        let mut short = Pilot::new(BlockPos::new(900, 64, 0), cfg.clone());
        let mut few = sense(Vec3::new(0.5, 100., 0.5), Vec3::new(0.5, 0., 0.));
        few.rockets = 2;
        assert!(matches!(short.tick(&t, &few), Step::Fly(Control { fire: false, .. })));
        assert_eq!((short.phase, short.aborted), (Phase::Land, Some("running out of rockets")));
        let mut worn = Pilot::new(BlockPos::new(900, 64, 0), cfg);
        let mut tired = sense(Vec3::new(0.5, 100., 0.5), Vec3::new(1.5, 0., 0.));
        tired.uses_left = 3;
        worn.tick(&t, &tired);
        assert_eq!(worn.aborted, Some("the elytra is nearly broken"));
    }

    /// Azalea's own physics glides the bot from the pilot's controls, with a stand-in for the
    /// server: rockets appear when asked for and burn out, and touching ground ends the glide.
    #[test]
    fn glides_over_a_tower_and_lands_near_the_target() {
        let mut partial_chunks = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        for cx in -2..=7 {
            for cz in -2..=2 {
                partial_chunks.set(&ChunkPos::new(cx, cz), Some(Chunk::default()), &mut chunks);
            }
        }
        for x in -32..128 {
            for z in -32..48 {
                chunks.set_block_state(BlockPos::new(x, 64, z), BlockKind::Stone.into());
            }
        }
        // A tower across the way, above the cruising height.
        for x in 50..54 {
            for z in -4..5 {
                for y in 65..100 {
                    chunks.set_block_state(BlockPos::new(x, y, z), BlockKind::Stone.into());
                }
            }
        }
        let mut player = SimulatedPlayerBundle::new(Vec3::new(0.5, 75., 0.5));
        player.physics.velocity = Vec3::new(0.6, 0., 0.);
        let mut sim = Simulation::new(chunks, player);
        sim.app.add_systems(GameTick, apply_firework_boost.before(PhysicsSystems));
        sim.app.world_mut().entity_mut(sim.entity).insert(FallFlying(true));

        let target = BlockPos::new(110, 64, 6);
        let mut pilot = Pilot::new(target, config::Elytra { cruise_y: 90, ..Default::default() });
        let mut rocket: Option<(Entity, u32)> = None;
        let mut rockets_used = 0;
        let mut crossed_tower = false;
        let mut landed = false;
        let mut touchdown_vy = 0.;
        for tick in 0..4000u32 {
            let pos = sim.position();
            let physics = sim.physics();
            let s = Sense {
                pos,
                motion: physics.velocity,
                boosted: rocket.is_some(),
                fall_flying: *sim.component::<FallFlying>(),
                on_ground: physics.on_ground(),
                in_water: false,
                rockets: 64,
                uses_left: 400,
            };
            let step = {
                let world = sim.world.read();
                pilot.tick(&WorldTerrain::new(&world, Border::default(), pos.y), &s)
            };
            match step {
                Step::Landed => {
                    landed = true;
                    break;
                }
                Step::Fly(c) => {
                    *sim.app.world_mut().get_mut::<LookDirection>(sim.entity).unwrap() = LookDirection::new(c.yaw, c.pitch);
                    if c.fire && rocket.is_none() {
                        let e = sim.app.world_mut().spawn((FireworkRocket, AttachedToTarget(OptionalUnsignedInt(Some(0))))).id();
                        rocket = Some((e, tick + 25));
                        rockets_used += 1;
                    }
                }
            }
            if let Some((e, until)) = rocket
                && tick >= until
            {
                sim.app.world_mut().despawn(e);
                rocket = None;
            }
            sim.tick();
            let after = sim.physics();
            assert!(
                !after.horizontal_collision || after.velocity.horizontal_distance() < 0.3,
                "flew into a wall at {} (tick {tick})",
                sim.position()
            );
            if (50.0..54.0).contains(&sim.position().x) {
                crossed_tower = true;
                assert!(sim.position().y >= 100., "under the tower top at {}", sim.position());
            }
            if after.on_ground() {
                touchdown_vy = physics.velocity.y;
                sim.app.world_mut().entity_mut(sim.entity).insert(FallFlying(false));
            }
        }
        let end = sim.position();
        assert!(landed, "still flying at {end}");
        assert!(crossed_tower);
        assert!(rockets_used > 0);
        assert!(touchdown_vy > -MAX_LANDING_SINK - 0.1, "touched down at {touchdown_vy} blocks per tick");
        assert!(end.horizontal_distance_to(target.center()) <= ARRIVE_RADIUS, "landed at {end}");
        assert_eq!(pilot.aborted, None);
    }
}
