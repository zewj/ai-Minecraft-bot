//! Getting around: one navigator for trips, jobs and following.
//!
//! [`go`] drives Azalea's pathfinder (or creative flight) toward a [`Target`] and watches for
//! progress. Whenever the bot makes no real progress for `stuck_seconds`, recovery escalates
//! one stage, and the stage survives between calls so a follow loop or a job retrying the
//! same spot keeps escalating:
//! 1. search much longer, to find long detours;
//! 2. allow digging, pillaring and bridging (if the caller permits it);
//! 3. shake loose: step and jump in a random direction, then search again;
//! 4. in creative, fly there;
//! 5. give up and report [`Outcome::Stuck`].
//!
//! Plain trips (`come`, follow) only walk at first, so bots never dig through anyone's base
//! unless they're truly stuck.
//!
//! A target in a chunk that hasn't loaded yet isn't a reason to escalate: the bot heads for
//! the edge of what has loaded and waits there (up to 30 seconds) for more. A failed flight
//! comes down to the ground under the bot before walking. Trip, planning and correction
//! counters are summed up by [`metrics_line`] and logged every five minutes.
//!
//! Far survival trips glide with an elytra first when the bot has one (elytra.rs). While the
//! bot is paused ([`pause`]) a trip stands still and its clock and stuck timer stop.

use std::{
    collections::HashMap,
    f64::consts::TAU,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Vec3, WalkDirection,
    core::position::ChunkPos,
    ecs::prelude::*,
    entity::{LookDirection, metadata::Player},
    pathfinder::{
        PathfinderOpts,
        costs::COST_HEURISTIC,
        goals::{BlockPosGoal, Goal, RadiusGoal, ReachBlockPosGoal, XZGoal, YGoal},
        world::is_block_state_passable,
    },
    player::GameProfileComponent,
    prelude::*,
    world::ChunkStorage,
};

use crate::{
    config, fly, gamemode, pathing,
    state::{Mode, NavStatus, State, SwarmState},
};

/// Where to go.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Within `radius` of a point.
    Near(Vec3, f32),
    /// Feet in exactly this block.
    Block(BlockPos),
    /// Anywhere in this column.
    XZ(i32, i32),
    /// Anywhere at this height.
    Y(i32),
    /// Somewhere this solid block can be mined from.
    Reach(BlockPos),
    /// Within `reach` of this block (to place it), not in its space, and out of other bots' way.
    Stand(BlockPos, f64),
    /// On the nearest axis (x = 0 or z = 0) or diagonal (|x| = |z|) at the height the bot is at
    /// (Baritone's GoalAxis, `#axis`, at the current height rather than `axisHeight`).
    Axis,
    /// At least this far (horizontally) from a point (Baritone's GoalRunAway, `#invert`).
    RunAway(Vec3, f64),
    /// Under open sky (Baritone's `#surface`): out of a cave or mine.
    Surface,
    /// This many blocks the way the bot faces when the trip starts (Baritone's `#thisway`).
    Forward(i32),
    /// Feet or head in any of these blocks (Baritone's GoalComposite of GoalTwoBlocks): with
    /// digging allowed the path mines its way into the nearest one.
    Composite(Vec<BlockPos>),
}

#[derive(Clone, Copy, Debug)]
pub struct Opts {
    /// Dig, pillar and bridge from the start (`goto`, jobs).
    pub dig: bool,
    /// May start digging once stuck (plain trips).
    pub escalate: bool,
    /// Fly in creative.
    pub fly: bool,
    pub timeout: Duration,
    /// Stop walking when the time is up. A follow loop keeps the path running instead, so
    /// the bot doesn't stutter between its short slices.
    pub stop_on_timeout: bool,
}

impl Opts {
    /// A job's walk: digging allowed, flying in creative.
    pub fn job(secs: u64) -> Self {
        Opts { dig: true, escalate: true, fly: true, timeout: Duration::from_secs(secs), stop_on_timeout: true }
    }

    /// A plain trip: walk, dig only when stuck.
    pub fn walk(secs: u64) -> Self {
        Opts { dig: false, escalate: true, fly: true, timeout: Duration::from_secs(secs), stop_on_timeout: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Arrived,
    /// Recovery ran out of ideas.
    Stuck,
    TimedOut,
    /// The job was replaced, or the bot is running from a mob.
    Interrupted,
}

/// A [`Target`] as an Azalea goal.
#[derive(Debug)]
struct NavGoal {
    target: Target,
    reach: Option<ReachBlockPosGoal>,
    /// Other bots' feet, kept clear when choosing a spot to stand.
    others: Vec<Vec3>,
    spacing: f64,
    /// The height an axis goal is at.
    axis_y: i32,
    sky: Option<Sky>,
}

impl NavGoal {
    fn new(target: Target, chunks: Option<ChunkStorage>, others: Vec<Vec3>, here: BlockPos) -> Self {
        let (reach, sky) = match (&target, chunks) {
            (Target::Reach(pos), Some(chunks)) => (Some(ReachBlockPosGoal::new(*pos, chunks)), None),
            (Target::Surface, Some(chunks)) => (None, Some(Sky::new(chunks))),
            _ => (None, None),
        };
        NavGoal { target, reach, others, spacing: config::get().pathing.bot_spacing, axis_y: here.y, sky }
    }

    fn crowded(&self, n: BlockPos) -> bool {
        let feet = n.center_bottom();
        self.others.iter().any(|o| o.distance_to(feet) < self.spacing)
    }
}

/// Which columns are open to the sky, worked out once per column a search looks at.
struct Sky {
    chunks: ChunkStorage,
    tops: Mutex<HashMap<(i32, i32), i32>>,
}

impl std::fmt::Debug for Sky {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sky").finish_non_exhaustive()
    }
}

impl Sky {
    fn new(chunks: ChunkStorage) -> Self {
        Sky { chunks, tops: Mutex::new(HashMap::new()) }
    }

    /// The highest block in the column a player can't pass through (water counts), or
    /// i32::MAX for a column that hasn't loaded.
    fn top(&self, x: i32, z: i32) -> i32 {
        let mut tops = self.tops.lock().unwrap_or_else(PoisonError::into_inner);
        *tops.entry((x, z)).or_insert_with(|| {
            if self.chunks.get(&ChunkPos::new(x >> 4, z >> 4)).is_none() {
                return i32::MAX;
            }
            let min_y = self.chunks.min_y();
            let max_y = min_y + self.chunks.height() as i32 - 1;
            (min_y..=max_y)
                .rev()
                .find(|&y| self.chunks.get_block_state(BlockPos::new(x, y, z)).is_some_and(|s| !is_block_state_passable(s)))
                .unwrap_or(min_y - 1)
        })
    }

    /// Whether feet at `n` are under open sky.
    fn open(&self, n: BlockPos) -> bool {
        let top = self.top(n.x, n.z);
        top != i32::MAX && n.y > top
    }
}

/// Baritone's GoalAxis heuristic: distance to the nearest axis or diagonal, plus height.
fn axis_heuristic(n: BlockPos, y: i32) -> f32 {
    let (x, z) = (n.x.abs(), n.z.abs());
    let diff = x.max(z) - x.min(z);
    let flat = (x.min(z) as f32).min(diff as f32 * std::f32::consts::FRAC_1_SQRT_2);
    flat * COST_HEURISTIC + YGoal { y }.heuristic(n)
}

fn on_axis(n: BlockPos) -> bool {
    n.x == 0 || n.z == 0 || n.x.abs() == n.z.abs()
}

fn horizontal_distance(n: BlockPos, from: Vec3) -> f64 {
    let feet = n.center_bottom();
    ((feet.x - from.x).powi(2) + (feet.z - from.z).powi(2)).sqrt()
}

impl Goal for NavGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        match &self.target {
            Target::Near(p, r) => RadiusGoal::new(*p, *r).heuristic(n),
            Target::Block(b) | Target::Reach(b) => BlockPosGoal(*b).heuristic(n),
            Target::XZ(x, z) => XZGoal { x: *x, z: *z }.heuristic(n),
            Target::Y(y) => YGoal { y: *y }.heuristic(n),
            Target::Stand(b, reach) => ((eye(n).distance_to(b.center()) - reach).max(0.)) as f32,
            Target::Axis => axis_heuristic(n, self.axis_y),
            Target::RunAway(from, dist) => ((dist - horizontal_distance(n, *from)).max(0.)) as f32 * COST_HEURISTIC,
            Target::Surface => self.sky.as_ref().map_or(0., |sky| {
                let top = sky.top(n.x, n.z);
                if top == i32::MAX || n.y > top { 0. } else { YGoal { y: top + 1 }.heuristic(n) }
            }),
            // Made into a column before the trip starts (see `resolve`).
            Target::Forward(_) => 0.,
            Target::Composite(blocks) => blocks.iter().map(|b| BlockPosGoal(*b).heuristic(n)).fold(f32::INFINITY, f32::min),
        }
    }

    fn success(&self, n: BlockPos) -> bool {
        match &self.target {
            Target::Near(p, r) => RadiusGoal::new(*p, *r).success(n),
            Target::Block(b) => n == *b,
            Target::XZ(x, z) => n.x == *x && n.z == *z,
            Target::Y(y) => n.y == *y,
            Target::Reach(b) => self.reach.as_ref().map_or_else(|| BlockPosGoal(*b).success(n), |g| g.success(n)),
            Target::Stand(b, reach) => {
                n != *b && n.up(1) != *b && eye(n).distance_to(b.center()) <= *reach && !self.crowded(n)
            }
            Target::Axis => n.y == self.axis_y && on_axis(n),
            Target::RunAway(from, dist) => horizontal_distance(n, *from) >= *dist,
            Target::Surface => self.sky.as_ref().is_some_and(|sky| sky.open(n)),
            Target::Forward(_) => false,
            Target::Composite(blocks) => blocks.iter().any(|b| *b == n || *b == n.up(1)),
        }
    }
}

fn eye(n: BlockPos) -> Vec3 {
    n.center_bottom().up(1.62)
}

/// The goal with fresh world data and other bots' positions.
fn goal_for(bot: &Client, target: &Target) -> NavGoal {
    // Copying the chunk map isn't free, and only "reach" and "surface" goals look into it.
    let chunks = matches!(target, Target::Reach(_) | Target::Surface).then(|| bot.world().ok().map(|w| w.read().chunks.clone())).flatten();
    let others = bot.resource::<SwarmState>().others(&bot.username());
    let here = bot.position().map(BlockPos::from).unwrap_or_default();
    NavGoal::new(target.clone(), chunks, others, here)
}

pub fn arrived(bot: &Client, target: &Target) -> bool {
    bot.position().is_ok_and(|p| goal_for(bot, target).success(p.into()))
}

/// Targets that depend on how the bot stands when the trip starts, made concrete: `Forward`
/// becomes the column that far ahead.
fn resolve(bot: &Client, target: Target) -> Target {
    match target {
        Target::Forward(blocks) => {
            let (Ok(pos), Ok(look)) = (bot.position(), bot.component::<LookDirection>().map(|l| *l)) else { return target };
            let (x, z) = forward_column(pos, look.y_rot(), blocks);
            Target::XZ(x, z)
        }
        other => other,
    }
}

/// Baritone's GoalXZ.fromDirection: `blocks` ahead of `pos` facing `yaw` (degrees).
fn forward_column(pos: Vec3, yaw: f32, blocks: i32) -> (i32, i32) {
    let theta = (yaw as f64).to_radians();
    let x = pos.x - theta.sin() * blocks as f64;
    let z = pos.z + theta.cos() * blocks as f64;
    (x.floor() as i32, z.floor() as i32)
}

fn opts_for(dig: bool, stage: u8) -> PathfinderOpts {
    let p = &config::get().pathing;
    let (min, max) = if stage >= 1 {
        (p.stuck_min_timeout_ms, p.stuck_max_timeout_ms)
    } else {
        (p.min_timeout_ms, p.max_timeout_ms)
    };
    PathfinderOpts::new()
        // We handle "no path" ourselves; Azalea retrying in a loop just burns CPU.
        .retry_on_no_path(false)
        .allow_mining(dig && p.allow_break)
        .successors_fn(pathing::bot_moves)
        .min_timeout(Duration::from_millis(min))
        .max_timeout(Duration::from_millis(max))
}

/// The target of the bot's last search, to tell re-planning (which favours the old path)
/// from a new trip.
#[derive(Component)]
struct LastTarget(Target);

/// Record `target` as the bot's current one; returns whether it already was.
fn same_target_as_before(bot: &Client, target: &Target) -> bool {
    let mut ecs = bot.ecs.write();
    let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return false };
    let same = entity.get::<LastTarget>().is_some_and(|t| t.0 == *target);
    if !same {
        entity.insert(LastTarget(target.clone()));
    }
    same
}

/// Start (or restart) the walking search. Returns when, to time it.
fn start(bot: &Client, target: &Target, dig: bool, stage: u8) -> Instant {
    // Placement leaves the bot crouched; walking crouched is slow.
    let _ = bot.set_crouching(false);
    pathing::allow_building(bot, dig && config::get().pathing.allow_building);
    let favor_previous = same_target_as_before(bot, target);
    // Mobs can't hurt a creative bot, and a flying one is above them.
    let avoid_mobs = !gamemode::creative(bot) && !fly::is_flying(bot);
    pathing::prepare_search(bot, favor_previous, avoid_mobs);
    bot.start_goto_with_opts(goal_for(bot, target), opts_for(dig, stage));
    Instant::now()
}

/// Where to fly for a target, how close counts, and a cell to keep out of.
fn fly_point(bot: &Client, target: &Target) -> Option<(BlockPos, f64, Option<BlockPos>)> {
    let here = BlockPos::from(bot.position().ok()?);
    let sky_top = match target {
        Target::Surface => Some(Sky::new(bot.world().ok()?.read().chunks.clone()).top(here.x, here.z)).filter(|&t| t != i32::MAX),
        _ => None,
    };
    Some(flight_goal(here, target, sky_top))
}

/// [`fly_point`] for a bot at `here`, with the top of its column for a surface target.
fn flight_goal(here: BlockPos, target: &Target, sky_top: Option<i32>) -> (BlockPos, f64, Option<BlockPos>) {
    match target {
        Target::Near(p, r) => (BlockPos::from(*p), *r as f64, None),
        Target::Block(b) => (*b, 0.5, None),
        Target::XZ(x, z) => (BlockPos::new(*x, here.y, *z), 0.9, None),
        Target::Y(y) => (BlockPos::new(here.x, *y, here.z), 0.5, None),
        // Hover two blocks above (or next to) it: in reach, never inside it.
        Target::Reach(b) => (b.up(2), 1.5, None),
        // Hover just above (or beside) the spot, never in it: low enough that most of a layer
        // around it is in reach too.
        Target::Stand(b, reach) => (b.up(1), (reach - 2.5).clamp(0.5, 1.5), Some(*b)),
        Target::Axis => (nearest_axis_point(here), 0.5, None),
        Target::RunAway(from, dist) => {
            let away = Vec3::new(here.x as f64 + 0.5 - from.x, 0., here.z as f64 + 0.5 - from.z);
            let len = away.horizontal_distance_squared().sqrt();
            let dir = if len < 0.01 { Vec3::new(1., 0., 0.) } else { away * (1. / len) };
            let spot = Vec3::new(from.x + dir.x * (dist + 1.), here.y as f64, from.z + dir.z * (dist + 1.));
            (BlockPos::from(spot), 1., None)
        }
        // Straight up out of the column's roof (flight picks its own way round it).
        Target::Surface => (BlockPos::new(here.x, sky_top.map_or(here.y, |t| t + 1), here.z), 0.5, None),
        // Made concrete before flying (see `resolve`); hold position if not.
        Target::Forward(_) => (here, 0.5, None),
        Target::Composite(blocks) => {
            let nearest = blocks.iter().min_by_key(|b| (**b - here).length_squared()).copied().unwrap_or(here);
            (nearest, 0.5, None)
        }
    }
}

/// The nearest block at this height on an axis or a diagonal.
fn nearest_axis_point(here: BlockPos) -> BlockPos {
    let (x, z) = (here.x, here.z);
    let diagonal = (x + z).div_euclid(2);
    let anti = (x - z).div_euclid(2);
    [(0, z), (x, 0), (diagonal, diagonal), (anti, -anti)]
        .into_iter()
        .map(|(ax, az)| BlockPos::new(ax, here.y, az))
        .min_by_key(|p| (p.x - x).pow(2) + (p.z - z).pow(2))
        .unwrap_or(here)
}

/// The column a target is in (none for a height, or a target that isn't one place).
fn target_column(target: &Target) -> Option<(i32, i32)> {
    match target {
        Target::Near(p, _) => Some((p.x.floor() as i32, p.z.floor() as i32)),
        Target::Block(b) | Target::Reach(b) | Target::Stand(b, _) => Some((b.x, b.z)),
        Target::XZ(x, z) => Some((*x, *z)),
        Target::Y(_) | Target::Axis | Target::RunAway(..) | Target::Surface | Target::Forward(_) | Target::Composite(_) => None,
    }
}

/// Whether the chunk holding the target has arrived from the server.
fn target_loaded(bot: &Client, target: &Target) -> bool {
    target_column(target).is_none_or(|(x, z)| bot.world().is_ok_and(|w| w.read().chunks.get(&ChunkPos::new(x >> 4, z >> 4)).is_some()))
}

/// How long a walk keeps waiting near the edge of the loaded world for the target's chunk.
const CHUNK_WAIT: Duration = Duration::from_secs(30);

/// Go to `target`. Returns how it went; the bot is left where it got to.
pub async fn go(bot: &Client, state: &State, target: Target, opts: Opts, keep_going: &impl Fn() -> bool) -> Outcome {
    let started = Instant::now();
    wait_while_paused(bot, state, keep_going).await;
    let target = resolve(bot, target);
    let outcome = go_inner(bot, state, &target, opts, keep_going).await;
    *state.nav_ended.lock() = Some(Instant::now());
    match outcome {
        Outcome::Arrived => {
            state.stuck_stage.store(0, SeqCst);
            if state.nav() == NavStatus::Stuck {
                state.set_nav(NavStatus::Ok);
            }
        }
        Outcome::Stuck => state.set_nav(NavStatus::Stuck),
        _ => {}
    }
    let ms = started.elapsed().as_millis() as u64;
    METRICS.trip(outcome, ms);
    tracing::debug!(bot = %bot.username(), ?target, ?outcome, ms, "nav");
    log_metrics_now_and_then();
    outcome
}

/// The one block a target is, for travel modes that need a point (elytra).
fn target_point(target: &Target) -> Option<BlockPos> {
    match target {
        Target::Near(p, _) => Some(BlockPos::from(*p)),
        Target::Block(b) | Target::Reach(b) | Target::Stand(b, _) => Some(*b),
        Target::XZ(x, z) => Some(BlockPos::new(*x, 0, *z)),
        Target::Y(_) | Target::Axis | Target::RunAway(..) | Target::Surface | Target::Forward(_) | Target::Composite(_) => None,
    }
}

async fn go_inner(bot: &Client, state: &State, target: &Target, opts: Opts, keep_going: &impl Fn() -> bool) -> Outcome {
    let mut deadline = Instant::now() + opts.timeout;
    if arrived(bot, target) {
        return Outcome::Arrived;
    }

    // Creative: fly straight there; walking is the fallback.
    if opts.fly && gamemode::should_fly(bot) {
        if let Some((to, within, keep_out)) = fly_point(bot, target) {
            state.set_nav(NavStatus::Flying);
            let flew = fly::fly_to(bot, to, within, keep_out, deadline.saturating_duration_since(Instant::now()), keep_going).await;
            if !keep_going() {
                return Outcome::Interrupted;
            }
            if flew || arrived(bot, target) {
                // Stay airborne: a builder or miner works from here.
                fly::hover(bot);
                return Outcome::Arrived;
            }
            if Instant::now() >= deadline {
                // Out of time, not out of routes: stay up so the next call flies on.
                return Outcome::TimedOut;
            }
            METRICS.flight_fallbacks.fetch_add(1, Relaxed);
            tracing::info!(bot = %bot.username(), ?target, "flight failed; walking instead");
        }
    }
    if fly::is_flying(bot) {
        fly::land_safely(bot, keep_going).await;
    }
    // Far trips in survival: glide with an elytra if the bot has one, then walk the rest.
    if let Some(mut point) = target_point(target) {
        if matches!(target, Target::XZ(..)) {
            point.y = bot.position().map_or(point.y, |p| p.y as i32);
        }
        if crate::elytra::worth_it(bot, point) && crate::elytra::elytra_to(bot, state, point, keep_going).await {
            tracing::debug!(bot = %bot.username(), ?target, "landed from an elytra flight; walking the rest");
        }
        if !keep_going() {
            return Outcome::Interrupted;
        }
        if arrived(bot, target) {
            return Outcome::Arrived;
        }
    }
    if state.nav() == NavStatus::Flying {
        state.set_nav(NavStatus::Ok);
    }

    // A fresh trip starts its stuck timer now; a call right after the previous one (a follow
    // loop, a job retrying) keeps counting.
    let continuing = state.nav_ended.lock().is_some_and(|t| t.elapsed() < Duration::from_secs(2));
    if !continuing || state.last_moved.lock().is_none() {
        *state.last_moved.lock() = bot.position().ok().map(|p| (p, Instant::now()));
    }

    let stuck_after = Duration::from_secs(config::get().pathing.stuck_seconds.max(2));
    let mut dig = opts.dig || (opts.escalate && state.stuck_stage.load(SeqCst) >= 2);
    // Restarting a search costs CPU; once a second is plenty while the bot isn't stuck.
    let mut last_start = Instant::now();
    // When the current search started, until it's timed (to the tick).
    let mut planning = Some(start(bot, target, dig, state.stuck_stage.load(SeqCst)));
    let mut chunk_wait: Option<Instant> = None;
    loop {
        for _ in 0..5 {
            bot.wait_ticks(1).await;
            if let Some(t) = planning
                && !bot.is_calculating_path()
            {
                METRICS.walk_plan(t.elapsed());
                planning = None;
            }
        }
        if !keep_going() {
            return Outcome::Interrupted;
        }
        if state.paused.load(SeqCst) {
            // Paused: stand still, and don't count the pause against the trip's time or as
            // being stuck.
            clear_path(bot);
            let paused_for = wait_while_paused(bot, state, keep_going).await;
            deadline += paused_for;
            *state.last_moved.lock() = bot.position().ok().map(|p| (p, Instant::now()));
            if !keep_going() {
                return Outcome::Interrupted;
            }
            planning = Some(start(bot, target, dig, state.stuck_stage.load(SeqCst)));
            last_start = Instant::now();
            continue;
        }
        let Ok(pos) = bot.position() else { return Outcome::Interrupted };
        if arrived(bot, target) {
            return Outcome::Arrived;
        }
        if Instant::now() >= deadline {
            if opts.stop_on_timeout {
                clear_path(bot);
            }
            return Outcome::TimedOut;
        }
        note_progress(bot, state, pos);
        let since = state.last_moved.lock().map_or(Duration::ZERO, |(_, t)| t.elapsed());
        let idle = !bot.is_calculating_path() && !bot.is_executing_path();
        if since < stuck_after {
            // The pathfinder finished a partial path (or found nothing yet): keep going.
            if idle && last_start.elapsed() >= Duration::from_secs(1) {
                planning = Some(start(bot, target, dig, state.stuck_stage.load(SeqCst)));
                last_start = Instant::now();
            }
            continue;
        }

        // The target's chunk hasn't arrived: the pathfinder can only head for the edge of what
        // has, and chunks load as the bot gets close. Waiting there isn't being stuck.
        if !target_loaded(bot, target) && chunk_wait.get_or_insert_with(Instant::now).elapsed() < CHUNK_WAIT {
            tracing::debug!(bot = %bot.username(), ?target, "waiting for chunks toward the target");
            *state.last_moved.lock() = Some((pos, Instant::now()));
            if idle {
                planning = Some(start(bot, target, dig, state.stuck_stage.load(SeqCst)));
                last_start = Instant::now();
            }
            continue;
        }

        // No progress for a while: escalate.
        let stage = state.stuck_stage.fetch_add(1, SeqCst) + 1;
        *state.last_moved.lock() = Some((pos, Instant::now()));
        tracing::info!(bot = %bot.username(), stage, ?target, "no progress; recovering");
        match stage {
            1 => planning = Some(start(bot, target, dig, stage)),
            2 if opts.escalate && !dig => {
                dig = true;
                state.set_nav(NavStatus::Stuck);
                planning = Some(start(bot, target, dig, stage));
            }
            2 | 3 => {
                state.set_nav(NavStatus::Stuck);
                shake_loose(bot).await;
                planning = Some(start(bot, target, dig, stage));
            }
            4 if gamemode::should_fly(bot) => {
                if let Some((to, within, keep_out)) = fly_point(bot, target) {
                    state.set_nav(NavStatus::Flying);
                    clear_path(bot);
                    if fly::fly_to(bot, to, within, keep_out, Duration::from_secs(30), keep_going).await {
                        fly::hover(bot);
                        return Outcome::Arrived;
                    }
                    // Walking can't start while flying: come down first.
                    fly::land_safely(bot, keep_going).await;
                    state.set_nav(NavStatus::Stuck);
                    if !keep_going() {
                        return Outcome::Interrupted;
                    }
                    METRICS.flight_fallbacks.fetch_add(1, Relaxed);
                }
                planning = Some(start(bot, target, dig, stage));
            }
            _ => {
                clear_path(bot);
                return Outcome::Stuck;
            }
        }
    }
}

/// Navigation counters across all bots, for [`metrics_line`].
struct Metrics {
    trips: AtomicU64,
    arrived: AtomicU64,
    stuck: AtomicU64,
    timed_out: AtomicU64,
    trip_ms: AtomicU64,
    walk_plans: AtomicU64,
    walk_plan_ms: AtomicU64,
    flight_plans: AtomicU64,
    flight_plan_us: AtomicU64,
    flight_no_route: AtomicU64,
    /// Flights given up for walking.
    flight_fallbacks: AtomicU64,
    corrections_flying: AtomicU64,
    corrections_walking: AtomicU64,
}

static METRICS: Metrics = Metrics {
    trips: AtomicU64::new(0),
    arrived: AtomicU64::new(0),
    stuck: AtomicU64::new(0),
    timed_out: AtomicU64::new(0),
    trip_ms: AtomicU64::new(0),
    walk_plans: AtomicU64::new(0),
    walk_plan_ms: AtomicU64::new(0),
    flight_plans: AtomicU64::new(0),
    flight_plan_us: AtomicU64::new(0),
    flight_no_route: AtomicU64::new(0),
    flight_fallbacks: AtomicU64::new(0),
    corrections_flying: AtomicU64::new(0),
    corrections_walking: AtomicU64::new(0),
};

/// How often the counters go to the log.
const METRICS_EVERY: Duration = Duration::from_secs(300);
static METRICS_LOGGED: Mutex<Option<Instant>> = Mutex::new(None);

impl Metrics {
    fn trip(&self, outcome: Outcome, ms: u64) {
        self.trips.fetch_add(1, Relaxed);
        self.trip_ms.fetch_add(ms, Relaxed);
        match outcome {
            Outcome::Arrived => &self.arrived,
            Outcome::Stuck => &self.stuck,
            Outcome::TimedOut => &self.timed_out,
            Outcome::Interrupted => return,
        }
        .fetch_add(1, Relaxed);
    }

    fn walk_plan(&self, took: Duration) {
        self.walk_plans.fetch_add(1, Relaxed);
        self.walk_plan_ms.fetch_add(took.as_millis() as u64, Relaxed);
    }
}

/// Count one flight planning step (fly.rs) and how long it took.
pub(crate) fn record_flight_plan(ms: f64, found: bool) {
    METRICS.flight_plans.fetch_add(1, Relaxed);
    METRICS.flight_plan_us.fetch_add((ms * 1000.) as u64, Relaxed);
    if !found {
        METRICS.flight_no_route.fetch_add(1, Relaxed);
    }
}

/// Count a server correction of a bot's movement (fly.rs notices them).
pub(crate) fn record_correction(flying: bool) {
    if flying { &METRICS.corrections_flying } else { &METRICS.corrections_walking }.fetch_add(1, Relaxed);
}

fn average(total: u64, count: u64) -> f64 {
    if count == 0 { 0. } else { total as f64 / count as f64 }
}

/// One line summing up navigation since startup, all bots together: trips and how they ended,
/// average trip and planning times, flights given up for walking, and server corrections.
pub fn metrics_line() -> String {
    let m = &METRICS;
    let get = |counter: &AtomicU64| counter.load(Relaxed);
    let trips = get(&m.trips);
    format!(
        "nav: {trips} trips ({} arrived, {} stuck, {} timed out), avg {:.1}s; walk plans {} avg {:.0}ms; \
         flight plans {} avg {:.1}ms, {} without a route; {} flights fell back to walking; \
         corrections {} flying, {} walking",
        get(&m.arrived),
        get(&m.stuck),
        get(&m.timed_out),
        average(get(&m.trip_ms), trips) / 1000.,
        get(&m.walk_plans),
        average(get(&m.walk_plan_ms), get(&m.walk_plans)),
        get(&m.flight_plans),
        average(get(&m.flight_plan_us), get(&m.flight_plans)) / 1000.,
        get(&m.flight_no_route),
        get(&m.flight_fallbacks),
        get(&m.corrections_flying),
        get(&m.corrections_walking),
    )
}

/// Log [`metrics_line`] every few minutes, from whichever trip ends after the time is up.
fn log_metrics_now_and_then() {
    let mut logged = METRICS_LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    match *logged {
        None => *logged = Some(Instant::now()),
        Some(t) if t.elapsed() >= METRICS_EVERY => {
            *logged = Some(Instant::now());
            tracing::info!("{}", metrics_line());
        }
        Some(_) => {}
    }
}

/// Count moving a block or more, or starting on a new block to dig, as progress.
fn note_progress(bot: &Client, state: &State, pos: Vec3) {
    let mining = bot.component::<azalea::mining::Mining>().ok().map(|m| m.pos);
    let dug_new_block = mining.is_some() && {
        let mut last = state.last_mined.lock();
        let new = *last != mining;
        *last = mining;
        new
    };
    let mut last = state.last_moved.lock();
    let moved = last.is_none_or(|(p, _)| p.distance_to(pos) > 1.0);
    if moved || dug_new_block {
        *last = Some((pos, Instant::now()));
        if state.nav() == NavStatus::Stuck {
            state.set_nav(NavStatus::Ok);
        }
    }
}

/// Step off in a random direction with a jump: frees bots wedged on fences, in corners, or on
/// each other.
async fn shake_loose(bot: &Client) {
    clear_path(bot);
    let angle = (bot.ticks_connected() as f64 * 0.618).fract() * TAU;
    if let Ok(pos) = bot.position() {
        bot.look_at(Vec3::new(pos.x + angle.cos() * 4., pos.y + 1.6, pos.z + angle.sin() * 4.));
    }
    bot.walk(WalkDirection::Forward);
    for _ in 0..8 {
        bot.jump();
        bot.wait_ticks(2).await;
    }
    bot.walk(WalkDirection::None);
}

/// A `come`/`goto` order as a job: keeps going through mob escapes and long distances, and
/// tells the sender when it arrives or gives up.
pub async fn trip(bot: Client, state: State, job: u64, target: Target, opts: Opts, reply: Option<crate::commands::ReplyTo>) {
    let keep_going = || state.current(job);
    let tell = |msg: &str| {
        if let Some(r) = &reply {
            r.send(&state, msg);
        }
    };
    // Fixed once: re-planned slices of a `thisway` trip keep its first direction.
    let target = resolve(&bot, target);
    loop {
        if state.job.load(SeqCst) != job {
            return;
        }
        if state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
            continue;
        }
        // Long trips get re-planned in slices; only "stuck" ends them.
        let slice = Opts { timeout: Duration::from_secs(120), ..opts };
        match go(&bot, &state, target.clone(), slice, &keep_going).await {
            Outcome::Arrived => {
                if let Ok(p) = bot.position() {
                    tell(&format!("Arrived at {:.0} {:.0} {:.0}.", p.x, p.y, p.z));
                }
                break;
            }
            Outcome::Stuck => {
                if let Ok(p) = bot.position() {
                    tell(&format!("I'm stuck at {:.0} {:.0} {:.0}, can you help?", p.x, p.y, p.z));
                }
                break;
            }
            Outcome::TimedOut | Outcome::Interrupted => {
                if bot.position().is_err() {
                    // Disconnected: the order is re-run after the reconnect.
                    state.end_job(job, false);
                    return;
                }
            }
        }
    }
    state.end_job(job, true);
}

/// Follow a player as a job: keep a spot in a ring around them, so several bots don't pile
/// onto one block, and only re-plan when they've actually moved.
pub async fn follow(bot: Client, state: State, job: u64) {
    let keep_going = || state.current(job);
    let swarm = bot.resource::<SwarmState>();
    let n = swarm.bots.len().max(1);
    let slot = swarm.index_of(&bot.username());
    let angle = slot as f64 / n as f64 * TAU;
    let ring = if n == 1 { 0. } else { 2.5 };
    loop {
        if state.job.load(SeqCst) != job {
            break;
        }
        if state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
            continue;
        }
        let Some(name) = state.follow_target.lock().clone() else { break };
        let Some(target) = find_player(&bot, &name).and_then(|e| e.position().ok()) else {
            // Out of sight (or dead): wait for them to show up again.
            bot.wait_ticks(20).await;
            continue;
        };
        let spot = Vec3::new(target.x + angle.cos() * ring, target.y, target.z + angle.sin() * ring);
        let me = match bot.position() {
            Ok(p) => p,
            Err(_) => break,
        };
        if me.distance_to(spot) > 3.5 {
            let slice = Opts { stop_on_timeout: false, ..Opts::walk(3) };
            go(&bot, &state, Target::Near(spot, 2.), slice, &keep_going).await;
        } else {
            if gamemode::should_fly(&bot) {
                fly::hover(&bot);
            }
            if !state.eating.load(SeqCst) && !state.blocking.load(SeqCst) {
                // (While blocking, the bot faces the archer instead.)
                bot.look_at(target.up(1.6));
            }
            bot.wait_ticks(5).await;
        }
    }
    state.end_job(job, bot.position().is_ok());
}

pub fn find_player(bot: &Client, name: &str) -> Option<azalea::EntityRef> {
    bot.any_entity_by::<&GameProfileComponent, With<Player>>(|p: &GameProfileComponent| p.name.eq_ignore_ascii_case(name))
        .ok()
        .flatten()
}

/// Cancel whatever the bot is doing. Returns the new job number.
pub fn stop(bot: &Client, state: &State) -> u64 {
    *state.mode.lock() = Mode::Idle;
    *state.follow_target.lock() = None;
    *state.order.lock() = None;
    state.activity.lock().clear();
    *state.rate.lock() = None;
    state.stuck_stage.store(0, SeqCst);
    *state.last_moved.lock() = None;
    state.paused.store(false, SeqCst);
    state.set_nav(NavStatus::Ok);
    clear_path(bot);
    let _ = bot.set_crouching(false);
    state.job.fetch_add(1, SeqCst) + 1
}

/// `pause` (Baritone's #pause): stop moving but keep the order. Trips stand still where they
/// are until [`unpause`]; jobs wait at their next step too (see [`wait_while_paused`]).
pub fn pause(bot: &Client, state: &State) {
    state.paused.store(true, SeqCst);
    clear_path(bot);
    bot.walk(WalkDirection::None);
}

/// `unpause`/`resume` (Baritone's #resume): carry on with the order.
pub fn unpause(state: &State) {
    state.paused.store(false, SeqCst);
}

/// Wait while the bot is paused (or until the job is replaced). Returns how long it waited.
/// Job loops call this between steps so `pause` also holds work that isn't walking.
pub async fn wait_while_paused(bot: &Client, state: &State, keep_going: &impl Fn() -> bool) -> Duration {
    let started = Instant::now();
    while state.paused.load(SeqCst) && keep_going() {
        bot.wait_ticks(5).await;
    }
    started.elapsed()
}

/// Azalea's stop leaves the pathfinder stuck if a path is still being calculated,
/// so also give it a goal it already meets, which resets it properly.
pub fn clear_path(bot: &Client) {
    bot.stop_pathfinding();
    if let Ok(pos) = bot.position() {
        bot.start_goto(RadiusGoal::new(pos, 2.));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stand_goal_keeps_out_of_the_block_and_away_from_other_bots() {
        let target = BlockPos::new(0, 64, 0);
        let g = NavGoal::new(Target::Stand(target, 4.), None, vec![Vec3::new(2.5, 64., 0.5)], BlockPos::default());
        assert!(!g.success(BlockPos::new(0, 64, 0)), "inside the block");
        assert!(!g.success(BlockPos::new(0, 63, 0)), "head in the block");
        assert!(!g.success(BlockPos::new(2, 64, 0)), "another bot stands there");
        assert!(g.success(BlockPos::new(-1, 64, 0)));
        assert!(!g.success(BlockPos::new(10, 64, 0)), "out of reach");
    }

    #[test]
    fn column_and_height_goals() {
        let g = NavGoal::new(Target::XZ(5, -3), None, vec![], BlockPos::default());
        assert!(g.success(BlockPos::new(5, 100, -3)));
        assert!(!g.success(BlockPos::new(5, 100, -2)));
        let y = NavGoal::new(Target::Y(12), None, vec![], BlockPos::default());
        assert!(y.success(BlockPos::new(-40, 12, 9)));
        assert!(y.heuristic(BlockPos::new(0, 20, 0)) > 0.);
    }

    #[test]
    fn every_hover_cell_for_placing_counts_as_arrived() {
        // Builders stand within place::REACH - 0.3; every cell flying may end in must satisfy
        // the Stand goal, or a finished flight would be followed by walking.
        let b = BlockPos::new(0, 64, 0);
        let target = Target::Stand(b, 4.);
        let g = NavGoal::new(target.clone(), None, vec![], BlockPos::default());
        let (to, within, keep_out) = flight_goal(BlockPos::new(30, 90, 30), &target, None);
        for x in -2..=2 {
            for y in -2..=2 {
                for z in -2..=2 {
                    let n = to + BlockPos::new(x, y, z);
                    if Some(n) != keep_out && n.center().distance_to(to.center()) <= within {
                        assert!(g.success(n), "{n:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn nav_target_columns() {
        assert_eq!(target_column(&Target::Near(Vec3::new(-0.5, 70., 33.9), 2.)), Some((-1, 33)));
        assert_eq!(target_column(&Target::Stand(BlockPos::new(4, 60, -9), 4.)), Some((4, -9)));
        assert_eq!(target_column(&Target::XZ(100, -200)), Some((100, -200)));
        assert_eq!(target_column(&Target::Y(12)), None);
        assert_eq!(target_column(&Target::Surface), None);
    }

    #[test]
    fn nav_axis_goal() {
        let g = NavGoal::new(Target::Axis, None, vec![], BlockPos::new(37, 70, -12));
        assert!(g.success(BlockPos::new(0, 70, 500)), "on the z axis");
        assert!(g.success(BlockPos::new(-300, 70, 0)), "on the x axis");
        assert!(g.success(BlockPos::new(40, 70, -40)), "on a diagonal");
        assert!(!g.success(BlockPos::new(40, 71, -40)), "wrong height");
        assert!(!g.success(BlockPos::new(37, 70, -12)));
        assert_eq!(g.heuristic(BlockPos::new(5, 70, 5)), 0.);
        assert!(g.heuristic(BlockPos::new(37, 70, -12)) > g.heuristic(BlockPos::new(37, 70, -2)));
        // Flying goes to the nearest of them: here the z = 0 axis, 12 blocks away.
        assert_eq!(nearest_axis_point(BlockPos::new(37, 70, -12)), BlockPos::new(37, 70, 0));
        assert!(on_axis(nearest_axis_point(BlockPos::new(20, 64, 23))));
    }

    #[test]
    fn nav_run_away_goal() {
        let from = Vec3::new(0.5, 64., 0.5);
        let g = NavGoal::new(Target::RunAway(from, 10.), None, vec![], BlockPos::default());
        assert!(!g.success(BlockPos::new(5, 64, 5)));
        assert!(g.success(BlockPos::new(10, 64, 0)));
        assert!(g.success(BlockPos::new(-8, 90, -8)), "any height, 11.3 away");
        assert!(g.heuristic(BlockPos::new(1, 64, 0)) > g.heuristic(BlockPos::new(6, 64, 0)));
        assert_eq!(g.heuristic(BlockPos::new(20, 64, 0)), 0.);
        let (to, _, _) = flight_goal(BlockPos::new(3, 64, 0), &Target::RunAway(from, 10.), None);
        assert!(g.success(to), "{to:?}");
    }

    #[test]
    fn nav_surface_goal() {
        use azalea::world::{Chunk, PartialChunkStorage};
        // A stone roof at y = 70 over x 0..=3, open sky beside it.
        let mut partial = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        partial.set(&ChunkPos::new(0, 0), Some(Chunk::default()), &mut chunks);
        for x in 0..=3 {
            chunks.set_block_state(BlockPos::new(x, 70, 0), azalea::registry::builtin::BlockKind::Stone.into());
        }
        let g = NavGoal::new(Target::Surface, Some(chunks), vec![], BlockPos::new(1, 64, 0));
        assert!(!g.success(BlockPos::new(1, 64, 0)), "under the roof");
        assert!(g.success(BlockPos::new(1, 71, 0)), "on the roof");
        assert!(g.success(BlockPos::new(5, 64, 0)), "beside it");
        assert!(!g.success(BlockPos::new(40, 64, 0)), "unloaded chunk");
        assert!(g.heuristic(BlockPos::new(1, 64, 0)) > 0.);
        assert_eq!(g.heuristic(BlockPos::new(5, 64, 0)), 0.);
        let (to, _, _) = flight_goal(BlockPos::new(1, 64, 0), &Target::Surface, Some(70));
        assert_eq!(to, BlockPos::new(1, 71, 0));
    }

    #[test]
    fn nav_forward_goal() {
        // Yaw 0 faces south (+z), 90 west (-x), as in Minecraft.
        assert_eq!(forward_column(Vec3::new(0.5, 64., 0.5), 0., 10), (0, 10));
        assert_eq!(forward_column(Vec3::new(0.5, 64., 0.5), 90., 10), (-10, 0));
        assert_eq!(forward_column(Vec3::new(0.5, 64., 0.5), 180., 4), (0, -4));
    }

    #[test]
    fn nav_composite_goal() {
        let blocks = vec![BlockPos::new(10, 12, 0), BlockPos::new(-3, 40, 2)];
        let g = NavGoal::new(Target::Composite(blocks.clone()), None, vec![], BlockPos::default());
        assert!(g.success(BlockPos::new(10, 12, 0)), "feet in one");
        assert!(g.success(BlockPos::new(-3, 39, 2)), "head in the other");
        assert!(!g.success(BlockPos::new(10, 14, 0)));
        assert_eq!(g.heuristic(BlockPos::new(10, 12, 0)), 0.);
        let (to, _, _) = flight_goal(BlockPos::new(0, 40, 0), &Target::Composite(blocks), None);
        assert_eq!(to, BlockPos::new(-3, 40, 2));
    }

    #[test]
    fn nav_metrics_line_counts() {
        assert_eq!(average(10, 0), 0.);
        assert_eq!(average(10, 4), 2.5);
        record_flight_plan(2.5, false);
        record_correction(true);
        let line = metrics_line();
        assert!(line.starts_with("nav: "), "{line}");
        assert!(line.contains("without a route") && line.contains("corrections"), "{line}");
    }
}
