//! The builder: makes the world match a schematic (or an empty box, for `clear`).
//!
//! Every bot on the job repeatedly picks the most useful unclaimed task near it:
//! 1. dig out blocks that don't belong, top down, so nothing falls on anyone;
//! 2. place missing blocks bottom up, solid blocks before torches and buttons that hang on them;
//! 3. flip trapdoors, repeaters and comparators into the right setting.
//!
//! Blocks with nothing to place against get a temporary column of scaffolding under them,
//! which is dug out again once nothing needs it. Missing materials come from supply chests;
//! if there are none, the bots say what they still need and wait.

use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    sync::{Arc, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    pathfinder::goals::{Goal, ReachBlockPosGoal},
    physics::collision::BlockWithShape,
    prelude::*,
    registry::builtin::{BlockKind, ItemKind},
    world::World,
};
use parking_lot::Mutex;

use crate::{
    Mode, State, SwarmState, combat,
    commands::{ReplyTo, current},
    eat_if_needed, goto_within, is_kept, place, say,
    schematic::items_for_block,
    supply,
};

/// Blocks the builder may use for scaffolding (the same set pathing uses for pillaring).
const THROWAWAY: [ItemKind; 12] = [
    ItemKind::Dirt,
    ItemKind::Cobblestone,
    ItemKind::CobbledDeepslate,
    ItemKind::Netherrack,
    ItemKind::Stone,
    ItemKind::Andesite,
    ItemKind::Diorite,
    ItemKind::Granite,
    ItemKind::Tuff,
    ItemKind::Blackstone,
    ItemKind::EndStone,
    ItemKind::Basalt,
];

/// Give up on one block after this many failed attempts.
const MAX_FAILURES: u32 = 5;

pub struct Build {
    pub name: String,
    plan: Vec<(BlockPos, BlockState)>,
    inner: Mutex<Inner>,
}

struct Inner {
    /// Plan indices not yet confirmed done.
    remaining: Vec<usize>,
    /// Whether `remaining` came from a scan of the whole plan after it once ran dry.
    verified: bool,
    /// Task key → bot working on it.
    claimed: HashMap<Key, String>,
    /// Task key → failed attempts and when it may be tried again.
    failures: HashMap<Key, (u32, Instant)>,
    /// Scaffolding the bots put up; dug out at the end.
    scaffold: HashSet<BlockPos>,
    /// Scaffold blocks still to be placed.
    scaffold_todo: Vec<BlockPos>,
    finished: bool,
    last_reported_pct: u32,
    last_missing_report: Option<Instant>,
    done_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Plan(usize),
    Scaffold(BlockPos),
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

impl Build {
    pub fn new(name: String, plan: Vec<(BlockPos, BlockState)>) -> Self {
        let remaining = (0..plan.len()).collect();
        Build {
            name,
            plan,
            inner: Mutex::new(Inner {
                remaining,
                verified: false,
                claimed: HashMap::new(),
                failures: HashMap::new(),
                scaffold: HashSet::new(),
                scaffold_todo: Vec::new(),
                finished: false,
                last_reported_pct: 0,
                last_missing_report: None,
                done_count: 0,
            }),
        }
    }

    /// `clear`: everything in the box should be air.
    pub fn clear_box(a: BlockPos, b: BlockPos) -> Self {
        let mut plan = Vec::new();
        for x in a.x.min(b.x)..=a.x.max(b.x) {
            for y in a.y.min(b.y)..=a.y.max(b.y) {
                for z in a.z.min(b.z)..=a.z.max(b.z) {
                    plan.push((BlockPos::new(x, y, z), BlockState::AIR));
                }
            }
        }
        Build::new("clear".into(), plan)
    }

    pub fn total(&self) -> usize {
        self.plan.len()
    }

    pub fn finished(&self) -> bool {
        self.inner.lock().finished
    }

    fn progress(&self) -> String {
        let inner = self.inner.lock();
        format!("{}/{}", inner.done_count.min(self.plan.len()), self.plan.len())
    }

    fn release(&self, key: Key) {
        self.inner.lock().claimed.remove(&key);
    }

    fn failed(&self, key: Key, cooldown: Duration) {
        let mut inner = self.inner.lock();
        let entry = inner.failures.entry(key).or_insert((0, Instant::now()));
        entry.0 += 1;
        entry.1 = Instant::now() + cooldown;
    }

    /// Pick this bot's next task and claim it.
    fn next(&self, world: &World, me: Vec3, bot: &str, inventory: &HashMap<ItemKind, u32>) -> Task {
        let mut inner = self.inner.lock();
        let now = Instant::now();
        let mut done = HashSet::new();
        // Best task so far, by (priority, ordering key, distance).
        let mut best: Option<((u8, i64, f64), Task)> = None;
        let mut nearest_unloaded: Option<(f64, BlockPos)> = None;
        let mut missing: HashMap<ItemKind, u32> = HashMap::new();
        let mut unsupported: Vec<BlockPos> = Vec::new();
        let mut places_left = 0usize;
        let usable = |inner: &Inner, key: Key| {
            !inner.claimed.contains_key(&key)
                && inner.failures.get(&key).is_none_or(|(n, until)| *n < MAX_FAILURES && *until <= now)
        };
        let consider = |best: &mut Option<((u8, i64, f64), Task)>, score: (u8, i64, f64), task: Task| {
            if best.as_ref().is_none_or(|(s, _)| score.partial_cmp(s).is_some_and(|o| o.is_lt())) {
                *best = Some((score, task));
            }
        };

        for &i in &inner.remaining {
            let (pos, target) = self.plan[i];
            let key = Key::Plan(i);
            let Some(current) = world.get_block_state(pos) else {
                let d = pos.center().distance_to(me);
                if nearest_unloaded.is_none_or(|(n, _)| d < n) {
                    nearest_unloaded = Some((d, pos));
                }
                continue;
            };
            let distance = pos.center().distance_to(me);
            let target_air = is_air(target);
            // Scaffolding stays until nothing needs it.
            if target_air && inner.scaffold.contains(&pos) {
                continue;
            }
            if place::matches(current, target) || (target_air && clearable(current).is_none()) || auto_block(target) {
                done.insert(i);
                continue;
            }
            if !target_air && place::needs_toggle(current, target) {
                if usable(&inner, key) {
                    consider(&mut best, (2, 0, distance), Task::Toggle(key, pos));
                }
                continue;
            }
            // Something in the way that has to go first.
            if clearable(current).is_some() && !replaceable(current) && current.as_block_kind() != target.as_block_kind() {
                if usable(&inner, key) {
                    consider(&mut best, (0, -(pos.y as i64), distance), Task::Mine(key, pos));
                }
                continue;
            }
            if target_air {
                continue;
            }
            places_left += 1;
            let Some(item) = item_for(target) else {
                done.insert(i);
                continue;
            };
            if !inventory.contains_key(&item) {
                *missing.entry(item).or_default() += 1;
                continue;
            }
            if !place::has_support(world, pos) {
                unsupported.push(pos);
                continue;
            }
            if usable(&inner, key) {
                // Lowest layer first; within a layer, blocks that hang on others last.
                let hangs = target.is_collision_shape_empty() as i64;
                consider(&mut best, (1, pos.y as i64 * 2 + hangs, distance), Task::Place(key, pos, target, item));
            }
        }
        inner.remaining.retain(|i| !done.contains(i));
        inner.done_count = self.plan.len() - inner.remaining.len();

        // Scaffolding to put up.
        let throwaway = THROWAWAY.iter().copied().find(|k| inventory.contains_key(k));
        inner.scaffold_todo.retain(|p| world.get_block_state(*p).is_some_and(|s| replaceable(s)));
        if let Some(item) = throwaway {
            let todo = inner.scaffold_todo.clone();
            for pos in todo {
                let key = Key::Scaffold(pos);
                if usable(&inner, key) && place::has_support(world, pos) {
                    let state = BlockState::from(BlockKind::from_str(item.to_str()).unwrap_or(BlockKind::Dirt));
                    consider(&mut best, (1, pos.y as i64 * 2, pos.center().distance_to(me)), Task::Place(key, pos, state, item));
                }
            }
        }

        if let Some((_, task)) = best {
            match &task {
                Task::Mine(k, _) | Task::Place(k, ..) | Task::Toggle(k, _) => {
                    inner.claimed.insert(*k, bot.to_string());
                }
                _ => {}
            }
            return task;
        }

        // Nothing workable. Why?
        if throwaway.is_none() && (!inner.scaffold_todo.is_empty() || !unsupported.is_empty()) {
            return Task::Restock(THROWAWAY.iter().map(|k| (*k, 64)).take(2).collect());
        }
        if !unsupported.is_empty() && inner.scaffold_todo.is_empty() {
            // Prop up the lowest floating block with a column from the ground.
            unsupported.sort_by_key(|p| p.y);
            if let Some(column) = scaffold_column(world, unsupported[0], &self.plan_lookup_air()) {
                for p in &column {
                    inner.scaffold.insert(*p);
                }
                inner.scaffold_todo = column;
                return Task::Wait;
            }
        }
        if !missing.is_empty() {
            return Task::Restock(missing);
        }
        if let Some((_, pos)) = nearest_unloaded {
            return Task::Travel(pos);
        }
        if places_left > 0 || !inner.claimed.is_empty() {
            return Task::Wait;
        }
        // Everything placed: take the scaffolding down.
        let scaffold: Vec<BlockPos> = inner.scaffold.iter().copied().collect();
        for pos in scaffold {
            match world.get_block_state(pos) {
                Some(s) if clearable(s).is_some() => {
                    let key = Key::Scaffold(pos);
                    if usable(&inner, key) {
                        inner.claimed.insert(key, bot.to_string());
                        return Task::Mine(key, pos);
                    }
                    return Task::Wait;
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
            return Task::Wait;
        }
        inner.finished = true;
        Task::Done
    }

    /// Positions the plan wants empty, for deciding where scaffolding may go.
    fn plan_lookup_air(&self) -> HashSet<BlockPos> {
        self.plan.iter().filter(|(_, s)| !is_air(*s)).map(|(p, _)| *p).collect()
    }

    fn failures_given_up(&self) -> usize {
        self.inner.lock().failures.values().filter(|(n, _)| *n >= MAX_FAILURES).count()
    }
}

fn is_air(s: BlockState) -> bool {
    matches!(s.as_block_kind(), BlockKind::Air | BlockKind::CaveAir | BlockKind::VoidAir)
}

/// Blocks the builder never places itself: they come with another block (door tops, bed
/// heads) or can't be placed by hand (fluids, fire, portals).
fn auto_block(target: BlockState) -> bool {
    !is_air(target) && item_for(target).is_none()
}

fn item_for(target: BlockState) -> Option<ItemKind> {
    let name = format!("minecraft:{}", place::block_id(target));
    let items = items_for_block(&name, |k| target.get_property(k).map(String::from));
    // Potted plants need two items; the builder places the pot and leaves the plant to the player.
    items.first().and_then(|(item, _)| ItemKind::from_str(item).ok())
}

/// Things a placed block simply replaces: no need to dig them first.
fn replaceable(s: BlockState) -> bool {
    is_air(s)
        || matches!(
            s.as_block_kind(),
            BlockKind::Water | BlockKind::Lava | BlockKind::ShortGrass | BlockKind::TallGrass | BlockKind::Fern
                | BlockKind::LargeFern | BlockKind::DeadBush | BlockKind::Snow | BlockKind::Vine | BlockKind::Seagrass
                | BlockKind::TallSeagrass | BlockKind::Fire | BlockKind::SoulFire | BlockKind::StructureVoid
        )
}

/// `Some` if a bot can dig this block out: not air or fluid, not unbreakable.
fn clearable(s: BlockState) -> Option<()> {
    if is_air(s) || matches!(s.as_block_kind(), BlockKind::Water | BlockKind::Lava | BlockKind::BubbleColumn) {
        return None;
    }
    let hardness = s.behavior().destroy_time;
    (hardness >= 0.).then_some(())
}

/// Scaffold positions from the first solid block under `pos` up to just below it, if the
/// ground is within 32 blocks and the column doesn't cross blocks the plan wants.
fn scaffold_column(world: &World, pos: BlockPos, planned: &HashSet<BlockPos>) -> Option<Vec<BlockPos>> {
    let mut column = Vec::new();
    for depth in 1..=32 {
        let p = pos.down(depth);
        let state = world.get_block_state(p)?;
        if !state.is_collision_shape_empty() {
            column.reverse();
            return (!column.is_empty()).then_some(column);
        }
        if planned.contains(&p) {
            // A planned block below: it'll be placed first, and then supports this one.
            return None;
        }
        column.push(p);
    }
    None
}

/// Stand where the block is within reach, but not in the block's space.
#[derive(Debug)]
struct NearGoal {
    pos: BlockPos,
    reach: f64,
}

impl Goal for NearGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        let d = n.center().up(1.12).distance_to(self.pos.center());
        (d - self.reach).max(0.) as f32
    }
    fn success(&self, n: BlockPos) -> bool {
        n != self.pos && n.up(1) != self.pos && n.center().up(1.12).distance_to(self.pos.center()) <= self.reach
    }
}

fn inventory_counts(bot: &Client) -> HashMap<ItemKind, u32> {
    let mut counts = HashMap::new();
    if let Some(menu) = combat::player_menu(bot) {
        for item in &menu.slots()[menu.player_slots_range()] {
            if !item.is_empty() {
                *counts.entry(item.kind()).or_default() += item.count() as u32;
            }
        }
    }
    counts
}

/// Put `item` in the main hand. Returns false if the bot doesn't have it.
async fn hold(bot: &Client, item: ItemKind) -> bool {
    let Some(menu) = combat::player_menu(bot) else { return false };
    let slots = menu.slots();
    let hotbar = menu.hotbar_slots_range();
    let start = *hotbar.start();
    if let Some(i) = hotbar.clone().find(|&i| slots[i].kind() == item) {
        bot.set_selected_hotbar_slot((i - start) as u8);
        bot.wait_ticks(1).await;
        return true;
    }
    let Some(stored) = menu.player_slots_without_hotbar_range().find(|&i| slots[i].kind() == item) else { return false };
    // Keep tools and weapons where they are: use the right side of the hotbar.
    let target = hotbar
        .clone()
        .rev()
        .find(|&i| slots[i].is_empty())
        .or_else(|| hotbar.clone().rev().find(|&i| !is_kept(&slots[i])))
        .unwrap_or(*hotbar.end());
    if !combat::swap_slots(bot, stored, target) {
        return false;
    }
    bot.set_selected_hotbar_slot((target - start) as u8);
    bot.wait_ticks(2).await;
    true
}

/// Hold something that won't get placed by a right-click: an empty slot if there is one.
async fn hold_nothing(bot: &Client) {
    let Some(menu) = combat::player_menu(bot) else { return };
    let hotbar = menu.hotbar_slots_range();
    let start = *hotbar.start();
    if let Some(i) = hotbar.clone().find(|&i| menu.slots()[i].is_empty() || crate::is_tool(&menu.slots()[i])) {
        bot.set_selected_hotbar_slot((i - start) as u8);
        bot.wait_ticks(1).await;
    }
}

pub async fn run(bot: Client, state: State, job: u64, build: Arc<Build>, reply: Option<ReplyTo>) {
    let current = || current(&state, job);
    let tell = |msg: &str| match &reply {
        Some(r) => r.send(&state, msg),
        None => {}
    };
    let swarm = bot.resource::<SwarmState>();
    let name = bot.username();
    let mut last_gear = Instant::now();
    loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break;
        }
        *state.activity.lock() = format!("building {} {}", build.name, build.progress());
        report_progress(&build, &tell);
        eat_if_needed(bot.clone(), state.clone()).await;
        if last_gear.elapsed() > Duration::from_secs(5) {
            combat::manage_gear(&bot, &state);
            last_gear = Instant::now();
        }
        let (Ok(world), Ok(me)) = (bot.world(), bot.position()) else { break };
        let inventory = inventory_counts(&bot);
        let task = build.next(&world.read(), me, &name, &inventory);
        match task {
            Task::Done => {
                let given_up = build.failures_given_up();
                let msg = if given_up > 0 {
                    format!("Finished {} ({given_up} blocks I couldn't place).", build.name)
                } else {
                    format!("Finished {}!", build.name)
                };
                match &reply {
                    Some(r) => r.send(&state, &msg),
                    None => say(&state, msg),
                }
                break;
            }
            Task::Wait => bot.wait_ticks(20).await,
            Task::Travel(pos) => {
                *state.activity.lock() = format!("walking to the build site {} {}", build.name, build.progress());
                goto_within(&bot, NearGoal { pos, reach: 24. }, 60, &current).await;
            }
            Task::Restock(missing) => {
                let got = supply::withdraw(&bot, &missing, &current).await;
                if got.values().all(|n| *n == 0) {
                    let report_due = {
                        let mut inner = build.inner.lock();
                        let due = inner.last_missing_report.is_none_or(|t| t.elapsed() > Duration::from_secs(90));
                        if due {
                            inner.last_missing_report = Some(Instant::now());
                        }
                        due
                    };
                    if report_due {
                        let mut list: Vec<(ItemKind, u32)> = missing.into_iter().collect();
                        list.sort_by(|a, b| b.1.cmp(&a.1));
                        let text: Vec<String> =
                            list.iter().take(8).map(|(k, n)| format!("{n} {}", k.to_str().trim_start_matches("minecraft:"))).collect();
                        let msg = format!(
                            "Build {} needs: {}. Put them in a supply chest or give them to me.",
                            build.name,
                            text.join(", ")
                        );
                        match &reply {
                            Some(r) => r.send(&state, &msg),
                            None => say(&state, msg),
                        }
                    }
                    bot.wait_ticks(200).await;
                }
            }
            Task::Mine(key, pos) => {
                let chunks = world.read().chunks.clone();
                goto_within(&bot, ReachBlockPosGoal::new(pos, chunks.clone()), 30, &current).await;
                let reached = bot.position().is_ok_and(|p| ReachBlockPosGoal::new(pos, chunks).success(p.into()));
                if reached && current() {
                    bot.look_at(pos.center());
                    let _ = bot.mine_with_auto_tool(pos).await;
                }
                let cleared = world.read().get_block_state(pos).is_some_and(|s| clearable(s).is_none());
                if !cleared {
                    build.failed(key, Duration::from_secs(20));
                }
                build.release(key);
            }
            Task::Place(key, pos, target, item) => {
                let mut outcome = place::Outcome::TooFar;
                goto_within(&bot, NearGoal { pos, reach: place::REACH - 0.3 }, 30, &current).await;
                if current() && hold(&bot, item).await {
                    outcome = place::place(&bot, pos, target, &swarm.placement).await;
                }
                match outcome {
                    place::Outcome::Placed => {}
                    place::Outcome::Wrong => {
                        // Break the wrongly placed block; the next try uses the next rule.
                        let _ = bot.mine_with_auto_tool(pos).await;
                    }
                    place::Outcome::InTheWay => build.failed(key, Duration::from_secs(2)),
                    _ => build.failed(key, Duration::from_secs(15)),
                }
                build.release(key);
            }
            Task::Toggle(key, pos) => {
                goto_within(&bot, NearGoal { pos, reach: place::REACH - 0.3 }, 30, &current).await;
                hold_nothing(&bot).await;
                if !place::toggle(&bot, pos).await {
                    build.failed(key, Duration::from_secs(10));
                }
                build.release(key);
            }
        }
    }
    if state.job.load(SeqCst) == job {
        *state.mode.lock() = Mode::Idle;
        state.activity.lock().clear();
    }
}

/// Tell the requester every 10%.
fn report_progress(build: &Build, tell: &impl Fn(&str)) {
    let pct = {
        let inner = build.inner.lock();
        if build.plan.is_empty() { 100 } else { (inner.done_count * 100 / build.plan.len()) as u32 }
    };
    let step = pct / 10 * 10;
    let mut inner = build.inner.lock();
    if step > inner.last_reported_pct && step < 100 {
        inner.last_reported_pct = step;
        drop(inner);
        tell(&format!("{} is {step}% done ({}).", build.name, build.progress()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{Transform, block_state};

    #[test]
    fn items_for_planned_blocks() {
        let s = |n: &str, p: &[(&str, &str)]| {
            let p: Vec<(String, String)> = p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            block_state(n, &p, Transform::default()).unwrap()
        };
        assert_eq!(item_for(s("oak_planks", &[])), Some(ItemKind::OakPlanks));
        assert_eq!(item_for(s("wall_torch", &[("facing", "east")])), Some(ItemKind::Torch));
        assert!(auto_block(s("oak_door", &[("half", "upper")])));
        assert!(auto_block(s("water", &[])));
        assert!(!auto_block(s("air", &[])));
    }

    #[test]
    fn clear_box_covers_every_block() {
        let b = Build::clear_box(BlockPos::new(2, 0, 0), BlockPos::new(0, 1, 1));
        assert_eq!(b.total(), 3 * 2 * 2);
        assert!(b.plan.iter().all(|(_, s)| is_air(*s)));
    }

    #[test]
    fn near_goal_never_stands_in_the_target() {
        let g = NearGoal { pos: BlockPos::new(0, 64, 0), reach: 4. };
        assert!(!g.success(BlockPos::new(0, 64, 0)));
        assert!(!g.success(BlockPos::new(0, 63, 0)));
        assert!(g.success(BlockPos::new(1, 64, 0)));
        assert!(!g.success(BlockPos::new(10, 64, 0)));
    }
}
