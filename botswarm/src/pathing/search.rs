//! What one path search knows besides the world: Baritone's settings (from `[pathing]`), the
//! mobs and spawners to keep away from, and the previous path to favour. The search runs on
//! another thread over a world snapshot, so all of it is captured before the search starts and
//! handed over in the bot's `CustomPathfinderState`, next to the inventory facts place_moves.rs
//! keeps there.

use std::{
    collections::HashSet,
    str::FromStr,
    sync::{Arc, LazyLock},
};

use azalea::{
    BlockPos, Vec3,
    block::BlockStates,
    core::position::ChunkPos,

    entity::Position,
    pathfinder::{custom_state::CustomPathfinderState, moves::MovesCtx},
    prelude::*,
    registry::{
        builtin::BlockKind,
        tags::blocks::{ALL_SIGNS, ANVIL, BANNERS, BEDS, CAMPFIRES, COPPER_CHESTS, DOORS, FENCE_GATES, ICE, SHULKER_BOXES, TRAPDOORS},
    },
    world::{WorldName, find_blocks::find_blocks_in_chunk},
};
use parking_lot::Mutex;

use crate::config::{self, Config};

/// Baritone's mob and spawner avoidance: path costs inside the sphere are multiplied by
/// `coefficient` (above 1 keeps away, below 1 draws near).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Avoidance {
    pub center: BlockPos,
    pub radius_sq: i32,
    pub coefficient: f32,
}

impl Avoidance {
    pub fn new(center: BlockPos, radius: i32, coefficient: f32) -> Self {
        Avoidance { center, radius_sq: radius * radius, coefficient }
    }

    /// The multiplier for a move ending at `pos`.
    pub fn coefficient(&self, pos: BlockPos) -> f32 {
        let d = pos - self.center;
        if d.x * d.x + d.y * d.y + d.z * d.z <= self.radius_sq { self.coefficient } else { 1. }
    }
}

/// Everything a search reads besides the world and the inventory.
#[derive(Clone, Debug)]
pub struct SearchSettings {
    pub allow_sprint: bool,
    pub allow_parkour: bool,
    pub allow_parkour_place: bool,
    pub allow_diagonal_ascend: bool,
    pub allow_diagonal_descend: bool,
    pub allow_downward: bool,
    pub allow_water_bucket_fall: bool,
    pub assume_walk_on_water: bool,
    pub assume_walk_on_lava: bool,
    /// Tallest drop onto solid ground without a water bucket.
    pub max_fall_no_water: u32,
    /// Tallest drop with a water bucket to land in.
    pub max_fall_bucket: u32,
    pub jump_penalty: f32,
    pub walk_on_water_penalty: f32,
    pub break_penalty: f32,
    pub place_penalty: f32,
    /// Never broken by a path.
    pub avoid_breaking: HashSet<BlockKind>,
    /// Never walked into.
    pub avoid: HashSet<BlockKind>,
    pub avoidances: Vec<Avoidance>,
    /// The previous path's nodes, favoured by `backtrack_coefficient`.
    pub favored: HashSet<BlockPos>,
    pub backtrack_coefficient: f32,
}

/// Most blocks a drop may take: Azalea abandons a move after 40 ticks counted from the previous
/// node, and walking off the ledge (~5+ ticks) plus a 28-block fall (~30 ticks) leaves some
/// margin. Longer falls are also usually a ravine or cave the bot would just climb back out of.
pub const MAX_DROP: u32 = 28;

impl SearchSettings {
    /// The `[pathing]` settings, with nothing to avoid or favour yet.
    pub fn from_config(config: &Config) -> Self {
        let p = &config.pathing;
        let max_fall_no_water = if p.no_fall_damage { MAX_DROP.max(p.max_fall_height_no_water) } else { p.max_fall_height_no_water };
        SearchSettings {
            allow_sprint: p.allow_sprint,
            allow_parkour: p.allow_parkour,
            allow_parkour_place: p.allow_parkour_place && p.allow_building,
            allow_diagonal_ascend: p.allow_diagonal_ascend,
            allow_diagonal_descend: p.allow_diagonal_descend,
            allow_downward: p.allow_downward,
            allow_water_bucket_fall: p.allow_water_bucket_fall,
            assume_walk_on_water: p.assume_walk_on_water,
            assume_walk_on_lava: p.assume_walk_on_lava,
            max_fall_no_water: max_fall_no_water.min(MAX_DROP),
            max_fall_bucket: p.max_fall_height_bucket.min(MAX_DROP),
            jump_penalty: p.jump_penalty as f32,
            walk_on_water_penalty: p.walk_on_water_penalty as f32,
            break_penalty: p.block_break_additional_penalty as f32,
            place_penalty: p.block_placement_penalty as f32,
            avoid_breaking: parse_blocks(&p.avoid_breaking),
            avoid: parse_blocks(&p.avoid),
            avoidances: Vec::new(),
            favored: HashSet::new(),
            backtrack_coefficient: p.backtrack_cost_favoring as f32,
        }
    }

    /// The multiplier for a move ending at `pos`: the previous path's favour times every
    /// avoidance sphere around it (Baritone's Favoring).
    pub fn favoring(&self, pos: BlockPos) -> f32 {
        let mut coefficient = if !self.favored.is_empty() && self.favored.contains(&pos) { self.backtrack_coefficient } else { 1. };
        for avoidance in &self.avoidances {
            coefficient *= avoidance.coefficient(pos);
        }
        coefficient
    }

    /// Whether anything changes costs by position, so moves can skip the work otherwise.
    pub fn has_favoring(&self) -> bool {
        !self.favored.is_empty() || !self.avoidances.is_empty()
    }
}

/// Registry tags usable as `#name` in the block lists.
fn tag(name: &str) -> Option<Vec<BlockKind>> {
    let tag = match name {
        "all_signs" | "signs" => &ALL_SIGNS,
        "anvil" | "anvils" => &ANVIL,
        "banners" => &BANNERS,
        "beds" => &BEDS,
        "campfires" => &CAMPFIRES,
        "copper_chests" => &COPPER_CHESTS,
        "doors" => &DOORS,
        "fence_gates" => &FENCE_GATES,
        "ice" => &ICE,
        "shulker_boxes" => &SHULKER_BOXES,
        "trapdoors" => &TRAPDOORS,
        _ => return None,
    };
    Some(tag.iter().copied().collect())
}

/// Block ids (`chest`, `minecraft:chest`) and `#tags`; unknown names are skipped with a warning.
pub fn parse_blocks(names: &[String]) -> HashSet<BlockKind> {
    let mut kinds = HashSet::new();
    for name in names {
        let name = name.trim().to_ascii_lowercase();
        let name = name.strip_prefix("minecraft:").unwrap_or(&name);
        if let Some(tag_name) = name.strip_prefix('#') {
            match tag(tag_name) {
                Some(blocks) => kinds.extend(blocks.iter().copied()),
                None => tracing::warn!("[pathing] unknown block tag #{tag_name}"),
            }
        } else {
            match BlockKind::from_str(name) {
                Ok(kind) => {
                    kinds.insert(kind);
                }
                Err(_) => tracing::warn!("[pathing] unknown block {name}"),
            }
        }
    }
    kinds
}

/// The settings a search uses when nobody captured any (tests, or a goto from outside nav.rs),
/// rebuilt only when the config changes.
pub fn defaults() -> Arc<SearchSettings> {
    static CACHE: LazyLock<Mutex<Option<(usize, Arc<SearchSettings>)>>> = LazyLock::new(|| Mutex::new(None));
    let config = config::get();
    let key = config as *const Config as usize;
    let mut cache = CACHE.lock();
    if let Some((k, settings)) = &*cache
        && *k == key
    {
        return settings.clone();
    }
    let settings = Arc::new(SearchSettings::from_config(config));
    *cache = Some((key, settings.clone()));
    settings
}

/// The settings this search runs with (the config's when nobody captured any).
pub fn settings(ctx: &MovesCtx) -> Arc<SearchSettings> {
    ctx.custom_state.get::<Arc<SearchSettings>>().cloned().unwrap_or_else(defaults)
}

/// A fresh pathfinder state holding `settings` and whatever else `current` held (the inventory
/// facts). Always a new state rather than an edit: a search still running keeps the state it
/// started with, and Azalea panics if a finished search can't replay its own edges.
pub fn state_with<T: Clone + Send + Sync + 'static>(current: Option<&CustomPathfinderState>, value: T) -> CustomPathfinderState {
    let state = CustomPathfinderState::default();
    {
        let mut new = state.0.write();
        if let Some(current) = current {
            let current = current.0.read();
            if let Some(settings) = current.get::<Arc<SearchSettings>>() {
                new.insert(settings.clone());
            }
            if let Some(carried) = current.get::<super::place_moves::Scaffolding>() {
                new.insert(*carried);
            }
        }
        new.insert(value);
    }
    state
}

/// Capture the settings for the next search of this bot: `[pathing]`, mobs and spawners nearby
/// (unless `avoid_mobs` is off or the bot flies), and the previous path to favour.
pub fn prepare(bot: &Client, avoid_mobs: bool, previous_path: &[BlockPos]) {
    let config = config::get();
    let mut settings = SearchSettings::from_config(config);
    let p = &config.pathing;
    if p.backtrack_cost_favoring != 1. {
        settings.favored = previous_path.iter().copied().collect();
    }
    if avoid_mobs && p.avoid_mobs {
        settings.avoidances = avoidances(bot, p);
    }
    let settings = Arc::new(settings);
    let mut ecs = bot.ecs.write();
    let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return };
    let state = state_with(entity.get::<CustomPathfinderState>(), settings);
    entity.insert(state);
}

/// How far around the bot mobs count (Baritone uses every loaded mob; farther ones can't matter
/// to a path that's re-planned every few seconds anyway).
const MOB_SCAN_RADIUS: f64 = 64.;
/// Chunks around the bot searched for spawners (Baritone: two).
const SPAWNER_SCAN_CHUNKS: i32 = 2;

fn avoidances(bot: &Client, p: &config::Pathing) -> Vec<Avoidance> {
    let mut avoidances = Vec::new();
    let Ok(here) = bot.position() else { return avoidances };
    let Ok(world_name) = bot.component::<WorldName>().map(|w| w.clone()) else { return avoidances };
    if p.mob_avoidance_coefficient != 1. {
        let mobs: Vec<Vec3> = {
            let mut ecs = bot.ecs.write();
            let mut query = ecs.query_filtered::<(&WorldName, &Position), crate::combat::Hostile>();
            query
                .iter(&ecs)
                .filter(|(w, p)| **w == world_name && p.distance_to(here) <= MOB_SCAN_RADIUS)
                .map(|(_, p)| **p)
                .collect()
        };
        avoidances.extend(
            mobs.into_iter()
                .map(|m| Avoidance::new(BlockPos::from(m), p.mob_avoidance_radius, p.mob_avoidance_coefficient as f32)),
        );
    }
    if p.mob_spawner_avoidance_coefficient != 1.
        && let Ok(world) = bot.world()
    {
        let world = world.read();
        let center = ChunkPos::from(BlockPos::from(here));
        let spawner = BlockStates::from(BlockKind::Spawner);
        let min_y = world.chunks.min_y();
        for dx in -SPAWNER_SCAN_CHUNKS..=SPAWNER_SCAN_CHUNKS {
            for dz in -SPAWNER_SCAN_CHUNKS..=SPAWNER_SCAN_CHUNKS {
                let pos = ChunkPos::new(center.x + dx, center.z + dz);
                if let Some(chunk) = world.chunks.get(&pos) {
                    find_blocks_in_chunk(&spawner, pos, &chunk.read(), min_y, |b| {
                        avoidances.push(Avoidance::new(b, p.mob_spawner_avoidance_radius, p.mob_spawner_avoidance_coefficient as f32));
                    });
                }
            }
        }
    }
    avoidances
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mob_avoidance_multiplies_costs_inside_the_sphere() {
        let mut s = SearchSettings::from_config(&Config::default());
        s.avoidances.push(Avoidance::new(BlockPos::new(0, 64, 0), 8, 1.5));
        assert_eq!(s.favoring(BlockPos::new(8, 64, 0)), 1.5, "on the sphere's edge");
        assert_eq!(s.favoring(BlockPos::new(6, 70, 0)), 1.0, "outside (6²+6² > 8²)");
        // Two overlapping mobs multiply, and the previous path halves it again.
        s.avoidances.push(Avoidance::new(BlockPos::new(2, 64, 0), 8, 1.5));
        s.favored.insert(BlockPos::new(1, 64, 0));
        assert!((s.favoring(BlockPos::new(1, 64, 0)) - 1.5 * 1.5 * 0.5).abs() < 1e-6);
        assert!(s.has_favoring());
    }

    #[test]
    fn block_lists_take_ids_and_tags() {
        let kinds = parse_blocks(&["chest".into(), "minecraft:furnace".into(), "#beds".into(), "nonsense".into()]);
        assert!(kinds.contains(&BlockKind::Chest) && kinds.contains(&BlockKind::Furnace));
        assert!(kinds.contains(&BlockKind::RedBed) && kinds.contains(&BlockKind::WhiteBed));
        let defaults = SearchSettings::from_config(&Config::default());
        for kind in [BlockKind::Chest, BlockKind::CraftingTable, BlockKind::OakDoor, BlockKind::IronDoor, BlockKind::Spawner, BlockKind::ShulkerBox, BlockKind::OakSign, BlockKind::Ice] {
            assert!(defaults.avoid_breaking.contains(&kind), "{kind:?}");
        }
        assert!(defaults.avoid.contains(&BlockKind::Tripwire));
    }
}
