//! `mine here branch|strip`, `mine stairs` and `tunnel`: tunnels and staircases dug block by
//! block, taking ores off the walls (not in `tunnel`), lighting the way and keeping lava,
//! water and drops out.
//!
//! Movement is one block at a time with [`nav::go`] to a known spot inside the tunnel, so no
//! long path searches; the digging itself is done here, where it can be checked first.

use std::{
    collections::{HashSet, VecDeque},
    sync::atomic::Ordering::SeqCst,
    time::Instant,
};

use azalea::{
    BlockPos,
    block::{BlockState, fluid_state::FluidState},
    physics::collision::BlockWithShape,
    prelude::*,
    registry::builtin::{BlockKind, ItemKind},
};

use super::{
    FULL_MSG, Targets, eta_note, inventory_full, mine_one, needed_tier,
    pattern::{Dir, Layout, Pattern, TunnelStep, dir_name, falls, family, light_within, plan, right, snap_yaw, stair_step, tunnel_slice},
    pickaxe_tier, vein_around,
};
use crate::{
    build::hold,
    combat,
    commands::ReplyTo,
    config, gamemode,
    nav::{self, Opts, Outcome, Target},
    outbox::say,
    place,
    state::{State, SwarmState},
    supply,
    survival::eat_if_needed,
};

/// The bot's facing, snapped to north, south, east or west.
pub fn facing(bot: &Client) -> Dir {
    bot.direction().map(|d| snap_yaw(d.y_rot())).unwrap_or(super::pattern::SOUTH)
}

const FACES: [(i32, i32, i32); 6] = [(0, 1, 0), (0, -1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)];

fn faces(p: BlockPos) -> impl Iterator<Item = BlockPos> {
    FACES.iter().map(move |(x, y, z)| BlockPos::new(p.x + x, p.y + y, p.z + z))
}

fn state_at(bot: &Client, pos: BlockPos) -> Option<BlockState> {
    bot.world().ok()?.read().get_block_state(pos)
}

fn wet(s: BlockState) -> bool {
    !FluidState::from(s).is_empty()
}

/// Space a player can walk through: nothing to bump into and no fluid.
fn open(s: BlockState) -> bool {
    s.is_collision_shape_empty() && !wet(s)
}

fn solid(bot: &Client, pos: BlockPos) -> bool {
    state_at(bot, pos).is_some_and(|s| !s.is_collision_shape_empty())
}

/// Blocks worth spending on a plug, best first. Never gravel or sand: they'd fall out.
const FILLERS: [(ItemKind, BlockKind); 11] = [
    (ItemKind::Cobblestone, BlockKind::Cobblestone),
    (ItemKind::CobbledDeepslate, BlockKind::CobbledDeepslate),
    (ItemKind::Netherrack, BlockKind::Netherrack),
    (ItemKind::Dirt, BlockKind::Dirt),
    (ItemKind::Stone, BlockKind::Stone),
    (ItemKind::Deepslate, BlockKind::Deepslate),
    (ItemKind::Andesite, BlockKind::Andesite),
    (ItemKind::Diorite, BlockKind::Diorite),
    (ItemKind::Granite, BlockKind::Granite),
    (ItemKind::Tuff, BlockKind::Tuff),
    (ItemKind::Blackstone, BlockKind::Blackstone),
];

const TORCHES: [(ItemKind, BlockKind); 3] = [
    (ItemKind::Torch, BlockKind::Torch),
    (ItemKind::SoulTorch, BlockKind::SoulTorch),
    (ItemKind::CopperTorch, BlockKind::CopperTorch),
];

/// The first of `items` the bot carries.
fn carried(bot: &Client, items: &[(ItemKind, BlockKind)]) -> Option<(ItemKind, BlockKind)> {
    let menu = combat::player_menu(bot)?;
    let slots = &menu.slots()[menu.player_slots_range()];
    items.iter().copied().find(|(item, _)| slots.iter().any(|s| s.kind() == *item))
}

fn gives_light(kind: BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Torch
            | BlockKind::WallTorch
            | BlockKind::SoulTorch
            | BlockKind::SoulWallTorch
            | BlockKind::CopperTorch
            | BlockKind::CopperWallTorch
            | BlockKind::Lantern
            | BlockKind::SoulLantern
            | BlockKind::Glowstone
            | BlockKind::SeaLantern
            | BlockKind::Shroomlight
            | BlockKind::JackOLantern
    )
}

/// Fill each of `spots` that has no collision box (fluid, air) with a throwaway block. In
/// creative one is conjured. True if every spot ends up solid.
async fn fill(bot: &Client, spots: &[BlockPos]) -> bool {
    let filler = carried(bot, &FILLERS).or_else(|| gamemode::creative(bot).then_some(FILLERS[0]));
    let swarm = bot.resource::<SwarmState>();
    for &spot in spots {
        if solid(bot, spot) {
            continue;
        }
        let Some((item, block)) = filler else { return false };
        if !hold(bot, item).await {
            return false;
        }
        place::place(bot, spot, BlockState::from(block), &swarm.placement).await;
    }
    spots.iter().all(|&s| solid(bot, s))
}

/// Fluid in or next to `cells`, apart from blocks in `open_already` (where the bot is).
fn fluid_near(bot: &Client, cells: &[BlockPos], open_already: &[BlockPos]) -> Vec<BlockPos> {
    let Ok(world) = bot.world() else { return Vec::new() };
    let world = world.read();
    let mut out: Vec<BlockPos> = Vec::new();
    for &c in cells {
        for n in std::iter::once(c).chain(faces(c)) {
            if !open_already.contains(&n) && !out.contains(&n) && world.get_block_state(n).is_some_and(wet) {
                out.push(n);
            }
        }
    }
    out
}

/// How many open blocks are under `pos` before the ground, up to `max` (also `max` when the
/// chunk below isn't loaded). Fluid counts as ground here; [`fluid_near`] deals with it.
fn drop_below(bot: &Client, pos: BlockPos, max: i32) -> i32 {
    let Ok(world) = bot.world() else { return max };
    let world = world.read();
    for d in 1..=max {
        match world.get_block_state(pos.down(d)) {
            Some(s) if !open(s) => return d - 1,
            Some(_) => {}
            None => return max,
        }
    }
    max
}

/// Dig `cells` out (top down) until all are open, digging again whatever gravel or sand
/// falls in. False if something can't be mined (bedrock) or the job stopped.
async fn clear(bot: &Client, cells: &[BlockPos], keep_going: &impl Fn() -> bool) -> bool {
    for _ in 0..12 {
        let top = cells.iter().max_by_key(|c| c.y).copied();
        let loose = top.and_then(|t| state_at(bot, t.up(1))).is_some_and(|s| falls(BlockKind::from(s)));
        let mut dug = false;
        for &c in cells {
            if !keep_going() {
                return false;
            }
            let Some(s) = state_at(bot, c) else {
                // The chunk hasn't arrived yet.
                bot.wait_ticks(10).await;
                dug = true;
                continue;
            };
            if s.is_collision_shape_empty() {
                continue;
            }
            if s.behavior().destroy_time < 0. {
                return false;
            }
            bot.look_at(c.center());
            let _ = crate::survival::mine_block(&bot, c).await;
            super::wait_mined(bot, c).await;
            dug = true;
        }
        if !dug {
            return true;
        }
        // Let anything loosened above land before looking again.
        bot.wait_ticks(if loose { 20 } else { 2 }).await;
    }
    cells.iter().all(|&c| state_at(bot, c).is_some_and(|s| s.is_collision_shape_empty()))
}

enum Dug {
    Open,
    /// Fluid that couldn't be plugged, or gravel that would fall on the bot.
    Unsafe,
    /// Something unbreakable.
    Failed,
    Interrupted,
}

/// Open `cells` without letting lava or water in: plug fluid next to them first, and check
/// again afterwards for fluid that was hidden behind them.
async fn dig_safely(bot: &Client, cells: &[BlockPos], open_already: &[BlockPos], keep_going: &impl Fn() -> bool) -> Dug {
    // A gravel block over a block right above the bot would come down on its head.
    let overhead = cells.iter().any(|c| {
        open_already.contains(&c.down(1)) && state_at(bot, c.up(1)).is_some_and(|s| falls(BlockKind::from(s)))
    });
    if overhead {
        return Dug::Unsafe;
    }
    let fluid = fluid_near(bot, cells, open_already);
    if !fluid.is_empty() && !fill(bot, &fluid).await {
        return Dug::Unsafe;
    }
    if !clear(bot, cells, keep_going).await {
        return if keep_going() { Dug::Failed } else { Dug::Interrupted };
    }
    let fluid = fluid_near(bot, cells, open_already);
    if !fluid.is_empty() {
        let inside = fluid.iter().any(|f| cells.contains(f));
        if !fill(bot, &fluid).await || inside {
            return Dug::Unsafe;
        }
    }
    Dug::Open
}

/// A torch on the floor at `spot`, unless there's light within `every - 1` blocks already.
/// Only with torches the bot carries, even in creative. True if the spot is lit now.
async fn light(bot: &Client, spot: BlockPos, every: i32) -> bool {
    let Some((item, block)) = carried(bot, &TORCHES) else { return false };
    {
        let Ok(world) = bot.world() else { return false };
        let world = world.read();
        if light_within(spot, every - 1, |p| world.get_block_state(p).is_some_and(|s| gives_light(BlockKind::from(s)))) {
            return true;
        }
        let floor = world.get_block_state(spot.down(1)).is_some_and(|s| !s.is_collision_shape_empty());
        if !floor || !world.get_block_state(spot).is_some_and(|s| s.is_air()) {
            return false;
        }
    }
    if !hold(bot, item).await {
        return false;
    }
    let swarm = bot.resource::<SwarmState>();
    let placed = place::place(bot, spot, BlockState::from(block), &swarm.placement).await;
    matches!(placed, place::Outcome::Placed | place::Outcome::Wrong(_))
}

fn ore_kinds() -> HashSet<BlockKind> {
    Targets::parse("ores").expect("the ores alias parses").kinds
}

/// Ores touching `cells` that the bot can harvest.
fn exposed_ores(bot: &Client, cells: &[BlockPos], ores: &HashSet<BlockKind>, creative: bool) -> Vec<BlockPos> {
    let tier = if creative { Some(3) } else { pickaxe_tier(bot) };
    let Ok(world) = bot.world() else { return Vec::new() };
    let world = world.read();
    let mut out = Vec::new();
    for &c in cells {
        for n in faces(c) {
            let Some(kind) = world.get_block_state(n).map(BlockKind::from) else { continue };
            if ores.contains(&kind) && harvestable(kind, tier) && !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

fn harvestable(kind: BlockKind, tier: Option<u8>) -> bool {
    needed_tier(kind).is_none_or(|need| tier.is_some_and(|t| t >= need))
}

/// Mine the ore at `pos` and the rest of its vein. Returns how many blocks were mined.
async fn take_ore(bot: &Client, state: &State, pos: BlockPos, ores: &HashSet<BlockKind>, creative: bool, keep_going: &impl Fn() -> bool) -> u32 {
    let Some(kind) = state_at(bot, pos).map(BlockKind::from) else { return 0 };
    if !mine_one(bot, state, pos, creative, keep_going).await {
        return 0;
    }
    let mut mined = 1;
    let tier = if creative { Some(3) } else { pickaxe_tier(bot) };
    for b in vein_around(bot, pos, kind, |_, k| ores.contains(&k) && harvestable(k, tier)) {
        if !keep_going() {
            break;
        }
        let still = state_at(bot, b).is_some_and(|s| family(BlockKind::from(s)) == family(kind));
        if still && mine_one(bot, state, b, creative, keep_going).await {
            mined += 1;
        }
    }
    mined
}

/// Eat, sort gear and empty a full inventory into the supply chests. Err with the reason
/// when the job can't go on.
async fn upkeep(bot: &Client, state: &State, keep_going: &impl Fn() -> bool) -> Result<(), String> {
    if gamemode::creative(bot) {
        return Ok(());
    }
    if pickaxe_tier(bot).is_none() && !(crate::craft::ensure_tools(bot, state, keep_going).await && pickaxe_tier(bot).is_some()) {
        return Err("I need a pickaxe to dig tunnels (and couldn't craft one).".into());
    }
    eat_if_needed(bot.clone(), state.clone()).await;
    combat::manage_gear(bot, state);
    if keep_going() && inventory_full(bot) && !supply::deposit(bot, state, keep_going).await && keep_going() {
        return Err(FULL_MSG.into());
    }
    Ok(())
}

fn finish(bot: &Client, state: &State, job: u64, online: bool, msg: Option<String>, reply: &Option<ReplyTo>) {
    if state.job.load(SeqCst) == job
        && let Some(msg) = msg
    {
        tracing::info!(bot = %bot.username(), "{msg}");
        match reply {
            Some(r) => r.send(state, &msg),
            None => say(state, msg),
        }
    }
    state.end_job(job, online);
}

/// A walk of a block or two inside the tunnel: no flying in a 1x2 hole.
fn tunnel_walk(secs: u64) -> Opts {
    Opts { fly: false, ..Opts::walk(secs) }
}

/// Dig a branch or strip mine from `origin` (the bot's feet) toward `dir`, at `origin`'s
/// height, taking every ore that shows up in the walls. Tunnel blocks already open are
/// skipped, so the same command picks up where it left off.
pub async fn branch(bot: Client, state: State, job: u64, origin: BlockPos, dir: Dir, pattern: Pattern, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let steps = plan(pattern, origin, dir, Layout::from_config());
    let total = steps.len() as u32;
    let every = config::get().mining.torch_every;
    let ores = ore_kinds();
    let what = format!("{} mining", pattern.name());
    let started = Instant::now();
    let mut blocked: HashSet<BlockPos> = HashSet::new();
    let (mut i, mut dug, mut found, mut skipped, mut misses, mut since_torch) = (0usize, 0u32, 0u32, 0u32, 0u32, 0i32);
    let (online, msg) = loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break (true, None);
        }
        let Ok(pos) = bot.position() else { break (false, None) };
        let Some(&step) = steps.get(i) else {
            let skips = if skipped > 0 { format!(" ({skipped} spots left alone for lava, water or drops)") } else { String::new() };
            let (x, y, z) = (origin.x, origin.y, origin.z);
            break (true, Some(format!("Done {what} {} from {x} {y} {z}: {dug} blocks dug, {found} ores{skips}.", dir_name(dir))));
        };
        if let Err(e) = upkeep(&bot, &state, &keep_going).await {
            break (true, Some(e));
        }
        if !keep_going() {
            continue;
        }
        let left = total - i as u32;
        *state.activity.lock() = format!("{what} {i}/{total} blocks, {found} ores{}", eta_note(&state, dug, dug + left, started));

        // Past a spot that was too dangerous: nothing beyond it can be reached.
        if blocked.contains(&step.from) {
            blocked.insert(step.cell);
            i += 1;
            continue;
        }
        let cells = [step.cell.up(1), step.cell];
        let floor = solid(&bot, step.cell.down(1));
        if floor && cells.iter().all(|&c| state_at(&bot, c).is_some_and(open)) {
            // Dug on an earlier run.
            i += 1;
            continue;
        }
        // Usually one block back; after a trip to the chests or a resume, the way in.
        let far = pos.distance_to(step.from.center()) > 8.;
        let walk = if far { Opts::walk(120) } else { tunnel_walk(20) };
        if BlockPos::from(pos) != step.from && nav::go(&bot, &state, Target::Block(step.from), walk, &keep_going).await != Outcome::Arrived
        {
            if !keep_going() {
                continue;
            }
            misses += 1;
            if misses >= 3 {
                let f = step.from;
                break (true, Some(format!("I can't get back into the tunnel at {} {} {}.", f.x, f.y, f.z)));
            }
            continue;
        }
        misses = 0;
        let ok = match dig_safely(&bot, &cells, &[step.from, step.from.up(1)], &keep_going).await {
            Dug::Interrupted => continue,
            // Keep the tunnel level: a hole in the floor gets filled, or the tunnel ends here.
            Dug::Open => floor || fill(&bot, &[step.cell.down(1)]).await,
            Dug::Unsafe | Dug::Failed => false,
        };
        i += 1;
        if !ok {
            tracing::info!(bot = %bot.username(), x = step.cell.x, y = step.cell.y, z = step.cell.z, "tunnel blocked");
            blocked.insert(step.cell);
            skipped += 1;
            continue;
        }
        dug += 1;
        let creative = gamemode::creative(&bot);
        for ore in exposed_ores(&bot, &cells, &ores, creative) {
            if !keep_going() {
                break;
            }
            found += take_ore(&bot, &state, ore, &ores, creative, &keep_going).await;
        }
        since_torch += 1;
        if every > 0 && since_torch >= every && light(&bot, step.cell, every).await {
            since_torch = 0;
        }
    };
    finish(&bot, &state, job, online, msg, &reply);
}

/// Dig a 1-wide staircase (one block down or up per block forward, three blocks of
/// headroom) from where the bot stands to `target_y`, heading the way it faces. Lava, water,
/// bedrock or a deep drop ahead that can't be plugged turns it 90 degrees.
pub async fn stairs(bot: Client, state: State, job: u64, target_y: i32, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let every = config::get().mining.torch_every;
    let ores = ore_kinds();
    let started = Instant::now();
    let mut dir = facing(&bot);
    let mut stand: Option<BlockPos> = None;
    let (mut done, mut found, mut turns, mut misses, mut since_torch) = (0u32, 0u32, 0u32, 0u32, 0i32);
    let (online, msg) = loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break (true, None);
        }
        let Ok(pos) = bot.position() else { break (false, None) };
        let feet = BlockPos::from(pos);
        if let Err(e) = upkeep(&bot, &state, &keep_going).await {
            break (true, Some(e));
        }
        if !keep_going() {
            continue;
        }
        // Back onto the stairs after mining an ore or a trip to the chests.
        if let Some(back) = stand
            && back != feet
        {
            if nav::go(&bot, &state, Target::Block(back), tunnel_walk(60), &keep_going).await != Outcome::Arrived && keep_going() {
                misses += 1;
                if misses >= 3 {
                    break (true, Some(format!("I can't get back to the stairs at {} {} {}.", back.x, back.y, back.z)));
                }
            }
            continue;
        }
        if feet.y == target_y {
            break (true, Some(format!("Reached y={target_y} at {} {}: {done} steps, {found} ores.", feet.x, feet.z)));
        }
        let to_go = (feet.y - target_y).unsigned_abs();
        *state.activity.lock() = format!("stairs to y={target_y}, {to_go} to go{}", eta_note(&state, done, done + to_go, started));

        let step = stair_step(feet, dir, target_y < feet.y);
        let depth = drop_below(&bot, step.feet, 4);
        let blocked = match dig_safely(&bot, &step.clear, &[feet, feet.up(1)], &keep_going).await {
            Dug::Interrupted => continue,
            // A drop of up to 3 is only a short fall; deeper ones need a floor first.
            Dug::Open => depth > 0 && !fill(&bot, &[step.feet.down(1)]).await && depth > 3,
            Dug::Unsafe | Dug::Failed => true,
        };
        if blocked {
            turns += 1;
            if turns >= 4 {
                let (x, y, z) = (feet.x, feet.y, feet.z);
                break (true, Some(format!("Every way on from {x} {y} {z} has lava, water, gravel overhead, bedrock or a drop; stopped there.")));
            }
            dir = right(dir);
            tracing::info!(bot = %bot.username(), dir = dir_name(dir), "stairs turning");
            continue;
        }
        let quick = Opts { dig: false, escalate: false, ..tunnel_walk(10) };
        nav::go(&bot, &state, Target::Block(step.feet), quick, &keep_going).await;
        let Ok(now) = bot.position().map(BlockPos::from) else { continue };
        // Landing a little lower (a small cave) still counts: carry on from there.
        if now.x != step.feet.x || now.z != step.feet.z || now.y > step.feet.y {
            if keep_going() {
                misses += 1;
                if misses >= 3 {
                    break (true, Some(format!("I can't step to {} {} {}.", step.feet.x, step.feet.y, step.feet.z)));
                }
            }
            continue;
        }
        misses = 0;
        turns = 0;
        done += 1;
        stand = Some(now);
        let creative = gamemode::creative(&bot);
        for ore in exposed_ores(&bot, &step.clear, &ores, creative) {
            if !keep_going() {
                break;
            }
            found += take_ore(&bot, &state, ore, &ores, creative, &keep_going).await;
        }
        since_torch += 1;
        if every > 0 && since_torch >= every && light(&bot, feet, every).await {
            since_torch = 0;
        }
    };
    finish(&bot, &state, job, online, msg, &reply);
}

/// `tunnel [height width depth]` arguments, checked like Baritone's (at least 2 high, 1 wide,
/// 1 deep), and no higher than the bot can reach from the column behind: `None` for the
/// plain 1x2 tunnel that goes on until stopped.
pub fn parse_tunnel_size(args: &[&str]) -> Result<Option<(u32, u32, u32)>, String> {
    match args {
        [] => Ok(None),
        [h, w, d] => {
            let num = |s: &str| s.parse::<u32>().map_err(|_| format!("'{s}' isn't a number"));
            let (h, w, d) = (num(h)?, num(w)?, num(d)?);
            if !(2..=6).contains(&h) {
                return Err("the height must be 2 to 6".into());
            }
            if !(1..=32).contains(&w) {
                return Err("the width must be 1 to 32".into());
            }
            if !(1..=10_000).contains(&d) {
                return Err("the depth must be 1 to 10000".into());
            }
            Ok(Some((h, w, d)))
        }
        _ => Err("tunnel [height width depth], e.g. tunnel 3 3 20".into()),
    }
}

/// Dig a straight tunnel the way the bot faces (Baritone's `tunnel`): 1 wide and 2 high until
/// stopped, or `size` (height, width, depth) from the bot's own column like Baritone's sized
/// tunnel. Lava and water are plugged, gravel dug until it stops falling, holes in the floor
/// filled and torches placed every `mining.torch_every` blocks.
pub async fn tunnel(bot: Client, state: State, job: u64, size: Option<(u32, u32, u32)>, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let Ok(origin) = bot.position().map(BlockPos::from) else {
        state.end_job(job, false);
        return;
    };
    let dir = facing(&bot);
    let (height, width) = size.map_or((2, 1), |(h, w, _)| (h as i32, w as i32));
    let depth = size.map(|(_, _, d)| d as i32);
    let every = config::get().mining.torch_every;
    let what = match size {
        Some((h, w, d)) => format!("{h}x{w}x{d} tunnel"),
        None => "tunnel".to_string(),
    };
    let started = Instant::now();
    // The sized tunnel clears the bot's own column too (Baritone clears from its feet); the
    // plain one starts with the block ahead.
    let mut n = if size.is_some() { 0 } else { 1 };
    let mut queue: VecDeque<TunnelStep> = tunnel_slice(origin, dir, n, width, height).into();
    let mut blocked: HashSet<BlockPos> = HashSet::new();
    let (mut dug, mut skipped, mut misses, mut since_torch) = (0u32, 0u32, 0u32, 0i32);
    let (online, msg) = loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break (true, None);
        }
        let Ok(pos) = bot.position() else { break (false, None) };
        let Some(step) = queue.front().cloned() else {
            // A slice done: light it, then on to the next.
            since_torch += 1;
            if every > 0 && since_torch >= every && light(&bot, super::pattern::offset(origin, dir, n), every).await {
                since_torch = 0;
            }
            n += 1;
            if depth.is_some_and(|d| n > d) {
                let skips = if skipped > 0 { format!(" ({skipped} spots left alone for lava, water or bedrock)") } else { String::new() };
                break (true, Some(format!("Done digging the {what} heading {}: {dug} blocks dug{skips}.", dir_name(dir))));
            }
            queue = tunnel_slice(origin, dir, n, width, height).into();
            continue;
        };
        if let Err(e) = upkeep(&bot, &state, &keep_going).await {
            break (true, Some(e));
        }
        if !keep_going() {
            continue;
        }
        *state.activity.lock() = match depth {
            Some(d) => format!("{what} heading {}, {n}/{d}{}", dir_name(dir), eta_note(&state, n as u32, d as u32, started)),
            None => format!("{what} heading {}, {n} blocks", dir_name(dir)),
        };
        // Behind a spot that was too dangerous: nothing past it can be reached.
        if blocked.contains(&step.stand) {
            blocked.extend(step.cells.iter().copied());
            queue.pop_front();
            continue;
        }
        let floor = solid(&bot, step.floor);
        if floor && step.cells.iter().all(|&c| state_at(&bot, c).is_some_and(open)) {
            queue.pop_front();
            continue;
        }
        let walk = if pos.distance_to(step.stand.center()) > 8. { Opts::walk(120) } else { tunnel_walk(20) };
        if BlockPos::from(pos) != step.stand && nav::go(&bot, &state, Target::Block(step.stand), walk, &keep_going).await != Outcome::Arrived {
            if !keep_going() {
                continue;
            }
            misses += 1;
            if misses >= 3 {
                let s = step.stand;
                break (true, Some(format!("I can't get back into the tunnel at {} {} {}.", s.x, s.y, s.z)));
            }
            continue;
        }
        misses = 0;
        let ok = match dig_safely(&bot, &step.cells, &[step.stand, step.stand.up(1)], &keep_going).await {
            Dug::Interrupted => continue,
            // Keep the floor level: a hole gets filled, or the tunnel can't go on there.
            Dug::Open => floor || fill(&bot, &[step.floor]).await,
            Dug::Unsafe | Dug::Failed => false,
        };
        queue.pop_front();
        if !ok {
            let c = step.cells[step.cells.len() - 1];
            if depth.is_none() {
                let (x, y, z) = (c.x, c.y, c.z);
                break (true, Some(format!("Stopped the tunnel at {x} {y} {z}: lava, water, gravel overhead, bedrock or a hole I couldn't fill ({dug} blocks dug).")));
            }
            tracing::info!(bot = %bot.username(), x = c.x, y = c.y, z = c.z, "tunnel blocked");
            blocked.extend(step.cells.iter().copied());
            skipped += 1;
            continue;
        }
        dug += step.cells.len() as u32;
    };
    finish(&bot, &state, job, online, msg, &reply);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_sizes_parse() {
        assert_eq!(parse_tunnel_size(&[]), Ok(None));
        assert_eq!(parse_tunnel_size(&["3", "2", "10"]), Ok(Some((3, 2, 10))));
        assert!(parse_tunnel_size(&["1", "1", "10"]).is_err());
        assert!(parse_tunnel_size(&["2", "0", "10"]).is_err());
        assert!(parse_tunnel_size(&["2", "1"]).is_err());
        assert!(parse_tunnel_size(&["2", "x", "3"]).is_err());
    }
}
