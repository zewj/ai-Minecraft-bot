//! `farm [radius]` (Baritone's FarmProcess): harvest what's ripe around where the order was
//! given and plant it again. Wheat, carrots, potatoes, beetroot, nether wart and cocoa are
//! replanted; melons and pumpkins are taken off their stems; sugar cane, bamboo and cactus
//! are cut above the bottom block so they grow back. Empty farmland gets planted, growing
//! crops get bone meal while the bot carries some, and the drops are picked up. Bots on the
//! same farm share it through the swarm's claimed-blocks list.

use std::{
    collections::HashSet,
    sync::atomic::Ordering::SeqCst,
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    ecs::prelude::With,
    entity::{
        Position,
        metadata::{Item, ItemItem},
    },
    prelude::*,
    registry::builtin::{BlockKind, ItemKind},
};

use crate::{
    combat, commands::ReplyTo, gamemode, nav, outbox::say, place,
    schematic::{Transform, block_state},
    state::{Mode, State, SwarmState},
    supply, survival,
};

/// What the farm does with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Harvest,
    /// Still growing, and bone meal would speed it up.
    Bonemeal,
    Nothing,
}

/// Baritone's harvest rules: crops at full age, nether wart at 3, cocoa at 2, melons and
/// pumpkins always, and sugar cane, bamboo and cactus only above another block of their own
/// (so the bottom one stays and grows back). `age` is the block's age, `below` the block
/// under it.
pub fn judge(kind: BlockKind, age: Option<u32>, below: Option<BlockKind>) -> Work {
    let age = age.unwrap_or(0);
    let grown = |max: u32| if age >= max { Work::Harvest } else { Work::Bonemeal };
    match kind {
        BlockKind::Wheat | BlockKind::Carrots | BlockKind::Potatoes => grown(7),
        BlockKind::Beetroots => grown(3),
        BlockKind::Cocoa => grown(2),
        // Bone meal does nothing for nether wart.
        BlockKind::NetherWart if age >= 3 => Work::Harvest,
        BlockKind::Melon | BlockKind::Pumpkin => Work::Harvest,
        BlockKind::SugarCane | BlockKind::Bamboo | BlockKind::Cactus if below == Some(kind) => Work::Harvest,
        _ => Work::Nothing,
    }
}

/// The item that plants a harvested block again on the same spot.
fn replant_item(kind: BlockKind) -> Option<ItemKind> {
    Some(match kind {
        BlockKind::Wheat => ItemKind::WheatSeeds,
        BlockKind::Carrots => ItemKind::Carrot,
        BlockKind::Potatoes => ItemKind::Potato,
        BlockKind::Beetroots => ItemKind::BeetrootSeeds,
        BlockKind::NetherWart => ItemKind::NetherWart,
        BlockKind::Cocoa => ItemKind::CocoaBeans,
        _ => return None,
    })
}

/// What can go on empty farmland, and the block it becomes (Baritone's FARMLAND_PLANTABLE).
const FARMLAND_PLANTABLE: [(ItemKind, BlockKind); 6] = [
    (ItemKind::BeetrootSeeds, BlockKind::Beetroots),
    (ItemKind::MelonSeeds, BlockKind::MelonStem),
    (ItemKind::WheatSeeds, BlockKind::Wheat),
    (ItemKind::PumpkinSeeds, BlockKind::PumpkinStem),
    (ItemKind::Potato, BlockKind::Potatoes),
    (ItemKind::Carrot, BlockKind::Carrots),
];

/// Drops worth picking up (Baritone's PICKUP_DROPPED).
const PICKUP: [ItemKind; 16] = [
    ItemKind::BeetrootSeeds,
    ItemKind::Beetroot,
    ItemKind::MelonSeeds,
    ItemKind::MelonSlice,
    ItemKind::Melon,
    ItemKind::WheatSeeds,
    ItemKind::Wheat,
    ItemKind::PumpkinSeeds,
    ItemKind::Pumpkin,
    ItemKind::Potato,
    ItemKind::Carrot,
    ItemKind::NetherWart,
    ItemKind::CocoaBeans,
    ItemKind::SugarCane,
    ItemKind::Bamboo,
    ItemKind::Cactus,
];

/// The seed for empty farmland: what grows on the farmland next to it if the bot has that,
/// otherwise the first plantable it carries (Baritone plants any of them).
fn pick_seed(neighbours: &[BlockKind], carried: &HashSet<ItemKind>) -> Option<(ItemKind, BlockKind)> {
    let matching = neighbours.iter().find_map(|n| FARMLAND_PLANTABLE.iter().find(|(i, b)| b == n && carried.contains(i)));
    matching.or_else(|| FARMLAND_PLANTABLE.iter().find(|(i, _)| carried.contains(i))).copied()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Task {
    Harvest(BlockPos),
    /// The empty space over farmland.
    Plant(BlockPos),
    Bonemeal(BlockPos),
}

impl Task {
    fn pos(self) -> BlockPos {
        match self {
            Task::Harvest(p) | Task::Plant(p) | Task::Bonemeal(p) => p,
        }
    }
}

fn carried(bot: &Client) -> HashSet<ItemKind> {
    let Some(menu) = combat::player_menu(bot) else { return HashSet::new() };
    let slots = menu.slots();
    slots[9..=44].iter().filter(|i| !i.is_empty()).map(|i| i.kind()).collect()
}

pub async fn run(bot: Client, state: State, job: u64, center: Vec3, radius: i32, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let swarm = bot.resource::<SwarmState>();
    *state.mode.lock() = Mode::Farm;
    let mut harvested = 0u32;
    let mut skip: HashSet<BlockPos> = HashSet::new();
    loop {
        if state.job.load(SeqCst) != job {
            return;
        }
        if state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
            continue;
        }
        *state.activity.lock() = format!("farming, {harvested} harvested");
        survival::eat_if_needed(bot.clone(), state.clone()).await;
        if bot.position().is_err() {
            state.end_job(job, false);
            return;
        }
        let creative = gamemode::creative(&bot);
        let full = combat::player_menu(&bot).is_some_and(|m| m.slots()[9..=44].iter().all(|i| !i.is_empty()));
        if full && !creative && !supply::deposit(&bot, &state, &keep_going).await {
            let msg = "My inventory is full and there's no supply chest with room. Send give, or add one with supply add x y z.";
            match &reply {
                Some(r) => r.send(&state, msg),
                None => say(&state, msg),
            }
            break;
        }
        let have = carried(&bot);
        let can_plant = creative || FARMLAND_PLANTABLE.iter().any(|(i, _)| have.contains(i));
        let Some(task) = next_task(&bot, &swarm, center, radius, &skip, can_plant, have.contains(&ItemKind::BoneMeal)) else {
            // Nothing to do: gather what's lying around, then check again in a few seconds.
            *state.activity.lock() = format!("farming, waiting for crops ({harvested} harvested)");
            pick_up_drops(&bot, &state, center, radius as f64 + 2., &keep_going).await;
            bot.wait_ticks(100).await;
            skip.clear();
            continue;
        };
        let done = match task {
            Task::Harvest(pos) => {
                let ok = harvest(&bot, &state, pos, &keep_going).await;
                harvested += ok as u32;
                ok
            }
            Task::Plant(pos) => plant(&bot, &state, pos, &have, &keep_going).await,
            Task::Bonemeal(pos) => bonemeal(&bot, &state, pos, &keep_going).await,
        };
        swarm.claimed.lock().remove(&task.pos());
        if !done && keep_going() {
            skip.insert(task.pos());
        }
    }
    state.end_job(job, bot.position().is_ok());
}

/// The nearest thing to do in the farm area that no other bot is on, claimed: harvests
/// first, then planting empty farmland, then bone meal (Baritone's order).
fn next_task(bot: &Client, swarm: &SwarmState, center: Vec3, radius: i32, skip: &HashSet<BlockPos>, can_plant: bool, bone_meal: bool) -> Option<Task> {
    let me = bot.position().ok()?;
    let world = bot.world().ok()?;
    let world = world.read();
    let kind_at = |p: BlockPos| world.get_block_state(p).map(BlockKind::from);
    let c = BlockPos::from(center);
    let mut claimed = swarm.claimed.lock();
    // Best of each kind of task: (distance, task).
    let mut best: [Option<(f64, Task)>; 3] = [None; 3];
    let mut offer = |slot: usize, task: Task| {
        if claimed.contains(&task.pos()) || skip.contains(&task.pos()) {
            return;
        }
        let d = task.pos().center().distance_to(me);
        if best[slot].is_none_or(|(b, _)| d < b) {
            best[slot] = Some((d, task));
        }
    };
    for x in -radius..=radius {
        for z in -radius..=radius {
            for y in -4..=4 {
                let p = BlockPos::new(c.x + x, c.y + y, c.z + z);
                let Some(s) = world.get_block_state(p) else { continue };
                let kind = BlockKind::from(s);
                if kind == BlockKind::Air || kind == BlockKind::CaveAir {
                    continue;
                }
                if kind == BlockKind::Farmland {
                    if can_plant && world.get_block_state(p.up(1)).is_some_and(|a| a.is_air()) {
                        offer(1, Task::Plant(p.up(1)));
                    }
                    continue;
                }
                let stalk = matches!(kind, BlockKind::SugarCane | BlockKind::Bamboo | BlockKind::Cactus);
                let below = if stalk { kind_at(p.down(1)) } else { None };
                let age = s.get_property("age").and_then(|a| a.parse().ok());
                match judge(kind, age, below) {
                    Work::Harvest => {
                        // Cut a tall stalk just above its bottom block: everything over it comes down too.
                        let mut cut = p;
                        for _ in 0..32 {
                            if !stalk || kind_at(cut.down(2)) != Some(kind) {
                                break;
                            }
                            cut = cut.down(1);
                        }
                        offer(0, Task::Harvest(cut));
                    }
                    Work::Bonemeal if bone_meal => offer(2, Task::Bonemeal(p)),
                    _ => {}
                }
            }
        }
    }
    let (_, task) = best.into_iter().flatten().next()?;
    claimed.insert(task.pos());
    Some(task)
}

/// Hold `item`: from the inventory, or conjured in creative.
async fn hold_item(bot: &Client, item: ItemKind, have: &HashSet<ItemKind>) -> bool {
    if have.contains(&item) { crate::build::hold(bot, item).await } else { gamemode::conjure(bot, item).await }
}

async fn reach(bot: &Client, state: &State, pos: BlockPos, keep_going: &impl Fn() -> bool) -> bool {
    nav::go(bot, state, nav::Target::Stand(pos, place::REACH - 0.5), nav::Opts::walk(30), keep_going).await == nav::Outcome::Arrived
}

async fn harvest(bot: &Client, state: &State, pos: BlockPos, keep_going: &impl Fn() -> bool) -> bool {
    let Some(old) = bot.world().ok().and_then(|w| w.read().get_block_state(pos)) else { return false };
    let kind = BlockKind::from(old);
    if !reach(bot, state, pos, keep_going).await {
        return false;
    }
    bot.look_at(pos.center());
    survival::mine_block(bot, pos).await;
    bot.wait_ticks(4).await;
    pick_up_drops(bot, state, pos.center(), 5., keep_going).await;
    // Plant again on the same spot.
    let Some(seed) = replant_item(kind) else { return true };
    if !hold_item(bot, seed, &carried(bot)).await {
        return true; // Harvested, nothing to replant with.
    }
    let young = if kind == BlockKind::Cocoa {
        // Cocoa hangs off a log: keep the side it was on.
        let facing = old.get_property("facing").unwrap_or("north");
        block_state("cocoa", &[("facing".into(), facing.into()), ("age".into(), "0".into())], Transform::default())
            .unwrap_or_else(|| BlockState::from(kind))
    } else {
        BlockState::from(kind)
    };
    if !reach(bot, state, pos, keep_going).await {
        return true;
    }
    let rules = bot.resource::<SwarmState>().placement;
    let _ = place::place(bot, pos, young, &rules).await;
    true
}

async fn plant(bot: &Client, state: &State, pos: BlockPos, have: &HashSet<ItemKind>, keep_going: &impl Fn() -> bool) -> bool {
    let neighbours: Vec<BlockKind> = {
        let Ok(world) = bot.world() else { return false };
        let world = world.read();
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .iter()
            .filter_map(|(x, z)| world.get_block_state(BlockPos::new(pos.x + x, pos.y, pos.z + z)).map(BlockKind::from))
            .collect()
    };
    let choice = pick_seed(&neighbours, have).or_else(|| {
        // In creative anything can be conjured: match the neighbours, or wheat.
        gamemode::creative(bot).then(|| {
            neighbours
                .iter()
                .find_map(|n| FARMLAND_PLANTABLE.iter().find(|(_, b)| b == n).copied())
                .unwrap_or((ItemKind::WheatSeeds, BlockKind::Wheat))
        })
    });
    let Some((seed, crop)) = choice else { return false };
    if !reach(bot, state, pos, keep_going).await || !hold_item(bot, seed, have).await {
        return false;
    }
    let rules = bot.resource::<SwarmState>().placement;
    matches!(place::place(bot, pos, BlockState::from(crop), &rules).await, place::Outcome::Placed | place::Outcome::Wrong(_))
}

async fn bonemeal(bot: &Client, state: &State, pos: BlockPos, keep_going: &impl Fn() -> bool) -> bool {
    if !reach(bot, state, pos, keep_going).await || !crate::build::hold(bot, ItemKind::BoneMeal).await {
        return false;
    }
    place::toggle(bot, pos).await
}

/// Walk over the farm drops lying within `radius` of `near`, a few at most.
async fn pick_up_drops(bot: &Client, state: &State, near: Vec3, radius: f64, keep_going: &impl Fn() -> bool) {
    if gamemode::creative(bot) {
        return;
    }
    let mut tried: HashSet<BlockPos> = HashSet::new();
    for _ in 0..6 {
        if !keep_going() {
            return;
        }
        let item = crate::entities::nearest::<(&Position, &ItemItem), With<Item>>(bot, |(p, item): (&Position, &ItemItem)| {
            p.distance_to(near) <= radius && PICKUP.contains(&item.0.kind()) && !tried.contains(&BlockPos::from(**p))
        });
        let Some(at) = item.and_then(|e| e.position().ok()) else { return };
        tried.insert(BlockPos::from(at));
        nav::go(bot, state, nav::Target::Near(at, 0.8), nav::Opts::walk(5), keep_going).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harvest_rules() {
        use Work::*;
        assert_eq!(judge(BlockKind::Wheat, Some(7), None), Harvest);
        assert_eq!(judge(BlockKind::Wheat, Some(6), None), Bonemeal);
        assert_eq!(judge(BlockKind::Beetroots, Some(3), None), Harvest);
        assert_eq!(judge(BlockKind::NetherWart, Some(2), None), Nothing);
        assert_eq!(judge(BlockKind::NetherWart, Some(3), None), Harvest);
        assert_eq!(judge(BlockKind::Cocoa, Some(2), None), Harvest);
        assert_eq!(judge(BlockKind::Cocoa, Some(1), None), Bonemeal);
        assert_eq!(judge(BlockKind::Melon, None, None), Harvest);
        assert_eq!(judge(BlockKind::Pumpkin, None, None), Harvest);
        // Stalks: the bottom block stays.
        assert_eq!(judge(BlockKind::SugarCane, Some(0), Some(BlockKind::Sand)), Nothing);
        assert_eq!(judge(BlockKind::SugarCane, Some(0), Some(BlockKind::SugarCane)), Harvest);
        assert_eq!(judge(BlockKind::Cactus, Some(0), Some(BlockKind::Cactus)), Harvest);
        assert_eq!(judge(BlockKind::Bamboo, Some(0), Some(BlockKind::Dirt)), Nothing);
        assert_eq!(judge(BlockKind::OakSapling, Some(0), None), Nothing);
    }

    #[test]
    fn ages_come_from_block_states() {
        let s = |n: &str, age: &str| block_state(n, &[("age".into(), age.into())], Transform::default()).unwrap();
        let age = |st: BlockState| st.get_property("age").and_then(|a| a.parse::<u32>().ok());
        assert_eq!(judge(BlockKind::Wheat, age(s("wheat", "7")), None), Work::Harvest);
        assert_eq!(judge(BlockKind::Beetroots, age(s("beetroots", "2")), None), Work::Bonemeal);
    }

    #[test]
    fn replanting_and_seeds() {
        assert_eq!(replant_item(BlockKind::Potatoes), Some(ItemKind::Potato));
        assert_eq!(replant_item(BlockKind::Melon), None);
        let have: HashSet<ItemKind> = [ItemKind::WheatSeeds, ItemKind::Carrot].into();
        // Next to carrots, carrots; next to nothing planted, the first carried plantable.
        assert_eq!(pick_seed(&[BlockKind::Carrots], &have), Some((ItemKind::Carrot, BlockKind::Carrots)));
        assert_eq!(pick_seed(&[BlockKind::Air], &have), Some((ItemKind::WheatSeeds, BlockKind::Wheat)));
        assert_eq!(pick_seed(&[BlockKind::Potatoes], &have), Some((ItemKind::WheatSeeds, BlockKind::Wheat)));
        assert_eq!(pick_seed(&[], &HashSet::new()), None);
    }
}
