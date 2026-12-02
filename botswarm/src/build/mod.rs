//! The builder: makes the world match a schematic (or an empty box, for `clear`).
//!
//! Every bot on the job repeatedly picks the most useful task near it:
//! 1. dig out blocks that don't belong (or came out facing the wrong way), top down, so
//!    nothing falls on anyone;
//! 2. place missing blocks bottom up, each after whatever it rests on or hangs from (torches
//!    after their wall, sand after the block under it, redstone after the pistons it could
//!    fire, the second chest of a double chest after the first);
//! 3. flip trapdoors, repeaters, comparators and levers into the right setting;
//! 4. pour planned water and lava sources (and waterlog blocks) with buckets, if the bot has
//!    them.
//!
//! A block next to water or lava is only dug out once nothing floods in: the planned block
//! holding the liquid back goes in first, liquid outside the plan gets a plug of throwaway
//! blocks (when the spot is to stay empty), or the planned block goes straight back in.
//! Sand and gravel the plan leaves floating would just fall, so they're skipped.
//!
//! The whole plan is scanned at most about once a second into a shared candidate list;
//! each bot then takes the best candidate it can do. Among equally urgent tasks it takes the
//! nearest one within reach, so it doesn't move at all; with nothing in reach, it heads for
//! the spot with the most work around it. Once there, it places every other solid block of
//! the same layers within reach before moving on (several per tick).
//!
//! Taken tasks are *leased*: if a bot doesn't finish one in time (it died, disconnected, got
//! distracted by a mob), the task goes back to the pool. Blocks that keep failing are retried
//! a few times and then given up on, with the reasons kept for `buildinfo`.
//!
//! In survival, blocks with nothing to place against get a temporary column of scaffolding,
//! dug out again at the end (it's recorded in jobs.scaffold, so a build resumed after a
//! restart still takes it down), and missing materials come from supply chests (one trip
//! fetches everything still short; when the inventory fills up, whatever the rest of the
//! build doesn't need goes into them first). In creative, materials appear on demand, the
//! bots fly, and floating blocks are placed against thin air, so there's no scaffolding.
//!
//! Baritone's builder settings apply on top (see [`options`]): ignored blocks, substitutes,
//! never breaking existing blocks, ignoring direction, building in bands of layers, map art,
//! and repeating the finished plan at an offset.
//!
//! - [`classify`]: block categories
//! - [`order`]: what each block needs, and what has to be in place before it
//! - [`options`]: the Baritone builder settings
//! - [`progress`]: speed, time left, the layer in progress
//! - [`preview`]: `build preview`: what a schematic takes, before building it
//! - [`worker`]: what one bot does with its tasks

mod classify;
mod options;
mod order;
mod preview;
mod progress;
mod worker;

use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU32, Ordering::Relaxed},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    physics::collision::BlockWithShape,
    registry::builtin::{BlockKind, ItemKind},
    world::World,
};
use classify::{THROWAWAY, clearable, is_air, is_scaffold, item_for, replaceable, scaffold_column, scaffold_state};
use options::Rules;
use order::{Need, falls, flood_sources, free_below, is_fluid, is_piston, near_piston, powers, waits_for};
use parking_lot::Mutex;
use progress::{Rate, combined, current_layer, short_duration, time_left};
pub use preview::preview;
pub use worker::{hold, run};

use crate::{config, jobs, place};

/// How long a scan of the plan is reused before scanning again.
const SCAN_EVERY: Duration = Duration::from_millis(750);
/// A lone bot drops finished tasks from the list itself, so it can rescan far less often.
const SCAN_EVERY_SOLO: Duration = Duration::from_secs(3);
/// How far from its eyes a bot works on blocks without moving: a little under placing reach,
/// so the click on the block's far face is still in reach.
const WORK_REACH: f64 = place::REACH - 0.3;
/// Most blocks placed in one go from one spot (more would keep a lease-holder away too long).
const BATCH_LIMIT: usize = 48;
/// How many unloaded plan blocks a scan remembers, to send a bot toward the nearest.
const UNLOADED_SAMPLE: usize = 256;
/// A bot that asked for work this recently counts as working on the build.
const WORKER_TIMEOUT: Duration = Duration::from_secs(30);
/// How often each build logs its speed.
const RATE_LOG_EVERY: Duration = Duration::from_secs(60);

pub struct Build {
    pub name: String,
    /// The canonical command that started it (also its key in jobs.txt).
    pub key: String,
    /// The plan as given; copies made by `build_repeat` are this shifted by [`Build::shift`].
    plan: Vec<(BlockPos, BlockState)>,
    /// Plan index per position.
    index: HashMap<BlockPos, usize>,
    /// Plan blocks per layer (y).
    layers: HashMap<i32, usize>,
    /// The plan's lowest and highest layer, for building in bands of layers.
    min_y: i32,
    max_y: i32,
    rules: Rules,
    /// Which copy of a repeated build is in progress (0: the plan itself).
    round: AtomicU32,
    inner: Mutex<Inner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Plan(usize),
    Scaffold(BlockPos),
    /// A throwaway block keeping liquid outside the plan out of a spot being dug. It stays.
    Plug(BlockPos),
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// Dig out; with liquid next to it, put `refill` (the planned block and its item) straight
    /// back in.
    Mine { refill: Option<(BlockState, ItemKind)> },
    Place { target: BlockState, item: ItemKind, supported: bool },
    Toggle,
    Pour { bucket: ItemKind, into: bool },
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    key: Key,
    pos: BlockPos,
    kind: Kind,
    /// Priority class (dig, place, toggle) and order within it (layer).
    class: u8,
    order: i64,
}

#[derive(Debug)]
enum Task {
    Mine(Key, BlockPos, Option<(BlockState, ItemKind)>),
    Place(Key, BlockPos, BlockState, ItemKind),
    Toggle(Key, BlockPos),
    /// Empty a bucket there (into the block itself, if `into`).
    Pour(Key, BlockPos, ItemKind, bool),
    /// Go toward a part of the build that isn't loaded yet.
    Travel(BlockPos),
    /// Get materials from supply chests.
    Restock(HashMap<ItemKind, u32>),
    /// Nothing for this bot right now (others are on the last tasks, or materials are missing).
    Wait,
    Done,
}

/// What a finished task did, for the speed figures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    /// Placed or adjusted a block.
    Placed,
    Mined,
}

/// The layer in progress: its height, blocks still needing work, and blocks in the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layer {
    y: i32,
    left: usize,
    total: usize,
}

/// The counts behind progress reports.
#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    done: usize,
    to_dig: usize,
    to_place: usize,
    to_toggle: usize,
    /// Water and lava sources to pour, and blocks to waterlog.
    to_pour: usize,
    floating: usize,
    /// Blocks waiting for another one first (what they rest on, a piston, liquid held back).
    waiting: usize,
    /// Sand, gravel and the like with nothing under them in the plan: they'd only fall.
    would_fall: usize,
    unloaded: usize,
    layer: Option<Layer>,
}

impl Stats {
    /// Blocks still needing a bot (not counting parts that aren't loaded).
    fn left(&self) -> usize {
        self.to_dig + self.to_place + self.to_toggle + self.to_pour
    }
}

struct Scan {
    at: Instant,
    candidates: Vec<Candidate>,
    /// Items the remaining placements need, in total.
    needed: HashMap<ItemKind, u32>,
    /// Floating blocks with nothing to place against (survival needs scaffolding for these).
    unsupported: Vec<BlockPos>,
    /// Some of the plan blocks that aren't loaded.
    unloaded: Vec<BlockPos>,
}

struct Inner {
    /// Plan indices not yet confirmed done.
    remaining: Vec<usize>,
    /// Whether `remaining` came from a scan of the whole plan after it once ran dry.
    verified: bool,
    /// Task → bot working on it, and since when.
    leases: HashMap<Key, (String, Instant)>,
    /// Task → failed attempts, when it may be tried again, and the last reason.
    failures: HashMap<Key, (u32, Instant, &'static str)>,
    /// How often each failure reason came up.
    reasons: HashMap<&'static str, u32>,
    /// Tasks whose last click got no answer in time (lag or refusal; a second time counts).
    unanswered: HashSet<Key>,
    /// Scaffolding the bots put up; dug out at the end.
    scaffold: HashSet<BlockPos>,
    /// Scaffold blocks still to be placed.
    scaffold_todo: Vec<BlockPos>,
    scan: Option<Scan>,
    stats: Stats,
    placed: Rate,
    mined: Rate,
    /// Bots that asked for work, and when they last did.
    workers: HashMap<String, Instant>,
    last_rate_log: Instant,
    finished: bool,
    last_reported_pct: u32,
    last_missing_report: Option<Instant>,
    /// Something got done while blocks were waiting on others: rescan soon to free them.
    rescan_soon: bool,
    /// Liquid tasks no bot could do at the last look, for want of a bucket.
    no_bucket: usize,
    /// `sel replace`: plan indices whose spot held a block being replaced when first seen.
    claimed: HashSet<usize>,
}

impl Build {
    /// A build of `plan`, with the `[build]` settings as they are now. Scaffolding a previous
    /// run of the same build left up (recorded under `key`) is picked up again, so it still
    /// comes down at the end.
    pub fn new(name: String, key: String, plan: Vec<(BlockPos, BlockState)>) -> Self {
        Build::with_rules(name, key, plan, Rules::from_config(&config::get().build))
    }

    /// A build of a schematic file's plan: like [`Build::new`], with map art mode applied.
    pub fn from_schematic(name: String, key: String, plan: Vec<(BlockPos, BlockState)>) -> Self {
        let plan = if config::get().build.map_art_mode { options::map_art(plan) } else { plan };
        Build::new(name, key, plan)
    }

    /// `sel replace`: `plan` only applies where the world holds one of `from` when the spot
    /// is first seen. Each block is put back right after it's dug, so an interruption leaves
    /// at most a hole or two.
    pub fn replacing(name: String, key: String, plan: Vec<(BlockPos, BlockState)>, from: HashSet<BlockKind>) -> Self {
        let mut rules = Rules::from_config(&config::get().build);
        rules.replace = Some(from);
        Build::with_rules(name, key, plan, rules)
    }

    fn with_rules(name: String, key: String, plan: Vec<(BlockPos, BlockState)>, rules: Rules) -> Self {
        let remaining = (0..plan.len()).collect();
        let mut layers: HashMap<i32, usize> = HashMap::new();
        for (pos, _) in &plan {
            *layers.entry(pos.y).or_default() += 1;
        }
        let min_y = layers.keys().copied().min().unwrap_or(0);
        let max_y = layers.keys().copied().max().unwrap_or(0);
        let scaffold: HashSet<BlockPos> = jobs::scaffold(&key).into_iter().collect();
        if !scaffold.is_empty() {
            tracing::info!(build = %name, blocks = scaffold.len(), "picking up scaffolding from before");
        }
        let index = plan.iter().enumerate().map(|(i, (pos, _))| (*pos, i)).collect();
        Build {
            name,
            key,
            plan,
            index,
            layers,
            min_y,
            max_y,
            rules,
            round: AtomicU32::new(0),
            inner: Mutex::new(Inner {
                remaining,
                verified: false,
                leases: HashMap::new(),
                failures: HashMap::new(),
                reasons: HashMap::new(),
                unanswered: HashSet::new(),
                scaffold,
                scaffold_todo: Vec::new(),
                scan: None,
                stats: Stats::default(),
                placed: Rate::default(),
                mined: Rate::default(),
                workers: HashMap::new(),
                last_rate_log: Instant::now(),
                finished: false,
                last_reported_pct: 0,
                last_missing_report: None,
                rescan_soon: false,
                no_bucket: 0,
                claimed: HashSet::new(),
            }),
        }
    }

    /// `clear`: everything in the box should be air.
    pub fn clear_box(key: String, a: BlockPos, b: BlockPos) -> Self {
        let mut plan = Vec::new();
        for x in a.x.min(b.x)..=a.x.max(b.x) {
            for y in a.y.min(b.y)..=a.y.max(b.y) {
                for z in a.z.min(b.z)..=a.z.max(b.z) {
                    plan.push((BlockPos::new(x, y, z), BlockState::AIR));
                }
            }
        }
        Build::new("clear".into(), key, plan)
    }

    /// How far the copy in progress sits from the plan (`build_repeat`).
    fn shift(&self) -> BlockPos {
        self.rules.repeat.shift(self.round.load(Relaxed))
    }

    /// Plan entry `i` of the copy in progress.
    fn at(&self, i: usize) -> (BlockPos, BlockState) {
        let (pos, state) = self.plan[i];
        (pos + self.shift(), state)
    }

    /// The plan index for a world position in the copy in progress.
    fn index_of(&self, pos: BlockPos) -> Option<usize> {
        self.index.get(&(pos - self.shift())).copied()
    }

    /// " (copy 3)" while a repeated build is past its first copy.
    fn copy_label(&self) -> String {
        match self.round.load(Relaxed) {
            0 => String::new(),
            n => format!(" (copy {})", n + 1),
        }
    }

    /// The copy in progress is done: start on the next one, if `build_repeat` asks for one.
    fn next_copy(&self, inner: &mut Inner) -> bool {
        let round = self.round.load(Relaxed);
        if !self.rules.repeat.another_after(round) {
            return false;
        }
        self.round.store(round + 1, Relaxed);
        inner.remaining = (0..self.plan.len()).collect();
        inner.verified = false;
        inner.leases.clear();
        inner.failures.clear();
        inner.unanswered.clear();
        inner.claimed.clear();
        inner.scan = None;
        inner.stats = Stats::default();
        inner.last_reported_pct = 0;
        tracing::info!(build = %self.name, copy = round + 2, shift = ?self.shift(), "repeating the build");
        true
    }

    pub fn total(&self) -> usize {
        self.plan.len()
    }

    pub fn finished(&self) -> bool {
        self.inner.lock().finished
    }

    fn progress(&self) -> String {
        let inner = self.inner.lock();
        format!("{}/{}", inner.stats.done.min(self.plan.len()), self.plan.len())
    }

    /// Rough time to finish, from the speed over the last few minutes and the work left.
    /// `None` until there's a speed to go on.
    pub fn eta(&self) -> Option<Duration> {
        let inner = self.inner.lock();
        let now = Instant::now();
        let speed = combined(inner.placed.per_minute(now), inner.mined.per_minute(now))?;
        time_left(inner.stats.left(), speed)
    }

    /// The speed and time left, for status lines and the mod's overlay.
    pub fn rate(&self) -> Option<crate::state::Rate> {
        let inner = self.inner.lock();
        let now = Instant::now();
        let per_min = combined(inner.placed.per_minute(now), inner.mined.per_minute(now))?;
        Some(crate::state::Rate { per_min, eta: time_left(inner.stats.left(), per_min) })
    }

    /// Items the rest of the build still uses: what's left to place, and buckets for liquids.
    /// `None` before the first scan.
    fn needed_items(&self) -> Option<HashSet<ItemKind>> {
        let inner = self.inner.lock();
        let scan = inner.scan.as_ref()?;
        let mut items: HashSet<ItemKind> = scan.needed.keys().copied().collect();
        items.extend([ItemKind::WaterBucket, ItemKind::LavaBucket, ItemKind::Bucket]);
        Some(items)
    }

    /// For `status`: "building house 1234/5000 (24%) ~12m left".
    fn activity(&self) -> String {
        let eta = self.eta().map(|d| format!(" ~{} left", short_duration(d))).unwrap_or_default();
        format!("building {}{} {} ({}%){eta}", self.name, self.copy_label(), self.progress(), self.percent())
    }

    fn release(&self, key: Key) {
        self.inner.lock().leases.remove(&key);
    }

    /// Tasks succeeded: drop them from the shared list right away, so nobody (including this
    /// bot) picks them again before the next scan notices.
    fn complete(&self, done: &[(Key, Work)]) {
        if done.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut inner = self.inner.lock();
        let (mut placed, mut mined) = (0, 0);
        for (key, work) in done {
            inner.leases.remove(key);
            inner.unanswered.remove(key);
            match work {
                Work::Placed => placed += 1,
                Work::Mined => mined += 1,
            }
        }
        inner.placed.record(now, placed);
        inner.mined.record(now, mined);
        if let Some(scan) = inner.scan.as_mut() {
            if let [(key, _)] = done {
                scan.candidates.retain(|c| c.key != *key);
            } else {
                let keys: HashSet<Key> = done.iter().map(|(k, _)| *k).collect();
                scan.candidates.retain(|c| !keys.contains(&c.key));
            }
        }
        if inner.stats.waiting > 0 {
            inner.rescan_soon = true;
        }
    }

    /// Whether the block for this task is already right in the world (waterlogging included).
    fn matches_now(&self, key: Key, world: &World) -> bool {
        match key {
            Key::Plan(i) => {
                let (pos, target) = self.at(i);
                world.get_block_state(pos).is_some_and(|s| self.rules.need(s, target) == Need::Done)
            }
            Key::Scaffold(_) | Key::Plug(_) => true,
        }
    }

    /// A task failed: try again after `cooldown`, up to `max_failures` times.
    fn failed(&self, bot: &str, key: Key, pos: BlockPos, reason: &'static str, cooldown: Duration) {
        let max = config::get().build.max_failures;
        let mut inner = self.inner.lock();
        let entry = inner.failures.entry(key).or_insert((0, Instant::now(), reason));
        entry.0 += 1;
        entry.1 = Instant::now() + cooldown;
        entry.2 = reason;
        let attempts = entry.0;
        *inner.reasons.entry(reason).or_default() += 1;
        drop(inner);
        if attempts >= max {
            tracing::warn!(build = %self.name, %bot, x = pos.x, y = pos.y, z = pos.z, reason, "giving up on this block");
        } else {
            tracing::debug!(build = %self.name, %bot, x = pos.x, y = pos.y, z = pos.z, reason, attempts, "task failed");
        }
    }

    /// A click got no answer in time. The first time that's not held against the block: it
    /// rests a few seconds, and if the server's update was just late, the next scan finds it
    /// done. If it happens again, it's a failure like any other.
    fn unanswered(&self, bot: &str, key: Key, pos: BlockPos) {
        let first = self.inner.lock().unanswered.insert(key);
        if first {
            let mut inner = self.inner.lock();
            let until = Instant::now() + Duration::from_secs(3);
            inner.failures.entry(key).or_insert((0, until, "waiting for the server")).1 = until;
        } else {
            self.failed(bot, key, pos, place::Outcome::Failed.reason(), Duration::from_secs(15));
        }
    }

    /// Scan the plan: drop finished blocks and list everything workable. Blocks that have to
    /// wait for another one aren't listed until that one is in.
    fn scan(&self, inner: &mut Inner, world: &World) {
        let mut done = HashSet::new();
        let mut candidates = Vec::new();
        let mut needed: HashMap<ItemKind, u32> = HashMap::new();
        let mut unsupported = Vec::new();
        let mut unloaded = Vec::new();
        let mut stats = Stats::default();
        inner.rescan_soon = false;
        let shift = self.shift();
        let replacing = self.rules.replace.is_some();
        // Blocks still needing work per layer, for the layer-in-progress report.
        let (mut dig_layers, mut place_layers): (HashMap<i32, usize>, HashMap<i32, usize>) = Default::default();
        // Plan index, what it needs, and the block to end up there (after substitutes).
        let mut work: Vec<(usize, Need, BlockState)> = Vec::new();
        for &i in &inner.remaining {
            let (pos, target) = self.at(i);
            let Some(current) = world.get_block_state(pos) else {
                stats.unloaded += 1;
                if unloaded.len() < UNLOADED_SAMPLE {
                    unloaded.push(pos);
                }
                continue;
            };
            // Scaffolding stays until nothing needs it.
            if is_air(target) && inner.scaffold.contains(&pos) {
                continue;
            }
            // `sel replace` decides each spot the first time it's seen: once dug, it no
            // longer holds the block being replaced.
            if replacing && !inner.claimed.contains(&i) {
                if !self.rules.replaces(current) {
                    done.insert(i);
                    continue;
                }
                inner.claimed.insert(i);
            }
            match self.rules.need(current, target) {
                Need::Done => {
                    done.insert(i);
                }
                n => work.push((i, n, self.rules.resolve(current, target))),
            }
        }
        // Blocks still to be placed: others may have to wait for them.
        let will_place = |n: Need, target: BlockState| n == Need::Place || (n == Need::Dig && !is_air(target) && item_for(target).is_some());
        let pending: HashSet<BlockPos> = work.iter().filter(|&&(_, n, t)| will_place(n, t)).map(|&(i, ..)| self.at(i).0).collect();
        let pistons: HashSet<BlockPos> =
            work.iter().filter(|&&(_, n, t)| will_place(n, t) && is_piston(t)).map(|&(i, ..)| self.at(i).0).collect();
        let plan_at = |p: BlockPos| self.index_of(p).map(|j| self.plan[j].1);
        let mut plugs: HashSet<BlockPos> = HashSet::new();
        for (i, n, target) in work {
            let pos = self.at(i).0;
            let key = Key::Plan(i);
            match n {
                Need::Done => {}
                Need::Toggle => {
                    stats.to_toggle += 1;
                    *place_layers.entry(pos.y).or_default() += 1;
                    candidates.push(Candidate { key, pos, kind: Kind::Toggle, class: 2, order: 0 });
                }
                Need::Pour { bucket, into } => {
                    // Last of all, bottom up, so nothing placed later has to go in under water.
                    stats.to_pour += 1;
                    candidates.push(Candidate { key, pos, kind: Kind::Pour { bucket, into }, class: 3, order: pos.y as i64 });
                }
                Need::Dig => {
                    stats.to_dig += 1;
                    *dig_layers.entry(pos.y).or_default() += 1;
                    // The planned block goes in once this is out: its item is needed too.
                    if !is_air(target)
                        && let Some(item) = item_for(target)
                    {
                        *needed.entry(item).or_default() += 1;
                    }
                    // Liquid next to it would flood in: wait for the planned block holding it
                    // back, plug it if it's outside the plan and this spot stays empty, or put
                    // the planned block straight back in. Replacing puts it straight back in
                    // anyway, so the spot is never left without the block it's replacing.
                    let (mut blocked, mut refill) = (false, None);
                    if replacing && !is_air(target) {
                        refill = item_for(target).map(|item| (target, item));
                    }
                    for side in flood_sources(pos) {
                        if !world.get_block_state(side).is_some_and(is_fluid) {
                            continue;
                        }
                        match plan_at(side) {
                            Some(t) if !is_fluid(t) && pending.contains(&side) => blocked = true,
                            Some(_) => {}
                            None if is_air(target) => {
                                plugs.insert(side);
                                blocked = true;
                            }
                            None => refill = item_for(target).map(|item| (target, item)),
                        }
                    }
                    if blocked {
                        stats.waiting += 1;
                        continue;
                    }
                    candidates.push(Candidate { key, pos, kind: Kind::Mine { refill }, class: 0, order: -(pos.y as i64) });
                }
                Need::Place => {
                    let Some(item) = item_for(target) else { continue };
                    let below = pos.down(1);
                    if falls(target)
                        && plan_at(below).is_none_or(|t| is_air(t) || is_fluid(t))
                        && world.get_block_state(below).is_some_and(free_below)
                    {
                        stats.would_fall += 1;
                        continue;
                    }
                    stats.to_place += 1;
                    *place_layers.entry(pos.y).or_default() += 1;
                    *needed.entry(item).or_default() += 1;
                    let waits = waits_for(pos, target, plan_at).iter().any(|p| pending.contains(p))
                        || (powers(target) && near_piston(pos, &pistons));
                    if waits {
                        stats.waiting += 1;
                        continue;
                    }
                    let supported = place::has_support(world, pos);
                    if !supported {
                        stats.floating += 1;
                        unsupported.push(pos);
                    }
                    // Lowest layer first; within a layer, blocks that hang on others last.
                    let hangs = target.is_collision_shape_empty() as i64;
                    candidates.push(Candidate { key, pos, kind: Kind::Place { target, item, supported }, class: 1, order: pos.y as i64 * 2 + hangs });
                }
            }
        }
        // Plugs go in with the digging (and stay).
        for pos in plugs {
            let item = THROWAWAY[0];
            candidates.push(Candidate {
                key: Key::Plug(pos),
                pos,
                kind: Kind::Place { target: scaffold_state(item), item, supported: place::has_support(world, pos) },
                class: 0,
                order: -(pos.y as i64),
            });
        }
        // Building in layers: only the bands up to the first one with anything doable now
        // (earlier bands stay in, in case something there needs redoing).
        if let Some(layers) = self.rules.layers {
            let max_failures = config::get().build.max_failures;
            let given_up = |c: &Candidate| inner.failures.get(&c.key).is_some_and(|(n, ..)| *n >= max_failures);
            let band = |y: i32| options::band(y, self.min_y + shift.y, self.max_y + shift.y, layers);
            if let Some(current) = candidates.iter().filter(|c| !given_up(c)).map(|c| band(c.pos.y)).min() {
                // Plugs hold liquid back from a dig in the band, wherever they sit.
                candidates.retain(|c| matches!(c.key, Key::Plug(_)) || band(c.pos.y) <= current);
                unsupported.retain(|p| band(p.y) <= current);
            }
        }
        inner.remaining.retain(|i| !done.contains(i));
        stats.done = self.plan.len() - inner.remaining.len();
        stats.layer = current_layer(&dig_layers, &place_layers)
            .map(|(y, left)| Layer { y, left, total: self.layers.get(&(y - shift.y)).copied().unwrap_or(left) });

        // Scaffolding still to put up.
        inner.scaffold_todo.retain(|p| world.get_block_state(*p).is_some_and(replaceable));
        for &pos in &inner.scaffold_todo {
            let item = THROWAWAY[0];
            candidates.push(Candidate {
                key: Key::Scaffold(pos),
                pos,
                kind: Kind::Place { target: scaffold_state(item), item, supported: place::has_support(world, pos) },
                class: 1,
                order: pos.y as i64 * 2,
            });
        }
        inner.stats = stats;
        inner.scan = Some(Scan { at: Instant::now(), candidates, needed, unsupported, unloaded });
    }

    /// Pick this bot's next task and lease it.
    ///
    /// `solo` is the fast path for a lone bot: no leases (nobody else can take a task), no
    /// spacing checks, fewer scans (finished tasks are dropped from the list as they're done),
    /// and layers taken two at a time so the bot works through what's near it instead of
    /// crossing the whole build for each block of the lowest layer.
    #[allow(clippy::too_many_arguments)]
    fn next(&self, world: &World, me: Vec3, bot: &str, others: &[Vec3], inventory: &HashMap<ItemKind, u32>, creative: bool, solo: bool) -> Task {
        let max_failures = config::get().build.max_failures;
        let mut inner = self.inner.lock();
        let now = Instant::now();
        match inner.workers.get_mut(bot) {
            Some(seen) => *seen = now,
            None => {
                inner.workers.insert(bot.to_string(), now);
            }
        }
        if !solo {
            let lease = Duration::from_secs(config::get().build.claim_lease_secs);
            inner.leases.retain(|_, (_, since)| since.elapsed() < lease);
        }
        let scan_every = if solo { SCAN_EVERY_SOLO } else { SCAN_EVERY };
        let rescan = |s: &Scan| s.at.elapsed() >= scan_every || s.candidates.is_empty() || (inner.rescan_soon && s.at.elapsed() >= SCAN_EVERY);
        if inner.scan.as_ref().is_none_or(rescan) {
            self.scan(&mut inner, world);
        }
        let throwaway = THROWAWAY.iter().copied().find(|k| inventory.contains_key(k));
        let airplace = creative || config::get().creative.airplace_in_survival;
        let eye = me.up(1.62);

        let inner_ref = &*inner;
        let can_take = |c: &Candidate| usable(inner_ref, c, now, max_failures, others, solo);
        let has = |item: ItemKind| creative || inventory.contains_key(&item);
        let task_for = |c: &Candidate| -> Option<Task> {
            Some(match c.kind {
                Kind::Mine { refill } => Task::Mine(c.key, c.pos, refill.and_then(|(target, item)| self.placeable(c.key, target, item, has))),
                Kind::Toggle => Task::Toggle(c.key, c.pos),
                Kind::Pour { bucket, into } => {
                    if !has(bucket) {
                        return None;
                    }
                    Task::Pour(c.key, c.pos, bucket, into)
                }
                Kind::Place { target, item, supported } => {
                    // The cached flag goes stale as neighbours get placed; recheck the cheap way.
                    if !(supported || airplace || place::has_support(world, c.pos)) {
                        return None;
                    }
                    if matches!(c.key, Key::Scaffold(_) | Key::Plug(_)) {
                        // In creative any throwaway block can be conjured.
                        let item = if creative { throwaway.unwrap_or(item) } else { throwaway? };
                        Task::Place(c.key, c.pos, scaffold_state(item), item)
                    } else {
                        let (target, item) = self.placeable(c.key, target, item, has)?;
                        Task::Place(c.key, c.pos, target, item)
                    }
                }
            })
        };
        let scan = inner_ref.scan.as_ref().expect("scanned above");
        // The most urgent group of tasks: class (dig, place, toggle), then layer band.
        let mut rank: Option<(u8, i64)> = None;
        let mut group: Vec<(BlockPos, Task)> = Vec::new();
        for c in scan.candidates.iter().filter(|c| can_take(c)) {
            let r = (c.class, band(c.order, solo));
            if rank.is_some_and(|best| r > best) {
                continue;
            }
            let Some(task) = task_for(c) else { continue };
            if rank != Some(r) {
                rank = Some(r);
                group.clear();
            }
            group.push((c.pos, task));
        }
        if !group.is_empty() {
            let positions: Vec<BlockPos> = group.iter().map(|(p, _)| *p).collect();
            let (_, task) = group.swap_remove(choose(&positions, eye, WORK_REACH));
            if !solo && let Task::Mine(k, ..) | Task::Place(k, ..) | Task::Toggle(k, _) | Task::Pour(k, ..) = &task {
                inner.leases.insert(*k, (bot.to_string(), now));
            }
            return task;
        }

        // Nothing this bot can do. Decide why from fresh data, not a scan that may predate the
        // last few blocks.
        if scan.at.elapsed() >= SCAN_EVERY {
            inner.scan = None;
            drop(inner);
            return self.next(world, me, bot, others, inventory, creative, solo);
        }
        let shortfall: HashMap<ItemKind, u32> = if creative {
            HashMap::new()
        } else {
            let cap = config::get().build.restock_per_item;
            scan.needed
                .iter()
                .filter_map(|(item, need)| {
                    let short = need.saturating_sub(inventory.get(item).copied().unwrap_or(0));
                    (short > 0).then(|| (*item, short.min(cap)))
                })
                .collect()
        };
        let floating = !scan.unsupported.is_empty() && !creative;
        let plugs = !creative && scan.candidates.iter().any(|c| matches!(c.key, Key::Plug(_)));
        let lowest = scan.unsupported.iter().min_by_key(|p| p.y).copied();
        let unloaded = scan.unloaded.iter().min_by(|a, b| a.center().distance_to(me).total_cmp(&b.center().distance_to(me))).copied();
        let others_busy = !inner.leases.is_empty();
        // Blocks given up on, and liquids without a bucket, don't hold up the end of the build.
        let pourable = |c: &Candidate| match c.kind {
            Kind::Pour { bucket, .. } => creative || inventory.contains_key(&bucket),
            _ => true,
        };
        let given_up = |c: &Candidate| inner.failures.get(&c.key).is_some_and(|(n, ..)| *n >= max_failures);
        let work_left = scan.candidates.iter().any(|c| {
            !given_up(c) && pourable(c) && (!matches!(c.key, Key::Scaffold(_)) || inner.scaffold_todo.contains(&c.pos))
        });
        let no_bucket = scan.candidates.iter().filter(|c| !pourable(c)).count();
        inner.no_bucket = no_bucket;

        if (floating || plugs) && throwaway.is_none() {
            return Task::Restock(THROWAWAY.iter().take(2).map(|k| (*k, 64)).collect());
        }
        if floating && inner.scaffold_todo.is_empty() {
            // Prop up the lowest floating block with a column from the ground.
            let shift = self.shift();
            let planned: HashSet<BlockPos> = self.plan.iter().filter(|(_, s)| !is_air(*s)).map(|(p, _)| *p + shift).collect();
            if let Some(column) = lowest.and_then(|p| scaffold_column(world, p, &planned)) {
                for p in &column {
                    inner.scaffold.insert(*p);
                }
                inner.scaffold_todo = column;
                inner.scan = None;
                // Recorded before any of it goes up, so a crash can't leave it unrecorded.
                let record: Vec<BlockPos> = inner.scaffold.iter().copied().collect();
                drop(inner);
                jobs::save_scaffold(&self.key, &record);
                return Task::Wait;
            }
        }
        if !shortfall.is_empty() {
            return Task::Restock(shortfall);
        }
        if let Some(pos) = unloaded {
            return Task::Travel(pos);
        }
        if work_left || others_busy {
            return Task::Wait;
        }
        // Everything placed: take the scaffolding down.
        let (task, record) = self.next_scaffold(&mut inner, world, bot, now);
        let task = match task {
            Some(task) => task,
            // Check the whole plan once more before calling it done: blocks can fall, burn or
            // get broken.
            None if !inner.verified => {
                inner.verified = true;
                inner.remaining = (0..self.plan.len()).collect();
                inner.scan = None;
                Task::Wait
            }
            None if self.next_copy(&mut inner) => Task::Wait,
            None => {
                inner.finished = true;
                Task::Done
            }
        };
        drop(inner);
        if let Some(record) = record {
            jobs::save_scaffold(&self.key, &record);
        }
        task
    }

    /// The next scaffold block to dig out (or a wait while others do, or a trip to unloaded
    /// ones); `None` once it's all gone. Only blocks that still look like scaffolding are
    /// dug: if someone put something else there since, it stays. Also returns the updated
    /// record if blocks were found gone.
    fn next_scaffold(&self, inner: &mut Inner, world: &World, bot: &str, now: Instant) -> (Option<Task>, Option<Vec<BlockPos>>) {
        let mut found = None;
        let mut leased = false;
        let mut far = None;
        let mut gone = Vec::new();
        for &pos in &inner.scaffold {
            match world.get_block_state(pos) {
                Some(s) if clearable(s) && is_scaffold(s) => {
                    if inner.leases.contains_key(&Key::Scaffold(pos)) {
                        leased = true;
                    } else {
                        found = Some(pos);
                        break;
                    }
                }
                Some(_) => gone.push(pos),
                None => far = Some(pos),
            }
        }
        for pos in &gone {
            inner.scaffold.remove(pos);
        }
        let record = (!gone.is_empty()).then(|| inner.scaffold.iter().copied().collect());
        let task = match (found, far) {
            (Some(pos), _) => {
                let key = Key::Scaffold(pos);
                inner.leases.insert(key, (bot.to_string(), now));
                Some(Task::Mine(key, pos, None))
            }
            _ if leased => Some(Task::Wait),
            (None, Some(pos)) => Some(Task::Travel(pos)),
            (None, None) => None,
        };
        (task, record)
    }

    /// More placements for a bot about to place `first` from where it is: see
    /// [`batch_candidates`]. Each must be workable now (not failing, not leased, supported or
    /// placeable against air, and in survival, in the inventory). They're leased like any task.
    #[allow(clippy::too_many_arguments)]
    fn batch(
        &self,
        world: &World,
        me: Vec3,
        first: Key,
        bot: &str,
        others: &[Vec3],
        inventory: &HashMap<ItemKind, u32>,
        creative: bool,
        solo: bool,
    ) -> Vec<(Key, BlockPos, BlockState, ItemKind)> {
        let max_failures = config::get().build.max_failures;
        let airplace = creative || config::get().creative.airplace_in_survival;
        let now = Instant::now();
        let mut inner = self.inner.lock();
        let inner_ref = &*inner;
        let Some(scan) = inner_ref.scan.as_ref() else { return Vec::new() };
        let Some(lead) = scan.candidates.iter().find(|c| c.key == first) else { return Vec::new() };
        let mut stock = if creative { HashMap::new() } else { inventory.clone() };
        let in_stock = |stock: &HashMap<ItemKind, u32>, item: ItemKind| creative || stock.get(&item).is_some_and(|n| *n > 0);
        if let Kind::Place { target, item, .. } = lead.kind
            && let Some((_, item)) = self.placeable(lead.key, target, item, |it| in_stock(&stock, it))
            && let Some(n) = stock.get_mut(&item)
        {
            *n = n.saturating_sub(1);
        }
        let mut out = Vec::new();
        for i in batch_candidates(&scan.candidates, lead, me.up(1.62), me, solo) {
            if out.len() >= BATCH_LIMIT {
                break;
            }
            let c = &scan.candidates[i];
            let Kind::Place { target, item, supported } = c.kind else { continue };
            if !usable(inner_ref, c, now, max_failures, others, solo) || !(supported || airplace || place::has_support(world, c.pos)) {
                continue;
            }
            let Some((target, item)) = self.placeable(c.key, target, item, |it| in_stock(&stock, it)) else { continue };
            if let Some(n) = stock.get_mut(&item) {
                *n -= 1;
            }
            out.push((c.key, c.pos, target, item));
        }
        if !solo {
            for (key, ..) in &out {
                inner.leases.insert(*key, (bot.to_string(), now));
            }
        }
        out
    }

    /// The block and item to place for a task: the scanned choice if the bot has it, else the
    /// first `build_substitutes` alternative it has (Baritone takes the first one in the
    /// inventory). `None` if it has none of them.
    fn placeable(&self, key: Key, target: BlockState, item: ItemKind, has: impl Fn(ItemKind) -> bool) -> Option<(BlockState, ItemKind)> {
        if has(item) {
            return Some((target, item));
        }
        let Key::Plan(i) = key else { return None };
        self.rules.alternatives(self.plan[i].1).into_iter().find(|(_, it)| has(*it))
    }

    fn failures_given_up(&self) -> Vec<BlockPos> {
        let max = config::get().build.max_failures;
        let inner = self.inner.lock();
        inner.failures.iter().filter(|(_, (n, ..))| *n >= max).map(|(k, _)| self.key_pos(*k)).collect()
    }

    fn percent(&self) -> u32 {
        let inner = self.inner.lock();
        if self.plan.is_empty() { 100 } else { (inner.stats.done * 100 / self.plan.len()) as u32 }
    }

    /// Log the build's speed about once a minute while blocks are getting done.
    fn log_rates(&self) {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        if inner.last_rate_log.elapsed() < RATE_LOG_EVERY {
            return;
        }
        inner.last_rate_log = now;
        let (placed, mined) = (inner.placed.per_minute(now), inner.mined.per_minute(now));
        let Some(speed) = combined(placed, mined) else { return };
        let eta = time_left(inner.stats.left(), speed).map_or_else(|| "unknown".to_string(), short_duration);
        tracing::info!(
            build = %self.name,
            placed_per_min = %format!("{:.1}", placed.unwrap_or(0.)),
            mined_per_min = %format!("{:.1}", mined.unwrap_or(0.)),
            done = inner.stats.done,
            total = self.plan.len(),
            left = %eta,
            "build speed"
        );
    }

    /// `buildinfo`: progress, the layer in progress, speed and time left, what's missing, and
    /// why blocks failed.
    pub fn report(&self) -> Vec<String> {
        let now = Instant::now();
        let inner = self.inner.lock();
        let s = inner.stats;
        let bots = inner.workers.values().filter(|t| now.saturating_duration_since(**t) < WORKER_TIMEOUT).count();
        let mut lines = vec![format!(
            "{}{}: {}/{} done ({}%). To dig {}, to place {}{}{}{}{}{}. {} bot{} working.",
            self.name,
            self.copy_label(),
            s.done,
            self.plan.len(),
            if self.plan.is_empty() { 100 } else { s.done * 100 / self.plan.len() },
            s.to_dig,
            s.to_place,
            if s.floating > 0 { format!(" ({} floating)", s.floating) } else { String::new() },
            if s.to_toggle > 0 { format!(", to adjust {}", s.to_toggle) } else { String::new() },
            if s.to_pour > 0 { format!(", to pour {}", s.to_pour) } else { String::new() },
            if s.waiting > 0 { format!(", {} waiting on other blocks", s.waiting) } else { String::new() },
            if s.unloaded > 0 { format!(", {} not loaded yet", s.unloaded) } else { String::new() },
            bots,
            if bots == 1 { "" } else { "s" },
        )];
        if let Some(l) = s.layer {
            lines.push(format!("Layer y={}: {} of {} blocks left.", l.y, l.left, l.total));
        }
        if let Some(line) = skipped_line(s.would_fall, inner.no_bucket) {
            lines.push(line);
        }
        let (placed, mined) = (inner.placed.per_minute(now), inner.mined.per_minute(now));
        lines.push(match combined(placed, mined) {
            Some(speed) => format!(
                "Speed: {:.0} placed/min, {:.0} mined/min; {}.",
                placed.unwrap_or(0.),
                mined.unwrap_or(0.),
                match time_left(s.left(), speed) {
                    Some(d) if d.is_zero() => "almost done".to_string(),
                    Some(d) => format!("about {} left", short_duration(d)),
                    None => "no estimate yet".to_string(),
                }
            ),
            None => "Speed: not measured yet.".to_string(),
        });
        if let Some(scan) = &inner.scan
            && !scan.needed.is_empty()
        {
            let mut needed: Vec<(&ItemKind, &u32)> = scan.needed.iter().collect();
            needed.sort_by(|a, b| b.1.cmp(a.1));
            let list: Vec<String> = needed.iter().take(8).map(|(k, n)| format!("{n} {}", k.to_str().trim_start_matches("minecraft:"))).collect();
            lines.push(format!("Still to place: {}", list.join(", ")));
        }
        if !inner.reasons.is_empty() {
            let mut reasons: Vec<(&&str, &u32)> = inner.reasons.iter().collect();
            reasons.sort_by(|a, b| b.1.cmp(a.1));
            let list: Vec<String> = reasons.iter().map(|(r, n)| format!("{r} x{n}")).collect();
            let max = config::get().build.max_failures;
            let given_up: Vec<(&Key, &'static str)> = inner.failures.iter().filter(|(_, (n, ..))| *n >= max).map(|(k, (_, _, why))| (k, *why)).collect();
            let examples: Vec<String> = given_up
                .iter()
                .take(3)
                .map(|(k, why)| {
                    let p = self.key_pos(**k);
                    format!("{} {} {} ({why})", p.x, p.y, p.z)
                })
                .collect();
            lines.push(format!(
                "Failures: {}.{}",
                list.join(", "),
                if given_up.is_empty() {
                    String::new()
                } else {
                    format!(" Gave up on {} block{}, e.g. {}", given_up.len(), if given_up.len() == 1 { "" } else { "s" }, examples.join("; "))
                }
            ));
        }
        lines
    }

    fn key_pos(&self, key: Key) -> BlockPos {
        match key {
            Key::Plan(i) => self.at(i).0,
            Key::Scaffold(p) | Key::Plug(p) => p,
        }
    }
}

/// What the build leaves out, and why, for `buildinfo`.
fn skipped_line(would_fall: usize, no_bucket: usize) -> Option<String> {
    let mut parts = Vec::new();
    if would_fall > 0 {
        parts.push(format!("{would_fall} sand/gravel-like block{} with nothing under {} (would fall)", plural(would_fall), if would_fall == 1 { "it" } else { "them" }));
    }
    if no_bucket > 0 {
        parts.push(format!("{no_bucket} water/lava block{} (no bucket; give me water or lava buckets)", plural(no_bucket)));
    }
    (!parts.is_empty()).then(|| format!("Skipped: {}.", parts.join(", ")))
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Whether a bot may take this candidate now: not given up on or resting after a failure,
/// and (with several bots) not leased and not where another bot is.
fn usable(inner: &Inner, c: &Candidate, now: Instant, max_failures: u32, others: &[Vec3], solo: bool) -> bool {
    inner.failures.get(&c.key).is_none_or(|(n, until, _)| *n < max_failures && *until <= now)
        && (solo
            || (!inner.leases.contains_key(&c.key)
                // Keep out of other bots' space: don't place into them or dig from under them.
                && !others.iter().any(|o| {
                    let feet = BlockPos::from(*o);
                    feet == c.pos || feet.up(1) == c.pos || feet.down(1) == c.pos
                })))
}

/// Sort key within a task class. Several bots keep strict layers; a lone bot treats two
/// layers as one band, so it finishes what's near it instead of crossing the build per block.
fn band(order: i64, solo: bool) -> i64 {
    if solo { order.div_euclid(4) } else { order }
}

/// Of the tasks considered this many nearest are weighed for the work around them.
const CHOOSE_AMONG: usize = 64;
/// Blocks of extra travel one more block of work within reach of a task is worth...
const DENSITY_BONUS: f64 = 0.25;
/// ...counting at most this many (so a bot never goes more than 6 blocks out of its way).
const DENSITY_CAP: usize = 24;

/// Which of equally urgent tasks (positions) to do next, from a bot whose eyes are at `eye`:
/// the nearest one within `reach`, so the bot doesn't move at all; otherwise the one with the
/// most other tasks within reach of it, unless that's much further than the nearest. A bot
/// sent there stands among the work and batches it, instead of hopping along its edge.
fn choose(positions: &[BlockPos], eye: Vec3, reach: f64) -> usize {
    let dist = |i: usize| eye.distance_to(positions[i].center());
    let nearest = (0..positions.len()).min_by(|&a, &b| dist(a).total_cmp(&dist(b))).unwrap_or(0);
    if positions.len() <= 1 || dist(nearest) <= reach {
        return nearest;
    }
    let mut near: Vec<usize> = (0..positions.len()).collect();
    if near.len() > CHOOSE_AMONG {
        near.select_nth_unstable_by(CHOOSE_AMONG, |&a, &b| dist(a).total_cmp(&dist(b)));
        near.truncate(CHOOSE_AMONG);
    }
    // Only tasks near the ones weighed can count as their neighbours.
    let horizon = near.iter().map(|&i| dist(i)).fold(0., f64::max) + reach;
    let cell = |p: BlockPos| (p.x.div_euclid(5), p.y.div_euclid(5), p.z.div_euclid(5));
    let mut grid: HashMap<(i32, i32, i32), Vec<BlockPos>> = HashMap::new();
    for (i, &p) in positions.iter().enumerate() {
        if dist(i) <= horizon {
            grid.entry(cell(p)).or_default().push(p);
        }
    }
    let work_around = |p: BlockPos| {
        let (cx, cy, cz) = cell(p);
        let mut n = 0;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(bucket) = grid.get(&(cx + dx, cy + dy, cz + dz)) {
                        n += bucket.iter().filter(|q| q.center().distance_to(p.center()) <= reach).count();
                    }
                }
            }
        }
        n
    };
    near.into_iter()
        .map(|i| (i, dist(i) - DENSITY_BONUS * work_around(positions[i]).min(DENSITY_CAP) as f64))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(nearest, |(i, _)| i)
}

/// Candidates that can be placed alongside `first` from where the bot is without changing
/// anything the build order relies on: placements in the same band (nothing jumps ahead of a
/// lower layer), solid ones only (torches, buttons and the like wait until what they hang on
/// is in), not scaffolding, within reach of `eye`, and outside the bot's own space (`feet`).
/// Nearest first.
fn batch_candidates(candidates: &[Candidate], first: &Candidate, eye: Vec3, feet: Vec3, solo: bool) -> Vec<usize> {
    let first_band = band(first.order, solo);
    let mut picks: Vec<(f64, usize)> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c.key != first.key
                && matches!(c.key, Key::Plan(_))
                && matches!(c.kind, Kind::Place { .. })
                && c.class == first.class
                && band(c.order, solo) == first_band
                && c.order.rem_euclid(2) == 0
                && !place::overlaps_player(feet, c.pos)
        })
        .filter_map(|(i, c)| {
            let d = eye.distance_to(c.pos.center());
            (d <= WORK_REACH).then_some((d, i))
        })
        .collect();
    picks.sort_by(|a, b| a.0.total_cmp(&b.0));
    picks.into_iter().map(|(_, i)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;
    use azalea::{
        core::position::ChunkPos,
        world::{Chunk, PartialChunkStorage},
    };

    /// A loaded world (chunks -1..=1) with `blocks` set; keep the partial storage alive with it.
    fn world_with(blocks: &[(BlockPos, BlockState)]) -> (PartialChunkStorage, World) {
        let mut partial = PartialChunkStorage::default();
        let mut world = World::default();
        for x in -1..=1 {
            for z in -1..=1 {
                partial.set(&ChunkPos::new(x, z), Some(Chunk::default()), &mut world.chunks);
            }
        }
        for &(pos, s) in blocks {
            world.chunks.set_block_state(pos, s);
        }
        (partial, world)
    }

    fn listed(b: &Build) -> Vec<Key> {
        b.inner.lock().scan.as_ref().unwrap().candidates.iter().map(|c| c.key).collect()
    }

    #[test]
    fn scan_waits_for_supports_pistons_and_liquids() {
        let p = BlockPos::new;
        let stone = state("stone", &[]);
        let water = state("water", &[("level", "0")]);
        let mut blocks: Vec<(BlockPos, BlockState)> = (-4..16).flat_map(|x| (-4..8).map(move |z| (p(x, 63, z), stone))).collect();
        blocks.extend([(p(10, 64, 0), stone), (p(11, 64, 0), water)]);
        let (_partial, world) = world_with(&blocks);
        let plan = vec![
            (p(0, 64, 0), stone),
            (p(0, 65, 0), state("sand", &[])),
            (p(1, 64, 0), state("wall_torch", &[("facing", "east")])),
            (p(3, 66, 3), state("gravel", &[])),
            (p(5, 64, 0), state("piston", &[("facing", "up")])),
            (p(6, 64, 0), state("redstone_block", &[])),
            (p(8, 64, 0), water),
            (p(10, 64, 0), BlockState::AIR),
        ];
        let b = Build::new("t".into(), "scan test".into(), plan);
        b.scan(&mut b.inner.lock(), &world);
        let keys = listed(&b);
        for listed_now in [Key::Plan(0), Key::Plan(4), Key::Plan(6), Key::Plug(p(11, 64, 0))] {
            assert!(keys.contains(&listed_now), "{listed_now:?} in {keys:?}");
        }
        for waiting in [1, 2, 3, 5, 7] {
            assert!(!keys.contains(&Key::Plan(waiting)), "{waiting} in {keys:?}");
        }
        let stats = b.inner.lock().stats;
        assert_eq!((stats.would_fall, stats.waiting, stats.to_pour), (1, 4, 1));
        let pour = b.inner.lock().scan.as_ref().unwrap().candidates.iter().find(|c| c.key == Key::Plan(6)).map(|c| c.class);
        assert_eq!(pour, Some(3), "liquids go last");
        assert!(skipped_line(stats.would_fall, 0).unwrap().contains("1 sand/gravel-like block with nothing under it"));

        // The stone, the piston and the plug go in: everything waiting on them is free.
        world.chunks.set_block_state(p(0, 64, 0), stone);
        world.chunks.set_block_state(p(5, 64, 0), state("piston", &[("facing", "up")]));
        world.chunks.set_block_state(p(11, 64, 0), state("dirt", &[]));
        b.scan(&mut b.inner.lock(), &world);
        let keys = listed(&b);
        for listed_now in [Key::Plan(1), Key::Plan(2), Key::Plan(5), Key::Plan(7)] {
            assert!(keys.contains(&listed_now), "{listed_now:?} in {keys:?}");
        }
        assert!(!keys.iter().any(|k| matches!(k, Key::Plug(_))));
        assert_eq!(b.inner.lock().stats.waiting, 0);
    }

    #[test]
    fn digging_next_to_outside_water_puts_the_block_straight_back() {
        let p = BlockPos::new;
        let (stone, dirt) = (state("stone", &[]), state("dirt", &[]));
        let (_partial, world) = world_with(&[(p(0, 64, 0), dirt), (p(1, 64, 0), state("water", &[("level", "0")]))]);
        let b = Build::new("t".into(), "refill test".into(), vec![(p(0, 64, 0), stone)]);
        b.scan(&mut b.inner.lock(), &world);
        let inner = b.inner.lock();
        let c = inner.scan.as_ref().unwrap().candidates[0];
        assert!(matches!(c.kind, Kind::Mine { refill: Some((t, ItemKind::Stone)) } if t == stone), "{c:?}");
    }

    fn floor(y: i32) -> Vec<(BlockPos, BlockState)> {
        let stone = state("stone", &[]);
        (-8..8).flat_map(|x| (-8..8).map(move |z| (BlockPos::new(x, y, z), stone))).collect()
    }

    #[test]
    fn layers_hold_back_later_bands() {
        let p = BlockPos::new;
        let stone = state("stone", &[]);
        let (_partial, world) = world_with(&floor(63));
        let plan = vec![(p(0, 64, 0), stone), (p(0, 65, 0), stone), (p(1, 66, 0), stone)];
        let rules = Rules { layers: Some(options::Layers { top_down: false, height: 1 }), ..Rules::default() };
        let b = Build::with_rules("t".into(), "layers test".into(), plan.clone(), rules);
        b.scan(&mut b.inner.lock(), &world);
        assert_eq!(listed(&b), vec![Key::Plan(0)]);
        world.chunks.set_block_state(p(0, 64, 0), stone);
        b.scan(&mut b.inner.lock(), &world);
        assert_eq!(listed(&b), vec![Key::Plan(1)]);

        // Top down starts with the highest band.
        let rules = Rules { layers: Some(options::Layers { top_down: true, height: 2 }), ..Rules::default() };
        let b = Build::with_rules("t".into(), "layers test".into(), plan, rules);
        b.scan(&mut b.inner.lock(), &world);
        let mut keys = listed(&b);
        keys.sort_by_key(|k| format!("{k:?}"));
        assert_eq!(keys, vec![Key::Plan(1), Key::Plan(2)]);
    }

    #[test]
    fn repeat_builds_the_next_copy_at_the_offset() {
        let p = BlockPos::new;
        let stone = state("stone", &[]);
        let mut blocks = floor(63);
        blocks.push((p(0, 64, 0), stone));
        let (_partial, world) = world_with(&blocks);
        let rules = Rules { repeat: options::Repeat { step: p(0, 0, 2), count: 2 }, ..Rules::default() };
        let b = Build::with_rules("t".into(), "repeat test".into(), vec![(p(0, 64, 0), stone)], rules);
        let me = Vec3::new(0.5, 64., 3.5);
        let next = || b.next(&world, me, "bot", &[], &HashMap::new(), true, true);
        // The first copy already stands: a last check, then the second copy.
        assert!(matches!(next(), Task::Wait));
        assert!(matches!(next(), Task::Wait));
        assert!(matches!(next(), Task::Place(Key::Plan(0), pos, ..) if pos == p(0, 64, 2)), "second copy");
        assert!(b.report()[0].starts_with("t (copy 2)"));
        world.chunks.set_block_state(p(0, 64, 2), stone);
        b.complete(&[(Key::Plan(0), Work::Placed)]);
        let finish = || b.next(&world, me, "bot", &[], &HashMap::new(), true, true);
        let tasks: Vec<Task> = (0..4).map(|_| finish()).collect();
        assert!(tasks.iter().any(|t| matches!(t, Task::Done)), "only two copies: {tasks:?}");
    }

    #[test]
    fn substitutes_come_from_the_inventory() {
        let p = BlockPos::new;
        let (stone, andesite) = (state("stone", &[]), state("andesite", &[]));
        let (_partial, world) = world_with(&floor(63));
        let mut rules = Rules::default();
        rules.substitutes.insert(BlockKind::Stone, vec![BlockKind::Cobblestone, BlockKind::Andesite]);
        let b = Build::with_rules("t".into(), "substitute test".into(), vec![(p(0, 64, 0), stone)], rules);
        let inventory = HashMap::from([(ItemKind::Andesite, 10)]);
        let task = b.next(&world, Vec3::new(0.5, 64., 2.5), "bot", &[], &inventory, false, true);
        assert!(matches!(task, Task::Place(_, _, t, ItemKind::Andesite) if t == andesite), "{task:?}");
        world.chunks.set_block_state(p(0, 64, 0), andesite);
        assert!(b.matches_now(Key::Plan(0), &world));
    }

    #[test]
    fn replace_only_touches_what_held_the_old_block() {
        let p = BlockPos::new;
        let (glass, dirt) = (state("glass", &[]), state("dirt", &[]));
        let mut blocks = floor(63);
        blocks.extend([(p(0, 64, 0), dirt), (p(1, 64, 0), state("stone", &[]))]);
        let (_partial, world) = world_with(&blocks);
        let plan = vec![(p(0, 64, 0), glass), (p(1, 64, 0), glass), (p(2, 64, 0), glass)];
        let b = Build::replacing("replace".into(), "replace test".into(), plan, HashSet::from([BlockKind::Dirt]));
        b.scan(&mut b.inner.lock(), &world);
        {
            let inner = b.inner.lock();
            let candidates = &inner.scan.as_ref().unwrap().candidates;
            assert_eq!(candidates.len(), 1);
            assert!(matches!(candidates[0].kind, Kind::Mine { refill: Some((t, ItemKind::Glass)) } if t == glass), "dug and put straight back");
        }
        // Dug out: the spot is still remembered as one to fill.
        world.chunks.set_block_state(p(0, 64, 0), BlockState::AIR);
        b.scan(&mut b.inner.lock(), &world);
        assert_eq!(listed(&b), vec![Key::Plan(0)]);
    }

    #[test]
    fn skipped_blocks_are_explained() {
        assert_eq!(skipped_line(0, 0), None);
        assert_eq!(
            skipped_line(2, 1).unwrap(),
            "Skipped: 2 sand/gravel-like blocks with nothing under them (would fall), 1 water/lava block (no bucket; give me water or lava buckets)."
        );
    }

    fn placing(i: usize, pos: BlockPos, hangs: bool) -> Candidate {
        Candidate {
            key: Key::Plan(i),
            pos,
            kind: Kind::Place { target: BlockState::AIR, item: ItemKind::Stone, supported: true },
            class: 1,
            order: pos.y as i64 * 2 + hangs as i64,
        }
    }

    #[test]
    fn clear_box_covers_every_block() {
        let b = Build::clear_box("clear".into(), BlockPos::new(2, 0, 0), BlockPos::new(0, 1, 1));
        assert_eq!(b.total(), 3 * 2 * 2);
        assert!(b.plan.iter().all(|(_, s)| is_air(*s)));
        assert_eq!(b.layers.get(&1), Some(&6));
    }

    #[test]
    fn expired_leases_return_to_the_pool() {
        let b = Build::new("t".into(), "t".into(), vec![]);
        let key = Key::Plan(0);
        b.inner.lock().leases.insert(key, ("Bot1".into(), Instant::now() - Duration::from_secs(3600)));
        let lease = Duration::from_secs(config::get().build.claim_lease_secs);
        b.inner.lock().leases.retain(|_, (_, since)| since.elapsed() < lease);
        assert!(b.inner.lock().leases.is_empty());
    }

    #[test]
    fn a_lone_bot_takes_two_layers_at_a_time() {
        // Placement order is y*2 (+1 for hanging blocks).
        let o = |y: i64, hangs: i64| y * 2 + hangs;
        assert_eq!(band(o(64, 0), true), band(o(65, 1), true), "y 64 and 65 share a band");
        assert!(band(o(65, 1), true) < band(o(66, 0), true));
        assert!(band(o(64, 0), false) < band(o(65, 0), false), "several bots keep strict layers");
        // Digging goes top down (order -y): the same banding holds for negative orders.
        assert_eq!(band(-71, true), band(-72, true));
    }

    #[test]
    fn finished_tasks_leave_the_cached_list() {
        let b = Build::new("t".into(), "t".into(), vec![(BlockPos::new(0, 0, 0), BlockState::AIR)]);
        let c = Candidate { key: Key::Plan(0), pos: BlockPos::new(0, 0, 0), kind: Kind::Mine { refill: None }, class: 0, order: 0 };
        let d = Candidate { key: Key::Plan(1), pos: BlockPos::new(1, 0, 0), kind: Kind::Mine { refill: None }, class: 0, order: 0 };
        let e = Candidate { key: Key::Plan(2), pos: BlockPos::new(2, 0, 0), kind: Kind::Mine { refill: None }, class: 0, order: 0 };
        b.inner.lock().scan =
            Some(Scan { at: Instant::now(), candidates: vec![c, d, e], needed: HashMap::new(), unsupported: vec![], unloaded: vec![] });
        b.complete(&[(Key::Plan(0), Work::Mined)]);
        assert_eq!(b.inner.lock().scan.as_ref().unwrap().candidates.len(), 2);
        b.complete(&[(Key::Plan(1), Work::Mined), (Key::Plan(2), Work::Placed)]);
        assert!(b.inner.lock().scan.as_ref().unwrap().candidates.is_empty());
        let inner = b.inner.lock();
        assert_eq!(inner.mined.per_minute(Instant::now()), Some(8.), "two blocks over the 15 s minimum span");
        assert_eq!(inner.placed.per_minute(Instant::now()), None);
    }

    #[test]
    fn failures_are_counted_and_reported() {
        let b = Build::new("house".into(), "k".into(), vec![(BlockPos::new(1, 2, 3), BlockState::AIR)]);
        for _ in 0..config::get().build.max_failures {
            b.failed("Bot1", Key::Plan(0), BlockPos::new(1, 2, 3), "server refused", Duration::ZERO);
        }
        assert_eq!(b.failures_given_up(), vec![BlockPos::new(1, 2, 3)]);
        let report = b.report().join(" ");
        assert!(report.contains("server refused"), "{report}");
        assert!(report.contains("1 2 3"), "{report}");
        assert!(report.contains("Gave up on 1 block,"), "{report}");
    }

    #[test]
    fn a_late_answer_is_not_a_failure_the_first_time() {
        let b = Build::new("t".into(), "t".into(), vec![(BlockPos::new(0, 0, 0), BlockState::AIR)]);
        let key = Key::Plan(0);
        b.unanswered("Bot1", key, BlockPos::new(0, 0, 0));
        {
            let inner = b.inner.lock();
            let (n, until, _) = inner.failures[&key];
            assert_eq!(n, 0, "no failure counted");
            assert!(until > Instant::now(), "but it rests a moment");
            assert!(inner.reasons.is_empty());
        }
        b.unanswered("Bot1", key, BlockPos::new(0, 0, 0));
        assert_eq!(b.inner.lock().failures[&key].0, 1, "the second time it counts");
        b.complete(&[(key, Work::Placed)]);
        assert!(b.inner.lock().unanswered.is_empty());
    }

    #[test]
    fn report_shows_layer_and_speed() {
        let b = Build::new("house".into(), "k".into(), vec![]);
        assert!(b.report().iter().any(|l| l == "Speed: not measured yet."));
        assert_eq!(b.eta(), None);
        {
            let mut inner = b.inner.lock();
            inner.stats = Stats { to_place: 120, layer: Some(Layer { y: 70, left: 85, total: 144 }), ..Stats::default() };
            let start = Instant::now() - Duration::from_secs(60);
            for s in 0..60 {
                inner.placed.record(start + Duration::from_secs(s), 1);
            }
            inner.workers.insert("Bot1".into(), Instant::now());
        }
        let report = b.report();
        assert!(report.iter().any(|l| l == "Layer y=70: 85 of 144 blocks left."), "{report:?}");
        assert!(report.iter().any(|l| l.starts_with("Speed: 60 placed/min, 0 mined/min; about 2m left")), "{report:?}");
        assert!(report[0].ends_with("1 bot working."), "{report:?}");
        let eta = b.eta().unwrap();
        assert!((115..=125).contains(&eta.as_secs()), "{eta:?}");
        assert!(b.activity().ends_with("~2m left"), "{}", b.activity());
    }

    #[test]
    fn nearest_in_reach_comes_first() {
        let eye = Vec3::new(0.5, 65.62, 0.5);
        let positions = [BlockPos::new(3, 64, 0), BlockPos::new(1, 64, 0), BlockPos::new(30, 64, 0)];
        assert_eq!(choose(&positions, eye, WORK_REACH), 1);
    }

    #[test]
    fn out_of_reach_prefers_the_middle_of_the_work() {
        let eye = Vec3::new(0.5, 65.62, 0.5);
        // A lone block 8 away, and a 5x5 patch whose near edge is 9 away.
        let mut positions = vec![BlockPos::new(8, 64, 0)];
        for x in 9..14 {
            for z in -2..3 {
                positions.push(BlockPos::new(x, 64, z + 20));
            }
        }
        // The patch is off to the side (z ~ 20), much further than the lone block: stay near.
        assert_eq!(choose(&positions, eye, WORK_REACH), 0);
        // Now the patch is just past the lone block: head for the patch, level with its middle.
        let mut positions = vec![BlockPos::new(8, 64, 0)];
        for x in 9..14 {
            for z in -2..3 {
                positions.push(BlockPos::new(x, 64, z));
            }
        }
        let pick = positions[choose(&positions, eye, WORK_REACH)];
        assert!(pick != BlockPos::new(8, 64, 0) && pick.z == 0, "{pick:?}");
    }

    #[test]
    fn many_tasks_are_weighed_quickly() {
        let eye = Vec3::new(0.5, 65.62, 0.5);
        let positions: Vec<BlockPos> = (0..200).flat_map(|x| (0..200).map(move |z| BlockPos::new(x + 10, 64, z))).collect();
        let pick = positions[choose(&positions, eye, WORK_REACH)];
        assert!(pick.x <= 20, "{pick:?}");
    }

    #[test]
    fn batches_stay_in_reach_band_and_order() {
        let feet = Vec3::new(0.5, 65., 0.5);
        let eye = feet.up(1.62);
        let first = placing(0, BlockPos::new(2, 64, 0), false);
        let candidates = vec![
            first,
            placing(1, BlockPos::new(1, 64, 0), false),
            // In the bot's own space.
            placing(2, BlockPos::new(0, 65, 0), false),
            // Hangs on something: waits for the normal order.
            placing(3, BlockPos::new(-1, 64, 0), true),
            // Out of reach.
            placing(4, BlockPos::new(9, 64, 0), false),
            // The layer above shares a lone bot's band, the one after doesn't.
            placing(5, BlockPos::new(0, 65, 2), false),
            placing(6, BlockPos::new(0, 66, 1), false),
            // Digging isn't batched.
            Candidate { key: Key::Plan(7), pos: BlockPos::new(1, 64, 1), kind: Kind::Mine { refill: None }, class: 0, order: -64 },
            // Neither is scaffolding.
            Candidate { key: Key::Scaffold(BlockPos::new(-1, 64, 1)), ..placing(8, BlockPos::new(-1, 64, 1), false) },
            placing(9, BlockPos::new(2, 64, 2), false),
        ];
        assert_eq!(batch_candidates(&candidates, &first, eye, feet, true), vec![5, 1, 9]);
        // Several bots keep strict layers.
        assert_eq!(batch_candidates(&candidates, &first, eye, feet, false), vec![1, 9]);
    }
}
