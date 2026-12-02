//! Baritone's builder settings (the `[build]` keys named after them): which blocks count as
//! right (ignored blocks, okIfAir, buildIgnoreExisting, buildSubstitutes; buildIgnoreDirection
//! lives in `place::compare`), building in layers, map art mode and repeating a build.

use std::collections::{HashMap, HashSet};

use azalea::{
    BlockPos,
    block::{BlockState, BlockTrait},
    registry::builtin::{BlockKind, ItemKind},
};

use super::{
    classify::{is_air, item_for, replaceable},
    order::{self, Need},
};
use crate::{
    config::{self, LayerOrder},
    schematic,
};

/// What counts as done for one build, from the config when it started.
#[derive(Debug, Default)]
pub struct Rules {
    /// Blocks left where the plan wants air.
    pub ignore: HashSet<BlockKind>,
    /// Planned blocks that may stay air.
    pub ok_if_air: HashSet<BlockKind>,
    /// Planned block → what to build instead, in order of preference.
    pub substitutes: HashMap<BlockKind, Vec<BlockKind>>,
    /// Never break anything; only fill empty spots.
    pub ignore_existing: bool,
    pub layers: Option<Layers>,
    pub repeat: Repeat,
    /// `sel replace`: only spots that held one of these when first seen are worked on.
    pub replace: Option<HashSet<BlockKind>>,
}

/// `build_in_layers`: bands of `height` layers, from the bottom or from the top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layers {
    pub top_down: bool,
    pub height: i32,
}

/// `build_repeat`: once the plan is done, build it again shifted by `step`, until `count`
/// copies stand (negative: forever).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Repeat {
    pub step: BlockPos,
    pub count: i32,
}

impl Default for Repeat {
    fn default() -> Self {
        Repeat { step: BlockPos::new(0, 0, 0), count: 1 }
    }
}

impl Repeat {
    /// Whether another copy follows copy number `round` (counted from 0).
    pub fn another_after(self, round: u32) -> bool {
        self.step != BlockPos::new(0, 0, 0) && (self.count < 0 || (round as i64 + 1) < self.count as i64)
    }

    /// How far copy number `round` is from the plan.
    pub fn shift(self, round: u32) -> BlockPos {
        self.step * round as i32
    }
}

impl Rules {
    pub fn from_config(c: &config::Build) -> Self {
        let kinds = |names: &[String], key: &str| -> HashSet<BlockKind> { names.iter().filter_map(|n| kind(n, key)).collect() };
        let substitutes = c
            .build_substitutes
            .iter()
            .filter_map(|(from, to)| {
                let to: Vec<BlockKind> = to.iter().filter_map(|n| kind(n, "build_substitutes")).collect();
                Some((kind(from, "build_substitutes")?, to)).filter(|(_, to)| !to.is_empty())
            })
            .collect();
        Rules {
            ignore: kinds(&c.build_ignore_blocks, "build_ignore_blocks"),
            ok_if_air: kinds(&c.ok_if_air, "ok_if_air"),
            substitutes,
            ignore_existing: c.build_ignore_existing,
            layers: c
                .build_in_layers
                .then(|| Layers { top_down: c.layer_order == LayerOrder::TopDown, height: c.layer_height.max(1) as i32 }),
            repeat: Repeat { step: BlockPos::new(c.build_repeat[0], c.build_repeat[1], c.build_repeat[2]), count: c.build_repeat_count },
            replace: None,
        }
    }

    /// What the spot needs, with the settings applied (see [`order::need`] for the rest).
    pub fn need(&self, current: BlockState, target: BlockState) -> Need {
        let (current_kind, target_kind) = (current.as_block_kind(), target.as_block_kind());
        if is_air(current) && self.ok_if_air.contains(&target_kind) {
            return Need::Done;
        }
        if is_air(target) && self.ignore.contains(&current_kind) {
            return Need::Done;
        }
        // Grass and the like aren't broken, just placed over.
        if self.ignore_existing && !is_air(current) && (is_air(target) || !replaceable(current)) {
            return Need::Done;
        }
        order::need(current, self.resolve(current, target))
    }

    /// The block to build where the plan wants `target`, now holding `current`: a substitute
    /// already standing there stays; otherwise the first substitute.
    pub fn resolve(&self, current: BlockState, target: BlockState) -> BlockState {
        let Some(subs) = self.substitutes.get(&target.as_block_kind()) else { return target };
        // Air is almost always there and almost never wanted: it doesn't count as standing there.
        if !is_air(current) && subs.contains(&current.as_block_kind()) {
            return with_kind(target, current.as_block_kind());
        }
        with_kind(target, subs[0])
    }

    /// Every substitute for `target` that a bot can place, with its item, in order of preference.
    pub fn alternatives(&self, target: BlockState) -> Vec<(BlockState, ItemKind)> {
        let Some(subs) = self.substitutes.get(&target.as_block_kind()) else { return Vec::new() };
        subs.iter().map(|&k| with_kind(target, k)).filter_map(|s| Some((s, item_for(s)?))).collect()
    }

    /// Whether `sel replace` works on a spot holding `current` (the decision is remembered
    /// by the caller, since the spot stops holding it once dug).
    pub fn replaces(&self, current: BlockState) -> bool {
        self.replace.as_ref().is_none_or(|from| from.contains(&current.as_block_kind()))
    }
}

/// A block kind from a config list, logging names this version doesn't know.
fn kind(name: &str, key: &str) -> Option<BlockKind> {
    let kind = schematic::parse_block(name).map(|s| s.as_block_kind());
    if kind.is_none() {
        tracing::warn!("[build] {key}: there's no block called {name}; ignoring it");
    }
    kind
}

/// `state` as another kind of block, keeping every property both share (stairs stay stairs
/// facing the same way when oak becomes spruce).
pub fn with_kind(state: BlockState, kind: BlockKind) -> BlockState {
    if state.as_block_kind() == kind {
        return state;
    }
    let mut block: Box<dyn BlockTrait> = kind.into();
    for (k, v) in state.property_map() {
        let _ = block.set_property(k, v);
    }
    block.as_block_state()
}

/// The band (counted in building order from 0) that layer `y` of a build spanning `min_y` to
/// `max_y` belongs to.
pub fn band(y: i32, min_y: i32, max_y: i32, layers: Layers) -> i32 {
    let from_start = if layers.top_down { max_y - y } else { y - min_y };
    from_start.div_euclid(layers.height)
}

/// Map art mode: keep only the topmost non-air block of each column and the air above it.
/// Columns of nothing but air are left out entirely ("let them be whatever", like Baritone).
pub fn map_art(plan: Vec<(BlockPos, BlockState)>) -> Vec<(BlockPos, BlockState)> {
    let mut top: HashMap<(i32, i32), i32> = HashMap::new();
    for (pos, state) in &plan {
        if !is_air(*state) {
            let y = top.entry((pos.x, pos.z)).or_insert(pos.y);
            *y = (*y).max(pos.y);
        }
    }
    plan.into_iter().filter(|(pos, _)| top.get(&(pos.x, pos.z)).is_some_and(|&y| pos.y >= y)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;

    fn rules() -> Rules {
        Rules::default()
    }

    #[test]
    fn ignored_blocks_and_ok_if_air() {
        let (air, stone, grass) = (BlockState::AIR, state("stone", &[]), state("short_grass", &[]));
        let mut r = rules();
        assert_eq!(r.need(grass, air), Need::Dig);
        r.ignore.insert(BlockKind::ShortGrass);
        assert_eq!(r.need(grass, air), Need::Done, "ignored where air is planned");
        assert_eq!(r.need(grass, stone), Need::Place, "but still replaced where a block is planned");
        assert_eq!(r.need(air, stone), Need::Place);
        r.ok_if_air.insert(BlockKind::Stone);
        assert_eq!(r.need(air, stone), Need::Done);
        assert_eq!(r.need(state("dirt", &[]), stone), Need::Dig, "okIfAir only accepts air");
    }

    #[test]
    fn ignore_existing_never_breaks() {
        let (air, stone, dirt, grass) = (BlockState::AIR, state("stone", &[]), state("dirt", &[]), state("short_grass", &[]));
        let r = Rules { ignore_existing: true, ..rules() };
        assert_eq!(r.need(dirt, stone), Need::Done);
        assert_eq!(r.need(dirt, air), Need::Done);
        assert_eq!(r.need(air, stone), Need::Place);
        assert_eq!(r.need(grass, stone), Need::Place, "grass is placed over, not broken");
        let north = state("oak_stairs", &[("facing", "north")]);
        assert_eq!(r.need(north, state("oak_stairs", &[("facing", "east")])), Need::Done);
    }

    #[test]
    fn substitutes_build_instead_and_accept_what_stands() {
        let (air, stone, cobble, andesite) = (BlockState::AIR, state("stone", &[]), state("cobblestone", &[]), state("andesite", &[]));
        let mut r = rules();
        r.substitutes.insert(BlockKind::Stone, vec![BlockKind::Cobblestone, BlockKind::Andesite]);
        assert_eq!(r.resolve(air, stone), cobble);
        assert_eq!(r.need(air, stone), Need::Place);
        assert_eq!(r.need(cobble, stone), Need::Done);
        assert_eq!(r.need(andesite, stone), Need::Done, "any listed substitute standing there is fine");
        assert_eq!(r.need(stone, stone), Need::Dig, "the planned block itself isn't, unless listed");
        let alts: Vec<BlockState> = r.alternatives(stone).into_iter().map(|(s, _)| s).collect();
        assert_eq!(alts, vec![cobble, andesite]);
        // Properties carry over.
        r.substitutes.insert(BlockKind::OakStairs, vec![BlockKind::SpruceStairs]);
        let oak = state("oak_stairs", &[("facing", "west"), ("half", "top")]);
        let spruce = r.resolve(air, oak);
        assert_eq!((crate::place::block_id(spruce), spruce.get_property("facing"), spruce.get_property("half")), ("spruce_stairs", Some("west"), Some("top")));
    }

    #[test]
    fn config_names_become_rules() {
        let mut c = config::Build::default();
        c.build_substitutes.insert("stone".into(), vec!["cobblestone".into(), "not_a_block".into()]);
        c.build_ignore_blocks = vec!["minecraft:snow".into()];
        c.build_in_layers = true;
        c.layer_order = LayerOrder::TopDown;
        c.layer_height = 0;
        let r = Rules::from_config(&c);
        assert_eq!(r.substitutes.get(&BlockKind::Stone), Some(&vec![BlockKind::Cobblestone]));
        assert!(r.ignore.contains(&BlockKind::Snow));
        assert_eq!(r.layers, Some(Layers { top_down: true, height: 1 }));
        assert_eq!(r.repeat, Repeat { step: BlockPos::new(0, 0, 0), count: -1 });
        assert!(!r.repeat.another_after(0), "no offset: built once");
    }

    #[test]
    fn layer_bands_in_either_order() {
        let up = Layers { top_down: false, height: 2 };
        assert_eq!([60, 61, 62, 63, 64].map(|y| band(y, 60, 64, up)), [0, 0, 1, 1, 2]);
        let down = Layers { top_down: true, height: 1 };
        assert_eq!([60, 62, 64].map(|y| band(y, 60, 64, down)), [4, 2, 0]);
    }

    #[test]
    fn repeat_counts_copies() {
        let three = Repeat { step: BlockPos::new(0, 0, -5), count: 3 };
        assert!(three.another_after(0) && three.another_after(1) && !three.another_after(2));
        assert_eq!(three.shift(2), BlockPos::new(0, 0, -10));
        let forever = Repeat { step: BlockPos::new(1, 0, 0), count: -1 };
        assert!(forever.another_after(1000));
    }

    #[test]
    fn map_art_keeps_the_visible_top() {
        let (air, stone, wool) = (BlockState::AIR, state("stone", &[]), state("red_wool", &[]));
        let p = BlockPos::new;
        let plan = vec![(p(0, 0, 0), stone), (p(0, 1, 0), wool), (p(0, 2, 0), air), (p(1, 0, 0), air), (p(1, 1, 0), air), (p(2, 0, 0), stone)];
        assert_eq!(map_art(plan), vec![(p(0, 1, 0), wool), (p(0, 2, 0), air), (p(2, 0, 0), stone)]);
    }
}
