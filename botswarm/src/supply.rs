//! Supply chests: where builders restock and miners drop off loot. Saved in supply.txt.

use std::{collections::HashMap, fs};

use azalea::{BlockPos, prelude::*, registry::builtin::ItemKind};
use azalea_inventory::operations::QuickMoveClick;

use crate::{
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
