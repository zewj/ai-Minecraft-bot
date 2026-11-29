//! The builder: makes the world match a schematic (or an empty box, for `clear`).
//!
//! Every bot on the job repeatedly picks the most useful task near it:
//! 1. dig out blocks that don't belong, top down, so nothing falls on anyone;
//! 2. place missing blocks bottom up, solid blocks before torches and buttons that hang on them;
//! 3. flip trapdoors, repeaters and comparators into the right setting.
//!
//! The whole plan is scanned at most about once a second into a shared candidate list;
//! each bot then takes the best candidate it can do. Taken tasks are *leased*: if a bot
//! doesn't finish one in time (it died, disconnected, got distracted by a mob), the task goes
//! back to the pool. Blocks that keep failing are retried a few times and then given up on,
//! with the reasons kept for `buildinfo`.
//!
//! In survival, blocks with nothing to place against get a temporary column of scaffolding,
//! dug out again at the end, and missing materials come from supply chests (one trip fetches
//! everything still short). In creative, materials appear on demand, the bots fly, and
//! floating blocks are placed against thin air, so there's no scaffolding.
//!
//! - [`classify`]: block categories
//! - [`worker`]: what one bot does with its tasks

mod classify;
mod worker;

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use azalea::{BlockPos, Vec3, block::BlockState, physics::collision::BlockWithShape, registry::builtin::ItemKind, world::World};
use classify::{THROWAWAY, auto_block, clearable, is_air, item_for, replaceable, scaffold_column, scaffold_state};
use parking_lot::Mutex;
pub use worker::{hold, run};

use crate::{config, place};

/// How long a scan of the plan is reused before scanning again.
const SCAN_EVERY: Duration = Duration::from_millis(750);
/// A lone bot drops finished tasks from the list itself, so it can rescan far less often.
const SCAN_EVERY_SOLO: Duration = Duration::from_secs(3);

pub struct Build {
    pub name: String,
    /// The canonical command that started it (also its key in jobs.txt).
    pub key: String,
    plan: Vec<(BlockPos, BlockState)>,
    inner: Mutex<Inner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Plan(usize),
    Scaffold(BlockPos),
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Mine,
    Place { target: BlockState, item: ItemKind, supported: bool },
    Toggle,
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
    Mine(Key, BlockPos),
    Place(Key, BlockPos, BlockState, ItemKind),
    Toggle(Key, BlockPos),
    /// Walk toward a part of the build that isn't loaded yet.
    Travel(BlockPos),
    /// Get materials from supply chests.
    Restock(HashMap<ItemKind, u32>),
    /// Nothing for this bot right now (others are on the last tasks, or materials are missing).
    Wait,
    Done,
}

/// The counts behind progress reports.
#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    done: usize,
    to_dig: usize,
    to_place: usize,
    floating: usize,
    unloaded: usize,
}

struct Scan {
    at: Instant,
    candidates: Vec<Candidate>,
    /// Items the remaining placements need, in total.
    needed: HashMap<ItemKind, u32>,
    /// Floating blocks with nothing to place against (survival needs scaffolding for these).
    unsupported: Vec<BlockPos>,
    unloaded: Option<BlockPos>,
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
    /// Scaffolding the bots put up; dug out at the end.
    scaffold: HashSet<BlockPos>,
    /// Scaffold blocks still to be placed.
    scaffold_todo: Vec<BlockPos>,
    scan: Option<Scan>,
    stats: Stats,
    finished: bool,
    last_reported_pct: u32,
    last_missing_report: Option<Instant>,
}

impl Build {
    pub fn new(name: String, key: String, plan: Vec<(BlockPos, BlockState)>) -> Self {
        let remaining = (0..plan.len()).collect();
        Build {
            name,
            key,
            plan,
            inner: Mutex::new(Inner {
                remaining,
                verified: false,
                leases: HashMap::new(),
                failures: HashMap::new(),
                reasons: HashMap::new(),
                scaffold: HashSet::new(),
                scaffold_todo: Vec::new(),
                scan: None,
                stats: Stats::default(),
                finished: false,
                last_reported_pct: 0,
                last_missing_report: None,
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

    fn release(&self, key: Key) {
        self.inner.lock().leases.remove(&key);
    }

    /// A task succeeded: drop it from the shared list right away, so nobody (including this
    /// bot) picks it again before the next scan notices.
    fn complete(&self, key: Key) {
        let mut inner = self.inner.lock();
        inner.leases.remove(&key);
        if let Some(scan) = inner.scan.as_mut() {
            scan.candidates.retain(|c| c.key != key);
        }
    }

    /// Whether the block for this task is already right in the world.
    fn matches_now(&self, key: Key, world: &World) -> bool {
        match key {
            Key::Plan(i) => {
                let (pos, target) = self.plan[i];
                world.get_block_state(pos).is_some_and(|s| place::matches(s, target))
            }
            Key::Scaffold(_) => true,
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

    /// Scan the plan: drop finished blocks and list everything workable.
    fn scan(&self, inner: &mut Inner, world: &World) {
        let mut done = HashSet::new();
        let mut candidates = Vec::new();
        let mut needed: HashMap<ItemKind, u32> = HashMap::new();
        let mut unsupported = Vec::new();
        let mut unloaded: Option<BlockPos> = None;
        let mut stats = Stats::default();
        for &i in &inner.remaining {
            let (pos, target) = self.plan[i];
            let key = Key::Plan(i);
            let Some(current) = world.get_block_state(pos) else {
                stats.unloaded += 1;
                unloaded.get_or_insert(pos);
                continue;
            };
            let target_air = is_air(target);
            // Scaffolding stays until nothing needs it.
            if target_air && inner.scaffold.contains(&pos) {
                continue;
            }
            if place::matches(current, target) || (target_air && !clearable(current)) || auto_block(target) {
                done.insert(i);
                continue;
            }
            if !target_air && place::needs_toggle(current, target) {
                candidates.push(Candidate { key, pos, kind: Kind::Toggle, class: 2, order: 0 });
                continue;
            }
            // Something in the way that has to go first.
            if clearable(current) && !replaceable(current) && current.as_block_kind() != target.as_block_kind() {
                stats.to_dig += 1;
                candidates.push(Candidate { key, pos, kind: Kind::Mine, class: 0, order: -(pos.y as i64) });
                continue;
            }
            if target_air {
                continue;
            }
            let Some(item) = item_for(target) else {
                done.insert(i);
                continue;
            };
            stats.to_place += 1;
            *needed.entry(item).or_default() += 1;
            let supported = place::has_support(world, pos);
            if !supported {
                stats.floating += 1;
                unsupported.push(pos);
            }
            // Lowest layer first; within a layer, blocks that hang on others last.
            let hangs = target.is_collision_shape_empty() as i64;
            candidates.push(Candidate { key, pos, kind: Kind::Place { target, item, supported }, class: 1, order: pos.y as i64 * 2 + hangs });
        }
        inner.remaining.retain(|i| !done.contains(i));
        stats.done = self.plan.len() - inner.remaining.len();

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
        if !solo {
            let lease = Duration::from_secs(config::get().build.claim_lease_secs);
            inner.leases.retain(|_, (_, since)| since.elapsed() < lease);
        }
        let scan_every = if solo { SCAN_EVERY_SOLO } else { SCAN_EVERY };
        if inner.scan.as_ref().is_none_or(|s| s.at.elapsed() >= scan_every || s.candidates.is_empty()) {
            self.scan(&mut inner, world);
        }
        let throwaway = THROWAWAY.iter().copied().find(|k| inventory.contains_key(k));
        let airplace = creative || config::get().creative.airplace_in_survival;

        let inner_ref = &*inner;
        let usable = |c: &Candidate| {
            inner_ref.failures.get(&c.key).is_none_or(|(n, until, _)| *n < max_failures && *until <= now)
                && (solo
                    || (!inner_ref.leases.contains_key(&c.key)
                        // Keep out of other bots' space: don't place into them or dig from under them.
                        && !others.iter().any(|o| {
                            let feet = BlockPos::from(*o);
                            feet == c.pos || feet.up(1) == c.pos || feet.down(1) == c.pos
                        })))
        };
        let scan = inner_ref.scan.as_ref().expect("scanned above");
        let mut best: Option<((u8, i64, f64), Task)> = None;
        for c in scan.candidates.iter().filter(|c| usable(c)) {
            let task = match c.kind {
                Kind::Mine => Task::Mine(c.key, c.pos),
                Kind::Toggle => Task::Toggle(c.key, c.pos),
                Kind::Place { target, item, supported } => {
                    let scaffold = matches!(c.key, Key::Scaffold(_));
                    let item = if scaffold { match throwaway { Some(t) => t, None => continue } } else { item };
                    // The cached flag goes stale as neighbours get placed; recheck the cheap way.
                    let supported = supported || place::has_support(world, c.pos);
                    if !(creative || inventory.contains_key(&item)) || !(supported || airplace) {
                        continue;
                    }
                    let target = if scaffold { scaffold_state(item) } else { target };
                    Task::Place(c.key, c.pos, target, item)
                }
            };
            // Placement order is y*2 (+1 for hanging blocks); a lone bot takes two layers per band.
            let order = band(c.order, solo);
            let score = (c.class, order, c.pos.center().distance_to(me));
            if best.as_ref().is_none_or(|(s, _)| score.partial_cmp(s).is_some_and(|o| o.is_lt())) {
                best = Some((score, task));
            }
        }
        if let Some((_, task)) = best {
            if !solo && let Task::Mine(k, _) | Task::Place(k, ..) | Task::Toggle(k, _) = &task {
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
        let unloaded = scan.unloaded;
        let others_busy = !inner.leases.is_empty();
        let work_left = scan.candidates.iter().any(|c| !matches!(c.key, Key::Scaffold(_)) || inner.scaffold_todo.contains(&c.pos));

        if floating && throwaway.is_none() {
            return Task::Restock(THROWAWAY.iter().take(2).map(|k| (*k, 64)).collect());
        }
        if floating && inner.scaffold_todo.is_empty() {
            // Prop up the lowest floating block with a column from the ground.
            let lowest = scan.unsupported.iter().min_by_key(|p| p.y).copied();
            let planned: HashSet<BlockPos> = self.plan.iter().filter(|(_, s)| !is_air(*s)).map(|(p, _)| *p).collect();
            if let Some(column) = lowest.and_then(|p| scaffold_column(world, p, &planned)) {
                for p in &column {
                    inner.scaffold.insert(*p);
                }
                inner.scaffold_todo = column;
                inner.scan = None;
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
        let scaffold: Vec<BlockPos> = inner.scaffold.iter().copied().collect();
        for pos in scaffold {
            match world.get_block_state(pos) {
                Some(s) if clearable(s) => {
                    let key = Key::Scaffold(pos);
                    if inner.leases.contains_key(&key) {
                        return Task::Wait;
                    }
                    inner.leases.insert(key, (bot.to_string(), now));
                    return Task::Mine(key, pos);
                }
                _ => {
                    inner.scaffold.remove(&pos);
                }
            }
        }
        if !inner.scaffold.is_empty() {
            return Task::Wait;
        }
        // Check the whole plan once more before calling it done: blocks can fall, burn or get broken.
        if !inner.verified {
            inner.verified = true;
            inner.remaining = (0..self.plan.len()).collect();
            inner.scan = None;
            return Task::Wait;
        }
        inner.finished = true;
        Task::Done
    }

    fn failures_given_up(&self) -> Vec<BlockPos> {
        let max = config::get().build.max_failures;
        let inner = self.inner.lock();
        inner
            .failures
            .iter()
            .filter(|(_, (n, ..))| *n >= max)
            .map(|(k, _)| match k {
                Key::Plan(i) => self.plan[*i].0,
                Key::Scaffold(p) => *p,
            })
            .collect()
    }

    fn percent(&self) -> u32 {
        let inner = self.inner.lock();
        if self.plan.is_empty() { 100 } else { (inner.stats.done * 100 / self.plan.len()) as u32 }
    }

    /// `buildinfo`: progress, what's left, what's missing, and why blocks failed.
    pub fn report(&self) -> Vec<String> {
        let inner = self.inner.lock();
        let s = inner.stats;
        let mut lines = vec![format!(
            "{}: {}/{} done ({}%). To dig {}, to place {}{}{}. {} bot{} working.",
            self.name,
            s.done,
            self.plan.len(),
            if self.plan.is_empty() { 100 } else { s.done * 100 / self.plan.len() },
            s.to_dig,
            s.to_place,
            if s.floating > 0 { format!(" ({} floating)", s.floating) } else { String::new() },
            if s.unloaded > 0 { format!(", {} not loaded yet", s.unloaded) } else { String::new() },
            inner.leases.values().map(|(b, _)| b).collect::<HashSet<_>>().len(),
            if inner.leases.len() == 1 { "" } else { "s" },
        )];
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
            let given_up: Vec<String> = inner
                .failures
                .iter()
                .filter(|(_, (n, ..))| *n >= max)
                .take(3)
                .map(|(k, (_, _, why))| {
                    let p = match k {
                        Key::Plan(i) => self.plan[*i].0,
                        Key::Scaffold(p) => *p,
                    };
                    format!("{} {} {} ({why})", p.x, p.y, p.z)
                })
                .collect();
            lines.push(format!(
                "Failures: {}.{}",
                list.join(", "),
                if given_up.is_empty() { String::new() } else { format!(" Gave up on e.g. {}", given_up.join("; ")) }
            ));
        }
        lines
    }
}

/// Sort key within a task class. Several bots keep strict layers; a lone bot treats two
/// layers as one band, so it finishes what's near it instead of crossing the build per block.
fn band(order: i64, solo: bool) -> i64 {
    if solo { order.div_euclid(4) } else { order }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_box_covers_every_block() {
        let b = Build::clear_box("clear".into(), BlockPos::new(2, 0, 0), BlockPos::new(0, 1, 1));
        assert_eq!(b.total(), 3 * 2 * 2);
        assert!(b.plan.iter().all(|(_, s)| is_air(*s)));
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
        let c = Candidate { key: Key::Plan(0), pos: BlockPos::new(0, 0, 0), kind: Kind::Mine, class: 0, order: 0 };
        b.inner.lock().scan =
            Some(Scan { at: Instant::now(), candidates: vec![c], needed: HashMap::new(), unsupported: vec![], unloaded: None });
        b.complete(Key::Plan(0));
        assert!(b.inner.lock().scan.as_ref().unwrap().candidates.is_empty());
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
    }
}
