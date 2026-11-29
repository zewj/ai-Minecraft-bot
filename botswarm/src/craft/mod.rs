//! Crafting, smelting and replacing broken tools.
//!
//! The recipes are a built-in table ([`recipes`]): servers no longer send them. Ingredients
//! go into the grid with pickup clicks (a stack, one right click per item for part of one)
//! and the result comes out with a shift-click, which crafts as many as the grid holds.
//! Recipes that fit 2x2 use the inventory's own grid; the rest need a crafting table, which
//! is found nearby, placed from the inventory, or crafted. Missing ingredients come from the
//! supply chests first.
//!
//! - [`recipes`]: the recipe table and planning (logs -> planks -> sticks -> pickaxe)
//! - [`smelt`]: furnaces

mod recipes;
mod smelt;

use std::ops::RangeInclusive;

use azalea::{
    BlockPos,
    block::{BlockState, BlockStates},
    container::ContainerHandle,
    entity::inventory::Inventory,
    physics::collision::BlockWithShape,
    prelude::*,
    registry::{
        builtin::{BlockKind, ItemKind},
        item::{ItemStack, MaxStackSizeExt},
        tags::items::{AXES, PICKAXES},
    },
};
pub use recipes::item_name;
use recipes::{Counts, Ing, PlanError, Step};
pub use smelt::{smelt_job, smelt_result};

use crate::{
    build, combat,
    commands::ReplyTo,
    config, gamemode,
    nav::{self, Opts, Outcome, Target},
    place,
    state::{State, SwarmState},
    supply,
    survival::is_kept,
};

/// Ticks to wait for the server to answer a click before giving up on it.
const ANSWER_TICKS: usize = 20;

/// Craft `count` of `item` (rounded up to whole crafts), making intermediate items on the way
/// and fetching missing ingredients from the supply chests. Returns how many were made, or
/// why it couldn't ("need 2 more sticks").
pub async fn craft(bot: &Client, state: &State, item: ItemKind, count: u32, keep_going: &impl Fn() -> bool) -> Result<u32, String> {
    if count == 0 {
        return Ok(0);
    }
    let mut steps = plan_with_supplies(bot, state, item, count, keep_going).await?;
    let container = if steps.iter().any(|s| recipe_of(s).needs_table()) {
        let table = ensure_table(bot, state, keep_going).await?;
        // Making the table may have used planks the plan counted on.
        steps = plan_with_supplies(bot, state, item, count, keep_going).await?;
        open_block(bot, state, table, keep_going).await.ok_or_else(|| stopped_or(keep_going, "I couldn't open the crafting table"))?
    } else {
        bot.open_inventory().ok().flatten().ok_or("my inventory is busy (a container is open)")?
    };
    let width = if container.id() == 0 { 2 } else { 3 };
    let before = count_of(bot, item);
    let done = run(bot, &container, &steps, width, keep_going).await;
    container.close();
    // Let the closing settle so the inventory is current.
    bot.wait_ticks(2).await;
    let made = count_of(bot, item).saturating_sub(before);
    match done {
        Ok(()) => Ok(made),
        Err(_) if made > 0 && !keep_going() => Ok(made),
        Err(e) => Err(e),
    }
}

/// `craft <item> [count]` as a job.
pub async fn craft_job(bot: Client, state: State, job: u64, item: ItemKind, count: u32, reply: ReplyTo) {
    let keep_going = || state.current(job);
    let name = item_name(item);
    *state.activity.lock() = format!("crafting {count} {name}");
    let text = match craft(&bot, &state, item, count, &keep_going).await {
        _ if !keep_going() => None,
        Ok(n) => Some(format!("Crafted {n} {name}.")),
        Err(e) => Some(format!("I couldn't craft {name}: {e}.")),
    };
    if let Some(text) = text {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}

/// Tools [`ensure_tool`] can replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Pickaxe,
    /// For chopping: much faster than bare hands.
    Axe,
}

impl ToolKind {
    /// Every craftable tier, best first.
    fn tiers(self) -> [ItemKind; 5] {
        use ItemKind::*;
        match self {
            ToolKind::Pickaxe => [DiamondPickaxe, IronPickaxe, CopperPickaxe, StonePickaxe, WoodenPickaxe],
            ToolKind::Axe => [DiamondAxe, IronAxe, CopperAxe, StoneAxe, WoodenAxe],
        }
    }

    fn is(self, kind: ItemKind) -> bool {
        match self {
            ToolKind::Pickaxe => PICKAXES.contains(&kind),
            ToolKind::Axe => AXES.contains(&kind),
        }
    }
}

/// Make sure the bot has a pickaxe, crafting the best it can if not. See [`ensure_tool`].
pub async fn ensure_tools(bot: &Client, state: &State, keep_going: &impl Fn() -> bool) -> bool {
    ensure_tool(bot, state, ToolKind::Pickaxe, keep_going).await
}

/// Make sure the bot carries a `tool`. Without one (and with `crafting.auto_tools` on), craft
/// the best tier it can: diamond, iron, copper, stone, then wood. The supply chests are only
/// visited for something better than the inventory alone makes (iron or diamond), or when the
/// inventory makes nothing. Returns true if it has one now. Creative bots never need tools.
/// Checking costs nothing when the bot already has one.
pub async fn ensure_tool(bot: &Client, state: &State, tool: ToolKind, keep_going: &impl Fn() -> bool) -> bool {
    if has_tool(bot, tool) || gamemode::creative(bot) {
        return true;
    }
    if !config::get().crafting.auto_tools {
        return false;
    }
    let tiers = tool.tiers();
    let stock = inventory(bot);
    let local = tiers.iter().position(|&t| recipes::plan(&stock, t, 1).is_ok());
    let chests = !bot.resource::<SwarmState>().supply.lock().list().is_empty();
    let worth_a_trip = if chests { local.map_or(tiers.len(), |i| i.min(2)) } else { 0 };
    let tries = tiers[..worth_a_trip].iter().chain(local.map(|i| &tiers[i]));
    for &t in tries {
        if !keep_going() {
            return false;
        }
        match craft(bot, state, t, 1, keep_going).await {
            Ok(n) if n > 0 => {
                tracing::info!("crafted a new {}", item_name(t));
                tool_to_hotbar(bot, tool);
                return true;
            }
            Ok(_) => {}
            Err(e) => tracing::debug!("couldn't craft a {}: {e}", item_name(t)),
        }
    }
    has_tool(bot, tool)
}

/// Whether the inventory holds a `tool`, read in place (no copy of the inventory).
fn has_tool(bot: &Client, tool: ToolKind) -> bool {
    bot.component::<Inventory>().is_ok_and(|inv| {
        let menu = &inv.inventory_menu;
        menu.player_slots_range().any(|i| menu.slot(i).is_some_and(|s| tool.is(s.kind())))
    })
}

/// Put a `tool` from the main inventory into the hotbar, where mining's auto-tool looks.
fn tool_to_hotbar(bot: &Client, tool: ToolKind) {
    let Some(menu) = combat::player_menu(bot) else { return };
    let slots = menu.slots();
    let hotbar = menu.hotbar_slots_range();
    if hotbar.clone().any(|i| tool.is(slots[i].kind())) {
        return;
    }
    let Some(stored) = menu.player_slots_without_hotbar_range().find(|&i| tool.is(slots[i].kind())) else { return };
    let target =
        hotbar.clone().find(|&i| slots[i].is_empty()).or_else(|| hotbar.clone().rev().find(|&i| !is_kept(&slots[i])));
    if let Some(target) = target {
        combat::swap_slots(bot, stored, target);
    }
}

fn recipe_of(step: &Step) -> &'static recipes::Recipe {
    recipes::recipe(step.item).expect("planned steps have recipes")
}

fn stopped_or(keep_going: &impl Fn() -> bool, reason: &str) -> String {
    if keep_going() { reason.to_string() } else { "stopped".to_string() }
}

/// Item counts in some slots of a menu.
fn tally(slots: &[ItemStack], range: RangeInclusive<usize>) -> Counts {
    let mut counts = Counts::new();
    for s in &slots[range] {
        if let ItemStack::Present(d) = s {
            *counts.entry(d.kind).or_default() += d.count as u32;
        }
    }
    counts
}

/// What the bot carries.
fn inventory(bot: &Client) -> Counts {
    combat::player_menu(bot).map(|m| tally(&m.slots(), m.player_slots_range())).unwrap_or_default()
}

fn count_of(bot: &Client, item: ItemKind) -> u32 {
    supply::inventory_count(bot, &|s: &ItemStack| s.kind() == item)
}

/// Plan crafting `count` of `item`, fetching once from the supply chests what the inventory lacks.
async fn plan_with_supplies(bot: &Client, state: &State, item: ItemKind, count: u32, keep_going: &impl Fn() -> bool) -> Result<Vec<Step>, String> {
    let mut fetched = false;
    loop {
        match recipes::plan(&inventory(bot), item, count) {
            Ok(steps) => return Ok(steps),
            Err(PlanError::Unknown(_)) => return Err(format!("I don't know a recipe for {}", item_name(item))),
            Err(PlanError::Missing(missing)) => {
                if fetched || !keep_going() || !fetch(bot, state, &missing, keep_going).await {
                    return Err(recipes::describe_missing(&missing));
                }
                fetched = true;
            }
        }
    }
}

/// Take missing ingredients from the supply chests, or what they're made of (logs for
/// planks) when the chests have none. False if nothing came (or there are no supply chests).
async fn fetch(bot: &Client, state: &State, missing: &[(Ing, u32)], keep_going: &impl Fn() -> bool) -> bool {
    if bot.resource::<SwarmState>().supply.lock().list().is_empty() {
        return false;
    }
    let mut got_any = false;
    for &(ing, n) in missing {
        if !keep_going() {
            break;
        }
        let Some(got) = supply::take_matching(bot, state, &|s: &ItemStack| ing.accepts(s.kind()), Some(n), None, keep_going).await
        else {
            // No supply chest could be reached: no point trying the rest.
            return got_any;
        };
        got_any |= got > 0;
        if got < n
            && let Some((raw, count)) = recipes::raw_source(ing, n - got)
        {
            let more = supply::take_matching(bot, state, &|s: &ItemStack| raw.contains(&s.kind()), Some(count), None, keep_going).await;
            got_any |= more.is_some_and(|m| m > 0);
        }
    }
    got_any
}

/// Carry out planned crafts in an open crafting grid (`width` 2: the inventory's, 3: a table's).
async fn run(bot: &Client, c: &ContainerHandle, steps: &[Step], width: usize, keep_going: &impl Fn() -> bool) -> Result<(), String> {
    for step in steps {
        craft_step(bot, c, recipe_of(step), step.crafts, width, keep_going).await?;
    }
    Ok(())
}

/// Craft one recipe `crafts` times: fill the grid with as many crafts' worth as the stacks
/// allow, shift-click the result, repeat.
async fn craft_step(
    bot: &Client,
    c: &ContainerHandle,
    recipe: &recipes::Recipe,
    crafts: u32,
    width: usize,
    keep_going: &impl Fn() -> bool,
) -> Result<(), String> {
    let name = item_name(recipe.output);
    let cells = recipe.layout(width).ok_or_else(|| format!("{name} needs a crafting table"))?;
    // Both the inventory menu and a crafting table have the result in slot 0, the grid after it.
    let grid: Vec<usize> = (1..=width * width).collect();
    let mut left = crafts;
    while left > 0 {
        if !keep_going() {
            clear_grid(bot, c, &grid).await;
            return Err("stopped".into());
        }
        clear_grid(bot, c, &grid).await;
        let Ok(Some(menu)) = c.menu() else { return Err("the crafting grid closed".into()) };
        let mut slots = menu.slots();
        let player = menu.player_slots_range();
        let (k, kinds) = recipes::batch(&cells, &tally(&slots, player.clone()), left, |kind| kind.max_stack_size() as u32);
        if k == 0 {
            return Err(format!("ran out of ingredients for {name}"));
        }
        for (&cell, kind) in grid.iter().zip(&kinds) {
            if let Some(kind) = *kind {
                load(c, &mut slots, player.clone(), kind, cell, k);
            }
        }
        let shows_result = || c.menu().ok().flatten().is_some_and(|m| m.slots()[0].kind() == recipe.output);
        if !wait_until(bot, shows_result).await {
            clear_grid(bot, c, &grid).await;
            return Err(format!("the server didn't accept my {name} recipe"));
        }
        let before = count_in(c, recipe.output);
        c.shift_click(0usize);
        // Azalea's guess at the click moves the result but not the ingredients; the grid
        // only empties once the server has really crafted.
        let grid_empty = || c.menu().ok().flatten().is_some_and(|m| grid.iter().all(|&i| m.slots()[i].is_empty()));
        wait_until(bot, grid_empty).await;
        bot.wait_ticks(2).await;
        let made = count_in(c, recipe.output).saturating_sub(before) / recipe.count;
        if made == 0 {
            clear_grid(bot, c, &grid).await;
            return Err("my inventory is full".into());
        }
        left = left.saturating_sub(made);
    }
    Ok(())
}

/// How many of `item` the player part of an open menu holds.
fn count_in(c: &ContainerHandle, item: ItemKind) -> u32 {
    let Ok(Some(menu)) = c.menu() else { return 0 };
    tally(&menu.slots(), menu.player_slots_range()).get(&item).copied().unwrap_or(0)
}

/// Shift-click whatever is left in the grid back into the inventory.
async fn clear_grid(bot: &Client, c: &ContainerHandle, grid: &[usize]) {
    let Ok(Some(menu)) = c.menu() else { return };
    let slots = menu.slots();
    let full: Vec<usize> = grid.iter().copied().filter(|&i| !slots[i].is_empty()).collect();
    if full.is_empty() {
        return;
    }
    for i in full {
        c.shift_click(i);
    }
    bot.wait_ticks(2).await;
}

/// Poll `done` each tick for up to [`ANSWER_TICKS`].
async fn wait_until(bot: &Client, done: impl Fn() -> bool) -> bool {
    for _ in 0..ANSWER_TICKS {
        if done() {
            return true;
        }
        bot.wait_ticks(1).await;
    }
    done()
}

/// Move `n` items of `kind` from the `from` slots into `dest` with pickup clicks: a whole
/// stack goes with two left clicks, part of one with a right click per item. `slots` is the
/// menu as last read and is kept up to date. The caller makes sure `dest` has room. Returns
/// how many moved.
fn load(c: &ContainerHandle, slots: &mut [ItemStack], from: RangeInclusive<usize>, kind: ItemKind, dest: usize, n: u32) -> u32 {
    // Smallest stacks first: odd ones get used up and full stacks stay whole.
    let mut sources: Vec<usize> = from.filter(|&i| slots[i].kind() == kind).collect();
    sources.sort_by_key(|&i| slots[i].count());
    let mut moved = 0;
    for src in sources {
        if moved == n {
            break;
        }
        // Only stacks that merge with what's there (same components): a click on a
        // different item would swap them.
        if let (Some(d), Some(s)) = (slots[dest].as_present(), slots[src].as_present())
            && !s.is_same_item_and_components(d)
        {
            continue;
        }
        let have = slots[src].count() as u32;
        let take = have.min(n - moved);
        c.left_click(src);
        if take == have {
            c.left_click(dest);
        } else {
            for _ in 0..take {
                c.right_click(dest);
            }
            c.left_click(src);
        }
        if slots[dest].is_empty() {
            slots[dest] = slots[src].clone();
            set_count(&mut slots[dest], take as i32);
        } else {
            let now = slots[dest].count() + take as i32;
            set_count(&mut slots[dest], now);
        }
        set_count(&mut slots[src], (have - take) as i32);
        moved += take;
    }
    moved
}

fn set_count(stack: &mut ItemStack, count: i32) {
    if count <= 0 {
        *stack = ItemStack::Empty;
    } else if let ItemStack::Present(d) = stack {
        d.count = count;
    }
}

/// The nearest block of one of `kinds` within `radius`.
fn find_station(bot: &Client, kinds: &[BlockKind], radius: i32) -> Option<BlockPos> {
    let pos = bot.position().ok()?;
    let here = BlockPos::from(pos);
    let world = bot.world().ok()?;
    let world = world.read();
    // find_blocks walks outward by x+y+z distance; twice the radius covers the whole sphere.
    world
        .find_blocks(pos, &BlockStates::from(kinds))
        .take_while(|b| (b.x - here.x).abs() + (b.y - here.y).abs() + (b.z - here.z).abs() <= radius * 2)
        .filter(|b| b.center().distance_to(pos) <= radius as f64)
        .min_by(|a, b| a.center().distance_to(pos).total_cmp(&b.center().distance_to(pos)))
}

/// A crafting table to use: one nearby, else one from the inventory put down, else a new one.
async fn ensure_table(bot: &Client, state: &State, keep_going: &impl Fn() -> bool) -> Result<BlockPos, String> {
    if let Some(pos) = find_station(bot, &[BlockKind::CraftingTable], config::get().crafting.table_search_radius) {
        return Ok(pos);
    }
    if count_of(bot, ItemKind::CraftingTable) == 0 {
        let steps = plan_with_supplies(bot, state, ItemKind::CraftingTable, 1, keep_going)
            .await
            .map_err(|e| format!("there's no crafting table nearby and I can't make one ({e})"))?;
        let inv = bot.open_inventory().ok().flatten().ok_or("my inventory is busy (a container is open)")?;
        let done = run(bot, &inv, &steps, 2, keep_going).await;
        inv.close();
        bot.wait_ticks(2).await;
        done?;
    }
    place_station(bot, ItemKind::CraftingTable, BlockKind::CraftingTable)
        .await
        .ok_or_else(|| "I couldn't find a spot to put a crafting table down".to_string())
}

/// Spots around the feet, nearest first, where a block can go on the ground.
const AROUND: [(i32, i32); 12] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1), (2, 0), (-2, 0), (0, 2), (0, -2)];

/// Put `block` down next to the bot from the `item` it carries. Returns where.
async fn place_station(bot: &Client, item: ItemKind, block: BlockKind) -> Option<BlockPos> {
    let feet = BlockPos::from(bot.position().ok()?);
    let world = bot.world().ok()?;
    let spots: Vec<BlockPos> = {
        let world = world.read();
        let solid = |p: BlockPos| world.get_block_state(p).is_some_and(|s| !s.is_collision_shape_empty());
        let air = |p: BlockPos| world.get_block_state(p).is_some_and(|s| s.is_air());
        [0, 1, -1]
            .into_iter()
            .flat_map(|dy| AROUND.iter().map(move |&(dx, dz)| BlockPos::new(feet.x + dx, feet.y + dy, feet.z + dz)))
            .filter(|&p| air(p) && solid(p.down(1)) && !place::bot_inside(bot, p))
            .take(6)
            .collect()
    };
    if spots.is_empty() || !build::hold(bot, item).await {
        return None;
    }
    let swarm = bot.resource::<SwarmState>();
    for spot in spots {
        place::place(bot, spot, BlockState::from(block), &swarm.placement).await;
        if world.read().get_block_state(spot).is_some_and(|s| BlockKind::from(s) == block) {
            return Some(spot);
        }
        if count_of(bot, item) == 0 {
            break;
        }
    }
    None
}

/// Walk up to a block (table, furnace) and open it.
async fn open_block(bot: &Client, state: &State, pos: BlockPos, keep_going: &impl Fn() -> bool) -> Option<ContainerHandle> {
    if nav::go(bot, state, Target::Reach(pos), Opts::job(60), keep_going).await != Outcome::Arrived || !keep_going() {
        return None;
    }
    // Placing leaves the bot sneaking, and a sneaking click places the held item instead.
    if bot.crouching() {
        let _ = bot.set_crouching(false);
        bot.wait_ticks(1).await;
    }
    bot.look_at(pos.center());
    bot.open_container_at(pos).await.ok().flatten()
}
