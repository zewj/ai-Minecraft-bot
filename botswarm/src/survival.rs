//! Looking after itself between orders: eating, potions, the right tool for each block,
//! armor repair, health warnings, and what counts as gear.

use std::{
    collections::HashMap,
    sync::{LazyLock, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos,
    block::{BlockState, BlockStates},
    entity::{ActiveEffects, Attributes, FluidOnEyes, Physics, metadata::OnFire, mining::get_mine_progress},
    physics::collision::BlockWithShape,
    prelude::*,
    protocol::packets::game::{ServerboundUseItem, s_interact::InteractionHand},
    registry::{
        builtin::{BlockKind, ItemKind, MobEffect, Potion},
        item::{
            ItemStack,
            components::{Damage, Enchantments, Equippable, Food, MaxDamage, PotionContents, RepairCost, Tool, Unbreakable},
        },
        tags::items::{AXES, HOES, PICKAXES, SHOVELS, SWORDS},
    },
};
use parking_lot::Mutex;

use crate::{
    combat,
    commands::ReplyTo,
    config, gamemode, nav,
    outbox::say,
    state::{Mode, State},
};

fn cfg() -> &'static config::Survival {
    &config::get().survival
}

pub fn warn_about_health(bot: &Client, state: &State) -> eyre::Result<()> {
    let health = bot.health()?;
    // At 0 the bot is already dead; the death message says enough.
    if health > 0. && health <= 6. && !state.warned_low_health.swap(true, SeqCst) {
        say(state, format!("I'm low on health ({health:.0}/20)!"));
    } else if health > 10. {
        state.warned_low_health.store(false, SeqCst);
    }
    Ok(())
}

/// The hotbar slot (player menu index) to move an item from the main inventory into:
/// an empty one, else the last one that isn't gear or food, else the last that isn't a sword.
fn hotbar_target(slots: &[ItemStack]) -> usize {
    let hotbar = 36..=44;
    hotbar
        .clone()
        .rev()
        .find(|&i| slots[i].is_empty())
        .or_else(|| hotbar.clone().rev().find(|&i| !is_kept(&slots[i])))
        .or_else(|| hotbar.clone().rev().find(|&i| !SWORDS.contains(&slots[i].kind())))
        .unwrap_or(44)
}

/// Make sure the item in player menu slot `slot` is in the hotbar, and return its hotbar
/// index (0-8). Doesn't select it.
fn into_hotbar(bot: &Client, slot: usize) -> Option<u8> {
    if (36..=44).contains(&slot) {
        return Some((slot - 36) as u8);
    }
    let menu = combat::player_menu(bot)?;
    let target = hotbar_target(&menu.slots());
    combat::swap_slots(bot, slot, target).then_some((target - 36) as u8)
}

/// Use the held item (eat, drink, throw). Azalea's start_use_item right-clicks the block in
/// view instead when looking at one, so this sends the plain "use item" packet with an
/// explicit facing (the server turns the player to it first).
fn use_held_item(bot: &Client, x_rot: Option<f32>) {
    if let Ok(dir) = bot.direction() {
        let x_rot = x_rot.unwrap_or(dir.x_rot());
        bot.write_packet(ServerboundUseItem { hand: InteractionHand::MainHand, seq: 0, y_rot: dir.y_rot(), x_rot });
    }
}

// ---------------------------------------------------------------------------------------------
// Food

/// Foods with side effects, by how bad they are: eaten only when starving, least bad first.
fn food_harm(kind: ItemKind) -> u8 {
    match kind {
        ItemKind::Chicken => 1,
        ItemKind::RottenFlesh | ItemKind::SuspiciousStew => 2,
        ItemKind::SpiderEye | ItemKind::PoisonousPotato | ItemKind::ChorusFruit => 3,
        ItemKind::Pufferfish => 4,
        _ => 0,
    }
}

/// Kept for emergencies (see `use_potion_if_needed`), never eaten just for hunger.
fn precious(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::GoldenApple | ItemKind::EnchantedGoldenApple)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FoodOption {
    kind: ItemKind,
    nutrition: i32,
    saturation: f32,
}

/// Food level at or below which anything edible is fair game.
const STARVING: u32 = 6;

/// Which food to eat (index into `options`). Hurt: the most filling, since healing needs a
/// full bar and saturation. Otherwise the biggest one that fits the gap in the bar without
/// waste, or else the smallest. Harmful food only when starving; golden apples never.
fn pick_food(options: &[FoodOption], food: u32, health: f32) -> Option<usize> {
    let need = 20 - food.min(20) as i32;
    let starving = food <= STARVING;
    let allowed: Vec<(usize, &FoodOption)> =
        options.iter().enumerate().filter(|(_, o)| !precious(o.kind) && (starving || food_harm(o.kind) == 0)).collect();
    let least_harm = allowed.iter().map(|(_, o)| food_harm(o.kind)).min()?;
    let allowed = allowed.into_iter().filter(|(_, o)| food_harm(o.kind) == least_harm);
    let value = |o: &FoodOption| o.nutrition as f32 + o.saturation;
    if health < 14. {
        return allowed.max_by(|(_, a), (_, b)| value(a).total_cmp(&value(b))).map(|(i, _)| i);
    }
    let (fits, overshoot): (Vec<_>, Vec<_>) = allowed.partition(|(_, o)| o.nutrition <= need);
    fits.into_iter()
        .max_by(|(_, a), (_, b)| value(a).total_cmp(&value(b)))
        .or_else(|| {
            overshoot
                .into_iter()
                .min_by(|(_, a), (_, b)| a.nutrition.cmp(&b.nutrition).then(b.saturation.total_cmp(&a.saturation)))
        })
        .map(|(i, _)| i)
}

/// Eat if hungry or hurt (food also heals). Waits until the bite is finished. Creative bots
/// never get hungry.
pub async fn eat_if_needed(bot: Client, state: State) {
    if gamemode::creative(&bot) {
        return;
    }
    let (Ok(health), Ok(hunger), Some(menu)) = (bot.health(), bot.hunger(), combat::player_menu(&bot)) else { return };
    if hunger.food >= 20 || (hunger.food >= 15 && health >= 14.) {
        return;
    }
    let slots = menu.slots();
    let food_slot = if cfg().smart_food {
        let found: Vec<(usize, FoodOption)> = (9..=44)
            .filter_map(|i| {
                let food = slots[i].get_component::<Food>()?;
                Some((i, FoodOption { kind: slots[i].kind(), nutrition: food.nutrition, saturation: food.saturation }))
            })
            .collect();
        let options: Vec<FoodOption> = found.iter().map(|(_, o)| *o).collect();
        pick_food(&options, hunger.food, health).map(|i| found[i].0)
    } else {
        let is_food = |i: &usize| slots[*i].get_component::<Food>().is_some();
        (36..=44).find(is_food).or_else(|| (9..=35).find(is_food))
    };
    let Some(food_slot) = food_slot else {
        if hunger.food <= STARVING && !state.warned_no_food.swap(true, SeqCst) {
            say(&state, "I'm hungry and have no food.");
        }
        return;
    };
    state.warned_no_food.store(false, SeqCst);
    // Can't eat with the shield up; it gets lowered once the fight is over.
    if state.blocking.load(SeqCst) || state.eating.swap(true, SeqCst) {
        return;
    }
    let Some(slot) = into_hotbar(&bot, food_slot) else {
        state.eating.store(false, SeqCst);
        return;
    };
    bot.set_selected_hotbar_slot(slot);
    // Let the slot change reach the server before eating, or it would use the old item.
    bot.wait_ticks(1).await;
    use_held_item(&bot, None);
    bot.wait_ticks(35).await;
    state.eating.store(false, SeqCst);
}

// ---------------------------------------------------------------------------------------------
// Potions

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Drink,
    /// A splash potion, thrown at the bot's own feet.
    Throw,
    Eat,
}

#[derive(Clone, Debug, PartialEq)]
struct Remedy {
    how: Use,
    effects: Vec<MobEffect>,
    /// 2 for the strong version of a potion.
    power: u8,
}

/// What the bot could use a potion for right now.
#[derive(Clone, Debug, Default, PartialEq)]
struct Need {
    low_health: bool,
    fighting: bool,
    fleeing: bool,
    burning: bool,
    active: Vec<MobEffect>,
}

/// Effects a bot never wants on itself.
fn harmful(effect: MobEffect) -> bool {
    matches!(
        effect,
        MobEffect::InstantDamage
            | MobEffect::Poison
            | MobEffect::Wither
            | MobEffect::Weakness
            | MobEffect::Slowness
            | MobEffect::MiningFatigue
            | MobEffect::Blindness
            | MobEffect::Darkness
            | MobEffect::Nausea
            | MobEffect::Hunger
            | MobEffect::Levitation
            | MobEffect::Unluck
            | MobEffect::BadOmen
            | MobEffect::Infested
            | MobEffect::Oozing
            | MobEffect::Weaving
            | MobEffect::WindCharged
    )
}

/// The effects of a standard potion and how strong it is.
fn potion_effects(potion: Potion) -> (&'static [MobEffect], u8) {
    use MobEffect as E;
    match potion {
        Potion::Healing => (&[E::InstantHealth], 1),
        Potion::StrongHealing => (&[E::InstantHealth], 2),
        Potion::Regeneration | Potion::LongRegeneration => (&[E::Regeneration], 1),
        Potion::StrongRegeneration => (&[E::Regeneration], 2),
        Potion::Strength | Potion::LongStrength => (&[E::Strength], 1),
        Potion::StrongStrength => (&[E::Strength], 2),
        Potion::Swiftness | Potion::LongSwiftness => (&[E::Speed], 1),
        Potion::StrongSwiftness => (&[E::Speed], 2),
        Potion::FireResistance | Potion::LongFireResistance => (&[E::FireResistance], 1),
        Potion::Harming | Potion::StrongHarming => (&[E::InstantDamage], 1),
        Potion::Poison | Potion::LongPoison | Potion::StrongPoison => (&[E::Poison], 1),
        Potion::Weakness | Potion::LongWeakness => (&[E::Weakness], 1),
        Potion::Slowness | Potion::LongSlowness | Potion::StrongSlowness => (&[E::Slowness], 1),
        Potion::TurtleMaster | Potion::LongTurtleMaster | Potion::StrongTurtleMaster => (&[E::Slowness, E::Resistance], 1),
        Potion::Infested => (&[E::Infested], 1),
        Potion::Oozing => (&[E::Oozing], 1),
        Potion::Weaving => (&[E::Weaving], 1),
        Potion::WindCharged => (&[E::WindCharged], 1),
        // Water, awkward and the like do nothing useful here.
        _ => (&[], 1),
    }
}

/// What an inventory item can do as a remedy, if anything.
fn remedy_of(item: &ItemStack) -> Option<Remedy> {
    let how = match item.kind() {
        ItemKind::Potion => Use::Drink,
        ItemKind::SplashPotion => Use::Throw,
        ItemKind::GoldenApple => return Some(Remedy { how: Use::Eat, effects: vec![MobEffect::Regeneration, MobEffect::Absorption], power: 2 }),
        ItemKind::EnchantedGoldenApple => {
            return Some(Remedy {
                how: Use::Eat,
                effects: vec![MobEffect::Regeneration, MobEffect::Absorption, MobEffect::Resistance, MobEffect::FireResistance],
                power: 1,
            });
        }
        _ => return None,
    };
    let contents = item.get_component::<PotionContents>()?;
    let (base, power) = contents.potion.map(potion_effects).unwrap_or((&[], 1));
    let mut effects = base.to_vec();
    effects.extend(contents.custom_effects.iter().map(|e| e.id));
    (!effects.is_empty()).then_some(Remedy { how, effects, power })
}

/// Which remedy to use now (index into `options`), in order of urgency: healing when low,
/// fire resistance when burning, strength when fighting, speed when running. Never one with
/// a harmful effect, never one whose effect is already running, and golden apples only to heal.
fn pick_remedy(options: &[Remedy], need: &Need) -> Option<usize> {
    let wants: [(bool, MobEffect); 5] = [
        (need.low_health, MobEffect::InstantHealth),
        (need.low_health, MobEffect::Regeneration),
        (need.burning, MobEffect::FireResistance),
        (need.fighting, MobEffect::Strength),
        (need.fleeing, MobEffect::Speed),
    ];
    for (wanted, effect) in wants {
        if !wanted || (effect != MobEffect::InstantHealth && need.active.contains(&effect)) {
            continue;
        }
        let healing = matches!(effect, MobEffect::InstantHealth | MobEffect::Regeneration);
        let rank = |r: &Remedy| {
            // Potions before golden apples. Splash potions act at once, so they go first in a
            // fight and are saved for one otherwise.
            let kind = match (r.how, need.fighting) {
                (Use::Eat, _) => 0,
                (Use::Throw, true) | (Use::Drink, false) => 2,
                _ => 1,
            };
            (kind, r.power)
        };
        let best = options
            .iter()
            .enumerate()
            .filter(|(_, r)| r.effects.contains(&effect) && !r.effects.iter().any(|&e| harmful(e)))
            .filter(|(_, r)| r.how != Use::Eat || healing)
            .max_by_key(|(_, r)| rank(r));
        if let Some((i, _)) = best {
            return Some(i);
        }
    }
    None
}

/// Called often during `combat::survive`: drink, throw or eat something when it would help
/// (`survival.use_potions`). Runs the use itself in the background, marked as eating.
pub fn use_potion_if_needed(bot: &Client, state: &State, fighting: bool) {
    if !cfg().use_potions || state.eating.load(SeqCst) {
        return;
    }
    let (Ok(health), Some(menu)) = (bot.health(), combat::player_menu(bot)) else { return };
    let burning = bot.component::<OnFire>().is_ok_and(|f| **f) || bot.physics().is_ok_and(|p| p.is_in_lava());
    let active: Vec<MobEffect> = bot.component::<ActiveEffects>().map(|e| e.0.keys().copied().collect()).unwrap_or_default();
    let need = Need { low_health: health <= cfg().potion_health, fighting, fleeing: state.fleeing.load(SeqCst), burning, active };
    if !(need.low_health || need.burning || need.fighting || need.fleeing) {
        return;
    }
    let slots = menu.slots();
    let found: Vec<(usize, Remedy)> = (9..=44).filter_map(|i| remedy_of(&slots[i]).map(|r| (i, r))).collect();
    let options: Vec<Remedy> = found.iter().map(|(_, r)| r.clone()).collect();
    let Some(pick) = pick_remedy(&options, &need) else { return };
    let (slot, how) = (found[pick].0, found[pick].1.how);
    if state.eating.swap(true, SeqCst) {
        return;
    }
    combat::release_shield(bot, state);
    tracing::info!(bot = %bot.username(), item = %slots[slot].kind(), health, "using a remedy");
    let (bot, state) = (bot.clone(), state.clone());
    tokio::spawn(async move {
        if let Some(hotbar) = into_hotbar(&bot, slot) {
            bot.set_selected_hotbar_slot(hotbar);
            bot.wait_ticks(1).await;
            match how {
                Use::Throw => {
                    // Straight down, so it lands at the bot's feet.
                    use_held_item(&bot, Some(90.));
                    bot.wait_ticks(10).await;
                }
                Use::Drink | Use::Eat => {
                    use_held_item(&bot, None);
                    bot.wait_ticks(35).await;
                }
            }
        }
        state.eating.store(false, SeqCst);
    });
}

// ---------------------------------------------------------------------------------------------
// Tools

/// Tools with this many uses left are spared (`survival.save_tools`), so they can still be
/// repaired instead of breaking.
const WORN_OUT: i32 = 5;

/// One way to mine a block.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ToolOption {
    /// Player menu slot (36-44 is the hotbar), or None for the bare hand.
    slot: Option<usize>,
    /// Mining progress per tick; 1 or more breaks the block at once.
    speed: f32,
    /// Gets the drops of a block that needs the right tool.
    harvests: bool,
    /// Uses left before it breaks; None for items that don't wear.
    uses_left: Option<i32>,
    held: bool,
}

/// The tool to mine a block with. Fastest first; among equally fast ones (anything that
/// breaks it at once counts as equal) one that doesn't wear, then the one in hand, then one
/// in the hotbar. A block that needs the right tool is mined with one if the bot has one;
/// None when its only right tools are worn out and `save_tools` spares them.
fn pick_tool(options: &[ToolOption], needs_tool: bool, save_tools: bool) -> Option<ToolOption> {
    let worn = |o: &ToolOption| save_tools && o.uses_left.is_some_and(|u| u <= WORN_OUT);
    let key = |o: &ToolOption| (o.speed.min(1.), o.uses_left.is_none(), o.held, o.slot.is_some_and(|s| s >= 36));
    let cmp = |a: &&ToolOption, b: &&ToolOption| {
        let (ka, kb) = (key(a), key(b));
        ka.0.total_cmp(&kb.0).then(ka.1.cmp(&kb.1)).then(ka.2.cmp(&kb.2)).then(ka.3.cmp(&kb.3))
    };
    let usable = options.iter().filter(|o| !worn(o));
    if needs_tool && options.iter().any(|o| o.harvests) {
        return usable.filter(|o| o.harvests).max_by(cmp).copied();
    }
    usable.max_by(cmp).copied()
}

/// Whether this item gets the drops of a block that needs the right tool.
fn harvests(block: BlockKind, item: &ItemStack) -> bool {
    let Some(tool) = item.get_component::<Tool>() else { return false };
    tool.rules.iter().find(|r| r.correct_for_drops.is_some() && r.blocks.contains(block)).and_then(|r| r.correct_for_drops) == Some(true)
}

/// Uses left before the item breaks, for items that wear.
fn uses_left(item: &ItemStack) -> Option<i32> {
    if item.get_component::<Unbreakable>().is_some() {
        return None;
    }
    let max = item.get_component::<MaxDamage>()?.amount;
    let damage = item.get_component::<Damage>().map_or(0, |d| d.amount);
    Some(max - damage)
}

fn block_gone(bot: &Client, pos: BlockPos, before: BlockState) -> bool {
    bot.world().is_ok_and(|w| w.read().get_block_state(pos).is_some_and(|s| s != before && s.is_collision_shape_empty()))
}

/// Mine a block with the fastest tool for it from the whole inventory (moved into the hotbar
/// when needed), then give the server a moment to confirm. Returns whether the block is gone.
/// With `survival.auto_tool` off it only looks in the hotbar, as azalea does.
pub async fn mine_block(bot: &Client, pos: BlockPos) -> bool {
    let Ok(world) = bot.world() else { return false };
    let Some(before) = world.read().get_block_state(pos) else { return false };
    if before.is_air() {
        return true;
    }
    bot.look_at(pos.center());
    if gamemode::creative(bot) {
        // Swords, tridents and maces can't break blocks in creative.
        let blocked = |i: &ItemStack| i.get_component::<Tool>().is_some_and(|t| !t.can_destroy_blocks_in_creative);
        if let (Some(menu), Ok(sel)) = (combat::player_menu(bot), bot.selected_hotbar_slot())
            && blocked(&menu.slots()[36 + sel as usize])
            && let Some(free) = (36..=44).find(|&i| !blocked(&menu.slots()[i]))
        {
            bot.set_selected_hotbar_slot((free - 36) as u8);
            bot.wait_ticks(1).await;
        }
        bot.mine(pos).await;
    } else if !cfg().auto_tool {
        let _ = bot.mine_with_auto_tool(pos).await;
    } else {
        let kind = BlockKind::from(before);
        let block = before.to_trait();
        let needs_tool = block.behavior().requires_correct_tool_for_drops;
        let Some(menu) = combat::player_menu(bot) else { return false };
        let slots = menu.slots();
        let selected = bot.selected_hotbar_slot().map(|s| 36 + s as usize).unwrap_or(36);
        let Ok(options) = bot.query_self::<(&Physics, &FluidOnEyes, &Attributes, &ActiveEffects), _>(|(physics, eyes, attrs, effects)| {
            let speed = |item: &ItemStack| get_mine_progress(block, item, eyes, physics, attrs, effects);
            let mut options = vec![ToolOption { slot: None, speed: speed(&ItemStack::Empty), harvests: false, uses_left: None, held: false }];
            options.extend((9..=44).filter(|&i| slots[i].is_present()).map(|i| ToolOption {
                slot: Some(i),
                speed: speed(&slots[i]),
                harvests: harvests(kind, &slots[i]),
                uses_left: uses_left(&slots[i]),
                held: i == selected,
            }));
            options
        }) else {
            return false;
        };
        let Some(choice) = pick_tool(&options, needs_tool, cfg().save_tools) else {
            tracing::warn!(bot = %bot.username(), block = %kind, "only worn-out tools can mine this; sparing them");
            return false;
        };
        let moved = choice.slot.is_some_and(|s| s < 36);
        let hotbar = match choice.slot {
            Some(slot) => into_hotbar(bot, slot),
            // Bare hand: the held item or an empty hotbar slot, or anything that isn't a tool
            // (blocks mine like a hand).
            None => {
                let free = |i: &usize| slots[*i].is_empty() || slots[*i].get_component::<Tool>().is_none() && uses_left(&slots[*i]).is_none();
                std::iter::once(selected).chain(36..=44).find(free).map(|i| (i - 36) as u8)
            }
        };
        if let Some(hotbar) = hotbar
            && (moved || hotbar as usize + 36 != selected)
        {
            bot.set_selected_hotbar_slot(hotbar);
            // The server has to know the new item before the first hit, or it times the break
            // with the old one and refuses it.
            bot.wait_ticks(1).await;
        }
        bot.mine(pos).await;
    }
    finish_digging(bot, pos, before).await
}

/// After the first try at a block: wait for the server to confirm the break, and if the dig
/// stopped short (the bot turned to face a mob, ate, or the server lagged and put the block
/// back), look at it again and keep digging. Gives up after a few tries or half a minute.
async fn finish_digging(bot: &Client, pos: BlockPos, before: BlockState) -> bool {
    const TRIES: u32 = 5;
    let started = std::time::Instant::now();
    for attempt in 1..=TRIES {
        // A break is predicted locally; give the server a second to agree.
        for _ in 0..20 {
            if block_gone(bot, pos, before) {
                return true;
            }
            bot.wait_ticks(1).await;
        }
        if block_gone(bot, pos, before) {
            return true;
        }
        // Something else is there now (gravel fell in, a player placed a block): not ours to fight.
        let now = bot.world().ok().and_then(|w| w.read().get_block_state(pos));
        if now != Some(before) || attempt == TRIES || started.elapsed() > std::time::Duration::from_secs(30) {
            break;
        }
        tracing::debug!(bot = %bot.username(), x = pos.x, y = pos.y, z = pos.z, attempt, "dig stopped early; digging again");
        bot.look_at(pos.center());
        bot.wait_ticks(1).await;
        bot.mine(pos).await;
    }
    block_gone(bot, pos, before)
}

pub fn is_tool(item: &ItemStack) -> bool {
    let kind = item.kind();
    [&SWORDS, &AXES, &PICKAXES, &SHOVELS, &HOES].iter().any(|tag| tag.contains(&kind))
}

/// Gear, food, potions and torches the bot needs for itself; everything else is loot for the owner.
pub fn is_kept(item: &ItemStack) -> bool {
    let kind = item.kind();
    is_tool(item)
        || item.get_component::<Food>().is_some()
        || item.get_component::<Equippable>().is_some()
        || matches!(kind, ItemKind::Shield | ItemKind::TotemOfUndying | ItemKind::Torch | ItemKind::Potion | ItemKind::SplashPotion)
}

// ---------------------------------------------------------------------------------------------
// Armor repair
/// The item that repairs armor of this kind on an anvil.
fn repair_material(armor: ItemKind) -> Option<ItemKind> {
    let id = armor.to_str().trim_start_matches("minecraft:");
    let material = match id.split('_').next()? {
        "leather" => ItemKind::Leather,
        "chainmail" | "iron" => ItemKind::IronIngot,
        "golden" => ItemKind::GoldIngot,
        "copper" => ItemKind::CopperIngot,
        "diamond" => ItemKind::Diamond,
        "netherite" => ItemKind::NetheriteIngot,
        "turtle" => ItemKind::TurtleScute,
        _ => return None,
    };
    Some(material)
}

/// Worn down far enough to be worth repairing.
fn needs_repair(uses_left: i32, max: i32, below: f64) -> bool {
    max > 0 && (uses_left as f64) < max as f64 * below
}

/// Units of material an anvil uses to repair `damage` (each restores a quarter), capped at
/// what the bot has.
fn anvil_units(damage: i32, max: i32, have: u32) -> u32 {
    let per_unit = (max / 4).max(1);
    (((damage + per_unit - 1) / per_unit).max(0) as u32).min(have)
}

/// Experience levels the anvil charges: the item's prior work penalty plus one per unit.
/// Above 39 survival anvils refuse ("Too Expensive!").
fn anvil_cost(prior: u32, units: u32) -> Option<u32> {
    let cost = prior + units;
    (cost < 40).then_some(cost)
}

fn enchanted(item: &ItemStack) -> bool {
    item.get_component::<Enchantments>().is_some_and(|e| !e.levels.is_empty())
}

/// When each bot last tried a repair, so a failed attempt isn't retried every few seconds.
static REPAIR_TRIED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
const REPAIR_RETRY: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
enum RepairPlan {
    /// Armor slot, material slot, anvil.
    Anvil(usize, usize, BlockPos),
    /// Armor slot, the spare piece's slot.
    Combine(usize, usize),
}

/// For an idle bot (`survival.repair_armor`): repair worn armor at a nearby anvil with the
/// right material and enough levels, or else combine it with a damaged spare of the same kind
/// in the crafting grid (unenchanted pieces only: the grid strips enchantments).
/// Runs the repair in the background.
pub fn repair_armor_if_needed(bot: &Client, state: &State) {
    let cfg = cfg();
    if !cfg.repair_armor || gamemode::creative(bot) || state.mode() != Mode::Idle || state.fleeing.load(SeqCst) {
        return;
    }
    let name = bot.username();
    if REPAIR_TRIED.lock().get(&name).is_some_and(|t| t.elapsed() < REPAIR_RETRY) {
        return;
    }
    let Some(menu) = combat::player_menu(bot) else { return };
    let slots = menu.slots();
    let level = bot.experience().map_or(0, |e| e.level);
    let Some(plan) = (5..=8).find_map(|armor| {
        let piece = &slots[armor];
        let max = piece.get_component::<MaxDamage>()?.amount;
        let left = uses_left(piece)?;
        if !needs_repair(left, max, cfg.repair_below) {
            return None;
        }
        if let Some(material) = repair_material(piece.kind())
            && let Some(mat_slot) = (9..=44).find(|&i| slots[i].kind() == material)
        {
            let have = (9..=44).filter(|&i| slots[i].kind() == material).map(|i| slots[i].count() as u32).sum::<u32>();
            let units = anvil_units(max - left, max, have.min(slots[mat_slot].count() as u32));
            let prior = piece.get_component::<RepairCost>().map_or(0, |c| c.cost);
            if units > 0
                && anvil_cost(prior, units).is_some_and(|cost| level >= cost)
                && let Some(anvil) = nearest_anvil(bot, cfg.anvil_radius)
            {
                return Some(RepairPlan::Anvil(armor, mat_slot, anvil));
            }
        }
        if enchanted(piece) {
            return None;
        }
        let spare = (9..=44).find(|&i| slots[i].kind() == piece.kind() && !enchanted(&slots[i]) && uses_left(&slots[i]).is_some_and(|l| l < max))?;
        Some(RepairPlan::Combine(armor, spare))
    }) else {
        return;
    };
    REPAIR_TRIED.lock().insert(name, Instant::now());
    let (bot, state) = (bot.clone(), state.clone());
    tokio::spawn(async move {
        if let RepairPlan::Anvil(_, _, anvil) = plan {
            let job = state.job.load(SeqCst);
            let keep_going = || state.current(job) && state.mode() == Mode::Idle;
            let stand = nav::Target::Stand(anvil, 3.5);
            if nav::go(&bot, &state, stand, nav::Opts::walk(30), &keep_going).await != nav::Outcome::Arrived {
                return;
            }
        }
        // Hands busy (the eating flag): keeps gear changes, food and potions off the inventory
        // while pieces are in the anvil or the crafting grid.
        if state.eating.swap(true, SeqCst) {
            return;
        }
        match plan {
            RepairPlan::Anvil(armor, material, anvil) => repair_at_anvil(&bot, &state, armor, material, anvil).await,
            RepairPlan::Combine(armor, spare) => combine_in_grid(&bot, &state, armor, spare).await,
        }
        state.eating.store(false, SeqCst);
    });
}

fn nearest_anvil(bot: &Client, radius: f64) -> Option<BlockPos> {
    let me = bot.position().ok()?;
    let here = BlockPos::from(me);
    let world = bot.world().ok()?;
    let world = world.read();
    let kinds: std::collections::HashSet<BlockKind> = [BlockKind::Anvil, BlockKind::ChippedAnvil, BlockKind::DamagedAnvil].into();
    let states = BlockStates::from(&kinds);
    let reach = (radius * 1.8) as i32;
    world
        .find_blocks(me, &states)
        .take_while(|b| (b.x - here.x).abs() + (b.y - here.y).abs() + (b.z - here.z).abs() <= reach)
        .find(|b| b.center().distance_to(me) <= radius)
}

fn piece_name(item: &ItemStack) -> String {
    item.kind().to_str().trim_start_matches("minecraft:").replace('_', " ")
}

async fn repair_at_anvil(bot: &Client, state: &State, armor: usize, material: usize, anvil: BlockPos) {
    let Some(menu) = combat::player_menu(bot) else { return };
    let slots = menu.slots();
    let piece = slots[armor].clone();
    if piece.is_empty() || slots[material].is_empty() {
        return;
    }
    // Anvils only take items from the inventory, so the piece comes off into an empty slot first.
    let Some(free) = (9..=44).find(|&i| slots[i].is_empty()) else {
        tracing::info!(bot = %bot.username(), "no free inventory slot to take armor off for repair");
        return;
    };
    let Ok(Some(inv)) = bot.open_inventory() else { return };
    inv.left_click(armor);
    inv.left_click(free);
    drop(inv);
    bot.wait_ticks(2).await;
    bot.look_at(anvil.center());
    let Ok(Some(handle)) = bot.open_container_at(anvil).await else { return };
    // Anvil menu: 0 and 1 are the inputs, 2 the result, then the player inventory from 3,
    // which is the player menu's slot numbers minus 6.
    let (free_a, material_a) = (free - 6, material - 6);
    handle.left_click(free_a);
    handle.left_click(0usize);
    handle.left_click(material_a);
    handle.left_click(1usize);
    let mut repaired = false;
    for _ in 0..20 {
        bot.wait_ticks(1).await;
        if handle.slots().is_some_and(|s| s.get(2).is_some_and(ItemStack::is_present)) {
            handle.left_click(2usize);
            handle.left_click(free_a);
            repaired = true;
            break;
        }
    }
    bot.wait_ticks(2).await;
    // Whatever is still in the inputs goes back where it came from.
    if handle.slots().is_some_and(|s| s.first().is_some_and(ItemStack::is_present)) {
        handle.left_click(0usize);
        handle.left_click(free_a);
    }
    if handle.slots().is_some_and(|s| s.get(1).is_some_and(ItemStack::is_present)) {
        handle.left_click(1usize);
        handle.left_click(material_a);
    }
    handle.close();
    let name = piece_name(&piece);
    if repaired {
        tracing::info!(bot = %bot.username(), piece = %name, "repaired armor at an anvil");
        say(state, format!("Repaired my {name} at the anvil."));
    } else {
        tracing::info!(bot = %bot.username(), piece = %name, "the anvil didn't repair the armor");
    }
    // `combat::manage_gear` puts the piece back on.
}

async fn combine_in_grid(bot: &Client, state: &State, armor: usize, spare: usize) {
    let Some(piece) = combat::player_menu(bot).map(|m| m.slots()[armor].clone()) else { return };
    let Ok(Some(inv)) = bot.open_inventory() else { return };
    // Player menu: 0 is the crafting result, 1-4 the 2x2 grid.
    inv.left_click(armor);
    inv.left_click(1usize);
    inv.left_click(spare);
    inv.left_click(2usize);
    drop(inv);
    let mut combined = false;
    for _ in 0..10 {
        bot.wait_ticks(1).await;
        if combat::player_menu(bot).is_some_and(|m| m.slots()[0].is_present()) {
            combined = true;
            break;
        }
    }
    let Ok(Some(inv)) = bot.open_inventory() else { return };
    if combined {
        // Straight back onto the armor slot.
        inv.left_click(0usize);
        inv.left_click(armor);
        let name = piece_name(&piece);
        tracing::info!(bot = %bot.username(), piece = %name, "combined two damaged armor pieces");
        say(state, format!("Combined two worn {name}s into one."));
    } else {
        inv.left_click(1usize);
        inv.left_click(armor);
        inv.left_click(2usize);
        inv.left_click(spare);
    }
}

// ---------------------------------------------------------------------------------------------

/// Walk to a player and throw them every item that isn't gear or food.
pub async fn give_items(bot: Client, state: State, job: u64, to: String, reply: ReplyTo) {
    let keep_going = || state.current(job);
    let Some(start) = nav::find_player(&bot, &to).and_then(|o| o.position().ok()) else {
        reply.send(&state, &format!("I can't see {to}. Get closer or send come first."));
        state.end_job(job, true);
        return;
    };
    *state.mode.lock() = Mode::Give;
    nav::go(&bot, &state, nav::Target::Near(start, 2.5), nav::Opts::walk(30), &keep_going).await;
    if !keep_going() {
        state.end_job(job, bot.position().is_ok());
        return;
    }
    // Looked up again: the player may have moved during the walk.
    let target = nav::find_player(&bot, &to)
        .filter(|o| o.position().is_ok_and(|p| bot.position().is_ok_and(|me| me.distance_to(p) < 5.)));
    let Some(target) = target else {
        reply.send(&state, "I couldn't reach you to hand things over.");
        state.end_job(job, true);
        return;
    };
    let _ = target.look_at();
    // Let the new facing reach the server, or the items fly the old way.
    bot.wait_ticks(2).await;
    let Some(menu) = combat::player_menu(&bot) else { return };
    let loot: Vec<usize> = (9..=44).filter(|&i| !menu.slots()[i].is_empty() && !is_kept(&menu.slots()[i])).collect();
    if loot.is_empty() {
        reply.send(&state, "I've got nothing to give you.");
    } else if let Ok(Some(inv)) = bot.open_inventory() {
        for slot in loot {
            inv.click(azalea_inventory::operations::ThrowClick::All { slot: slot as u16 });
        }
        reply.send(&state, "Here you go.");
    } else {
        reply.send(&state, "I can't open my inventory right now (another container is open).");
    }
    state.end_job(job, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(slot: usize, speed: f32, harvests: bool, uses_left: Option<i32>) -> ToolOption {
        ToolOption { slot: Some(slot), speed, harvests, uses_left, held: false }
    }
    const HAND: ToolOption = ToolOption { slot: None, speed: 0.01, harvests: false, uses_left: None, held: false };

    #[test]
    fn survival_tool_choice_prefers_fastest_harvesting_tool() {
        let stone = [HAND, tool(10, 0.05, true, Some(100)), tool(37, 0.1, true, Some(200)), tool(38, 0.2, false, Some(50))];
        // The fast shovel doesn't get drops from stone; the faster pickaxe wins.
        assert_eq!(pick_tool(&stone, true, true).unwrap().slot, Some(37));
        // Dirt doesn't need a tool: the fastest wins.
        assert_eq!(pick_tool(&stone, false, true).unwrap().slot, Some(38));
    }

    #[test]
    fn survival_tool_choice_spares_worn_tools() {
        let opts = [HAND, tool(10, 0.1, true, Some(3)), tool(11, 0.05, true, Some(300))];
        assert_eq!(pick_tool(&opts, true, true).unwrap().slot, Some(11));
        assert_eq!(pick_tool(&opts, true, false).unwrap().slot, Some(10));
        // Only a worn pickaxe can harvest it: leave the block rather than break the pickaxe.
        let only_worn = [HAND, tool(10, 0.1, true, Some(2))];
        assert_eq!(pick_tool(&only_worn, true, true), None);
        // No tool can harvest it at all: mine it by hand as before.
        let none = [HAND, tool(10, 0.02, false, Some(2))];
        assert_eq!(pick_tool(&none, true, true).unwrap().slot, None);
        // A block that needs no tool: the hand rather than a worn shovel.
        let dirt = [HAND, tool(10, 0.3, false, Some(4))];
        assert_eq!(pick_tool(&dirt, false, true).unwrap().slot, None);
    }

    #[test]
    fn survival_tool_choice_instant_breaks_skip_wear() {
        // Both break grass at once; the hand doesn't wear.
        let opts = [ToolOption { speed: 1., ..HAND }, tool(37, 5., false, Some(100))];
        assert_eq!(pick_tool(&opts, false, true).unwrap().slot, None);
        // Equal tools: the held one, then the hotbar one.
        let held = [tool(10, 0.2, true, Some(9)), ToolOption { held: true, ..tool(12, 0.2, true, Some(9)) }];
        assert_eq!(pick_tool(&held, true, true).unwrap().slot, Some(12));
        let hotbar = [tool(10, 0.2, true, Some(9)), tool(40, 0.2, true, Some(9))];
        assert_eq!(pick_tool(&hotbar, true, true).unwrap().slot, Some(40));
    }

    fn food(kind: ItemKind, nutrition: i32, saturation: f32) -> FoodOption {
        FoodOption { kind, nutrition, saturation }
    }

    #[test]
    fn survival_food_choice_avoids_waste() {
        let opts = [
            food(ItemKind::CookedBeef, 8, 12.8),
            food(ItemKind::Bread, 5, 6.),
            food(ItemKind::Carrot, 3, 3.6),
            food(ItemKind::Cookie, 2, 0.4),
        ];
        // 3 missing: the carrot fills it exactly.
        assert_eq!(pick_food(&opts, 17, 20.), Some(2));
        // 6 missing: bread.
        assert_eq!(pick_food(&opts, 14, 20.), Some(1));
        // 1 missing: nothing fits, so the smallest.
        assert_eq!(pick_food(&opts, 19, 20.), Some(3));
        // Hurt: the most filling, waste or not.
        assert_eq!(pick_food(&opts, 17, 8.), Some(0));
    }

    #[test]
    fn survival_food_choice_avoids_harmful_and_precious_food() {
        let bad = [food(ItemKind::RottenFlesh, 4, 0.8), food(ItemKind::Pufferfish, 1, 0.2), food(ItemKind::GoldenApple, 4, 9.6)];
        assert_eq!(pick_food(&bad, 12, 20.), None);
        // Starving: the least harmful one.
        assert_eq!(pick_food(&bad, 4, 20.), Some(0));
        let mixed = [food(ItemKind::RottenFlesh, 4, 0.8), food(ItemKind::Apple, 4, 2.4)];
        assert_eq!(pick_food(&mixed, 2, 20.), Some(1));
    }

    fn remedy(how: Use, effects: &[MobEffect], power: u8) -> Remedy {
        Remedy { how, effects: effects.to_vec(), power }
    }

    #[test]
    fn survival_potion_choice() {
        let opts = [
            remedy(Use::Drink, &[MobEffect::InstantHealth], 1),
            remedy(Use::Throw, &[MobEffect::InstantHealth], 1),
            remedy(Use::Drink, &[MobEffect::Strength], 1),
            remedy(Use::Drink, &[MobEffect::FireResistance], 1),
            remedy(Use::Eat, &[MobEffect::Regeneration, MobEffect::Absorption], 2),
            remedy(Use::Drink, &[MobEffect::Poison], 1),
        ];
        // Nothing needed: nothing used.
        assert_eq!(pick_remedy(&opts, &Need::default()), None);
        // Low in a fight: the splash potion acts at once.
        let low_fight = Need { low_health: true, fighting: true, ..Need::default() };
        assert_eq!(pick_remedy(&opts, &low_fight), Some(1));
        let low = Need { low_health: true, ..Need::default() };
        assert_eq!(pick_remedy(&opts, &low), Some(0));
        // Burning comes before strength.
        let burning = Need { burning: true, fighting: true, ..Need::default() };
        assert_eq!(pick_remedy(&opts, &burning), Some(3));
        // Already strong: no second strength potion.
        let strong = Need { fighting: true, active: vec![MobEffect::Strength], ..Need::default() };
        assert_eq!(pick_remedy(&opts, &strong), None);
        // Golden apple only to heal, and only when no potion does.
        let apples = [remedy(Use::Eat, &[MobEffect::Regeneration, MobEffect::Absorption], 2)];
        assert_eq!(pick_remedy(&apples, &low), Some(0));
        let fire_apple = [remedy(Use::Eat, &[MobEffect::FireResistance], 1)];
        assert_eq!(pick_remedy(&fire_apple, &burning), None);
        // Turtle master slows the bot down; never.
        let turtle = [remedy(Use::Drink, &[MobEffect::Slowness, MobEffect::Resistance], 1)];
        assert_eq!(pick_remedy(&turtle, &low_fight), None);
    }

    #[test]
    fn survival_potion_effects_table() {
        assert_eq!(potion_effects(Potion::StrongHealing), (&[MobEffect::InstantHealth][..], 2));
        assert!(potion_effects(Potion::Harming).0.iter().all(|&e| harmful(e)));
        assert!(potion_effects(Potion::Awkward).0.is_empty());
    }

    #[test]
    fn survival_armor_repair_math() {
        assert_eq!(repair_material(ItemKind::IronChestplate), Some(ItemKind::IronIngot));
        assert_eq!(repair_material(ItemKind::ChainmailBoots), Some(ItemKind::IronIngot));
        assert_eq!(repair_material(ItemKind::GoldenHelmet), Some(ItemKind::GoldIngot));
        assert_eq!(repair_material(ItemKind::NetheriteLeggings), Some(ItemKind::NetheriteIngot));
        assert_eq!(repair_material(ItemKind::TurtleHelmet), Some(ItemKind::TurtleScute));
        assert_eq!(repair_material(ItemKind::Elytra), None);
        assert!(needs_repair(50, 240, 0.25));
        assert!(!needs_repair(60, 240, 0.25));
        // Iron chestplate (240) at 40 left: 200 damage, 60 per ingot, 4 ingots.
        assert_eq!(anvil_units(200, 240, 10), 4);
        assert_eq!(anvil_units(200, 240, 2), 2);
        assert_eq!(anvil_units(0, 240, 5), 0);
        assert_eq!(anvil_cost(3, 4), Some(7));
        assert_eq!(anvil_cost(38, 4), None);
    }
}
