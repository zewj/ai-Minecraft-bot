//! Supply chests: where builders restock and miners drop off loot. Saved in supply.txt.

use std::{collections::HashMap, fs};

use azalea::{
    BlockPos,
    container::ContainerHandle,
    prelude::*,
    registry::{builtin::ItemKind, item::ItemStack},
};
use azalea_inventory::operations::QuickMoveClick;

use crate::{
    commands::ReplyTo,
    nav::{self, Opts, Outcome, Target},
    state::{State, SwarmState},
    survival::is_kept,
};

const FILE: &str = "supply.txt";

#[derive(Default)]
pub struct Chests {
    list: Vec<BlockPos>,
}

impl Chests {
    pub fn load() -> Self {
        let list = fs::read_to_string(FILE)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let n: Vec<i32> = l.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                match n[..] {
                    [x, y, z] => Some(BlockPos::new(x, y, z)),
                    _ => None,
                }
            })
            .collect();
        Chests { list }
    }

    pub fn list(&self) -> &[BlockPos] {
        &self.list
    }

    pub fn add(&mut self, pos: BlockPos) -> eyre::Result<()> {
        if !self.list.contains(&pos) {
            self.list.push(pos);
        }
        self.save()
    }

    pub fn remove(&mut self, pos: BlockPos) -> eyre::Result<bool> {
        let before = self.list.len();
        self.list.retain(|p| *p != pos);
        self.save()?;
        Ok(self.list.len() != before)
    }

    pub fn clear(&mut self) -> eyre::Result<()> {
        self.list.clear();
        self.save()
    }

    fn save(&self) -> eyre::Result<()> {
        let text: String = self.list.iter().map(|p| format!("{} {} {}\n", p.x, p.y, p.z)).collect();
        fs::write(FILE, text)?;
        Ok(())
    }
}

/// Supply chests nearest first.
fn by_distance(bot: &Client) -> Vec<BlockPos> {
    let mut list = bot.resource::<SwarmState>().supply.lock().list().to_vec();
    if let Ok(me) = bot.position() {
        list.sort_by(|a, b| a.center().distance_to(me).total_cmp(&b.center().distance_to(me)));
    }
    list
}

async fn open(bot: &Client, state: &State, chest: BlockPos, keep_going: &impl Fn() -> bool) -> Option<azalea::container::ContainerHandle> {
    if nav::go(bot, state, Target::Reach(chest), Opts::job(60), keep_going).await != Outcome::Arrived || !keep_going() {
        return None;
    }
    bot.look_at(chest.center());
    bot.open_container_at(chest).await.ok().flatten()
}

/// Put everything that isn't gear or food into supply chests. Returns false if there are no
/// supply chests or none had room.
pub async fn deposit(bot: &Client, state: &State, keep_going: &impl Fn() -> bool) -> bool {
    for chest in by_distance(bot) {
        let Some(container) = open(bot, state, chest, keep_going).await else { continue };
        let Ok(Some(menu)) = container.menu() else { continue };
        let slots = menu.slots();
        for i in menu.player_slots_range() {
            if !slots[i].is_empty() && !is_kept(&slots[i]) {
                container.click(QuickMoveClick::Left { slot: i as u16 });
            }
        }
        bot.wait_ticks(2).await;
        let Ok(Some(after)) = container.menu() else { continue };
        let left = after.player_slots_range().filter(|&i| !after.slots()[i].is_empty() && !is_kept(&after.slots()[i])).count();
        container.close();
        if left == 0 {
            return true;
        }
    }
    false
}

/// Take up to the wanted number of each item from supply chests. Returns what it got.
pub async fn withdraw(bot: &Client, state: &State, wanted: &HashMap<ItemKind, u32>, keep_going: &impl Fn() -> bool) -> HashMap<ItemKind, u32> {
    let mut got: HashMap<ItemKind, u32> = HashMap::new();
    for chest in by_distance(bot) {
        if wanted.iter().all(|(k, n)| got.get(k).copied().unwrap_or(0) >= *n) || !keep_going() {
            break;
        }
        let Some(container) = open(bot, state, chest, keep_going).await else { continue };
        let Ok(Some(menu)) = container.menu() else { continue };
        let slots = menu.slots();
        let player = menu.player_slots_range();
        let mut free = player.clone().filter(|&s| slots[s].is_empty()).count();
        for (i, item) in slots.iter().enumerate() {
            if player.contains(&i) || item.is_empty() {
                continue;
            }
            let kind = item.kind();
            let Some(&need) = wanted.get(&kind) else { continue };
            let have = got.entry(kind).or_default();
            if *have >= need {
                continue;
            }
            // Stop when the inventory is full: shift-click would silently do nothing.
            if free == 0 {
                break;
            }
            free -= 1;
            container.click(QuickMoveClick::Left { slot: i as u16 });
            *have += item.count() as u32;
        }
        bot.wait_ticks(2).await;
        container.close();
    }
    got
}

/// How many items `want` accepts in the given slots.
fn count_in(slots: &[ItemStack], range: impl Iterator<Item = usize>, want: &impl Fn(&ItemStack) -> bool) -> u32 {
    range.map(|i| &slots[i]).filter(|s| !s.is_empty() && want(s)).map(|s| s.count() as u32).sum()
}

/// A slot in `range` that can take more of `like`: an empty one, or the same item with room.
fn room_for(slots: &[ItemStack], range: impl Iterator<Item = usize>, like: &ItemStack) -> Option<(usize, u32)> {
    use azalea::registry::item::MaxStackSizeExt;
    let like = like.as_present()?;
    let max = like.kind.max_stack_size() as u32;
    range
        .filter_map(|i| match &slots[i] {
            ItemStack::Empty => Some((i, max)),
            ItemStack::Present(s) if s.is_same_item_and_components(like) && (s.count as u32) < max => Some((i, max - s.count as u32)),
            _ => None,
        })
        .max_by_key(|&(_, room)| room)
}

/// Move `n` items (fewer than the whole stack) from `from` to `to`: pick the stack up, drop
/// one at a time with right clicks, and put the rest back.
fn move_part(c: &ContainerHandle, from: usize, to: usize, n: u32) {
    c.left_click(from);
    for _ in 0..n {
        c.right_click(to);
    }
    c.left_click(from);
}

/// Move up to `limit` (all when `None`) of the items `want` accepts from the `from` slots of an
/// open container to its `to` slots. Returns how many moved.
async fn transfer(
    bot: &Client,
    c: &ContainerHandle,
    from: impl Iterator<Item = usize> + Clone,
    to: impl Iterator<Item = usize> + Clone,
    want: &impl Fn(&ItemStack) -> bool,
    limit: Option<u32>,
) -> u32 {
    let Ok(Some(menu)) = c.menu() else { return 0 };
    let slots = menu.slots();
    let before = count_in(&slots, to.clone(), want);
    let mut left = limit;
    for i in from.clone() {
        if left == Some(0) {
            break;
        }
        let stack = &slots[i];
        if stack.is_empty() || !want(stack) {
            continue;
        }
        let n = stack.count() as u32;
        match left {
            Some(l) if n > l => {
                // Only part of this stack: one place that has room for it is enough.
                if let Some((slot, room)) = room_for(&slots, to.clone(), stack) {
                    move_part(c, i, slot, l.min(room));
                }
                break;
            }
            _ => {
                c.click(QuickMoveClick::Left { slot: i as u16 });
                left = left.map(|l| l - n);
            }
        }
    }
    // Count what actually arrived: shift-clicks into a full container do nothing.
    bot.wait_ticks(2).await;
    let Ok(Some(after)) = c.menu() else { return 0 };
    count_in(&after.slots(), to, want).saturating_sub(before)
}

/// Put items into supply chests, nearest first: `item` (up to `count`), or with no item,
/// everything that isn't gear or food. Returns how many went in, or `None` if no supply chest
/// could be reached.
pub async fn put(bot: &Client, state: &State, item: Option<ItemKind>, count: Option<u32>, keep_going: &impl Fn() -> bool) -> Option<u32> {
    let want = |s: &ItemStack| match item {
        Some(k) => s.kind() == k,
        None => !is_kept(s),
    };
    let mut moved = 0;
    let mut reached = false;
    for chest in by_distance(bot) {
        if count.is_some_and(|c| moved >= c) || !keep_going() {
            break;
        }
        let Some(container) = open(bot, state, chest, keep_going).await else { continue };
        let Ok(Some(menu)) = container.menu() else { continue };
        reached = true;
        let player = menu.player_slots_range();
        let chest_slots = (0..menu.len()).filter(|i| !player.contains(i));
        moved += transfer(bot, &container, player.clone(), chest_slots, &want, count.map(|c| c - moved)).await;
        let left = inventory_count(bot, &want);
        container.close();
        if left == 0 {
            break;
        }
    }
    reached.then_some(moved)
}

/// Take up to `count` of `item` from supply chests, nearest first. Returns how many it got, or
/// `None` if no supply chest could be reached.
pub async fn take(bot: &Client, state: &State, item: ItemKind, count: u32, keep_going: &impl Fn() -> bool) -> Option<u32> {
    let want = |s: &ItemStack| s.kind() == item;
    let mut got = 0;
    let mut reached = false;
    for chest in by_distance(bot) {
        if got >= count || !keep_going() {
            break;
        }
        let Some(container) = open(bot, state, chest, keep_going).await else { continue };
        let Ok(Some(menu)) = container.menu() else { continue };
        reached = true;
        let player = menu.player_slots_range();
        let chest_slots = (0..menu.len()).filter(|i| !player.contains(i));
        got += transfer(bot, &container, chest_slots, player.clone(), &want, Some(count - got)).await;
        container.close();
    }
    reached.then_some(got)
}

/// How many items `want` accepts in the bot's own inventory.
fn inventory_count(bot: &Client, want: &impl Fn(&ItemStack) -> bool) -> u32 {
    crate::combat::player_menu(bot).map_or(0, |m| count_in(&m.slots(), m.player_slots_range(), want))
}

fn item_name(item: Option<ItemKind>) -> String {
    item.map_or_else(|| "items".into(), |k| k.to_str().trim_start_matches("minecraft:").to_string())
}

/// `deposit [item] [count]` as a job.
pub async fn deposit_job(bot: Client, state: State, job: u64, item: Option<ItemKind>, count: Option<u32>, reply: ReplyTo) {
    let keep_going = || state.current(job);
    *state.activity.lock() = format!("depositing {}", item_name(item));
    let text = match put(&bot, &state, item, count, &keep_going).await {
        _ if !keep_going() => None,
        None => Some("I couldn't reach a supply chest. Add one with: supply add x y z".to_string()),
        Some(0) if inventory_count(&bot, &|s: &ItemStack| item.map_or(!is_kept(s), |k| s.kind() == k)) == 0 => {
            Some(format!("I don't have any {}.", item_name(item)))
        }
        Some(0) => Some("The supply chests are full.".to_string()),
        Some(n) => Some(format!("Deposited {n} {}.", item_name(item))),
    };
    if let Some(text) = text {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}

/// `withdraw <item> [count]` as a job.
pub async fn withdraw_job(bot: Client, state: State, job: u64, item: ItemKind, count: u32, reply: ReplyTo) {
    let keep_going = || state.current(job);
    *state.activity.lock() = format!("fetching {count} {}", item_name(Some(item)));
    let text = match take(&bot, &state, item, count, &keep_going).await {
        _ if !keep_going() => None,
        None => Some("I couldn't reach a supply chest. Add one with: supply add x y z".to_string()),
        Some(0) => Some(format!("The supply chests have no {} (or my inventory is full).", item_name(Some(item)))),
        Some(n) if n < count => Some(format!("Got {n} {} (all I could find room for).", item_name(Some(item)))),
        Some(n) => Some(format!("Got {n} {}.", item_name(Some(item)))),
    };
    if let Some(text) = text {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}
