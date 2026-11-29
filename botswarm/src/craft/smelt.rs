//! `smelt`: cooking ores, raw food, sand and the like in a furnace.
//!
//! A smoker (food) or blast furnace (ores) is used when one is nearby, since they're twice as
//! fast; otherwise a furnace, which is placed from the inventory or crafted when there's none.
//! Furnace menus have the input in slot 0, fuel in slot 1 and the result in slot 2.

use std::time::Duration;

use azalea::{
    prelude::*,
    registry::{
        builtin::{BlockKind, ItemKind},
        item::MaxStackSizeExt,
    },
};

use super::{
    count_of, find_station, inventory, item_name, load, open_block, place_station,
    recipes::{Counts, PLANKS, is_burnable_log},
    tally,
};
use crate::{
    commands::ReplyTo,
    config,
    state::{Rate, State},
    supply,
};

/// What smelting `kind` gives.
pub fn smelt_result(kind: ItemKind) -> Option<ItemKind> {
    use ItemKind::*;
    Some(match kind {
        RawIron | IronOre | DeepslateIronOre => IronIngot,
        RawGold | GoldOre | DeepslateGoldOre | NetherGoldOre => GoldIngot,
        RawCopper | CopperOre | DeepslateCopperOre => CopperIngot,
        AncientDebris => NetheriteScrap,
        CoalOre | DeepslateCoalOre => Coal,
        DiamondOre | DeepslateDiamondOre => Diamond,
        EmeraldOre | DeepslateEmeraldOre => Emerald,
        LapisOre | DeepslateLapisOre => LapisLazuli,
        RedstoneOre | DeepslateRedstoneOre => Redstone,
        NetherQuartzOre => Quartz,
        Beef => CookedBeef,
        Porkchop => CookedPorkchop,
        Chicken => CookedChicken,
        Mutton => CookedMutton,
        Rabbit => CookedRabbit,
        Cod => CookedCod,
        Salmon => CookedSalmon,
        Potato => BakedPotato,
        Kelp => DriedKelp,
        Sand | RedSand => Glass,
        Cobblestone => Stone,
        Stone => SmoothStone,
        CobbledDeepslate => Deepslate,
        StoneBricks => CrackedStoneBricks,
        Sandstone => SmoothSandstone,
        RedSandstone => SmoothRedSandstone,
        QuartzBlock => SmoothQuartz,
        Basalt => SmoothBasalt,
        Netherrack => NetherBrick,
        ClayBall => Brick,
        Clay => Terracotta,
        WetSponge => Sponge,
        Cactus => GreenDye,
        SeaPickle => LimeDye,
        ChorusFruit => PoppedChorusFruit,
        k if is_burnable_log(k) => Charcoal,
        _ => return None,
    })
}

fn is_raw_food(kind: ItemKind) -> bool {
    use ItemKind::*;
    matches!(kind, Beef | Porkchop | Chicken | Mutton | Rabbit | Cod | Salmon | Potato | Kelp)
}

/// Ores and raw metal: what a blast furnace takes.
fn is_ore(kind: ItemKind) -> bool {
    use ItemKind::*;
    matches!(kind, RawIron | RawGold | RawCopper | AncientDebris) || (kind.to_str().ends_with("_ore") && smelt_result(kind).is_some())
}

/// What a bare `smelt` cooks: things that are mostly worth having smelted (ores, raw metal,
/// raw food, sand, clay, wet sponges). Cobblestone, logs and other building or crafting
/// materials stay as they are unless named.
pub fn smelt_by_default(kind: ItemKind) -> bool {
    use ItemKind::*;
    is_ore(kind) || is_raw_food(kind) || matches!(kind, Sand | RedSand | ClayBall | WetSponge)
}

/// The blocks that can smelt `kind`, the faster special one first.
fn stations(kind: ItemKind) -> &'static [BlockKind] {
    if is_raw_food(kind) {
        &[BlockKind::Smoker, BlockKind::Furnace]
    } else if is_ore(kind) {
        &[BlockKind::BlastFurnace, BlockKind::Furnace]
    } else {
        &[BlockKind::Furnace]
    }
}

/// Seconds per item: smokers and blast furnaces are twice as fast.
fn secs_per_item(block: BlockKind) -> u32 {
    if block == BlockKind::Furnace { 10 } else { 5 }
}

/// Fuels in the order they're used, best first. Planks and logs come after these.
const FUELS: [ItemKind; 5] = [ItemKind::Coal, ItemKind::Charcoal, ItemKind::CoalBlock, ItemKind::DriedKelpBlock, ItemKind::LavaBucket];

/// Items one piece of `kind` smelts.
pub fn fuel_value(kind: ItemKind) -> Option<f32> {
    use ItemKind::*;
    Some(match kind {
        Coal | Charcoal => 8.,
        CoalBlock => 80.,
        DriedKelpBlock => 20.,
        LavaBucket => 100.,
        k if PLANKS.items.contains(&k) || is_burnable_log(k) => 1.5,
        _ => return None,
    })
}

/// The fuel to burn for `items` more items, and how many of it (as many as needed, at most
/// what there is): coal first, then other fuels, planks, and logs last, keeping `keep_logs`
/// of them for crafting unless nothing else burns. Never the item being smelted.
pub fn choose_fuel(inv: &Counts, items: u32, input: ItemKind, keep_logs: u32) -> Option<(ItemKind, u32)> {
    if items == 0 {
        return None;
    }
    let have = |k: ItemKind| if k == input { 0 } else { inv.get(&k).copied().unwrap_or(0) };
    let amount = |k: ItemKind, available: u32| {
        let value = fuel_value(k)?;
        (available > 0).then(|| ((items as f32 / value).ceil() as u32).clamp(1, available))
    };
    if let Some(found) = FUELS.iter().chain(PLANKS.items).find_map(|&k| amount(k, have(k)).map(|n| (k, n))) {
        return Some(found);
    }
    // The log kind there's most of; deterministic between kinds with equal counts.
    let mut logs: Vec<(ItemKind, u32)> = inv.iter().map(|(&k, _)| (k, have(k))).filter(|&(k, n)| n > 0 && is_burnable_log(k)).collect();
    logs.sort_by_key(|&(k, n)| (std::cmp::Reverse(n), k.to_str()));
    let total: u32 = logs.iter().map(|(_, n)| n).sum();
    let &(log, n) = logs.first()?;
    let spare = total.saturating_sub(keep_logs).min(n);
    amount(log, if spare > 0 { spare } else { n }).map(|c| (log, c))
}

/// Items the fuel in the inventory can smelt, apart from `inputs` and the logs kept back.
fn fuel_capacity(inv: &Counts, inputs: &[(ItemKind, u32)], keep_logs: u32) -> f32 {
    let mut logs = 0;
    let mut total = 0.;
    for (&k, &n) in inv {
        if inputs.iter().any(|(i, _)| *i == k) {
            continue;
        }
        if is_burnable_log(k) {
            logs += n;
        } else if let Some(v) = fuel_value(k) {
            total += v * n as f32;
        }
    }
    total + 1.5 * logs.saturating_sub(keep_logs) as f32
}

/// `smelt [item] [count]` as a job. With no item, everything [`smelt_by_default`] accepts in
/// the inventory; with an item but no count, all of it (a stack from the supply chests if the
/// inventory has none).
pub async fn smelt_job(bot: Client, state: State, job: u64, item: Option<ItemKind>, count: Option<u32>, reply: ReplyTo) {
    let keep_going = || state.current(job);
    *state.activity.lock() = "getting ready to smelt".into();
    let text = smelt(&bot, &state, item, count, &keep_going).await;
    if keep_going() {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}

async fn smelt(bot: &Client, state: &State, item: Option<ItemKind>, count: Option<u32>, keep_going: &impl Fn() -> bool) -> String {
    let inputs: Vec<(ItemKind, u32)> = match item {
        Some(item) => {
            if smelt_result(item).is_none() {
                return format!("I don't know how to smelt {}.", item_name(item));
            }
            let have = count_of(bot, item);
            let want = count.unwrap_or(if have > 0 { have } else { item.max_stack_size() as u32 });
            if have < want {
                supply::take(bot, state, item, want - have, keep_going).await;
            }
            let n = count_of(bot, item).min(want);
            if n == 0 {
                return format!("I have no {} (and the supply chests have none).", item_name(item));
            }
            vec![(item, n)]
        }
        None => {
            let mut all: Vec<(ItemKind, u32)> = inventory(bot).into_iter().filter(|&(k, _)| smelt_by_default(k)).collect();
            all.sort_by_key(|(k, _)| k.to_str());
            all
        }
    };
    if inputs.is_empty() {
        return "I have nothing to smelt (ores, raw metal, raw food, sand or clay).".into();
    }
    let keep_logs = config::get().crafting.keep_logs;
    let total: u32 = inputs.iter().map(|(_, n)| n).sum();
    let capacity = fuel_capacity(&inventory(bot), &inputs, keep_logs);
    if capacity < total as f32 {
        let coal = ((total as f32 - capacity) / 8.).ceil() as u32;
        let is_coal = |s: &azalea::registry::item::ItemStack| matches!(s.kind(), ItemKind::Coal | ItemKind::Charcoal);
        supply::take_matching(bot, state, &is_coal, Some(coal), None, keep_going).await;
    }
    let mut done = Vec::new();
    let mut problem = None;
    for &(kind, n) in &inputs {
        if !keep_going() {
            break;
        }
        let (made, err) = smelt_kind(bot, state, kind, n, keep_going).await;
        if made > 0 {
            done.push(format!("{made} {}", item_name(smelt_result(kind).expect("checked"))));
        }
        if err.is_some() {
            problem = err;
            break;
        }
    }
    let made = if done.is_empty() { "Nothing smelted".to_string() } else { format!("Smelted {}", done.join(", ")) };
    match problem {
        Some(p) => format!("{made}: {p}."),
        None => format!("{made}."),
    }
}

/// A furnace (or faster station) for `kind`: nearby, else placed from the inventory, else
/// crafted from cobblestone.
async fn furnace_for(bot: &Client, state: &State, kind: ItemKind, keep_going: &impl Fn() -> bool) -> Result<azalea::BlockPos, String> {
    let radius = config::get().crafting.furnace_search_radius;
    if let Some(pos) = stations(kind).iter().find_map(|&b| find_station(bot, &[b], radius)) {
        return Ok(pos);
    }
    if count_of(bot, ItemKind::Furnace) == 0 {
        super::craft(bot, state, ItemKind::Furnace, 1, keep_going)
            .await
            .map_err(|e| format!("there's no furnace nearby and I can't make one ({e})"))?;
    }
    place_station(bot, ItemKind::Furnace, BlockKind::Furnace).await.ok_or_else(|| "I couldn't find a spot to put a furnace down".to_string())
}

const INPUT: usize = 0;
const FUEL: usize = 1;
const RESULT: usize = 2;

/// Smelt `n` of `kind` from the inventory. Returns how many results it collected, and why it
/// stopped early, if it did. A replaced job leaves what's still cooking in the furnace.
async fn smelt_kind(bot: &Client, state: &State, kind: ItemKind, n: u32, keep_going: &impl Fn() -> bool) -> (u32, Option<String>) {
    let pos = match furnace_for(bot, state, kind, keep_going).await {
        Ok(pos) => pos,
        Err(e) => return (0, Some(e)),
    };
    let block = bot.world().ok().and_then(|w| w.read().get_block_state(pos)).map_or(BlockKind::Furnace, BlockKind::from);
    let secs = secs_per_item(block);
    let Some(c) = open_block(bot, state, pos, keep_going).await else {
        return (0, Some(if keep_going() { "I couldn't open the furnace".into() } else { "stopped".into() }));
    };
    let name = item_name(kind);
    let keep_logs = config::get().crafting.keep_logs;
    let mut want = n;
    let (mut loaded, mut made) = (0, 0);
    let mut last = (0, 0);
    let mut idle_ticks = 0;
    let result = loop {
        if !keep_going() {
            break None;
        }
        let Ok(Some(menu)) = c.menu() else { break Some("the furnace closed".to_string()) };
        let mut slots = menu.slots();
        let player = menu.player_slots_range();
        if !slots[RESULT].is_empty() {
            let had = slots[RESULT].count();
            c.shift_click(RESULT);
            bot.wait_ticks(2).await;
            let now = c.menu().ok().flatten().map_or(had, |m| m.slots()[RESULT].count());
            made += (had - now).max(0) as u32;
            if now > 0 {
                break Some("my inventory is full".into());
            }
            continue;
        }
        // A burnt-out lava bucket leaves an empty bucket in the fuel slot.
        if slots[FUEL].kind() == ItemKind::Bucket || (!slots[INPUT].is_empty() && slots[INPUT].kind() != kind) {
            let slot = if slots[FUEL].kind() == ItemKind::Bucket { FUEL } else { INPUT };
            c.shift_click(slot);
            bot.wait_ticks(2).await;
            continue;
        }
        if loaded < want {
            let room = (kind.max_stack_size() - slots[INPUT].count()).max(0) as u32;
            loaded += load(&c, &mut slots, player.clone(), kind, INPUT, (want - loaded).min(room));
            if loaded < want && tally(&slots, player.clone()).get(&kind).is_none_or(|&left| left == 0) {
                // Fewer than expected (eaten, dropped, used): smelt what there is.
                want = loaded;
            }
        }
        let queued = slots[INPUT].count().max(0) as u32;
        let fuel_kind = slots[FUEL].kind();
        let fueled = fuel_value(fuel_kind).map_or(0., |v| v * slots[FUEL].count() as f32);
        if (queued as f32) > fueled {
            let stock = tally(&slots, player.clone());
            let more = queued - fueled as u32;
            let fuel = if slots[FUEL].is_empty() {
                choose_fuel(&stock, more, kind, keep_logs)
            } else {
                // The fuel slot only takes more of the same.
                let have = stock.get(&fuel_kind).copied().unwrap_or(0);
                let value = fuel_value(fuel_kind).unwrap_or(1.);
                (have > 0 && fuel_kind != kind).then(|| (fuel_kind, ((more as f32 / value).ceil() as u32).clamp(1, have)))
            };
            if let Some((fuel, count)) = fuel {
                let room = (fuel.max_stack_size() - slots[FUEL].count()).max(0) as u32;
                load(&c, &mut slots, player.clone(), fuel, FUEL, count.min(room));
            }
        }
        if loaded >= want && slots[INPUT].is_empty() {
            break None;
        }
        let left = want.saturating_sub(made);
        *state.activity.lock() = format!("smelting {name}: {made}/{want}");
        *state.rate.lock() = Some(Rate { per_min: 60. / secs as f64, eta: Some(Duration::from_secs((left * secs) as u64)) });
        bot.wait_ticks(20).await;
        // No item cooked in well over one item's time: the furnace has gone out.
        let now = c.menu().ok().flatten().map(|m| {
            let s = m.slots();
            (s[INPUT].count(), s[RESULT].count())
        });
        let Some(now) = now else { continue };
        idle_ticks = if now == last { idle_ticks + 20 } else { 0 };
        last = now;
        if idle_ticks > secs * 20 + 60 {
            let fuel_left = c.menu().ok().flatten().is_some_and(|m| !m.slots()[FUEL].is_empty());
            if !fuel_left {
                // Take back what can't be cooked, so it isn't left behind.
                c.shift_click(INPUT);
                bot.wait_ticks(2).await;
                break Some("I ran out of fuel".into());
            }
            if idle_ticks > secs * 60 {
                break Some("the furnace isn't smelting".into());
            }
        }
    };
    if let Ok(Some(menu)) = c.menu()
        && !menu.slots()[RESULT].is_empty()
    {
        let had = menu.slots()[RESULT].count();
        c.shift_click(RESULT);
        bot.wait_ticks(2).await;
        let now = c.menu().ok().flatten().map_or(had, |m| m.slots()[RESULT].count());
        made += (had - now).max(0) as u32;
    }
    c.close();
    *state.rate.lock() = None;
    (made, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smelting_table() {
        assert_eq!(smelt_result(ItemKind::RawIron), Some(ItemKind::IronIngot));
        assert_eq!(smelt_result(ItemKind::DeepslateGoldOre), Some(ItemKind::GoldIngot));
        assert_eq!(smelt_result(ItemKind::Sand), Some(ItemKind::Glass));
        assert_eq!(smelt_result(ItemKind::Cobblestone), Some(ItemKind::Stone));
        assert_eq!(smelt_result(ItemKind::StrippedBirchWood), Some(ItemKind::Charcoal));
        assert_eq!(smelt_result(ItemKind::CrimsonStem), None, "nether stems don't burn into charcoal");
        assert_eq!(smelt_result(ItemKind::Beef), Some(ItemKind::CookedBeef));
        assert_eq!(smelt_result(ItemKind::Diamond), None);
    }

    #[test]
    fn bare_smelt_leaves_building_materials() {
        assert!(smelt_by_default(ItemKind::RawCopper));
        assert!(smelt_by_default(ItemKind::IronOre));
        assert!(smelt_by_default(ItemKind::Chicken));
        assert!(smelt_by_default(ItemKind::Sand));
        assert!(!smelt_by_default(ItemKind::Cobblestone));
        assert!(!smelt_by_default(ItemKind::OakLog));
        assert!(!smelt_by_default(ItemKind::IronIngot));
        assert_eq!(stations(ItemKind::Porkchop)[0], BlockKind::Smoker);
        assert_eq!(stations(ItemKind::RawGold)[0], BlockKind::BlastFurnace);
        assert_eq!(stations(ItemKind::Sand), &[BlockKind::Furnace]);
    }

    fn inv(items: &[(ItemKind, u32)]) -> Counts {
        items.iter().copied().collect()
    }

    #[test]
    fn fuel_prefers_coal_and_keeps_logs() {
        let stock = inv(&[(ItemKind::OakLog, 10), (ItemKind::OakPlanks, 8), (ItemKind::Coal, 5)]);
        assert_eq!(choose_fuel(&stock, 12, ItemKind::RawIron, 4), Some((ItemKind::Coal, 2)));
        assert_eq!(choose_fuel(&stock, 100, ItemKind::RawIron, 4), Some((ItemKind::Coal, 5)), "all the coal, more later");
        let wood = inv(&[(ItemKind::OakLog, 10), (ItemKind::BirchPlanks, 4)]);
        assert_eq!(choose_fuel(&wood, 3, ItemKind::Sand, 4), Some((ItemKind::BirchPlanks, 2)), "planks before logs");
        let logs = inv(&[(ItemKind::OakLog, 6)]);
        assert_eq!(choose_fuel(&logs, 30, ItemKind::Sand, 4), Some((ItemKind::OakLog, 2)), "only the spare logs");
        let few = inv(&[(ItemKind::OakLog, 3)]);
        assert_eq!(choose_fuel(&few, 3, ItemKind::Sand, 4), Some((ItemKind::OakLog, 2)), "the kept logs when nothing else burns");
        let input = inv(&[(ItemKind::OakLog, 20)]);
        assert_eq!(choose_fuel(&input, 8, ItemKind::OakLog, 0), None, "never the input");
        assert_eq!(choose_fuel(&Counts::new(), 8, ItemKind::Sand, 0), None);
        assert_eq!(choose_fuel(&inv(&[(ItemKind::LavaBucket, 2)]), 8, ItemKind::Sand, 0), Some((ItemKind::LavaBucket, 1)));
    }

    #[test]
    fn fuel_capacity_skips_inputs_and_kept_logs() {
        let stock = inv(&[(ItemKind::Coal, 2), (ItemKind::OakLog, 6), (ItemKind::Cobblestone, 64)]);
        assert_eq!(fuel_capacity(&stock, &[(ItemKind::Cobblestone, 64)], 4), 16. + 3.);
        assert_eq!(fuel_capacity(&stock, &[(ItemKind::OakLog, 6)], 4), 16.);
    }
}
