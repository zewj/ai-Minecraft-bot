//! `mine <blocks> [count]` (and `chop`): find blocks, dig to them, mine them, pick up the
//! drops, then the rest of the vein. Bots that got the same order share one count and never
//! go for the same block. Blocks in loaded chunks come first, then remembered ones (see
//! [`crate::memory`]); with neither, the bot explores outward chunk by chunk.
//!
//! - [`tunnel`]: branch and strip mines, staircases, `tunnel`
//! - [`pattern`]: the geometry behind them (tunnel layouts, stair steps, veins)

mod pattern;
mod tunnel;

use std::{
    collections::HashSet,
    str::FromStr,
    sync::atomic::{AtomicI64, Ordering::SeqCst},
    sync::Arc,
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    block::BlockStates,
    ecs::prelude::With,
    entity::{
        Position,
        metadata::{Item, ItemItem},
    },
    physics::collision::BlockWithShape,
    prelude::*,
    registry::{
        builtin::{BlockKind, ItemKind},
        tags::blocks::LOGS,
        tags::items::PICKAXES,
    },
};
pub use pattern::{Pattern, dir_name, parse_dir};
use pattern::{eta, family};
pub use tunnel::{branch, facing, parse_tunnel_size, stairs, tunnel};

use crate::{
    combat,
    commands::ReplyTo,
    config, gamemode,
    memory::{self, Spiral},
    nav::{self, Opts, Outcome, Target},
    outbox::say,
    state::{State, SwarmState},
    supply,
    survival::eat_if_needed,
};

const FULL_MSG: &str = "My inventory is full and there's no supply chest with room. Send give, or add one with supply add x y z.";

/// How far (on any axis) from the first block a vein is followed.
const VEIN_RADIUS: i32 = 8;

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

    pub fn kinds(&self) -> &HashSet<BlockKind> {
        &self.kinds
    }
}

/// The items blocks of `kinds` drop: the block itself where it has an item, and what ores and
/// a few others give instead. Used to pick up drops lying around (Baritone matches drops by
/// the loot table the same way).
fn drop_items(kinds: &HashSet<BlockKind>) -> HashSet<ItemKind> {
    let mut out = HashSet::new();
    for kind in kinds {
        let id = kind.to_str().trim_start_matches("minecraft:");
        if let Ok(item) = ItemKind::from_str(id) {
            out.insert(item);
        }
        let other = match id {
            "nether_gold_ore" => ItemKind::GoldNugget,
            "nether_quartz_ore" => ItemKind::Quartz,
            "stone" => ItemKind::Cobblestone,
            "deepslate" => ItemKind::CobbledDeepslate,
            "gravel" => ItemKind::Flint,
            "grass_block" | "podzol" | "mycelium" | "dirt_path" | "farmland" => ItemKind::Dirt,
            "glowstone" => ItemKind::GlowstoneDust,
            "clay" => ItemKind::ClayBall,
            "snow" | "snow_block" => ItemKind::Snowball,
            "melon" => ItemKind::MelonSlice,
            _ if id.ends_with("coal_ore") => ItemKind::Coal,
            _ if id.ends_with("iron_ore") => ItemKind::RawIron,
            _ if id.ends_with("copper_ore") => ItemKind::RawCopper,
            _ if id.ends_with("gold_ore") => ItemKind::RawGold,
            _ if id.ends_with("redstone_ore") => ItemKind::Redstone,
            _ if id.ends_with("lapis_ore") => ItemKind::LapisLazuli,
            _ if id.ends_with("diamond_ore") => ItemKind::Diamond,
            _ if id.ends_with("emerald_ore") => ItemKind::Emerald,
            _ => continue,
        };
        out.insert(other);
    }
    out
}

/// Whether the `[mining]` height limits allow mining at `y`.
fn height_ok(y: i32) -> bool {
    let m = &config::get().mining;
    (m.min_y..=m.max_y).contains(&y)
}

/// The nearest dropped item within 16 blocks that `wanted` takes, leaving out spots in `skip`.
fn dropped_item(bot: &Client, wanted: &HashSet<ItemKind>, skip: &HashSet<BlockPos>) -> Option<Vec3> {
    let me = bot.position().ok()?;
    let item = crate::entities::nearest::<(&Position, &ItemItem), With<Item>>(bot, |(p, item): (&Position, &ItemItem)| {
        p.distance_to(me) < 16. && wanted.contains(&item.0.kind()) && !skip.contains(&BlockPos::from(**p))
    })?;
    item.position().ok()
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

    fn record_one(&self) {
        self.mined.fetch_add(1, SeqCst);
        if let Some(r) = &self.remaining {
            r.fetch_sub(1, SeqCst);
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
    let mut chunk_waits = 0;
    let mut finished_msg = None;
    let mut tried_tool = false;
    // Remembered blocks already walked to; still-there ones are found in the loaded chunks.
    let mut visited: HashSet<BlockPos> = HashSet::new();
    let drops = drop_items(&targets.kinds);
    let mut skip_items: HashSet<BlockPos> = HashSet::new();
    let mut spiral: Option<Spiral> = None;
    let mut explore_stuck = 0;
    let start = bot.position().map(BlockPos::from).unwrap_or_default();
    memory::track(&bot, &targets.kinds);
    // Chopping with bare hands is slow: craft an axe first if the logs or chests allow one.
    if !gamemode::creative(&bot) && !kinds.is_empty() && kinds.iter().all(|k| LOGS.contains(k)) {
        crate::craft::ensure_tool(&bot, &state, crate::craft::ToolKind::Axe, &keep_going).await;
    }
    let started = Instant::now();
    let mined_before = quota.mined.load(SeqCst);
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
        let mut activity = format!("mining {} {}", targets.label, quota.progress());
        if let Some(r) = &quota.remaining {
            let done = (quota.mined.load(SeqCst) - mined_before).max(0) as u32;
            activity += &eta_note(&state, done, done + r.load(SeqCst).max(0) as u32, started);
        }
        *state.activity.lock() = activity;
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
            if !supply::deposit(&bot, &state, &keep_going).await && keep_going() {
                finished_msg = Some(FULL_MSG.into());
                break true;
            }
            continue;
        }
        // A broken (or missing) pickaxe: craft a new one, once per time it goes missing.
        if !creative && pickaxe_tier(&bot).is_none() {
            if !tried_tool {
                tried_tool = true;
                crate::craft::ensure_tools(&bot, &state, &keep_going).await;
            }
        } else {
            tried_tool = false;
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

        // Drops of what's being mined lying around (from a full inventory earlier, or blocks
        // broken by something else), like Baritone's mineScanDroppedItems.
        if !creative
            && config::get().mining.scan_dropped_items
            && let Some(item) = dropped_item(&bot, &drops, &skip_items)
        {
            *state.activity.lock() = format!("picking up dropped {} {}", targets.label, quota.progress());
            let quick = Opts { timeout: Duration::from_secs(8), ..Opts::walk(8) };
            nav::go(&bot, &state, Target::Near(item, 0.8), quick, &keep_going).await;
            bot.wait_ticks(3).await;
            // One try each: an item that can't be reached (or picked up) isn't chased again.
            skip_items.insert(BlockPos::from(item));
            continue;
        }

        let Ok(next) = next_block(&bot, &swarm, &kinds, &skip) else { break false };
        let Some(block) = next else {
            // Chunks still arriving (just joined, or just walked somewhere new): wait for them
            // instead of calling the area empty.
            if !chunks_loaded(&bot) && chunk_waits < 30 {
                chunk_waits += 1;
                *state.activity.lock() = format!("waiting for chunks to look for {}", targets.label);
                bot.wait_ticks(20).await;
                continue;
            }
            chunk_waits = 0;
            // Remembered from chunks seen earlier (not in legit mode: that would be seeing
            // through walls).
            if !config::get().mining.legit_mine
                && let Some(far) = remembered(&bot, &swarm, &kinds, &skip, &visited)
            {
                *state.activity.lock() = format!("heading for {} remembered at {} {} {}", targets.label, far.x, far.y, far.z);
                let before = bot.position().map(|p| far.center().distance_to(p)).unwrap_or(f64::MAX);
                let outcome = nav::go(&bot, &state, Target::Near(far.center(), 24.), Opts::job(120), &keep_going).await;
                let after = bot.position().map(|p| far.center().distance_to(p)).unwrap_or(f64::MAX);
                match outcome {
                    Outcome::Arrived => {
                        visited.insert(far);
                        // Check it on arrival: gone (or changed) means forget it.
                        let still = bot.world().ok().and_then(|w| w.read().get_block_state(far)).map(|s| kinds.contains(&BlockKind::from(s)));
                        if still == Some(false) {
                            memory::forget(&bot, far);
                        }
                    }
                    Outcome::TimedOut if after < before - 8. => {}
                    Outcome::Interrupted => {}
                    _ if keep_going() => {
                        skip.insert(far);
                    }
                    _ => {}
                }
                continue;
            }
            // Nothing known anywhere: explore outward from where the order started, chunk by
            // chunk, skipping chunks already seen (Baritone's exploreForBlocks).
            if !config::get().mining.explore_for_blocks {
                finished_msg = Some(format!("I can't find any more {} around here ({}).", targets.label, quota.progress()));
                break true;
            }
            *state.activity.lock() = format!("looking for {} {}", targets.label, quota.progress());
            let spiral = spiral.get_or_insert_with(|| Spiral::around_block(start.x, start.z));
            match memory::explore_step(&bot, &state, spiral, &keep_going).await {
                Some(Outcome::Stuck) => {
                    explore_stuck += 1;
                    if explore_stuck >= 8 {
                        finished_msg = Some(format!("I can't find any more {} around here ({}).", targets.label, quota.progress()));
                        break true;
                    }
                }
                Some(_) => explore_stuck = 0,
                None => bot.wait_ticks(20).await,
            }
            continue;
        };
        explore_stuck = 0;
        let kind = bot.world().ok().and_then(|w| w.read().get_block_state(block)).map(BlockKind::from);
        let mined = mine_one(&bot, &state, block, creative, &keep_going).await;
        swarm.claimed.lock().remove(&block);
        if !mined {
            if keep_going() {
                skip.insert(block);
            }
            continue;
        }
        quota.record_one();
        let Some(kind) = kind else { continue };
        // The rest of the vein (or tree) before looking further afield.
        let solo = swarm.solo();
        let vein = vein_around(&bot, block, kind, |p, k| {
            kinds.contains(&k) && height_ok(p.y) && !skip.contains(&p) && (solo || !swarm.claimed.lock().contains(&p))
        });
        let legit = config::get().mining.legit_mine;
        for b in vein {
            if quota.done() || !keep_going() {
                break;
            }
            if !solo && !swarm.claimed.lock().insert(b) {
                continue;
            }
            let still = bot.world().is_ok_and(|w| {
                let w = w.read();
                // In legit mode a block deeper in the vein only counts once digging has opened it up.
                w.get_block_state(b).is_some_and(|s| kinds.contains(&BlockKind::from(s)))
                    && (!legit || memory::exposed(b, |p| w.get_block_state(p)))
            });
            let ok = still && mine_one(&bot, &state, b, creative, &keep_going).await;
            if !solo {
                swarm.claimed.lock().remove(&b);
            }
            if ok {
                quota.record_one();
            } else if still && keep_going() {
                skip.insert(b);
            }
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
    memory::untrack(&targets.kinds);
    state.end_job(job, online);
}

fn inventory_full(bot: &Client) -> bool {
    // shortcut: counts only empty slots, so it stops a little early while stacks still have room.
    combat::player_menu(bot).is_some_and(|m| m.slots()[9..=44].iter().all(|i| !i.is_empty()))
}

/// Whether the chunks around the bot have arrived: its own and those 16 blocks away each way.
fn chunks_loaded(bot: &Client) -> bool {
    let (Ok(pos), Ok(world)) = (bot.position(), bot.world()) else { return false };
    let here = BlockPos::from(pos);
    let world = world.read();
    [(0, 0), (16, 0), (-16, 0), (0, 16), (0, -16)]
        .iter()
        .all(|(dx, dz)| world.get_block_state(BlockPos::new(here.x + dx, here.y, here.z + dz)).is_some())
}

/// ", ~3m left" for a status line, or nothing until there's a rate to go by. Also records the
/// rate for the mod's overlay.
fn eta_note(state: &State, done: u32, total: u32, started: Instant) -> String {
    let minutes = started.elapsed().as_secs_f64() / 60.;
    if done >= 3 && minutes > 0. {
        let per_min = done as f64 / minutes;
        let eta = (done < total).then(|| std::time::Duration::from_secs_f64((total - done) as f64 / per_min * 60.));
        *state.rate.lock() = Some(crate::state::Rate { per_min, eta });
    }
    eta(done, total, started.elapsed()).map(|e| format!(", {e}")).unwrap_or_default()
}

/// After digging: a lagging server can take a few ticks to say the block is gone, so look a
/// few times before calling it a failure.
async fn wait_mined(bot: &Client, pos: BlockPos) -> bool {
    for _ in 0..10 {
        if bot.world().is_ok_and(|w| w.read().get_block_state(pos).is_some_and(|s| s.is_collision_shape_empty())) {
            return true;
        }
        bot.wait_ticks(1).await;
    }
    false
}

/// The rest of the vein around `start`, a block of `kind` just mined: connected blocks of the
/// same ore (deepslate or not) that `wanted` accepts, nearest first.
fn vein_around(bot: &Client, start: BlockPos, kind: BlockKind, wanted: impl Fn(BlockPos, BlockKind) -> bool) -> Vec<BlockPos> {
    let Ok(world) = bot.world() else { return Vec::new() };
    let world = world.read();
    let fam = family(kind);
    pattern::vein(start, config::get().mining.vein_limit, VEIN_RADIUS, |p| {
        world.get_block_state(p).map(BlockKind::from).is_some_and(|k| family(k) == fam && wanted(p, k))
    })
}

/// Walk (digging if needed) to a block, mine it and pick up the drop. False if unreachable.
async fn mine_one(bot: &Client, state: &State, block: BlockPos, creative: bool, keep_going: &impl Fn() -> bool) -> bool {
    if nav::go(bot, state, Target::Reach(block), Opts::job(40), keep_going).await != Outcome::Arrived || !keep_going() {
        return false;
    }
    bot.look_at(block.center());
    let _ = crate::survival::mine_block(&bot, block).await;
    let gone = wait_mined(bot, block).await;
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
/// Blocks outside the `[mining]` height limits, and in legit mode blocks the bot couldn't see,
/// don't count.
fn next_block(bot: &Client, swarm: &SwarmState, kinds: &HashSet<BlockKind>, skip: &HashSet<BlockPos>) -> eyre::Result<Option<BlockPos>> {
    let pos = bot.position()?;
    let here = BlockPos::from(pos);
    let world = bot.world()?;
    let world = world.read();
    let states = BlockStates::from(kinds);
    let legit = config::get().mining.legit_mine;
    let usable = |b: &BlockPos| height_ok(b.y) && !skip.contains(b) && (!legit || memory::exposed(*b, |p| world.get_block_state(p)));
    // find_blocks walks outward by x+y+z distance; 110 covers every block within 64 in a
    // straight line. Of the first few found, the nearest in a straight line wins.
    let nearby = || {
        world
            .find_blocks(pos, &states)
            .take_while(|b| (b.x - here.x).abs() + (b.y - here.y).abs() + (b.z - here.z).abs() <= 110)
            .filter(|b| b.center().distance_to(pos) < 64.)
    };
    let nearest = |found: Vec<BlockPos>| found.into_iter().min_by(|a, b| a.center().distance_to(pos).total_cmp(&b.center().distance_to(pos)));
    // A lone bot has nobody to share with: skip the claims.
    if swarm.solo() {
        return Ok(nearest(nearby().filter(|b| usable(b)).take(16).collect()));
    }
    let mut claimed = swarm.claimed.lock();
    let found = nearest(nearby().filter(|b| !claimed.contains(b) && usable(b)).take(16).collect());
    if let Some(b) = found {
        claimed.insert(b);
    }
    Ok(found)
}

/// The nearest remembered block of `kinds` that isn't skipped, already visited or another
/// bot's.
fn remembered(bot: &Client, swarm: &SwarmState, kinds: &HashSet<BlockKind>, skip: &HashSet<BlockPos>, visited: &HashSet<BlockPos>) -> Option<BlockPos> {
    let here = BlockPos::from(bot.position().ok()?);
    let solo = swarm.solo();
    memory::nearest_known(bot, kinds, here, 32 + skip.len().min(256))
        .into_iter()
        .find(|b| height_ok(b.y) && !skip.contains(b) && !visited.contains(b) && (solo || !swarm.claimed.lock().contains(b)))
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

    #[test]
    fn drops_of_mined_blocks() {
        let d = drop_items(Targets::parse("diamonds,stone,oak_log,nether_gold_ore").unwrap().kinds());
        assert!(d.contains(&ItemKind::Diamond));
        assert!(d.contains(&ItemKind::DiamondOre));
        assert!(d.contains(&ItemKind::Cobblestone));
        assert!(d.contains(&ItemKind::CobbledDeepslate));
        assert!(d.contains(&ItemKind::OakLog));
        assert!(d.contains(&ItemKind::GoldNugget));
        assert!(!d.contains(&ItemKind::RawGold));
    }

    #[test]
    fn default_height_limits_allow_everything() {
        assert!(height_ok(-64) && height_ok(320));
        assert!(!height_ok(-65));
    }
}
