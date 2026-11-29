//! One bot's share of a build: take a task, go there, do it, report.

use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use azalea::{BlockPos, prelude::*, registry::builtin::ItemKind};

use super::{Build, Task, classify::clearable};
use crate::{
    combat,
    commands::ReplyTo,
    fly, gamemode, jobs,
    nav::{self, Opts, Outcome as NavOutcome, Target},
    outbox::say,
    place,
    state::{State, SwarmState},
    supply,
    survival::{eat_if_needed, is_kept, is_tool},
};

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
        *state.activity.lock() = format!("building {} {}", build.name, build.progress());
        report_progress(&build, &tell);
        if !creative {
            eat_if_needed(bot.clone(), state.clone()).await;
            if last_gear.elapsed() > Duration::from_secs(5) {
                combat::manage_gear(&bot, &state);
                last_gear = Instant::now();
            }
        }
        let inventory = inventory_counts(&bot);
        let solo = swarm.solo();
        let others = swarm.others(&name);
        let task = build.next(&world.read(), me, &name, &others, &inventory, creative, solo);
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
                *state.activity.lock() = format!("walking to the build site {} {}", build.name, build.progress());
                nav::go(&bot, &state, Target::Stand(pos, 24.), Opts::job(60), &keep_going).await;
            }
            Task::Restock(missing) => restock(&bot, &state, &build, &tell, missing, &keep_going).await,
            Task::Mine(key, pos) => {
                let walked = nav::go(&bot, &state, Target::Reach(pos), Opts::job(30), &keep_going).await;
                if walked == NavOutcome::Arrived && keep_going() {
                    bot.look_at(pos.center());
                    let _ = bot.mine_with_auto_tool(pos).await;
                }
                let cleared = world.read().get_block_state(pos).is_some_and(|s| !clearable(s));
                if cleared {
                    build.complete(key);
                } else {
                    if keep_going() {
                        let reason = if walked == NavOutcome::Arrived { "couldn't dig it" } else { "couldn't get there" };
                        build.failed(&name, key, pos, reason, Duration::from_secs(20));
                    }
                    build.release(key);
                }
            }
            Task::Place(key, pos, target, item) => {
                let outcome = place_one(&bot, &state, &swarm, pos, target, item, &keep_going).await;
                match outcome {
                    // Done only if it fully matches; a first slab of a double slab stays listed.
                    Some(place::Outcome::Placed)
                        if world.read().get_block_state(pos).is_some_and(|s| place::matches(s, target)) =>
                    {
                        build.complete(key);
                        continue;
                    }
                    Some(place::Outcome::Placed) => {}
                    Some(place::Outcome::Wrong(what)) => {
                        tracing::info!(build = %build.name, x = pos.x, y = pos.y, z = pos.z, block = place::block_id(target), what, "placed wrong; breaking it to retry");
                        // Break the wrongly placed block; the next try uses the next rule.
                        let _ = bot.mine_with_auto_tool(pos).await;
                    }
                    Some(place::Outcome::InTheWay) => build.failed(&name, key, pos, place::Outcome::InTheWay.reason(), Duration::from_secs(2)),
                    Some(other) => build.failed(&name, key, pos, other.reason(), Duration::from_secs(15)),
                    None if keep_going() => build.failed(&name, key, pos, "couldn't get there", Duration::from_secs(20)),
                    None => {}
                }
                build.release(key);
            }
            Task::Toggle(key, pos) => {
                nav::go(&bot, &state, Target::Stand(pos, place::REACH - 0.3), Opts::job(30), &keep_going).await;
                hold_nothing(&bot).await;
                let toggled = place::toggle(&bot, pos).await;
                if toggled && build.matches_now(key, &world.read()) {
                    build.complete(key);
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

/// Get within reach and place one block. `None` if the bot couldn't get there or get the item.
async fn place_one(
    bot: &Client,
    state: &State,
    swarm: &SwarmState,
    pos: BlockPos,
    target: azalea::block::BlockState,
    item: ItemKind,
    keep_going: &impl Fn() -> bool,
) -> Option<place::Outcome> {
    let walked = nav::go(bot, state, Target::Stand(pos, place::REACH - 0.3), Opts::job(30), keep_going).await;
    if walked != NavOutcome::Arrived || !keep_going() {
        return None;
    }
    if !hold(bot, item).await {
        return None;
    }
    Some(place::place(bot, pos, target, &swarm.placement).await)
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
