//! Looking after itself between orders: eating, health warnings, and what counts as gear.

use std::sync::atomic::Ordering::SeqCst;

use azalea::{
    prelude::*,
    protocol::packets::game::{ServerboundUseItem, s_interact::InteractionHand},
    registry::{
        builtin::ItemKind,
        item::{
            ItemStack,
            components::{Equippable, Food},
        },
        tags::items::{AXES, HOES, PICKAXES, SHOVELS, SWORDS},
    },
};

use crate::{
    combat,
    commands::ReplyTo,
    gamemode, nav,
    outbox::say,
    state::{Mode, State},
};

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
    let hotbar = menu.hotbar_slots_range();
    let is_food = |item: &ItemStack| item.get_component::<Food>().is_some();
    let in_hotbar = slots[hotbar.clone()].iter().position(is_food);
    let slot = match in_hotbar {
        Some(slot) => slot,
        None => {
            // No food in the hotbar: move some up from the main inventory (slots 9-35) first,
            // into an empty hotbar slot, or else the last slot that doesn't hold a tool.
            let Some(food) = (9..=35).find(|&i| is_food(&slots[i])) else {
                if hunger.food <= 6 && !state.warned_no_food.swap(true, SeqCst) {
                    say(&state, "I'm hungry and have no food.");
                }
                return;
            };
            let hotbar_slots = &slots[hotbar.clone()];
            let target =
                hotbar_slots.iter().position(|i| i.is_empty()).or_else(|| hotbar_slots.iter().rposition(|i| !is_tool(i))).unwrap_or(8);
            if !combat::swap_slots(&bot, food, hotbar.start() + target) {
                return;
            }
            target
        }
    };
    state.warned_no_food.store(false, SeqCst);
    // Can't eat with the shield up; it gets lowered once the fight is over.
    if state.blocking.load(SeqCst) || state.eating.swap(true, SeqCst) {
        return;
    }

    bot.set_selected_hotbar_slot(slot as u8);
    // Let the slot change reach the server before eating, or it would use the old item.
    bot.wait_ticks(1).await;
    // Azalea's start_use_item right-clicks the block in view instead of eating when looking at one,
    // so send the plain "use item" packet directly.
    if let Ok(dir) = bot.direction() {
        bot.write_packet(ServerboundUseItem { hand: InteractionHand::MainHand, seq: 0, y_rot: dir.y_rot(), x_rot: dir.x_rot() });
    }
    bot.wait_ticks(35).await;
    state.eating.store(false, SeqCst);
}

pub fn is_tool(item: &ItemStack) -> bool {
    let kind = item.kind();
    [&SWORDS, &AXES, &PICKAXES, &SHOVELS, &HOES].iter().any(|tag| tag.contains(&kind))
}

/// Gear, food and torches the bot needs for itself; everything else is loot for the owner.
pub fn is_kept(item: &ItemStack) -> bool {
    let kind = item.kind();
    is_tool(item)
        || item.get_component::<Food>().is_some()
        || item.get_component::<Equippable>().is_some()
        || matches!(kind, ItemKind::Shield | ItemKind::TotemOfUndying | ItemKind::Torch)
}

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
