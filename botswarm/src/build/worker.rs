//! One bot's share of a build: take a task, go there (unless it's already within reach), do
//! it along with everything else that can be placed from the same spot, report.

use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos,
    block::BlockState,
    prelude::*,
    registry::{builtin::ItemKind, item::ItemStack},
};

use super::{
    Build, Key, Task, WORK_REACH, Work,
    classify::{THROWAWAY, clearable},
};
use crate::{
    combat,
    commands::ReplyTo,
    config, fly, gamemode, jobs,
    nav::{self, Opts, Outcome as NavOutcome, Target},
    outbox::say,
    place,
    state::{State, SwarmState},
    supply,
    survival::{eat_if_needed, is_kept, is_tool},
};

/// Close enough to an unloaded part of the build for the server to send its chunks.
const TRAVEL_NEAR: f64 = 16.;
/// How long after a trip to drop off spare items the bot checks for a full inventory again.
const DEPOSIT_RETRY: Duration = Duration::from_secs(60);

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

/// Put `item` in the main hand: from the hotbar, from the inventory, or (in creative) from
/// nothing. Returns false if the bot can't get it.
pub async fn hold(bot: &Client, item: ItemKind) -> bool {
    let Some(menu) = combat::player_menu(bot) else { return false };
    let slots = menu.slots();
    let hotbar = menu.hotbar_slots_range();
    let start = *hotbar.start();
    // Already in hand (the common case for runs of the same block): nothing to do.
    if let Ok(selected) = bot.selected_hotbar_slot()
        && slots.get(start + selected as usize).is_some_and(|s| s.kind() == item)
    {
        return true;
    }
    if let Some(i) = hotbar.clone().find(|&i| slots[i].kind() == item) {
        bot.set_selected_hotbar_slot((i - start) as u8);
        bot.wait_ticks(1).await;
        return true;
    }
    let Some(stored) = menu.player_slots_without_hotbar_range().find(|&i| slots[i].kind() == item) else {
        return gamemode::creative(bot) && gamemode::conjure(bot, item).await;
    };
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
    if let Some(i) = hotbar.clone().find(|&i| menu.slots()[i].is_empty() || is_tool(&menu.slots()[i])) {
        bot.set_selected_hotbar_slot((i - start) as u8);
        bot.wait_ticks(1).await;
    }
}

pub async fn run(bot: Client, state: State, job: u64, build: Arc<Build>, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let tell = |msg: &str| match &reply {
        Some(r) => r.send(&state, msg),
        None => say(&state, msg),
    };
    let swarm = bot.resource::<SwarmState>();
    let name = bot.username();
    let mut last_gear = Instant::now();
    let mut last_deposit: Option<Instant> = None;
    tracing::info!(build = %build.name, bot = %name, "joining build");
    let online = loop {
        if state.job.load(SeqCst) != job {
            break true;
        }
        if state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
            continue;
        }
        let (Ok(world), Ok(me)) = (bot.world(), bot.position()) else { break false };
        let creative = gamemode::creative(&bot);
        *state.activity.lock() = build.activity();
        report_progress(&build, &tell);
        build.log_rates();
        *state.rate.lock() = build.rate();
        if !creative {
            eat_if_needed(bot.clone(), state.clone()).await;
            if last_gear.elapsed() > Duration::from_secs(5) {
                combat::manage_gear(&bot, &state);
                last_gear = Instant::now();
            }
        }
        let inventory = inventory_counts(&bot);
        if !creative && last_deposit.is_none_or(|t| t.elapsed() > DEPOSIT_RETRY) && supply::inventory_full(&bot) {
            last_deposit = Some(Instant::now());
            if deposit_spare(&bot, &state, &build, &inventory, &keep_going).await {
                continue;
            }
        }
        let solo = swarm.solo();
        let others = swarm.others(&name);
        let task = build.next(&world.read(), me, &name, &others, &inventory, creative, solo);
        // Whether the block's chunk is loaded: trouble getting to an unloaded part isn't held
        // against its blocks (the bot goes there and waits for it instead).
        let loaded = |pos: BlockPos| world.read().get_block_state(pos).is_some();
        match task {
            Task::Done => {
                let given_up = build.failures_given_up();
                jobs::forget(&build.key);
                tell(&if given_up.is_empty() {
                    format!("Finished {}!", build.name)
                } else {
                    format!("Finished {} ({} blocks I couldn't place; send buildinfo for details).", build.name, given_up.len())
                });
                tracing::info!(build = %build.name, given_up = given_up.len(), "build finished");
                break true;
            }
            Task::Wait => {
                if creative && fly::is_flying(&bot) {
                    fly::hover(&bot);
                }
                bot.wait_ticks(20).await;
            }
            Task::Travel(pos) => {
                *state.activity.lock() = format!("going to an unloaded part of {} {}", build.name, build.progress());
                if me.distance_to(pos.center()) <= TRAVEL_NEAR {
                    // Close enough: give the server time to send the chunk.
                    if creative && fly::is_flying(&bot) {
                        fly::hover(&bot);
                    }
                    bot.wait_ticks(20).await;
                } else {
                    nav::go(&bot, &state, Target::Near(pos.center(), TRAVEL_NEAR as f32), Opts::job(60), &keep_going).await;
                }
            }
            Task::Restock(missing) => restock(&bot, &state, &build, &tell, missing, &keep_going).await,
            Task::Mine(key, pos, refill) => {
                let walked = if in_reach(&bot, pos) {
                    NavOutcome::Arrived
                } else {
                    nav::go(&bot, &state, Target::Reach(pos), Opts::job(30), &keep_going).await
                };
                if walked == NavOutcome::Arrived && keep_going() {
                    bot.look_at(pos.center());
                    let _ = crate::survival::mine_block(&bot, pos).await;
                }
                let cleared = world.read().get_block_state(pos).is_some_and(|s| !clearable(s));
                if cleared {
                    build.complete(&[(key, Work::Mined)]);
                    // Liquid next to it: the planned block goes straight in, before it floods.
                    if let Some((target, item)) = refill
                        && keep_going()
                        && hold(&bot, item).await
                        && place::place(&bot, pos, target, &swarm.placement).await == place::Outcome::Placed
                        && build.matches_now(key, &world.read())
                    {
                        build.complete(&[(key, Work::Placed)]);
                    }
                } else {
                    if keep_going() && loaded(pos) {
                        let reason = if walked == NavOutcome::Arrived { "couldn't dig it" } else { "couldn't get there" };
                        build.failed(&name, key, pos, reason, Duration::from_secs(20));
                    }
                    build.release(key);
                }
            }
            Task::Pour(key, pos, bucket, into) => {
                let arrived = in_reach(&bot, pos)
                    || nav::go(&bot, &state, Target::Stand(pos, WORK_REACH), Opts::job(30), &keep_going).await == NavOutcome::Arrived;
                if !arrived || !keep_going() {
                    if keep_going() && loaded(pos) {
                        build.failed(&name, key, pos, "couldn't get there", Duration::from_secs(20));
                    }
                    build.release(key);
                    continue;
                }
                let poured = hold(&bot, bucket).await && place::pour(&bot, pos, into).await;
                if poured && build.matches_now(key, &world.read()) {
                    build.complete(&[(key, Work::Placed)]);
                    continue;
                }
                if keep_going() {
                    let reason = if poured { "liquid came out wrong" } else { "couldn't pour there" };
                    build.failed(&name, key, pos, reason, Duration::from_secs(15));
                }
                build.release(key);
            }
            Task::Place(key, pos, target, item) => {
                let arrived = in_reach(&bot, pos)
                    || nav::go(&bot, &state, Target::Stand(pos, WORK_REACH), Opts::job(30), &keep_going).await == NavOutcome::Arrived;
                if !arrived || !keep_going() {
                    if keep_going() && loaded(pos) {
                        build.failed(&name, key, pos, "couldn't get there", Duration::from_secs(20));
                    }
                    build.release(key);
                    continue;
                }
                // Everything else that can go in from here goes in now, before moving on.
                let mut blocks = vec![(key, pos, target, item)];
                if let Ok(here) = bot.position() {
                    blocks.extend(build.batch(&world.read(), here, key, &name, &others, &inventory, creative, solo));
                }
                place_blocks(&bot, &swarm, &build, &name, blocks, &keep_going).await;
            }
            Task::Toggle(key, pos) => {
                if !in_reach(&bot, pos) {
                    nav::go(&bot, &state, Target::Stand(pos, WORK_REACH), Opts::job(30), &keep_going).await;
                }
                hold_nothing(&bot).await;
                let toggled = place::toggle(&bot, pos).await;
                if toggled && build.matches_now(key, &world.read()) {
                    build.complete(&[(key, Work::Placed)]);
                    continue;
                }
                if toggled {
                    // Repeaters can need a few clicks: keep it listed for the next one.
                    build.release(key);
                    continue;
                }
                if keep_going() {
                    build.failed(&name, key, pos, "toggle didn't take", Duration::from_secs(10));
                }
                build.release(key);
            }
        }
    };
    state.end_job(job, online);
}

/// Whether the bot can work on `pos` from where it is, without moving: within reach of its
/// eyes, and not standing (or hovering) in the block's space.
fn in_reach(bot: &Client, pos: BlockPos) -> bool {
    place::eye_pos(bot).is_some_and(|eye| eye.distance_to(pos.center()) <= WORK_REACH) && !place::bot_inside(bot, pos)
}

/// Place a batch from where the bot is: its own task first, then the rest, grouped by item so
/// each item is taken in hand once. Settles every result with the build: placed blocks are
/// done, wrong ones are broken to be placed again, blocks the server hasn't answered for yet
/// rest a moment (a late answer still counts), and the extra blocks that turn out not to be
/// placeable from here simply go back to the pool.
async fn place_blocks(
    bot: &Client,
    swarm: &SwarmState,
    build: &Build,
    name: &str,
    blocks: Vec<(Key, BlockPos, BlockState, ItemKind)>,
    keep_going: &impl Fn() -> bool,
) {
    let Some(&(lead, ..)) = blocks.first() else { return };
    let per_tick = config::get().build.max_places_per_tick;
    let mut groups: Vec<(ItemKind, Vec<(Key, BlockPos, BlockState)>)> = Vec::new();
    for (key, pos, target, item) in blocks {
        match groups.iter_mut().find(|(i, _)| *i == item) {
            Some((_, group)) => group.push((key, pos, target)),
            None => groups.push((item, vec![(key, pos, target)])),
        }
    }
    let mut done = Vec::new();
    for (item, group) in groups {
        if !keep_going() || !hold(bot, item).await {
            for &(key, pos, _) in &group {
                if key == lead && keep_going() {
                    build.failed(name, key, pos, "couldn't get the item", Duration::from_secs(15));
                }
                build.release(key);
            }
            continue;
        }
        let spots: Vec<(BlockPos, BlockState)> = group.iter().map(|&(_, pos, target)| (pos, target)).collect();
        let outcomes = place::place_many(bot, &spots, &swarm.placement, per_tick).await;
        for (&(key, pos, target), outcome) in group.iter().zip(outcomes) {
            let own = key == lead;
            match outcome {
                // Done only if it fully matches; a first slab of a double slab stays listed.
                place::Outcome::Placed if bot.world().is_ok_and(|w| w.read().get_block_state(pos).is_some_and(|s| place::matches(s, target))) => {
                    done.push((key, Work::Placed));
                    continue;
                }
                place::Outcome::Placed => {}
                place::Outcome::Wrong(what) => {
                    tracing::info!(build = %build.name, x = pos.x, y = pos.y, z = pos.z, block = place::block_id(target), what, "placed wrong; breaking it to retry");
                    // Break the wrongly placed block; the next try uses the next rule.
                    let _ = crate::survival::mine_block(&bot, pos).await;
                    build.failed(name, key, pos, outcome.reason(), Duration::from_secs(1));
                }
                // The server hasn't answered (yet).
                place::Outcome::Failed => build.unanswered(name, key, pos),
                place::Outcome::InTheWay if own => build.failed(name, key, pos, outcome.reason(), Duration::from_secs(2)),
                other if own => build.failed(name, key, pos, other.reason(), Duration::from_secs(15)),
                _ => {}
            }
            build.release(key);
        }
    }
    build.complete(&done);
}

/// Fetch everything still short from the supply chests in one trip; if they have nothing,
/// say what's missing (at most every 90 seconds per build) and wait.
async fn restock(bot: &Client, state: &State, build: &Build, tell: &impl Fn(&str), missing: HashMap<ItemKind, u32>, keep_going: &impl Fn() -> bool) {
    let got = supply::withdraw(bot, state, &missing, keep_going).await;
    let total: u32 = got.values().sum();
    if total > 0 {
        tracing::info!(build = %build.name, items = total, "restocked from supply chests");
        return;
    }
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
        let text: Vec<String> = list.iter().take(8).map(|(k, n)| format!("{n} {}", k.to_str().trim_start_matches("minecraft:"))).collect();
        tell(&format!("Build {} needs: {}. Put them in a supply chest or give them to me.", build.name, text.join(", ")));
    }
    bot.wait_ticks(200).await;
}

/// The inventory is full: put what the rest of the build doesn't use into the supply chests,
/// so restocking and pickups have room. Gear, food and torches stay (see `is_kept`), and so do
/// the first kind of throwaway block, for scaffolding and plugs. Returns whether it went to a
/// chest (time passed, so the caller looks at the world afresh).
async fn deposit_spare(bot: &Client, state: &State, build: &Build, inventory: &HashMap<ItemKind, u32>, keep_going: &impl Fn() -> bool) -> bool {
    // Before the first scan nothing is known to be spare.
    let Some(needed) = build.needed_items() else { return false };
    let throwaway = THROWAWAY.iter().copied().find(|k| inventory.contains_key(k));
    let spare = |s: &ItemStack| !s.is_empty() && !is_kept(s) && !needed.contains(&s.kind()) && Some(s.kind()) != throwaway;
    if supply::inventory_count(bot, &spare) == 0 {
        return false;
    }
    *state.activity.lock() = format!("dropping off spare items ({})", build.name);
    match supply::put_matching(bot, state, &spare, None, None, keep_going).await {
        Some(n) => tracing::info!(build = %build.name, items = n, "inventory full; dropped off what the build doesn't need"),
        None => tracing::info!(build = %build.name, "inventory full and no supply chest to drop things off in"),
    }
    true
}

/// Tell the requester every 10%.
fn report_progress(build: &Build, tell: &impl Fn(&str)) {
    let pct = build.percent();
    let step = pct / 10 * 10;
    let mut inner = build.inner.lock();
    if step > inner.last_reported_pct && step < 100 {
        inner.last_reported_pct = step;
        drop(inner);
        tell(&format!("{} is {step}% done ({}).", build.name, build.progress()));
    }
}
