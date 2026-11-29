//! Supply chests: where builders restock, miners drop off loot, and `deposit`/`withdraw`
//! go. Saved in supply.txt as `x y z [name]`, one per line.

use std::{collections::HashMap, fs, str::FromStr};

use azalea::{
    BlockPos,
    container::ContainerHandle,
    prelude::*,
    registry::{
        builtin::{BlockKind, ItemKind},
        item::{ItemStack, components::Food},
    },
};
use azalea_inventory::operations::QuickMoveClick;

use crate::{
    commands::ReplyTo,
    inventory::parse_item,
    nav::{self, Opts, Outcome, Target},
    state::{State, SwarmState},
    survival::{is_kept, is_tool},
};

const FILE: &str = "supply.txt";

#[derive(Clone, Debug, PartialEq)]
pub struct Chest {
    pub pos: BlockPos,
    pub name: Option<String>,
}

#[derive(Default)]
pub struct Chests {
    list: Vec<Chest>,
}

impl Chests {
    pub fn load() -> Self {
        Chests { list: parse(&fs::read_to_string(FILE).unwrap_or_default()) }
    }

    pub fn list(&self) -> &[Chest] {
        &self.list
    }

    /// The chest with this name (any case).
    pub fn find(&self, name: &str) -> Option<BlockPos> {
        self.list.iter().find(|c| c.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))).map(|c| c.pos)
    }

    /// Add a chest, or rename one already listed. A name already used elsewhere moves here.
    pub fn add(&mut self, pos: BlockPos, name: Option<&str>) -> eyre::Result<()> {
        if name.is_some_and(|n| !valid_name(n)) {
            eyre::bail!("chest names are letters, digits, - and _ (up to 24), and not a number");
        }
        upsert(&mut self.list, pos, name);
        self.save()
    }

    pub fn remove(&mut self, pos: BlockPos) -> eyre::Result<bool> {
        let before = self.list.len();
        self.list.retain(|c| c.pos != pos);
        self.save()?;
        Ok(self.list.len() != before)
    }

    pub fn clear(&mut self) -> eyre::Result<()> {
        self.list.clear();
        self.save()
    }

    fn save(&self) -> eyre::Result<()> {
        fs::write(FILE, format(&self.list))?;
        Ok(())
    }
}

fn parse(text: &str) -> Vec<Chest> {
    text.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let mut n = [0; 3];
            for v in &mut n {
                *v = words.next()?.parse().ok()?;
            }
            Some(Chest { pos: BlockPos::new(n[0], n[1], n[2]), name: words.next().map(str::to_string) })
        })
        .collect()
}

/// Add a chest or rename a listed one. A name used by another chest moves here.
fn upsert(list: &mut Vec<Chest>, pos: BlockPos, name: Option<&str>) {
    if let Some(name) = name {
        for c in list.iter_mut().filter(|c| c.pos != pos && c.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))) {
            c.name = None;
        }
    }
    let name = name.map(str::to_string);
    match list.iter_mut().find(|c| c.pos == pos) {
        Some(c) => c.name = name,
        None => list.push(Chest { pos, name }),
    }
}

fn format(list: &[Chest]) -> String {
    list.iter()
        .map(|c| match &c.name {
            Some(name) => format!("{} {} {} {name}\n", c.pos.x, c.pos.y, c.pos.z),
            None => format!("{} {} {}\n", c.pos.x, c.pos.y, c.pos.z),
        })
        .collect()
}

/// Names can't be numbers, so `supply add <name> x y z` and `supply add x y z` never clash.
pub fn valid_name(name: &str) -> bool {
    (1..=24).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && name.parse::<f64>().is_err()
}

/// Supply chests nearest first, or just `only`.
fn by_distance(bot: &Client, only: Option<BlockPos>) -> Vec<BlockPos> {
    if let Some(pos) = only {
        return vec![pos];
    }
    let mut list: Vec<BlockPos> = bot.resource::<SwarmState>().supply.lock().list().iter().map(|c| c.pos).collect();
    if let Ok(me) = bot.position() {
        list.sort_by(|a, b| a.center().distance_to(me).total_cmp(&b.center().distance_to(me)));
    }
    list
}

async fn open(bot: &Client, state: &State, chest: BlockPos, keep_going: &impl Fn() -> bool) -> Option<ContainerHandle> {
    if nav::go(bot, state, Target::Reach(chest), Opts::job(60), keep_going).await != Outcome::Arrived || !keep_going() {
        return None;
    }
    bot.look_at(chest.center());
    bot.open_container_at(chest).await.ok().flatten()
}

/// Put everything that isn't gear or food into supply chests. Returns false if there are no
/// supply chests or none had room.
pub async fn deposit(bot: &Client, state: &State, keep_going: &impl Fn() -> bool) -> bool {
    put_matching(bot, state, &|s| !is_kept(s), None, None, keep_going).await.is_some()
        && inventory_count(bot, &|s| !is_kept(s)) == 0
}

/// Take up to the wanted number of each item from supply chests. Returns what it got.
pub async fn withdraw(bot: &Client, state: &State, wanted: &HashMap<ItemKind, u32>, keep_going: &impl Fn() -> bool) -> HashMap<ItemKind, u32> {
    let mut got: HashMap<ItemKind, u32> = HashMap::new();
    for chest in by_distance(bot, None) {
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

/// Put the items `want` accepts (up to `limit`) into supply chests, nearest first, or only
/// into `chest`. Returns how many went in, or `None` if no supply chest could be reached.
pub async fn put_matching(
    bot: &Client,
    state: &State,
    want: &impl Fn(&ItemStack) -> bool,
    limit: Option<u32>,
    chest: Option<BlockPos>,
    keep_going: &impl Fn() -> bool,
) -> Option<u32> {
    let mut moved = 0;
    let mut reached = false;
    for pos in by_distance(bot, chest) {
        if limit.is_some_and(|c| moved >= c) || !keep_going() {
            break;
        }
        let Some(container) = open(bot, state, pos, keep_going).await else { continue };
        let Ok(Some(menu)) = container.menu() else { continue };
        reached = true;
        let player = menu.player_slots_range();
        let chest_slots = (0..menu.len()).filter(|i| !player.contains(i));
        moved += transfer(bot, &container, player.clone(), chest_slots, want, limit.map(|c| c - moved)).await;
        container.close();
        if inventory_count(bot, want) == 0 {
            break;
        }
    }
    reached.then_some(moved)
}

/// Take the items `want` accepts (up to `limit`, else until the inventory is full) from
/// supply chests, nearest first, or only from `chest`. Returns how many it got, or `None` if
/// no supply chest could be reached.
pub async fn take_matching(
    bot: &Client,
    state: &State,
    want: &impl Fn(&ItemStack) -> bool,
    limit: Option<u32>,
    chest: Option<BlockPos>,
    keep_going: &impl Fn() -> bool,
) -> Option<u32> {
    let mut got = 0;
    let mut reached = false;
    for pos in by_distance(bot, chest) {
        if limit.is_some_and(|c| got >= c) || !keep_going() || inventory_full(bot) {
            break;
        }
        let Some(container) = open(bot, state, pos, keep_going).await else { continue };
        let Ok(Some(menu)) = container.menu() else { continue };
        reached = true;
        let player = menu.player_slots_range();
        let chest_slots = (0..menu.len()).filter(|i| !player.contains(i));
        got += transfer(bot, &container, chest_slots, player.clone(), want, limit.map(|c| c - got)).await;
        container.close();
    }
    reached.then_some(got)
}

/// Take up to `count` of `item` from supply chests, nearest first.
pub async fn take(bot: &Client, state: &State, item: ItemKind, count: u32, keep_going: &impl Fn() -> bool) -> Option<u32> {
    take_matching(bot, state, &|s: &ItemStack| s.kind() == item, Some(count), None, keep_going).await
}

/// How many items `want` accepts in the bot's own inventory.
pub fn inventory_count(bot: &Client, want: &impl Fn(&ItemStack) -> bool) -> u32 {
    crate::combat::player_menu(bot).map_or(0, |m| count_in(&m.slots(), m.player_slots_range(), want))
}

/// No empty slot left in the main inventory or hotbar.
pub fn inventory_full(bot: &Client) -> bool {
    crate::combat::player_menu(bot).is_some_and(|m| m.slots()[m.player_slots_range()].iter().all(|i| !i.is_empty()))
}

/// Kinds of items `deposit all except ...` can keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Tools, weapons, armor, shields, totems and torches.
    Gear,
    Food,
    Tools,
    Blocks,
}

impl Category {
    fn parse(s: &str) -> Option<Category> {
        Some(match s.trim().to_ascii_lowercase().trim_end_matches('s') {
            "gear" => Category::Gear,
            "food" => Category::Food,
            "tool" => Category::Tools,
            "block" => Category::Blocks,
            _ => return None,
        })
    }

    fn holds(self, s: &ItemStack) -> bool {
        match self {
            Category::Gear => is_kept(s) && s.get_component::<Food>().is_none(),
            Category::Food => s.get_component::<Food>().is_some(),
            Category::Tools => is_tool(s),
            Category::Blocks => BlockKind::from_str(s.kind().to_str().trim_start_matches("minecraft:")).is_ok(),
        }
    }
}

/// What a `deposit` or `withdraw` moves.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// Everything that isn't gear or food (plain `deposit`).
    Loot,
    /// Everything, except these categories.
    All(Vec<Category>),
    Item(ItemKind),
}

impl Filter {
    pub fn accepts(&self, s: &ItemStack) -> bool {
        match self {
            Filter::Loot => !is_kept(s),
            Filter::All(except) => !except.iter().any(|c| c.holds(s)),
            Filter::Item(k) => s.kind() == *k,
        }
    }

    fn describe(&self) -> String {
        match self {
            Filter::Loot => "items".into(),
            Filter::All(except) if except.is_empty() => "items".into(),
            Filter::All(_) => "items (keeping what you asked)".into(),
            Filter::Item(k) => k.to_str().trim_start_matches("minecraft:").to_string(),
        }
    }
}

/// A parsed `deposit`/`withdraw` order.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub filter: Filter,
    /// None: all of it (deposit), or as much as fits (withdraw).
    pub count: Option<u32>,
    /// A named chest (`in <name>` / `from <name>`), else the nearest ones.
    pub chest: Option<String>,
}

/// `deposit [all [except gear,food,tools,blocks] | <item> [count]] [in <name>]`
/// `withdraw <all | <item> [count|all]> [from <name>]`
pub fn parse_request(args: &[&str], withdraw: bool) -> eyre::Result<Request> {
    let mut args = args.to_vec();
    let mut chest = None;
    if let [.., word, name] = args[..]
        && matches!(word.to_ascii_lowercase().as_str(), "in" | "to" | "into" | "from")
    {
        chest = Some(name.to_string());
        args.truncate(args.len() - 2);
    }
    let usage = if withdraw { "withdraw <item> [count|all] [from <chest>], or withdraw all" } else {
        "deposit, deposit all [except gear,food,tools,blocks], or deposit <item> [count] [in <chest>]"
    };
    let lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    let words: Vec<&str> = lower.iter().map(String::as_str).collect();
    let (filter, count) = match words[..] {
        [] if !withdraw => (Filter::Loot, None),
        ["all"] => (Filter::All(Vec::new()), None),
        ["all", "except", ref rest @ ..] if !withdraw && !rest.is_empty() => {
            let except = rest.join(",").split(',').filter(|s| !s.is_empty()).map(|s| Category::parse(s).ok_or_else(|| eyre::eyre!("keep what? gear, food, tools or blocks"))).collect::<eyre::Result<_>>()?;
            (Filter::All(except), None)
        }
        [item] => {
            let item = parse_item(item)?;
            let default = if withdraw {
                use azalea::registry::item::MaxStackSizeExt;
                Some(item.max_stack_size() as u32)
            } else {
                None
            };
            (Filter::Item(item), default)
        }
        [item, "all"] => (Filter::Item(parse_item(item)?), None),
        [item, count] => {
            let count = count.parse::<u32>().ok().filter(|c| (1..=2304).contains(c)).ok_or_else(|| eyre::eyre!("count must be 1 to 2304"))?;
            (Filter::Item(parse_item(item)?), Some(count))
        }
        _ => eyre::bail!("{usage}"),
    };
    Ok(Request { filter, count, chest })
}

/// The named chest's position, if a name was given.
fn chest_of(bot: &Client, request: &Request) -> eyre::Result<Option<BlockPos>> {
    match &request.chest {
        None => Ok(None),
        Some(name) => bot.resource::<SwarmState>().supply.lock().find(name).map(Some).ok_or_else(|| eyre::eyre!("there's no supply chest called {name}")),
    }
}

/// `deposit ...` as a job.
pub async fn deposit_job(bot: Client, state: State, job: u64, request: Request, reply: ReplyTo) {
    let keep_going = || state.current(job);
    let what = request.filter.describe();
    *state.activity.lock() = format!("depositing {what}");
    let want = |s: &ItemStack| request.filter.accepts(s);
    let text = match chest_of(&bot, &request) {
        Err(e) => Some(format!("Error: {e}")),
        Ok(_) if inventory_count(&bot, &want) == 0 => Some(format!("I don't have any {what}.")),
        Ok(chest) => match put_matching(&bot, &state, &want, request.count, chest, &keep_going).await {
            _ if !keep_going() => None,
            None => Some("I couldn't reach a supply chest. Add one with: supply add [name] x y z".to_string()),
            Some(0) => Some("The supply chests are full.".to_string()),
            Some(n) => Some(format!("Deposited {n} {what}.")),
        },
    };
    if let Some(text) = text {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}

/// `withdraw ...` as a job.
pub async fn withdraw_job(bot: Client, state: State, job: u64, request: Request, reply: ReplyTo) {
    let keep_going = || state.current(job);
    let what = request.filter.describe();
    *state.activity.lock() = format!("fetching {what}");
    let want = |s: &ItemStack| request.filter.accepts(s);
    let text = match chest_of(&bot, &request) {
        Err(e) => Some(format!("Error: {e}")),
        Ok(chest) => match take_matching(&bot, &state, &want, request.count, chest, &keep_going).await {
            _ if !keep_going() => None,
            None => Some("I couldn't reach a supply chest. Add one with: supply add [name] x y z".to_string()),
            Some(0) => Some(format!("The supply chests have no {what} (or my inventory is full).")),
            Some(n) if request.count.is_some_and(|c| n < c) => Some(format!("Got {n} {what} (all I could find or carry).")),
            Some(n) => Some(format!("Got {n} {what}.")),
        },
    };
    if let Some(text) = text {
        reply.send(&state, &text);
    }
    state.end_job(job, bot.position().is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chest_file_round_trips_with_and_without_names() {
        let list = vec![
            Chest { pos: BlockPos::new(1, 64, -2), name: None },
            Chest { pos: BlockPos::new(5, 70, 3), name: Some("ores".into()) },
        ];
        assert_eq!(parse(&format(&list)), list);
        assert_eq!(parse("1 2\nbad line\n3 4 5\n"), vec![Chest { pos: BlockPos::new(3, 4, 5), name: None }]);
    }

    #[test]
    fn names_are_never_numbers() {
        assert!(valid_name("ores"));
        assert!(valid_name("wood_2"));
        assert!(!valid_name("12"));
        assert!(!valid_name("-3"));
        assert!(!valid_name("a b"));
        assert!(!valid_name(""));
    }

    #[test]
    fn renaming_moves_a_name() {
        let mut list = vec![Chest { pos: BlockPos::new(0, 0, 0), name: Some("ores".into()) }];
        upsert(&mut list, BlockPos::new(1, 0, 0), Some("ORES"));
        assert_eq!(list[0].name, None, "the old chest stays, without the name");
        assert_eq!(list[1].name.as_deref(), Some("ORES"));
        upsert(&mut list, BlockPos::new(0, 0, 0), Some("wood"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name.as_deref(), Some("wood"));
    }

    #[test]
    fn requests_parse() {
        let r = parse_request(&[], false).unwrap();
        assert_eq!(r.filter, Filter::Loot);
        let r = parse_request(&["all", "except", "gear,food"], false).unwrap();
        assert_eq!(r.filter, Filter::All(vec![Category::Gear, Category::Food]));
        let r = parse_request(&["all", "except", "gear,", "tools"], false).unwrap();
        assert_eq!(r.filter, Filter::All(vec![Category::Gear, Category::Tools]));
        let r = parse_request(&["cobblestone", "32", "in", "stone"], false).unwrap();
        assert_eq!((r.filter, r.count, r.chest.as_deref()), (Filter::Item(ItemKind::Cobblestone), Some(32), Some("stone")));
        let r = parse_request(&["torch"], true).unwrap();
        assert_eq!(r.count, Some(64), "withdraw defaults to a stack");
        let r = parse_request(&["torch", "all", "from", "lights"], true).unwrap();
        assert_eq!((r.count, r.chest.as_deref()), (None, Some("lights")));
        assert_eq!(parse_request(&["all"], true).unwrap().filter, Filter::All(vec![]));
        assert!(parse_request(&[], true).is_err());
        assert!(parse_request(&["all", "except", "shoes"], false).is_err());
        assert!(parse_request(&["dirt", "0"], false).is_err());
    }
}
