//! `farm [radius]`: harvest ripe crops around where the order was given and plant them again.
//! Bots on the same farm share it through the swarm's claimed-blocks list.

use std::{
    collections::HashSet,
    str::FromStr,
    sync::atomic::Ordering::SeqCst,
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    prelude::*,
    registry::builtin::{BlockKind, ItemKind},
};

use crate::{
    combat, commands::ReplyTo, gamemode, nav, outbox::say, place,
    state::{Mode, State, SwarmState},
    supply, survival,
};

/// (crop block, ripe age, seed item that plants it)
const CROPS: [(BlockKind, &str, ItemKind); 5] = [
    (BlockKind::Wheat, "7", ItemKind::WheatSeeds),
    (BlockKind::Carrots, "7", ItemKind::Carrot),
    (BlockKind::Potatoes, "7", ItemKind::Potato),
    (BlockKind::Beetroots, "3", ItemKind::BeetrootSeeds),
    (BlockKind::NetherWart, "3", ItemKind::NetherWart),
];

fn crop(kind: BlockKind) -> Option<(&'static str, ItemKind)> {
    CROPS.iter().find(|(k, ..)| *k == kind).map(|(_, age, seed)| (*age, *seed))
}

pub fn ripe(state: BlockState) -> bool {
    crop(state.as_block_kind()).is_some_and(|(age, _)| state.get_property("age") == Some(age))
}

pub async fn run(bot: Client, state: State, job: u64, center: Vec3, radius: i32, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let swarm = bot.resource::<SwarmState>();
    *state.mode.lock() = Mode::Farm;
    let mut harvested = 0u32;
    let mut skip: HashSet<BlockPos> = HashSet::new();
    loop {
        if state.job.load(SeqCst) != job {
            return;
        }
        if state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
            continue;
        }
        *state.activity.lock() = format!("farming, {harvested} harvested");
        survival::eat_if_needed(bot.clone(), state.clone()).await;
        if bot.position().is_err() {
            state.end_job(job, false);
            return;
        }
        let full = combat::player_menu(&bot).is_some_and(|m| m.slots()[9..=44].iter().all(|i| !i.is_empty()));
        if full && !gamemode::creative(&bot) && !supply::deposit(&bot, &state, &keep_going).await {
            let msg = "My inventory is full and there's no supply chest with room. Send give, or add one with supply add x y z.";
            match &reply {
                Some(r) => r.send(&state, msg),
                None => say(&state, msg),
            }
            break;
        }
        let Some(target) = next_ripe(&bot, &swarm, center, radius, &skip) else {
            // Nothing ripe: check again in a few seconds.
            *state.activity.lock() = format!("farming, waiting for crops ({harvested} harvested)");
            bot.wait_ticks(100).await;
            skip.clear();
            continue;
        };
        let planted = harvest_and_replant(&bot, &state, target, &keep_going).await;
        swarm.claimed.lock().remove(&target);
        match planted {
            Some(()) => harvested += 1,
            None if keep_going() => {
                skip.insert(target);
            }
            None => {}
        }
    }
    state.end_job(job, bot.position().is_ok());
}

/// The nearest ripe crop in the farm area that no other bot is on, claimed.
fn next_ripe(bot: &Client, swarm: &SwarmState, center: Vec3, radius: i32, skip: &HashSet<BlockPos>) -> Option<BlockPos> {
    let me = bot.position().ok()?;
    let world = bot.world().ok()?;
    let world = world.read();
    let c = BlockPos::from(center);
    let mut claimed = swarm.claimed.lock();
    let mut best: Option<(f64, BlockPos)> = None;
    for x in -radius..=radius {
        for z in -radius..=radius {
            for y in -4..=4 {
                let p = BlockPos::new(c.x + x, c.y + y, c.z + z);
                if claimed.contains(&p) || skip.contains(&p) {
                    continue;
                }
                if world.get_block_state(p).is_some_and(ripe) {
                    let d = p.center().distance_to(me);
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, p));
                    }
                }
            }
        }
    }
    let (_, p) = best?;
    claimed.insert(p);
    Some(p)
}

async fn harvest_and_replant(bot: &Client, state: &State, pos: BlockPos, keep_going: &impl Fn() -> bool) -> Option<()> {
    let kind = bot.world().ok()?.read().get_block_state(pos)?.as_block_kind();
    let (_, seed) = crop(kind)?;
    if nav::go(bot, state, nav::Target::Stand(pos, place::REACH - 0.5), nav::Opts::walk(30), keep_going).await != nav::Outcome::Arrived {
        return None;
    }
    bot.look_at(pos.center());
    crate::survival::mine_block(&bot, pos).await;
    // Walk onto it so the drops are picked up.
    nav::go(bot, state, nav::Target::Near(pos.center(), 0.8), nav::Opts::walk(4), keep_going).await;
    bot.wait_ticks(4).await;
    // Plant again: seeds first from the hotbar or inventory.
    let have = combat::player_menu(bot).is_some_and(|m| m.slots()[9..=44].iter().any(|i| i.kind() == seed));
    let holding = if have { crate::build::hold(bot, seed).await } else { gamemode::conjure(bot, seed).await };
    if !holding {
        return Some(()); // Harvested, nothing to replant with.
    }
    let young = BlockState::from(BlockKind::from_str(kind.to_str()).unwrap_or(kind));
    let rules = bot.resource::<SwarmState>().placement;
    let _ = place::place(bot, pos, young, &rules).await;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{Transform, block_state};

    #[test]
    fn only_full_grown_crops_are_ripe() {
        let s = |n: &str, age: &str| block_state(n, &[("age".into(), age.into())], Transform::default()).unwrap();
        assert!(ripe(s("wheat", "7")));
        assert!(!ripe(s("wheat", "6")));
        assert!(ripe(s("beetroots", "3")));
        assert!(!ripe(s("oak_sapling", "0")));
    }
}
