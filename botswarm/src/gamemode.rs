//! Creative mode: noticing it, and the shortcuts it allows (any item on demand, flying,
//! placing against thin air, no scaffolding).
//!
//! `creative` in botswarm.toml (and the `creative auto|on|off` command) decides whether the
//! bots trust the server's gamemode or are told.

use azalea::{
    core::game_type::GameMode,
    entity::{PlayerAbilities, inventory::Inventory},
    prelude::*,
    protocol::packets::game::ServerboundSetCreativeModeSlot,
    registry::{builtin::ItemKind, item::ItemStack},
};

use crate::{
    config,
    state::{CreativeOverride, SwarmState},
};

/// The bot's gamemode as the server reports it.
pub fn current(bot: &Client) -> Option<GameMode> {
    bot.component::<GameMode>().ok().map(|g| *g)
}

pub fn name(bot: &Client) -> &'static str {
    match current(bot) {
        Some(GameMode::Creative) => "creative",
        Some(GameMode::Adventure) => "adventure",
        Some(GameMode::Spectator) => "spectator",
        _ => "survival",
    }
}

/// Whether to use creative behaviour: the server's gamemode, unless overridden.
pub fn creative(bot: &Client) -> bool {
    let swarm = bot.resource::<SwarmState>();
    match swarm.creative_override() {
        CreativeOverride::On => true,
        CreativeOverride::Off => false,
        CreativeOverride::Auto => current(bot) == Some(GameMode::Creative),
    }
}

/// Whether the server lets this bot fly right now.
pub fn may_fly(bot: &Client) -> bool {
    bot.component::<PlayerAbilities>().is_ok_and(|a| a.can_fly)
}

/// Fly instead of walking: creative behaviour, flying enabled in the config, allowed by the
/// server, and not paused after the server kept correcting this bot's flights.
pub fn should_fly(bot: &Client) -> bool {
    config::get().creative.fly && creative(bot) && may_fly(bot) && crate::fly::flight_allowed(bot)
}

/// Placing against air: always in creative, and in survival only if the config says so.
pub fn airplace(bot: &Client) -> bool {
    creative(bot) || config::get().creative.airplace_in_survival
}

/// The hotbar slot (0-8) used for blocks conjured in creative, clear of tools.
const CREATIVE_SLOT: usize = 8;

/// In creative, put a full stack of `item` in the hand from nothing. Returns false when the
/// bot isn't really in creative (the server would ignore the request).
pub async fn conjure(bot: &Client, item: ItemKind) -> bool {
    if current(bot) != Some(GameMode::Creative) {
        return false;
    }
    let Some(menu) = crate::combat::player_menu(bot) else { return false };
    let hotbar = menu.hotbar_slots_range();
    let hotbar_start = *hotbar.start();
    // Already holding it somewhere in the hotbar?
    let existing = hotbar.clone().find(|&i| menu.slots()[i].kind() == item);
    let selected = match existing {
        Some(i) => i - hotbar_start,
        None => {
            let slot = hotbar_start + CREATIVE_SLOT;
            let stack = ItemStack::new(item, 64);
            bot.write_packet(ServerboundSetCreativeModeSlot { slot_num: slot as u16, item_stack: stack.clone() });
            // The server doesn't echo creative slot changes, so update our own copy.
            set_local_slot(bot, slot, stack);
            CREATIVE_SLOT
        }
    };
    bot.set_selected_hotbar_slot(selected as u8);
    bot.wait_ticks(1).await;
    true
}

fn set_local_slot(bot: &Client, slot: usize, stack: ItemStack) {
    let mut ecs = bot.ecs.write();
    if let Some(mut inventory) = ecs.get_mut::<Inventory>(bot.entity)
        && let Some(s) = inventory.inventory_menu.slot_mut(slot)
    {
        *s = stack;
    }
}
