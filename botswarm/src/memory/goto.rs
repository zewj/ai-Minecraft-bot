//! `goto <block>` and `find <block>` (Baritone's GetToBlockProcess and #find): the nearest
//! block of a kind, loaded or remembered, and a walk to it that gives up on unreachable ones
//! and tries the next.

use std::{
    collections::{HashSet, VecDeque},
    sync::atomic::Ordering::SeqCst,
};

use azalea::{BlockPos, block::BlockStates, physics::collision::BlockWithShape, prelude::*, registry::builtin::BlockKind};

use super::{Spiral, beds, explore_step, nearest_known};
use crate::{
    commands::ReplyTo,
    config, mine,
    nav::{self, Opts, Outcome, Target},
    outbox::say,
    state::State,
};

/// Block ids and the mine aliases (`diamonds`, `logs`...), plus `bed` for any colour and
/// `portal` for a nether portal.
pub fn parse_kinds(name: &str) -> Result<HashSet<BlockKind>, String> {
    match name.to_ascii_lowercase().as_str() {
        "bed" | "beds" => Ok(beds()),
        "portal" | "nether_portal" => Ok([BlockKind::NetherPortal].into_iter().collect()),
        _ => mine::Targets::parse(name).map(|t| t.kinds().clone()),
    }
}

/// Up to `n` blocks of `kinds` nearest the bot, from the loaded chunks and from memory,
/// leaving out `skip`.
fn candidates(bot: &Client, kinds: &HashSet<BlockKind>, skip: &HashSet<BlockPos>, n: usize) -> Vec<BlockPos> {
    let Ok(pos) = bot.position() else { return Vec::new() };
    let here = BlockPos::from(pos);
    let mut found: Vec<BlockPos> = Vec::new();
    if let Ok(world) = bot.world() {
        let states = BlockStates::from(kinds);
        let world = world.read();
        found.extend(world.find_blocks(here, &states).filter(|b| !skip.contains(b)).take(n * 2 + 8));
    }
    found.extend(nearest_known(bot, kinds, here, n * 2 + skip.len().min(64)).into_iter().filter(|b| !skip.contains(b)));
    found.sort_unstable_by_key(|b| ((b.center().distance_squared_to(pos) * 16.) as i64, b.x, b.y, b.z));
    found.dedup();
    found.truncate(n);
    found
}

/// `find <block>`: the nearest few known positions.
pub fn find_line(bot: &Client, name: &str) -> eyre::Result<String> {
    let kinds = parse_kinds(name).map_err(|e| eyre::eyre!(e))?;
    let found = candidates(bot, &kinds, &HashSet::new(), 5);
    if found.is_empty() {
        return Ok(format!("I don't know where any {name} is yet."));
    }
    let me = bot.position().unwrap_or_default();
    let list: Vec<String> =
        found.iter().map(|b| format!("{} {} {} ({:.0}m)", b.x, b.y, b.z, b.center().distance_to(me))).collect();
    Ok(format!("Nearest {name}: {}.", list.join(", ")))
}

/// How to stand at a block: in a portal (to use it), next to anything without a collision
/// box, or within reach of a solid one.
fn goal_for(kind: BlockKind, solid: bool, pos: BlockPos) -> Target {
    if kind == BlockKind::NetherPortal {
        Target::Block(pos)
    } else if !solid {
        Target::Near(pos.center(), 1.5)
    } else {
        Target::Reach(pos)
    }
}

/// `start` and every block connected to it face to face that `is_kind` accepts, up to
/// `limit`: one unreachable block usually means its neighbours are too (Baritone's
/// blacklistClosest).
pub fn connected(start: BlockPos, limit: usize, is_kind: impl Fn(BlockPos) -> bool) -> Vec<BlockPos> {
    let mut out = vec![start];
    let mut seen: HashSet<BlockPos> = out.iter().copied().collect();
    let mut queue = VecDeque::from([start]);
    while let Some(p) = queue.pop_front() {
        for (x, y, z) in [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)] {
            let n = BlockPos::new(p.x + x, p.y + y, p.z + z);
            if out.len() < limit && seen.insert(n) && is_kind(n) {
                out.push(n);
                queue.push_back(n);
            }
        }
    }
    out
}

fn loaded(bot: &Client, pos: BlockPos) -> bool {
    bot.world().is_ok_and(|w| w.read().get_block_state(pos).is_some())
}

/// Walk to the nearest block named `name`; unreachable ones (and blocks of the same kind
/// touching them) are left out and the next nearest tried. With nothing known it explores.
pub async fn goto_block(bot: Client, state: State, job: u64, name: String, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let finish = |msg: Option<String>, online: bool| {
        if state.job.load(SeqCst) == job
            && let Some(msg) = msg
        {
            match &reply {
                Some(r) => r.send(&state, &msg),
                None => say(&state, msg),
            }
        }
        state.end_job(job, online);
    };
    let kinds = match parse_kinds(&name) {
        Ok(k) => k,
        Err(e) => return finish(Some(e), bot.position().is_ok()),
    };
    let mut blacklist: HashSet<BlockPos> = HashSet::new();
    let mut spiral: Option<Spiral> = None;
    // The current target and the closest the bot has got to it, to tell slow from stuck.
    let mut best: Option<(BlockPos, f64)> = None;
    let (online, msg) = loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break (true, None);
        }
        let Ok(pos) = bot.position() else { break (false, None) };
        let Some(target) = candidates(&bot, &kinds, &blacklist, 1).first().copied() else {
            if !config::get().mining.explore_for_blocks {
                let gave_up = if blacklist.is_empty() { "" } else { " I couldn't reach the ones I knew of." };
                break (true, Some(format!("I don't know where any {name} is.{gave_up}")));
            }
            *state.activity.lock() = format!("looking for {name}");
            let spiral = spiral.get_or_insert_with(|| Spiral::around_block(pos.x.floor() as i32, pos.z.floor() as i32));
            if explore_step(&bot, &state, spiral, &keep_going).await.is_none() {
                bot.wait_ticks(20).await;
            }
            continue;
        };
        *state.activity.lock() = format!("going to the {name} at {} {} {}", target.x, target.y, target.z);
        let dist = target.center().distance_to(pos);
        if best.is_none_or(|(t, d)| t != target || dist < d - 4.) {
            best = Some((target, dist));
        }
        let outcome = if !loaded(&bot, target) {
            // Remembered from a chunk that isn't loaded: head that way until it is, then
            // check it's still there.
            let walk = nav::go(&bot, &state, Target::XZ(target.x, target.z), Opts::job(120), &|| keep_going() && !loaded(&bot, target)).await;
            if walk == Outcome::Interrupted && keep_going() { Outcome::TimedOut } else { walk }
        } else {
            let (kind, solid) = bot
                .world()
                .ok()
                .and_then(|w| w.read().get_block_state(target))
                .map(|s| (BlockKind::from(s), !s.is_collision_shape_empty()))
                .unwrap_or((BlockKind::Air, true));
            nav::go(&bot, &state, goal_for(kind, solid, target), Opts::job(120), &keep_going).await
        };
        match outcome {
            Outcome::Arrived if loaded(&bot, target) && candidates_contains(&bot, &kinds, target) => {
                break (true, Some(format!("Arrived at the {name} at {} {} {}.", target.x, target.y, target.z)));
            }
            Outcome::Arrived => {}
            Outcome::Interrupted => {}
            Outcome::TimedOut if bot.position().is_ok_and(|p| best.is_some_and(|(_, d)| target.center().distance_to(p) < d - 4.)) => {}
            Outcome::Stuck | Outcome::TimedOut => {
                tracing::info!(bot = %bot.username(), x = target.x, y = target.y, z = target.z, "can't reach {name}, trying the next");
                let world = bot.world().ok();
                let same = |p: BlockPos| {
                    world.as_ref().is_some_and(|w| w.read().get_block_state(p).is_some_and(|s| kinds.contains(&BlockKind::from(s))))
                };
                blacklist.extend(connected(target, 64, same));
                best = None;
            }
        }
    };
    finish(msg, online);
}

/// Whether the block at `pos` is (still) one of `kinds`.
fn candidates_contains(bot: &Client, kinds: &HashSet<BlockKind>, pos: BlockPos) -> bool {
    bot.world().is_ok_and(|w| w.read().get_block_state(pos).is_some_and(|s| kinds.contains(&BlockKind::from(s))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_names_parse() {
        assert!(parse_kinds("chest").unwrap().contains(&BlockKind::Chest));
        assert!(parse_kinds("crafting_table").unwrap().contains(&BlockKind::CraftingTable));
        assert!(parse_kinds("diamonds").unwrap().contains(&BlockKind::DeepslateDiamondOre));
        assert!(parse_kinds("bed").unwrap().contains(&BlockKind::BlueBed));
        assert!(parse_kinds("portal").unwrap().contains(&BlockKind::NetherPortal));
        assert!(parse_kinds("no_such_block").is_err());
    }

    #[test]
    fn goals_fit_the_block() {
        let p = BlockPos::new(1, 2, 3);
        assert_eq!(goal_for(BlockKind::NetherPortal, false, p), Target::Block(p));
        assert_eq!(goal_for(BlockKind::Chest, true, p), Target::Reach(p));
        assert!(matches!(goal_for(BlockKind::Torch, false, p), Target::Near(..)));
    }

    #[test]
    fn unreachable_blocks_take_their_neighbours_along() {
        let group: HashSet<BlockPos> = [BlockPos::new(0, 0, 0), BlockPos::new(1, 0, 0), BlockPos::new(1, 1, 0), BlockPos::new(5, 0, 0)].into();
        let found = connected(BlockPos::new(0, 0, 0), 64, |p| group.contains(&p));
        assert_eq!(found.len(), 3);
        assert!(!found.contains(&BlockPos::new(5, 0, 0)));
        assert_eq!(connected(BlockPos::new(0, 0, 0), 2, |p| group.contains(&p)).len(), 2);
    }
}
