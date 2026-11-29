//! `sort`: tidy the main inventory. Partial stacks of the same item are merged, then the 27
//! storage slots are ordered gear, food, blocks, everything else, by item name. The hotbar is
//! left alone, since that's where the tools and the block in hand live.

use std::str::FromStr;

use azalea::{
    prelude::*,
    registry::{
        builtin::{BlockKind, ItemKind},
        item::{ItemStack, MaxStackSizeExt, components::Food},
    },
};

use crate::{combat, commands::ReplyTo, state::State, survival::is_kept};

/// Storage slots of the player's inventory menu (the hotbar is 36..=44).
const STORAGE: std::ops::RangeInclusive<usize> = 9..=35;
/// Every step is one swap or merge, so this is plenty for 27 slots.
const MAX_STEPS: usize = 120;

/// Sorting key: group, then item name, then bigger stacks first. Empty slots go last.
fn key(s: &ItemStack) -> (u8, &'static str, i32) {
    let ItemStack::Present(data) = s else { return (4, "", 0) };
    let id = data.kind.to_str();
    let group = if is_kept(s) && s.get_component::<Food>().is_none() {
        0
    } else if s.get_component::<Food>().is_some() {
        1
    } else if BlockKind::from_str(id.trim_start_matches("minecraft:")).is_ok() {
        2
    } else {
        3
    };
    (group, id, -data.count)
}

/// The next move that tidies `slots`: `(from, to)` means pick up `from` and click `to`, which
/// merges into a partial stack of the same item or swaps the two. `None` once sorted.
pub fn next_step(slots: &[ItemStack]) -> Option<(usize, usize)> {
    // First merge partial stacks into the earliest one of the same item.
    for (i, a) in slots.iter().enumerate() {
        let ItemStack::Present(a) = a else { continue };
        if a.count >= a.kind.max_stack_size() {
            continue;
        }
        let later = slots[i + 1..].iter().position(|b| b.as_present().is_some_and(|b| b.is_same_item_and_components(a)));
        if let Some(j) = later {
            return Some((i + 1 + j, i));
        }
    }
    // Then order them: put the smallest remaining key in each position (selection sort, so at
    // most one swap per slot).
    for p in 0..slots.len() {
        let (q, smallest) = slots.iter().enumerate().skip(p).min_by_key(|(_, s)| key(s))?;
        if key(smallest) < key(&slots[p]) {
            return Some((q, p));
        }
    }
    None
}

/// Sort the inventory. Returns how many moves it took, or `None` if the inventory couldn't be
/// opened (another container is open).
pub async fn sort(bot: &Client) -> Option<usize> {
    for step in 0..MAX_STEPS {
        let menu = combat::player_menu(bot)?;
        let slots = &menu.slots()[STORAGE];
        let Some((from, to)) = next_step(slots) else { return Some(step) };
        if !combat::swap_slots(bot, STORAGE.start() + from, STORAGE.start() + to) {
            return None;
        }
        // Let the clicks apply before reading the inventory again.
        bot.wait_ticks(1).await;
    }
    Some(MAX_STEPS)
}

/// `sort` as a job.
pub async fn sort_job(bot: Client, state: State, job: u64, reply: ReplyTo) {
    *state.activity.lock() = "sorting my inventory".into();
    let text = match sort(&bot).await {
        None => "I can't open my inventory right now (another container is open).".to_string(),
        Some(0) => "My inventory is already tidy.".to_string(),
        Some(_) => "Inventory sorted.".to_string(),
    };
    if state.current(job) {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}

/// Parse an item id like `cobblestone` or `minecraft:oak_log`.
pub fn parse_item(name: &str) -> eyre::Result<ItemKind> {
    let name = name.trim().to_ascii_lowercase();
    let kind = ItemKind::from_str(name.trim_start_matches("minecraft:")).map_err(|_| eyre::eyre!("unknown item '{name}'"))?;
    if kind == ItemKind::Air {
        eyre::bail!("unknown item '{name}'");
    }
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply a step the way the server does: merge into a same-item stack with room, else swap.
    fn apply(slots: &mut [ItemStack], (from, to): (usize, usize)) {
        let (a, b) = (slots[from].clone(), slots[to].clone());
        match (a.as_present(), b.as_present()) {
            (Some(x), Some(y)) if x.is_same_item_and_components(y) => {
                let max = y.kind.max_stack_size();
                let moved = x.count.min(max - y.count);
                slots[to] = ItemStack::new(y.kind, y.count + moved);
                slots[from] = ItemStack::new(x.kind, x.count - moved);
            }
            _ => slots.swap(from, to),
        }
    }

    fn sorted(mut slots: Vec<ItemStack>) -> Vec<ItemStack> {
        for _ in 0..MAX_STEPS {
            match next_step(&slots) {
                Some(step) => apply(&mut slots, step),
                None => return slots,
            }
        }
        panic!("sorting didn't settle");
    }

    #[test]
    fn merges_stacks_and_groups_items() {
        let slots = vec![
            ItemStack::new(ItemKind::Dirt, 10),
            ItemStack::Empty,
            ItemStack::new(ItemKind::Bread, 3),
            ItemStack::new(ItemKind::Dirt, 60),
            ItemStack::new(ItemKind::DiamondPickaxe, 1),
            ItemStack::new(ItemKind::Stick, 5),
        ];
        let out = sorted(slots);
        let kinds: Vec<(ItemKind, i32)> = out.iter().filter_map(|s| s.as_present().map(|d| (d.kind, d.count))).collect();
        assert_eq!(
            kinds,
            vec![(ItemKind::DiamondPickaxe, 1), (ItemKind::Bread, 3), (ItemKind::Dirt, 64), (ItemKind::Dirt, 6), (ItemKind::Stick, 5)]
        );
        assert!(out[5..].iter().all(ItemStack::is_empty), "empty slots last");
    }

    #[test]
    fn a_sorted_inventory_needs_no_moves() {
        let slots = vec![ItemStack::new(ItemKind::Cobblestone, 64), ItemStack::new(ItemKind::Cobblestone, 64), ItemStack::Empty];
        assert_eq!(next_step(&slots), None);
    }

    #[test]
    fn item_names_parse() {
        assert_eq!(parse_item("minecraft:oak_log").unwrap(), ItemKind::OakLog);
        assert_eq!(parse_item("Cobblestone").unwrap(), ItemKind::Cobblestone);
        assert!(parse_item("air").is_err());
        assert!(parse_item("nope").is_err());
    }
}
