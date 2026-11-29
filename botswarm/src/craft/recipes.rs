//! The crafting recipes the bots know, and planning a craft from what's in the inventory.
//!
//! Servers since 1.21.2 only send the recipe book's display data, not the recipes, so the
//! common ones are written out here. Shapeless recipes are written as any shape that fits,
//! since the server accepts them in any arrangement.

use std::{collections::HashMap, string::String};

use azalea::registry::builtin::ItemKind::{self, *};

/// Items of the same use that recipes accept interchangeably (vanilla's item tags).
#[derive(Debug, PartialEq, Eq)]
pub struct Group {
    /// For messages ("need 3 more planks").
    pub name: &'static str,
    pub items: &'static [ItemKind],
}

/// One recipe ingredient: a single item, or any item of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ing {
    Item(ItemKind),
    Any(&'static Group),
}

impl Ing {
    pub fn items(&self) -> &[ItemKind] {
        match self {
            Ing::Item(k) => std::slice::from_ref(k),
            Ing::Any(g) => g.items,
        }
    }

    pub fn accepts(&self, kind: ItemKind) -> bool {
        self.items().contains(&kind)
    }

    /// "planks", "sticks", "iron ingots": a plural for "need N more ...".
    pub fn name(&self) -> String {
        match self {
            Ing::Item(k) => plural(*k),
            Ing::Any(g) => g.name.to_string(),
        }
    }
}

/// An item's id as words ("iron ingot").
pub fn item_name(kind: ItemKind) -> String {
    kind.to_str().trim_start_matches("minecraft:").replace('_', " ")
}

fn plural(kind: ItemKind) -> String {
    let name = item_name(kind);
    if name.ends_with('s') { name } else { format!("{name}s") }
}

pub const PLANKS: Group = Group {
    name: "planks",
    items: &[
        OakPlanks,
        SprucePlanks,
        BirchPlanks,
        JunglePlanks,
        AcaciaPlanks,
        CherryPlanks,
        DarkOakPlanks,
        PaleOakPlanks,
        MangrovePlanks,
        PoplarPlanks,
        BambooPlanks,
        CrimsonPlanks,
        WarpedPlanks,
    ],
};
/// Cobblestone and its look-alikes (vanilla's stone_tool_materials and stone_crafting_materials).
pub const STONE: Group = Group { name: "cobblestone", items: &[Cobblestone, CobbledDeepslate, Blackstone] };
pub const COALS: Group = Group { name: "coal or charcoal", items: &[Coal, Charcoal] };

const OAK_LOGS: Group = Group { name: "oak logs", items: &[OakLog, OakWood, StrippedOakLog, StrippedOakWood] };
const SPRUCE_LOGS: Group = Group { name: "spruce logs", items: &[SpruceLog, SpruceWood, StrippedSpruceLog, StrippedSpruceWood] };
const BIRCH_LOGS: Group = Group { name: "birch logs", items: &[BirchLog, BirchWood, StrippedBirchLog, StrippedBirchWood] };
const JUNGLE_LOGS: Group = Group { name: "jungle logs", items: &[JungleLog, JungleWood, StrippedJungleLog, StrippedJungleWood] };
const ACACIA_LOGS: Group = Group { name: "acacia logs", items: &[AcaciaLog, AcaciaWood, StrippedAcaciaLog, StrippedAcaciaWood] };
const CHERRY_LOGS: Group = Group { name: "cherry logs", items: &[CherryLog, CherryWood, StrippedCherryLog, StrippedCherryWood] };
const DARK_OAK_LOGS: Group =
    Group { name: "dark oak logs", items: &[DarkOakLog, DarkOakWood, StrippedDarkOakLog, StrippedDarkOakWood] };
const PALE_OAK_LOGS: Group =
    Group { name: "pale oak logs", items: &[PaleOakLog, PaleOakWood, StrippedPaleOakLog, StrippedPaleOakWood] };
const MANGROVE_LOGS: Group =
    Group { name: "mangrove logs", items: &[MangroveLog, MangroveWood, StrippedMangroveLog, StrippedMangroveWood] };
const POPLAR_LOGS: Group = Group { name: "poplar logs", items: &[PoplarLog, PoplarWood, StrippedPoplarLog, StrippedPoplarWood] };
const BAMBOO_BLOCKS: Group = Group { name: "bamboo blocks", items: &[BambooBlock, StrippedBambooBlock] };
const CRIMSON_STEMS: Group =
    Group { name: "crimson stems", items: &[CrimsonStem, CrimsonHyphae, StrippedCrimsonStem, StrippedCrimsonHyphae] };
const WARPED_STEMS: Group = Group { name: "warped stems", items: &[WarpedStem, WarpedHyphae, StrippedWarpedStem, StrippedWarpedHyphae] };

const P: Ing = Ing::Any(&PLANKS);
const C: Ing = Ing::Any(&STONE);
const S: Ing = Ing::Item(Stick);
const I: Ing = Ing::Item(IronIngot);
const G: Ing = Ing::Item(GoldIngot);
const D: Ing = Ing::Item(Diamond);
const CU: Ing = Ing::Item(CopperIngot);

#[derive(Debug, PartialEq, Eq)]
pub struct Recipe {
    pub output: ItemKind,
    /// Items one craft makes.
    pub count: u32,
    /// Rows top to bottom; a space is an empty cell, other characters are looked up in `key`.
    pub rows: &'static [&'static str],
    pub key: &'static [(char, Ing)],
}

impl Recipe {
    /// Needs a crafting table's 3x3 grid (the inventory has a 2x2 one).
    pub fn needs_table(&self) -> bool {
        self.rows.len() > 2 || self.rows.iter().any(|r| r.len() > 2)
    }

    /// The ingredient in each cell of a `width` x `width` grid, row by row, with the recipe in
    /// the top left corner. `None` if it doesn't fit.
    pub fn layout(&self, width: usize) -> Option<Vec<Option<Ing>>> {
        if self.rows.len() > width || self.rows.iter().any(|r| r.len() > width) {
            return None;
        }
        let mut cells = vec![None; width * width];
        for (y, row) in self.rows.iter().enumerate() {
            for (x, ch) in row.chars().enumerate() {
                if ch != ' ' {
                    cells[y * width + x] = self.key.iter().find(|(k, _)| *k == ch).map(|(_, ing)| *ing);
                }
            }
        }
        Some(cells)
    }

    /// Each ingredient with how many one craft takes.
    pub fn needs(&self) -> impl Iterator<Item = (Ing, u32)> + '_ {
        self.key.iter().map(|&(ch, ing)| (ing, self.rows.iter().flat_map(|r| r.chars()).filter(|&c| c == ch).count() as u32))
    }
}

const fn r(output: ItemKind, count: u32, rows: &'static [&'static str], key: &'static [(char, Ing)]) -> Recipe {
    Recipe { output, count, rows, key }
}

const PICKAXE: &[&str] = &["MMM", " S ", " S "];
const AXE: &[&str] = &["MM", "MS", " S"];
const SHOVEL: &[&str] = &["M", "S", "S"];
const HOE: &[&str] = &["MM", " S", " S"];
const SWORD: &[&str] = &["M", "M", "S"];
const SLAB: &[&str] = &["XXX"];
const STAIRS: &[&str] = &["X  ", "XX ", "XXX"];
const PANE: &[&str] = &["XXX", "XXX"];

pub const RECIPES: &[Recipe] = &[
    r(OakPlanks, 4, &["L"], &[('L', Ing::Any(&OAK_LOGS))]),
    r(SprucePlanks, 4, &["L"], &[('L', Ing::Any(&SPRUCE_LOGS))]),
    r(BirchPlanks, 4, &["L"], &[('L', Ing::Any(&BIRCH_LOGS))]),
    r(JunglePlanks, 4, &["L"], &[('L', Ing::Any(&JUNGLE_LOGS))]),
    r(AcaciaPlanks, 4, &["L"], &[('L', Ing::Any(&ACACIA_LOGS))]),
    r(CherryPlanks, 4, &["L"], &[('L', Ing::Any(&CHERRY_LOGS))]),
    r(DarkOakPlanks, 4, &["L"], &[('L', Ing::Any(&DARK_OAK_LOGS))]),
    r(PaleOakPlanks, 4, &["L"], &[('L', Ing::Any(&PALE_OAK_LOGS))]),
    r(MangrovePlanks, 4, &["L"], &[('L', Ing::Any(&MANGROVE_LOGS))]),
    r(PoplarPlanks, 4, &["L"], &[('L', Ing::Any(&POPLAR_LOGS))]),
    r(BambooPlanks, 2, &["L"], &[('L', Ing::Any(&BAMBOO_BLOCKS))]),
    r(CrimsonPlanks, 4, &["L"], &[('L', Ing::Any(&CRIMSON_STEMS))]),
    r(WarpedPlanks, 4, &["L"], &[('L', Ing::Any(&WARPED_STEMS))]),
    r(Stick, 4, &["P", "P"], &[('P', P)]),
    r(CraftingTable, 1, &["PP", "PP"], &[('P', P)]),
    r(Furnace, 1, &["CCC", "C C", "CCC"], &[('C', C)]),
    r(Smoker, 1, &[" L ", "LFL", " L "], &[('L', Ing::Any(&LOGS)), ('F', Ing::Item(Furnace))]),
    r(BlastFurnace, 1, &["III", "IFI", "SSS"], &[('I', I), ('F', Ing::Item(Furnace)), ('S', Ing::Item(SmoothStone))]),
    r(Chest, 1, &["PPP", "P P", "PPP"], &[('P', P)]),
    r(Torch, 4, &["C", "S"], &[('C', Ing::Any(&COALS)), ('S', S)]),
    r(Ladder, 3, &["S S", "SSS", "S S"], &[('S', S)]),
    r(Bowl, 4, &["P P", " P "], &[('P', P)]),
    r(WoodenPickaxe, 1, PICKAXE, &[('M', P), ('S', S)]),
    r(WoodenAxe, 1, AXE, &[('M', P), ('S', S)]),
    r(WoodenShovel, 1, SHOVEL, &[('M', P), ('S', S)]),
    r(WoodenHoe, 1, HOE, &[('M', P), ('S', S)]),
    r(WoodenSword, 1, SWORD, &[('M', P), ('S', S)]),
    r(StonePickaxe, 1, PICKAXE, &[('M', C), ('S', S)]),
    r(StoneAxe, 1, AXE, &[('M', C), ('S', S)]),
    r(StoneShovel, 1, SHOVEL, &[('M', C), ('S', S)]),
    r(StoneHoe, 1, HOE, &[('M', C), ('S', S)]),
    r(StoneSword, 1, SWORD, &[('M', C), ('S', S)]),
    r(CopperPickaxe, 1, PICKAXE, &[('M', CU), ('S', S)]),
    r(CopperAxe, 1, AXE, &[('M', CU), ('S', S)]),
    r(CopperShovel, 1, SHOVEL, &[('M', CU), ('S', S)]),
    r(CopperHoe, 1, HOE, &[('M', CU), ('S', S)]),
    r(CopperSword, 1, SWORD, &[('M', CU), ('S', S)]),
    r(IronPickaxe, 1, PICKAXE, &[('M', I), ('S', S)]),
    r(IronAxe, 1, AXE, &[('M', I), ('S', S)]),
    r(IronShovel, 1, SHOVEL, &[('M', I), ('S', S)]),
    r(IronHoe, 1, HOE, &[('M', I), ('S', S)]),
    r(IronSword, 1, SWORD, &[('M', I), ('S', S)]),
    r(GoldenPickaxe, 1, PICKAXE, &[('M', G), ('S', S)]),
    r(GoldenAxe, 1, AXE, &[('M', G), ('S', S)]),
    r(GoldenShovel, 1, SHOVEL, &[('M', G), ('S', S)]),
    r(GoldenHoe, 1, HOE, &[('M', G), ('S', S)]),
    r(GoldenSword, 1, SWORD, &[('M', G), ('S', S)]),
    r(DiamondPickaxe, 1, PICKAXE, &[('M', D), ('S', S)]),
    r(DiamondAxe, 1, AXE, &[('M', D), ('S', S)]),
    r(DiamondShovel, 1, SHOVEL, &[('M', D), ('S', S)]),
    r(DiamondHoe, 1, HOE, &[('M', D), ('S', S)]),
    r(DiamondSword, 1, SWORD, &[('M', D), ('S', S)]),
    r(Shield, 1, &["PIP", "PPP", " P "], &[('P', P), ('I', I)]),
    r(Bucket, 1, &["I I", " I "], &[('I', I)]),
    r(Shears, 1, &[" I", "I "], &[('I', I)]),
    r(FlintAndSteel, 1, &["IF"], &[('I', I), ('F', Ing::Item(Flint))]),
    r(IronHelmet, 1, &["III", "I I"], &[('I', I)]),
    r(IronChestplate, 1, &["I I", "III", "III"], &[('I', I)]),
    r(IronLeggings, 1, &["III", "I I", "I I"], &[('I', I)]),
    r(IronBoots, 1, &["I I", "I I"], &[('I', I)]),
    r(IronBars, 16, PANE, &[('X', I)]),
    r(Bread, 1, &["WWW"], &[('W', Ing::Item(Wheat))]),
    r(StoneBricks, 4, &["XX", "XX"], &[('X', Ing::Item(Stone))]),
    r(CobblestoneSlab, 6, SLAB, &[('X', Ing::Item(Cobblestone))]),
    r(CobblestoneStairs, 4, STAIRS, &[('X', Ing::Item(Cobblestone))]),
    r(StoneSlab, 6, SLAB, &[('X', Ing::Item(Stone))]),
    r(StoneStairs, 4, STAIRS, &[('X', Ing::Item(Stone))]),
    r(StoneBrickSlab, 6, SLAB, &[('X', Ing::Item(StoneBricks))]),
    r(StoneBrickStairs, 4, STAIRS, &[('X', Ing::Item(StoneBricks))]),
    r(GlassPane, 16, PANE, &[('X', Ing::Item(Glass))]),
    r(Lantern, 1, &["NNN", "NTN", "NNN"], &[('N', Ing::Item(IronNugget)), ('T', Ing::Item(Torch))]),
];

/// Any log that burns (planks for smokers; nether stems don't count).
const LOGS: Group = Group {
    name: "logs",
    items: &[
        OakLog,
        OakWood,
        StrippedOakLog,
        StrippedOakWood,
        SpruceLog,
        SpruceWood,
        StrippedSpruceLog,
        StrippedSpruceWood,
        BirchLog,
        BirchWood,
        StrippedBirchLog,
        StrippedBirchWood,
        JungleLog,
        JungleWood,
        StrippedJungleLog,
        StrippedJungleWood,
        AcaciaLog,
        AcaciaWood,
        StrippedAcaciaLog,
        StrippedAcaciaWood,
        CherryLog,
        CherryWood,
        StrippedCherryLog,
        StrippedCherryWood,
        DarkOakLog,
        DarkOakWood,
        StrippedDarkOakLog,
        StrippedDarkOakWood,
        PaleOakLog,
        PaleOakWood,
        StrippedPaleOakLog,
        StrippedPaleOakWood,
        MangroveLog,
        MangroveWood,
        StrippedMangroveLog,
        StrippedMangroveWood,
        PoplarLog,
        PoplarWood,
        StrippedPoplarLog,
        StrippedPoplarWood,
    ],
};

/// Logs that burn, for fuel choices.
pub fn is_burnable_log(kind: ItemKind) -> bool {
    LOGS.items.contains(&kind)
}

pub fn recipe(item: ItemKind) -> Option<&'static Recipe> {
    RECIPES.iter().find(|r| r.output == item)
}

/// Item counts, as in the bot's inventory.
pub type Counts = HashMap<ItemKind, u32>;

/// Craft `item` this many times (each craft makes `recipe.count`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub item: ItemKind,
    pub crafts: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlanError {
    Unknown(ItemKind),
    /// Raw materials the inventory is short of, and how many.
    Missing(Vec<(Ing, u32)>),
}

/// Intermediate items crafted on the way (logs -> planks -> sticks -> pickaxe is three deep).
const MAX_DEPTH: u32 = 4;

/// The crafts that turn the inventory into `count` new `item`s, intermediates first. The
/// inventory's own stock is used for ingredients but never counts toward `count` itself.
pub fn plan(inv: &Counts, item: ItemKind, count: u32) -> Result<Vec<Step>, PlanError> {
    if recipe(item).is_none() {
        return Err(PlanError::Unknown(item));
    }
    let mut inv = inv.clone();
    let mut steps = Vec::new();
    let mut missing = Vec::new();
    produce(&mut inv, item, count, 0, &mut steps, &mut missing);
    if missing.is_empty() { Ok(steps) } else { Err(PlanError::Missing(missing)) }
}

/// Plan crafting at least `n` of `item` (which has a recipe), adding them to `inv`.
fn produce(inv: &mut Counts, item: ItemKind, n: u32, depth: u32, steps: &mut Vec<Step>, missing: &mut Vec<(Ing, u32)>) {
    let Some(recipe) = recipe(item) else { return };
    let crafts = n.div_ceil(recipe.count);
    for (ing, per) in recipe.needs() {
        consume(inv, ing, per * crafts, depth + 1, steps, missing);
    }
    steps.push(Step { item, crafts });
    *inv.entry(item).or_default() += crafts * recipe.count;
}

/// Take `n` of `ing` out of `inv`, planning crafts for what's short. Shortages that can't be
/// crafted end up in `missing`.
fn consume(inv: &mut Counts, ing: Ing, n: u32, depth: u32, steps: &mut Vec<Step>, missing: &mut Vec<(Ing, u32)>) {
    let mut short = n;
    // Biggest stocks first, so odd leftovers of other kinds stay put.
    let mut kinds: Vec<ItemKind> = ing.items().iter().copied().filter(|k| inv.get(k).is_some_and(|&c| c > 0)).collect();
    kinds.sort_by_key(|k| std::cmp::Reverse(inv[k]));
    for kind in kinds {
        let have = inv.get_mut(&kind).expect("listed above");
        let used = (*have).min(short);
        *have -= used;
        short -= used;
        if short == 0 {
            return;
        }
    }
    let mut deeper = None;
    if depth < MAX_DEPTH {
        for &alt in ing.items() {
            if recipe(alt).is_none() {
                continue;
            }
            let (mut inv2, mut steps2, mut missing2) = (inv.clone(), Vec::new(), Vec::new());
            produce(&mut inv2, alt, short, depth, &mut steps2, &mut missing2);
            if missing2.is_empty() {
                *inv2.get_mut(&alt).expect("just produced") -= short;
                *inv = inv2;
                steps.extend(steps2);
                return;
            }
            deeper.get_or_insert(missing2);
        }
    }
    // A single craftable item (sticks) is reported by what it lacks; a group (planks) as itself.
    match (ing, deeper) {
        (Ing::Item(_), Some(deeper)) => {
            for (ing, n) in deeper {
                add_missing(missing, ing, n);
            }
        }
        _ => add_missing(missing, ing, short),
    }
}

fn add_missing(missing: &mut Vec<(Ing, u32)>, ing: Ing, n: u32) {
    match missing.iter_mut().find(|(i, _)| *i == ing) {
        Some((_, total)) => *total += n,
        None => missing.push((ing, n)),
    }
}

/// "need 3 more planks and 2 more iron ingots"
pub fn describe_missing(missing: &[(Ing, u32)]) -> String {
    let parts: Vec<String> = missing.iter().map(|(ing, n)| format!("{n} more {}", ing.name())).collect();
    match parts.as_slice() {
        [] => "nothing missing".into(),
        [one] => format!("need {one}"),
        [rest @ .., last] => format!("need {} and {last}", rest.join(", ")),
    }
}

/// What to fetch from storage when `ing` is short by `n` and storage has none of it: the
/// ingredient of its one-ingredient recipes (any log, for planks), and how many, counted
/// with the first such recipe.
pub fn raw_source(ing: Ing, n: u32) -> Option<(Vec<ItemKind>, u32)> {
    let mut items = Vec::new();
    let mut count = None;
    for &alt in ing.items() {
        let Some(recipe) = recipe(alt) else { continue };
        let mut needs = recipe.needs();
        let (Some((raw, per)), None) = (needs.next(), needs.next()) else { continue };
        items.extend_from_slice(raw.items());
        count.get_or_insert(n.div_ceil(recipe.count) * per);
    }
    count.map(|c| (items, c))
}

/// How many crafts at once each cell can hold, given the items in `slots` (the player's
/// inventory part of the menu) for each cell's ingredient: the biggest batch, at most `want`,
/// for which every cell can be filled from a single stack kind. Also returns the item kind
/// chosen for each filled cell.
pub fn batch(cells: &[Option<Ing>], stock: &Counts, want: u32, max_stack: impl Fn(ItemKind) -> u32) -> (u32, Vec<Option<ItemKind>>) {
    let fits = |k: u32| assign(cells, stock, k, &max_stack);
    // Fits is monotonic in k: fewer per cell never needs more items.
    let (mut lo, mut hi) = (0, want.min(64));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(mid).is_some() { lo = mid } else { hi = mid - 1 }
    }
    match fits(lo) {
        Some(kinds) if lo > 0 => (lo, kinds),
        _ => (0, vec![None; cells.len()]),
    }
}

/// Pick an item kind for each cell so every cell gets `k` items of one kind, or `None`.
fn assign(cells: &[Option<Ing>], stock: &Counts, k: u32, max_stack: &impl Fn(ItemKind) -> u32) -> Option<Vec<Option<ItemKind>>> {
    let mut left = stock.clone();
    let mut kinds = vec![None; cells.len()];
    for (i, cell) in cells.iter().enumerate() {
        let Some(ing) = cell else { continue };
        let kind = ing
            .items()
            .iter()
            .copied()
            .filter(|kind| max_stack(*kind) >= k && left.get(kind).is_some_and(|&c| c >= k))
            .max_by_key(|kind| left[kind])?;
        *left.get_mut(&kind).expect("checked") -= k;
        kinds[i] = Some(kind);
    }
    Some(kinds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inv(items: &[(ItemKind, u32)]) -> Counts {
        items.iter().copied().collect()
    }

    #[test]
    fn recipes_are_unique_and_well_formed() {
        for (i, a) in RECIPES.iter().enumerate() {
            assert!(RECIPES[i + 1..].iter().all(|b| b.output != a.output), "{:?} listed twice", a.output);
            for ch in a.rows.iter().flat_map(|r| r.chars()).filter(|&c| c != ' ') {
                assert!(a.key.iter().any(|(k, _)| *k == ch), "{:?}: no key for {ch}", a.output);
            }
            assert!(a.needs().all(|(_, n)| n > 0), "{:?}: unused key", a.output);
            assert!(a.layout(3).is_some());
        }
    }

    #[test]
    fn lookup_and_groups() {
        let pick = recipe(StonePickaxe).unwrap();
        assert!(pick.needs_table());
        let needs: Vec<(Ing, u32)> = pick.needs().collect();
        assert_eq!(needs, vec![(C, 3), (S, 2)]);
        assert!(C.accepts(CobbledDeepslate) && C.accepts(Blackstone) && !C.accepts(Stone));
        assert!(!recipe(Stick).unwrap().needs_table());
        assert!(!recipe(CraftingTable).unwrap().needs_table());
        assert!(recipe(Torch).unwrap().key[0].1.accepts(Charcoal));
        assert!(recipe(Diamond).is_none());
        assert_eq!(item_name(IronIngot), "iron ingot");
        assert_eq!(Ing::Item(Stick).name(), "sticks");
        assert_eq!(P.name(), "planks");
    }

    #[test]
    fn shaped_layouts_sit_in_the_corner() {
        let axe = recipe(IronAxe).unwrap();
        assert_eq!(axe.layout(2), None, "an axe needs the 3x3 grid");
        let cells = axe.layout(3).unwrap();
        assert_eq!(cells, vec![Some(I), Some(I), None, Some(I), Some(S), None, None, Some(S), None]);
        let table = recipe(CraftingTable).unwrap().layout(2).unwrap();
        assert_eq!(table, vec![Some(P); 4]);
        let sticks = recipe(Stick).unwrap().layout(3).unwrap();
        assert_eq!(sticks, vec![Some(P), None, None, Some(P), None, None, None, None, None]);
    }

    #[test]
    fn plans_intermediates_from_logs() {
        let steps = plan(&inv(&[(OakLog, 2)]), WoodenPickaxe, 1).unwrap();
        let crafts = |item| steps.iter().filter(|s| s.item == item).map(|s| s.crafts).sum::<u32>();
        assert_eq!((crafts(OakPlanks), crafts(Stick), crafts(WoodenPickaxe)), (2, 1, 1));
        let pos = |item| steps.iter().position(|s| s.item == item).unwrap();
        assert!(pos(OakPlanks) < pos(Stick) && pos(Stick) < pos(WoodenPickaxe));
        assert_eq!(*steps.last().unwrap(), Step { item: WoodenPickaxe, crafts: 1 });
    }

    #[test]
    fn uses_stock_before_crafting() {
        let steps = plan(&inv(&[(Cobblestone, 1), (Blackstone, 2), (Stick, 5)]), StonePickaxe, 1).unwrap();
        assert_eq!(steps, vec![Step { item: StonePickaxe, crafts: 1 }]);
        // The item itself is always crafted, even if some are in stock.
        let steps = plan(&inv(&[(Stick, 10), (BirchPlanks, 2)]), Stick, 4).unwrap();
        assert_eq!(steps, vec![Step { item: Stick, crafts: 1 }]);
        // Mixed planks still make a table.
        let steps = plan(&inv(&[(OakPlanks, 2), (SprucePlanks, 2)]), CraftingTable, 1).unwrap();
        assert_eq!(steps.len(), 1);
    }

    #[test]
    fn reports_what_is_missing() {
        assert_eq!(plan(&inv(&[(OakLog, 1)]), WoodenPickaxe, 1), Err(PlanError::Missing(vec![(P, 1)])));
        let err = plan(&inv(&[(OakPlanks, 1)]), IronPickaxe, 1);
        assert_eq!(err, Err(PlanError::Missing(vec![(I, 3), (P, 1)])));
        assert_eq!(describe_missing(&[(I, 3), (P, 1)]), "need 3 more iron ingots and 1 more planks");
        assert_eq!(plan(&Counts::new(), Diamond, 1), Err(PlanError::Unknown(Diamond)));
    }

    #[test]
    fn storage_fallback_for_planks_is_logs() {
        let (logs, n) = raw_source(P, 5).unwrap();
        assert_eq!(n, 2);
        assert!(logs.contains(&OakLog) && logs.contains(&StrippedWarpedHyphae) && logs.contains(&BambooBlock));
        assert_eq!(raw_source(I, 3), None);
    }

    #[test]
    fn batches_fill_every_cell_from_one_kind() {
        let cells = recipe(CraftingTable).unwrap().layout(2).unwrap();
        let (k, kinds) = batch(&cells, &inv(&[(OakPlanks, 9)]), 10, |_| 64);
        assert_eq!(k, 2);
        assert!(kinds.iter().all(|k| *k == Some(OakPlanks)));
        // 3 oak + 2 birch: one table from a mix of the two.
        let (k, kinds) = batch(&cells, &inv(&[(OakPlanks, 3), (BirchPlanks, 2)]), 5, |_| 64);
        assert_eq!(k, 1);
        let of = |kind| kinds.iter().filter(|k| **k == Some(kind)).count();
        assert!(of(OakPlanks) <= 3 && of(BirchPlanks) <= 2 && of(OakPlanks) + of(BirchPlanks) == 4);
        let (k, _) = batch(&cells, &inv(&[(OakPlanks, 3)]), 1, |_| 64);
        assert_eq!(k, 0);
        let (k, _) = batch(&cells, &inv(&[(OakPlanks, 400)]), 100, |_| 64);
        assert_eq!(k, 64, "a cell holds one stack");
    }
}
