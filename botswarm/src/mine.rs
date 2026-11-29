//! `mine <blocks> [count]` (and `chop`): find blocks, dig to them, mine them, pick up the
//! drops. Bots that got the same order share one count and never go for the same block.

use std::{
    collections::HashSet,
    str::FromStr,
    sync::atomic::{AtomicI64, Ordering::SeqCst},
    sync::Arc,
};

use azalea::{
    BlockPos,
    block::BlockState,
    block::BlockStates,
    physics::collision::BlockWithShape,
    prelude::*,
    registry::{builtin::BlockKind, tags::blocks::LOGS, tags::items::PICKAXES},
};

use crate::{
    combat,
    commands::ReplyTo,
    gamemode,
    nav::{self, Opts, Outcome, Target},
    outbox::say,
    state::{State, SwarmState},
    supply,
    survival::eat_if_needed,
};

pub struct Targets {
    pub label: String,
    kinds: HashSet<BlockKind>,
}

impl Targets {
    /// A comma-separated list of block ids and aliases.
    pub fn parse(spec: &str) -> Result<Targets, String> {
        let mut kinds = HashSet::new();
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let alias: &[&str] = match part.to_ascii_lowercase().as_str() {
                "logs" | "wood" | "trees" => {
                    kinds.extend(LOGS.iter().copied());
                    continue;
                }
                "diamonds" | "diamond" => &["diamond_ore", "deepslate_diamond_ore"],
                "iron" => &["iron_ore", "deepslate_iron_ore"],
                "coal" => &["coal_ore", "deepslate_coal_ore"],
                "gold" => &["gold_ore", "deepslate_gold_ore", "nether_gold_ore"],
                "redstone" => &["redstone_ore", "deepslate_redstone_ore"],
                "lapis" => &["lapis_ore", "deepslate_lapis_ore"],
                "emerald" | "emeralds" => &["emerald_ore", "deepslate_emerald_ore"],
                "copper" => &["copper_ore", "deepslate_copper_ore"],
                "quartz" => &["nether_quartz_ore"],
                "debris" | "netherite" => &["ancient_debris"],
                "stone" | "cobblestone" => &["stone", "cobblestone", "deepslate", "cobbled_deepslate"],
                "ores" => &[
                    "coal_ore", "deepslate_coal_ore", "iron_ore", "deepslate_iron_ore", "copper_ore", "deepslate_copper_ore",
                    "gold_ore", "deepslate_gold_ore", "redstone_ore", "deepslate_redstone_ore", "lapis_ore", "deepslate_lapis_ore",
                    "diamond_ore", "deepslate_diamond_ore", "emerald_ore", "deepslate_emerald_ore", "nether_quartz_ore",
                    "nether_gold_ore", "ancient_debris",
                ],
                _ => {
                    let kind = BlockKind::from_str(part).map_err(|_| format!("unknown block '{part}'"))?;
                    if matches!(kind, BlockKind::Air | BlockKind::Bedrock | BlockKind::Water | BlockKind::Lava) {
                        return Err(format!("can't mine {part}"));
                    }
                    kinds.insert(kind);
                    continue;
                }
            };
            kinds.extend(alias.iter().map(|id| BlockKind::from_str(id).expect("alias ids are valid")));
        }
        if kinds.is_empty() {
            return Err("name at least one block".into());
        }
        Ok(Targets { label: spec.to_ascii_lowercase(), kinds })
    }
}

/// How many blocks are still wanted, shared by every bot on the order. Unlimited when `None`.
pub struct Quota {
    remaining: Option<AtomicI64>,
    mined: AtomicI64,
}

impl Quota {
    pub fn new(count: Option<u32>) -> Self {
        Quota { remaining: count.map(|c| AtomicI64::new(c as i64)), mined: AtomicI64::new(0) }
    }

    pub fn done(&self) -> bool {
        self.remaining.as_ref().is_some_and(|r| r.load(SeqCst) <= 0)
    }

    fn progress(&self) -> String {
        let mined = self.mined.load(SeqCst);
        match &self.remaining {
            Some(r) => format!("{mined}/{}", mined + r.load(SeqCst).max(0)),
            None => format!("{mined} so far"),
        }
    }
}

/// Pickaxe tier a block needs to drop anything: 1 stone, 2 iron, 3 diamond. Wood and gold
/// pickaxes are tier 0. Covers the blocks where the bot would otherwise waste its time.
fn needed_tier(kind: BlockKind) -> Option<u8> {
    let id = kind.to_str().trim_start_matches("minecraft:");
    let tier = if matches!(id, "obsidian" | "crying_obsidian" | "ancient_debris" | "netherite_block" | "respawn_anchor") {
        3
    } else if id.contains("diamond_ore") || id.contains("emerald_ore") || id.contains("redstone_ore")
        || (id.contains("gold_ore") && id != "nether_gold_ore")
    {
        2
    } else if id.contains("iron_ore") || id.contains("copper_ore") || id.contains("lapis_ore") {
        1
    } else if BlockState::from(kind).behavior().requires_correct_tool_for_drops {
        0
    } else {
        return None;
    };
    Some(tier)
}

fn pickaxe_tier(bot: &Client) -> Option<u8> {
    let menu = combat::player_menu(bot)?;
    menu.slots()[menu.player_slots_range()]
        .iter()
        .filter(|i| PICKAXES.contains(&i.kind()))
        .map(|i| match i.kind().to_str().trim_start_matches("minecraft:") {
            s if s.starts_with("netherite") || s.starts_with("diamond") => 3,
            s if s.starts_with("iron") => 2,
            s if s.starts_with("stone") || s.starts_with("copper") => 1,
            _ => 0,
        })
        .max()
}

const TIER_NAMES: [&str; 4] = ["any", "stone", "iron", "diamond"];

pub async fn run(bot: Client, state: State, job: u64, targets: Arc<Targets>, quota: Arc<Quota>, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let tell = |msg: &str| {
        if let Some(r) = &reply {
            r.send(&state, msg)
        }
    };
    let swarm = bot.resource::<SwarmState>();
    let mut skip = HashSet::new();
    let mut kinds = targets.kinds.clone();
    let mut explored = 0;
    let mut finished_msg = None;
    let online = loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break true;
        }
        if bot.position().is_err() {
            break false;
        }
        if quota.done() {
            finished_msg = Some(format!("Done mining {} ({}).", targets.label, quota.progress()));
            break true;
        }
        *state.activity.lock() = format!("mining {} {}", targets.label, quota.progress());
        // Creative players don't get hungry, don't need tools, and get no drops to carry.
        let creative = gamemode::creative(&bot);
        if !creative {
            eat_if_needed(bot.clone(), state.clone()).await;
            combat::manage_gear(&bot, &state);
        }
        if !keep_going() {
            continue;
        }
        if !creative && inventory_full(&bot) {
            if !supply::deposit(&bot, &state, &keep_going).await {
                finished_msg = Some("My inventory is full and there's no supply chest with room. Send give, or add one with supply add x y z.".into());
                break true;
            }
            continue;
        }
        // Drop kinds this bot can't harvest, and say so once.
        let tier = if creative { Some(3) } else { pickaxe_tier(&bot) };
        let unharvestable: Vec<BlockKind> =
            kinds.iter().copied().filter(|k| needed_tier(*k).is_some_and(|need| tier.is_none_or(|t| t < need))).collect();
        for k in &unharvestable {
            kinds.remove(k);
            let need = needed_tier(*k).unwrap_or(0) as usize;
            let what = if need == 0 { "a pickaxe".to_string() } else { format!("a {} pickaxe or better", TIER_NAMES[need]) };
            tell(&format!("I need {what} to mine {}.", k.to_str().trim_start_matches("minecraft:")));
        }
        if kinds.is_empty() {
            break true;
        }

        let Ok(next) = next_block(&bot, &swarm, &kinds, &skip) else { break false };
        let Some(block) = next else {
            // Nothing loaded nearby: wander out in a straight line to load new chunks, like
            // Baritone's mine does, a few times before giving up.
            if explored >= 6 {
                finished_msg = Some(format!("I can't find any more {} around here ({}).", targets.label, quota.progress()));
                break true;
            }
            explored += 1;
            if let Ok(pos) = bot.position() {
                let angle = (explored as f64) * 2.4 + (bot.username().len() as f64);
                let (x, z) = (pos.x + angle.cos() * 64., pos.z + angle.sin() * 64.);
                *state.activity.lock() = format!("looking for {} {}", targets.label, quota.progress());
                nav::go(&bot, &state, Target::XZ(x as i32, z as i32), Opts::job(60), &keep_going).await;
            }
            continue;
        };
        explored = 0;
        let mined = mine_one(&bot, &state, block, creative, &keep_going).await;
        swarm.claimed.lock().remove(&block);
        if mined {
            quota.mined.fetch_add(1, SeqCst);
            if let Some(r) = &quota.remaining {
                r.fetch_sub(1, SeqCst);
            }
        } else if keep_going() {
            skip.insert(block);
        }
    };
    if state.job.load(SeqCst) == job
        && let Some(msg) = finished_msg
    {
        match &reply {
            Some(r) => r.send(&state, &msg),
            None => say(&state, msg),
        }
    }
    state.end_job(job, online);
}

fn inventory_full(bot: &Client) -> bool {
    // shortcut: counts only empty slots, so it stops a little early while stacks still have room.
    combat::player_menu(bot).is_some_and(|m| m.slots()[9..=44].iter().all(|i| !i.is_empty()))
}

/// Walk (digging if needed) to a block, mine it and pick up the drop. False if unreachable.
async fn mine_one(bot: &Client, state: &State, block: BlockPos, creative: bool, keep_going: &impl Fn() -> bool) -> bool {
    if nav::go(bot, state, Target::Reach(block), Opts::job(40), keep_going).await != Outcome::Arrived || !keep_going() {
        return false;
    }
    bot.look_at(block.center());
    let _ = bot.mine_with_auto_tool(block).await;
    let gone = bot.world().is_ok_and(|w| w.read().get_block_state(block).is_some_and(|s| s.is_collision_shape_empty()));
    if gone && !creative && keep_going() {
        // Step into the hole (or under it, for logs up a tree) so the drop gets picked up.
        let quick = Opts { timeout: std::time::Duration::from_secs(4), ..Opts::job(4) };
        if nav::go(bot, state, Target::Block(block), quick, keep_going).await != Outcome::Arrived {
            nav::go(bot, state, Target::XZ(block.x, block.z), quick, keep_going).await;
        }
    }
    gone
}

/// Nearest wanted block within 64 blocks that no other bot is mining, claimed for this bot.
fn next_block(bot: &Client, swarm: &SwarmState, kinds: &HashSet<BlockKind>, skip: &HashSet<BlockPos>) -> eyre::Result<Option<BlockPos>> {
    let pos = bot.position()?;
    let here = BlockPos::from(pos);
    let world = bot.world()?;
    let world = world.read();
    let states = BlockStates::from(kinds);
    // A lone bot has nobody to share with: skip the claims.
    if swarm.solo() {
        return Ok(world
            .find_blocks(pos, &states)
            .take_while(|b| (b.x - here.x).abs() + (b.y - here.y).abs() + (b.z - here.z).abs() <= 110)
            .filter(|b| b.center().distance_to(pos) < 64.)
            .find(|b| !skip.contains(b)));
    }
    let mut claimed = swarm.claimed.lock();
    // find_blocks walks outward by x+y+z distance; 110 covers every block within 64 in a straight line.
    let found = world
        .find_blocks(pos, &states)
        .take_while(|b| (b.x - here.x).abs() + (b.y - here.y).abs() + (b.z - here.z).abs() <= 110)
        .filter(|b| b.center().distance_to(pos) < 64.)
        .find(|b| !claimed.contains(b) && !skip.contains(b));
    if let Some(b) = found {
        claimed.insert(b);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_ids_parse() {
        let t = Targets::parse("diamonds,iron_ore").unwrap();
        assert!(t.kinds.contains(&BlockKind::DeepslateDiamondOre));
        assert!(t.kinds.contains(&BlockKind::IronOre));
        assert!(Targets::parse("logs").unwrap().kinds.contains(&BlockKind::OakLog));
        assert!(Targets::parse("bedrock").is_err());
        assert!(Targets::parse("not_a_block").is_err());
    }

    #[test]
    fn harvest_tiers() {
        assert_eq!(needed_tier(BlockKind::DiamondOre), Some(2));
        assert_eq!(needed_tier(BlockKind::DeepslateIronOre), Some(1));
        assert_eq!(needed_tier(BlockKind::Obsidian), Some(3));
        assert_eq!(needed_tier(BlockKind::Stone), Some(0));
        assert_eq!(needed_tier(BlockKind::OakLog), None);
    }

    #[test]
    fn shared_quota_counts_down() {
        let q = Quota::new(Some(2));
        assert!(!q.done());
        q.mined.fetch_add(2, SeqCst);
        q.remaining.as_ref().unwrap().fetch_sub(2, SeqCst);
        assert!(q.done());
        assert_eq!(q.progress(), "2/2");
    }
}
