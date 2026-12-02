//! `botswarm.toml`: the settings worth changing without recompiling. A missing file is
//! written out with the defaults; missing keys take their defaults.

use std::{fs, path::Path};

use parking_lot::RwLock;

use serde::{Deserialize, Serialize};

pub const FILE: &str = "botswarm.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub creative: Creative,
    pub pathing: Pathing,
    pub build: Build,
    pub chat: Chat,
    pub combat: Combat,
    pub log: Log,
    pub mining: Mining,
    pub survival: Survival,
    pub crafting: Crafting,
    pub waypoints: Waypoints,
    pub memory: Memory,
    pub elytra: Elytra,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CreativeMode {
    /// Use creative behaviour when the server says the bot is in creative.
    #[default]
    Auto,
    /// Always behave as in creative (for servers that hide the gamemode).
    On,
    /// Never: survival logic even in creative.
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Creative {
    pub mode: CreativeMode,
    /// Fly instead of walking while in creative.
    pub fly: bool,
    /// Flying speed as a multiple of the base 0.9 blocks per tick. The result is capped at
    /// 1 block per tick, about a vanilla client's sprint-flying speed.
    pub fly_speed: f64,
    /// Highest feet y to fly or cruise at (unset: up to the build limit). A target above it
    /// is still reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_flight_altitude: Option<i32>,
    /// Place against thin air in survival too. Vanilla allows it; anti-cheats often don't.
    pub airplace_in_survival: bool,
}

impl Default for Creative {
    fn default() -> Self {
        Creative { mode: CreativeMode::Auto, fly: true, fly_speed: 1., max_flight_altitude: None, airplace_in_survival: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Pathing {
    /// Search time for ordinary moves: settle for a partial path after `min`, give up at `max`.
    pub min_timeout_ms: u64,
    pub max_timeout_ms: u64,
    /// Search time once a trip is stuck, to find long detours.
    pub stuck_min_timeout_ms: u64,
    pub stuck_max_timeout_ms: u64,
    /// Seconds without real progress before recovery starts.
    pub stuck_seconds: u64,
    /// Pillar and bridge on trips that may dig.
    pub allow_building: bool,
    /// Keep this many blocks away from other bots when picking a spot to stand.
    pub bot_spacing: f64,
    /// Break blocks in the way on trips that may dig (Baritone allowBreak). Off: never dig,
    /// even when stuck.
    pub allow_break: bool,
    /// Sprint along paths (Baritone allowSprint).
    pub allow_sprint: bool,
    /// Jump gaps of up to 3 blocks (Baritone allowParkour, which defaults off there; Azalea's
    /// parkour is reliable and has always been on here).
    pub allow_parkour: bool,
    /// Place a block mid-jump to land a gap with no floor on the far side (Baritone
    /// allowParkourPlace). Also needs `allow_parkour` and `allow_building`.
    pub allow_parkour_place: bool,
    /// Step down a block diagonally (Baritone allowDiagonalDescend).
    pub allow_diagonal_descend: bool,
    /// Jump up a block diagonally (Baritone allowDiagonalAscend).
    pub allow_diagonal_ascend: bool,
    /// Dig straight down through the block underfoot, and climb straight down ladders
    /// (Baritone allowDownward). Off: stairs instead of shafts.
    pub allow_downward: bool,
    /// Jump off drops taller than `max_fall_height_no_water` with a water bucket, empty it
    /// just before landing and pick the water back up (Baritone allowWaterBucketFall).
    pub allow_water_bucket_fall: bool,
    /// Tallest drop onto solid ground without a water bucket (Baritone maxFallHeightNoWater).
    pub max_fall_height_no_water: u32,
    /// With no-fall (cheats.rs) fall damage can't happen, so any drop up to 28 blocks counts
    /// as safe whatever `max_fall_height_no_water` says. Turn off on servers that stop no-fall,
    /// to get Baritone's limits (and water bucket landings) back.
    pub no_fall_damage: bool,
    /// Tallest drop with a water bucket to land in (Baritone maxFallHeightBucket).
    pub max_fall_height_bucket: u32,
    /// Blocks a path never breaks: block ids, or `#tag` for beds, doors, signs and so on
    /// (Baritone blocksToAvoidBreaking plus its hard-coded ice and infested blocks). Mining
    /// and building orders still break them on purpose.
    pub avoid_breaking: Vec<String>,
    /// Blocks a path never walks into (Baritone blocksToAvoid).
    pub avoid: Vec<String>,
    /// Keep away from hostile mobs and spawners when planning (Baritone avoidance). Skipped
    /// while flying.
    pub avoid_mobs: bool,
    /// Path costs within this many blocks of a hostile mob are multiplied by
    /// `mob_avoidance_coefficient` (Baritone mobAvoidanceRadius).
    pub mob_avoidance_radius: i32,
    /// Above 1 keeps away from mobs, below 1 seeks them out, 1 ignores them (Baritone
    /// mobAvoidanceCoefficient).
    pub mob_avoidance_coefficient: f64,
    /// The same around mob spawners (Baritone mobSpawnerAvoidanceRadius).
    pub mob_spawner_avoidance_radius: i32,
    /// Baritone mobSpawnerAvoidanceCoefficient.
    pub mob_spawner_avoidance_coefficient: f64,
    /// Moves back onto the previous path cost this much of their usual price when re-planning
    /// toward the same target, so the bot doesn't flip between two routes (Baritone
    /// backtrackCostFavoringCoefficient; 1 turns it off).
    pub backtrack_cost_favoring: f64,
    /// Extra ticks per block walked on water (Baritone walkOnWaterOnePenalty; only with
    /// `assume_walk_on_water`).
    pub walk_on_water_penalty: f64,
    /// Extra ticks for each jump: ascending, pillaring, parkour (Baritone jumpPenalty).
    pub jump_penalty: f64,
    /// Extra ticks for each block broken, so routes that don't dig win ties (Baritone
    /// blockBreakAdditionalPenalty).
    pub block_break_additional_penalty: f64,
    /// Extra ticks for each block placed, to save throwaway blocks (Baritone
    /// blockPlacementPenalty).
    pub block_placement_penalty: f64,
    /// Treat still water as a floor, for clients with a walk-on-water mod (Baritone
    /// assumeWalkOnWater).
    pub assume_walk_on_water: bool,
    /// Treat still lava as a floor, for fire resistance plus walk-on-lava (Baritone
    /// assumeWalkOnLava).
    pub assume_walk_on_lava: bool,
    /// Start planning the next stretch of a partial path once the rest of it is worth less
    /// than this many ticks, so the bot doesn't stop at its end (Baritone
    /// planningTickLookahead).
    pub planning_tick_lookahead: u32,
}

impl Default for Pathing {
    fn default() -> Self {
        Pathing {
            min_timeout_ms: 300,
            max_timeout_ms: 2500,
            stuck_min_timeout_ms: 1500,
            stuck_max_timeout_ms: 8000,
            stuck_seconds: 8,
            allow_building: true,
            bot_spacing: 1.5,
            allow_break: true,
            allow_sprint: true,
            allow_parkour: true,
            allow_parkour_place: false,
            allow_diagonal_descend: false,
            allow_diagonal_ascend: false,
            allow_downward: true,
            allow_water_bucket_fall: true,
            max_fall_height_no_water: 3,
            no_fall_damage: true,
            max_fall_height_bucket: 20,
            avoid_breaking: [
                "crafting_table", "furnace", "blast_furnace", "smoker", "chest", "trapped_chest", "#copper_chests", "barrel",
                "ender_chest", "#shulker_boxes", "#beds", "#doors", "#all_signs", "#anvil", "hopper", "dropper", "dispenser",
                "spawner", "brewing_stand", "enchanting_table", "beacon", "lectern", "respawn_anchor", "lodestone", "ice",
                "infested_stone", "infested_cobblestone", "infested_stone_bricks", "infested_mossy_stone_bricks",
                "infested_cracked_stone_bricks", "infested_chiseled_stone_bricks", "infested_deepslate",
            ]
            .map(String::from)
            .into(),
            avoid: vec!["tripwire".into()],
            avoid_mobs: true,
            mob_avoidance_radius: 8,
            mob_avoidance_coefficient: 1.5,
            mob_spawner_avoidance_radius: 16,
            mob_spawner_avoidance_coefficient: 2.0,
            backtrack_cost_favoring: 0.5,
            walk_on_water_penalty: 3.,
            jump_penalty: 2.,
            block_break_additional_penalty: 2.,
            block_placement_penalty: 20.,
            assume_walk_on_water: false,
            assume_walk_on_lava: false,
            planning_tick_lookahead: 150,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Build {
    /// A claimed task returns to the pool if its bot hasn't finished it in this many seconds.
    pub claim_lease_secs: u64,
    /// Give up on one block after this many failed attempts.
    pub max_failures: u32,
    /// Restart saved builds when the swarm starts.
    pub auto_resume: bool,
    /// How many of each missing item to fetch per trip to the supply chests (capped by room).
    pub restock_per_item: u32,
    /// Blocks placed per tick when several are within reach (each with its own aim). Vanilla
    /// has no limit; anti-cheat plugins may want 1.
    pub max_places_per_tick: u32,
    /// `build preview` estimate: blocks a creative builder places per minute for each click
    /// allowed per tick (`max_places_per_tick`). Conservative: flying between spots included.
    pub preview_creative_per_min: f64,
    /// `build preview` estimate: blocks a survival builder places per minute, walking,
    /// scaffolding and restocking included.
    pub preview_survival_per_min: f64,
    /// Baritone buildInLayers: work on one band of `layer_height` layers at a time, in
    /// `layer_order`, and only start the next band when nothing in this one can be done.
    pub build_in_layers: bool,
    /// Baritone layerOrder: "bottom-up" or "top-down" (for `build_in_layers`).
    pub layer_order: LayerOrder,
    /// Baritone layerHeight: how many block layers one band holds (for `build_in_layers`).
    pub layer_height: u32,
    /// Baritone buildIgnoreBlocks: blocks left alone where the plan wants air, as if they
    /// were air (e.g. ["short_grass", "snow"]).
    pub build_ignore_blocks: Vec<String>,
    /// Baritone buildIgnoreExisting: never break anything the plan disagrees with; only fill
    /// empty (or replaceable, like grass) spots.
    pub build_ignore_existing: bool,
    /// Baritone buildSubstitutes: planned block → blocks built instead, first one in the
    /// inventory wins; one already standing there is accepted. TOML: `{ stone = ["cobblestone",
    /// "andesite"] }`. List the planned block itself to keep it as the first choice.
    pub build_substitutes: std::collections::BTreeMap<String, Vec<String>>,
    /// Baritone okIfAir: planned blocks that may stay air (left out rather than placed).
    pub ok_if_air: Vec<String>,
    /// Baritone buildIgnoreDirection: accept blocks that face the wrong way (facing, axis,
    /// rotation, stair/trapdoor half) instead of breaking and placing them again.
    pub build_ignore_direction: bool,
    /// Baritone mapArtMode: in schematic builds, only the top block of each column (what a map
    /// shows) and the air above it matter; everything under it is left as it is.
    pub map_art_mode: bool,
    /// Baritone buildRepeat: after finishing, build the same plan again shifted by this
    /// [x, y, z] (e.g. [0, 0, -5] for a tunnel or highway). [0, 0, 0] builds once.
    pub build_repeat: [i32; 3],
    /// Baritone buildRepeatCount: how many copies `build_repeat` makes in total, the first
    /// included; -1 keeps going until stopped.
    pub build_repeat_count: i32,
}

impl Default for Build {
    fn default() -> Self {
        Build {
            claim_lease_secs: 45,
            max_failures: 5,
            auto_resume: true,
            restock_per_item: 256,
            max_places_per_tick: 4,
            preview_creative_per_min: 100.,
            preview_survival_per_min: 25.,
            build_in_layers: false,
            layer_order: LayerOrder::BottomUp,
            layer_height: 1,
            build_ignore_blocks: Vec::new(),
            build_ignore_existing: false,
            build_substitutes: Default::default(),
            ok_if_air: Vec::new(),
            build_ignore_direction: false,
            map_art_mode: false,
            build_repeat: [0, 0, 0],
            build_repeat_count: -1,
        }
    }
}

/// Which end of a build `build_in_layers` starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayerOrder {
    #[default]
    BottomUp,
    TopDown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Chat {
    /// Ticks between chat messages from one bot (vanilla kicks above about 1 per second).
    pub pace_ticks: u64,
    /// Seconds between status pushes to mod users while a bot is busy.
    pub status_push_secs: u64,
}

impl Default for Chat {
    fn default() -> Self {
        Chat { pace_ticks: 22, status_push_secs: 30 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Combat {
    /// Run from fights at or below this health (out of 20).
    pub flee_below_health: f32,
    /// Bots go and fight mobs attacking another bot nearby.
    pub help_allies: bool,
    pub help_radius: f64,
    /// Idle and guarding bots fight on the move: rush archers in a zigzag, hit creepers and
    /// back off before they blow, back away from heavy hitters while the sword recharges.
    /// Never steps toward lava or a drop.
    pub kite: bool,
    /// Default `guard` radius in blocks.
    pub guard_radius: f64,
    /// Guarding bots pick up drops inside the guarded area.
    pub guard_pickup: bool,
}

impl Default for Combat {
    fn default() -> Self {
        Combat { flee_below_health: 8., help_allies: true, help_radius: 24., kite: true, guard_radius: 12., guard_pickup: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Survival {
    /// Mine each block with the fastest tool in the whole inventory (false: hotbar only).
    pub auto_tool: bool,
    /// Don't use a tool with 5 or fewer uses left, so it can still be repaired. Off by default:
    /// a spared pickaxe stops mining, while a broken one gets replaced (`crafting.auto_tools`).
    pub save_tools: bool,
    /// Eat the food that fits the hunger best, and harmful food only when starving.
    pub smart_food: bool,
    /// Repair worn armor when idle: at an anvil nearby with the material and the levels, or
    /// by combining two damaged unenchanted pieces in the crafting grid.
    pub repair_armor: bool,
    /// Repair armor below this fraction of its durability.
    pub repair_below: f64,
    /// How far to look for an anvil, in blocks.
    pub anvil_radius: f64,
    /// Drink or throw potions (and eat golden apples) when low, burning or fighting.
    pub use_potions: bool,
    /// Health (out of 20) at or below which healing potions get used.
    pub potion_health: f32,
}

impl Default for Survival {
    fn default() -> Self {
        Survival {
            auto_tool: true,
            save_tools: false,
            smart_food: true,
            repair_armor: false,
            repair_below: 0.25,
            anvil_radius: 32.,
            use_potions: true,
            potion_health: 8.,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Log {
    /// tracing filter, like "info" or "botswarm=debug,azalea=warn".
    pub level: String,
    /// Also log here (empty: console only).
    pub file: String,
}

impl Default for Log {
    fn default() -> Self {
        Log { level: "info,azalea=warn".into(), file: "botswarm.log".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Mining {
    /// Blocks in a branch mine's main tunnel, and in each strip mine tunnel.
    pub branch_length: i32,
    /// Blocks between side branches (or strip tunnels); 3 leaves two blocks of wall between
    /// them, so every block is seen from one tunnel or the other.
    pub branch_spacing: i32,
    /// Blocks in each side branch, left and right.
    pub side_branch_length: i32,
    /// Parallel tunnels in a strip mine.
    pub strip_count: i32,
    /// Place a torch every this many blocks of tunnel or stairs (0: never).
    pub torch_every: i32,
    /// Most blocks of one ore vein (or tree) taken after mining one of them.
    pub vein_limit: usize,
    /// Only mine blocks the bot could see: ones touching air or fluid. Remembered blocks are
    /// left alone too, since knowing about them is like seeing through walls (Baritone
    /// legitMine).
    pub legit_mine: bool,
    /// Lowest height a block is mined at (Baritone minYLevelWhileMining, which counts from the
    /// world bottom: -64 is the overworld bottom, so no limit).
    pub min_y: i32,
    /// Highest height a block is mined at (Baritone maxYLevelWhileMining).
    pub max_y: i32,
    /// Pick up dropped items of the blocks being mined lying within 16 blocks, such as drops
    /// a broken pickaxe or a fall left behind (Baritone mineScanDroppedItems).
    pub scan_dropped_items: bool,
    /// With nothing wanted in sight or remembered, walk out chunk by chunk in a spiral around
    /// where the order started to find more, instead of giving up (Baritone exploreForBlocks).
    /// Also used by `goto <block>`.
    pub explore_for_blocks: bool,
}

impl Default for Mining {
    fn default() -> Self {
        Mining {
            branch_length: 64,
            branch_spacing: 3,
            side_branch_length: 16,
            strip_count: 5,
            torch_every: 8,
            vein_limit: 32,
            legit_mine: false,
            min_y: -64,
            max_y: 2031,
            scan_dropped_items: true,
            explore_for_blocks: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// Remember where ores, chests, beds, portals and other useful blocks were seen, so
    /// mining, `goto <block>` and `find` still know about them after their chunks unload, and
    /// exploring skips chunks already seen (Baritone chunkCaching).
    pub enabled: bool,
    /// Most block positions remembered per dimension; past this the ones farthest from where
    /// the bots are get forgotten first.
    pub max_positions: usize,
    /// Keep the memory in memory/<server>-<dimension>.txt across restarts.
    pub save: bool,
    /// Seconds between saves while something new was seen (it's also saved on shutdown).
    pub save_every_secs: u64,
}

impl Default for Memory {
    fn default() -> Self {
        Memory { enabled: true, max_positions: 200_000, save: true, save_every_secs: 120 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Crafting {
    /// Craft a new pickaxe (the best the materials allow) when the last one breaks.
    pub auto_tools: bool,
    /// How far to look for a crafting table before placing or crafting one.
    pub table_search_radius: i32,
    /// How far to look for a furnace (or smoker or blast furnace) before placing or crafting one.
    pub furnace_search_radius: i32,
    /// Logs kept back from burning as furnace fuel while other fuel is left, for planks and
    /// sticks later.
    pub keep_logs: u32,
}

impl Default for Crafting {
    fn default() -> Self {
        Crafting { auto_tools: true, table_search_radius: 32, furnace_search_radius: 32, keep_logs: 4 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Waypoints {
    /// Save a `death` waypoint where a bot dies (the last 5 are kept), so `wp goto death`
    /// leads back to its items.
    pub death_waypoints: bool,
}

impl Default for Waypoints {
    fn default() -> Self {
        Waypoints { death_waypoints: true }
    }
}

/// Elytra flight (Baritone's elytra process); defaults are Baritone's where it has the setting.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Elytra {
    /// Let long survival trips fly with an elytra instead of walking (the `elytra` order flies
    /// either way).
    pub enabled: bool,
    /// Trips shorter than this many blocks (horizontally) walk.
    pub min_distance: f64,
    /// Only take off with firework rockets in the inventory: without them a glide can only go
    /// down.
    pub require_fireworks: bool,
    /// Cruise at this feet height. 0: follow the terrain, `cruise_above` blocks over the
    /// highest ground ahead.
    pub cruise_y: i32,
    /// Blocks kept between the bot and the highest ground ahead when `cruise_y` is 0.
    pub cruise_above: i32,
    /// Fewest ticks between two rockets (Baritone waits 10 after each).
    pub firework_interval_ticks: u32,
    /// Use a rocket when the speed drops below this many blocks per tick
    /// (Baritone's `elytraFireworkSpeed`).
    pub firework_speed: f64,
    /// Land when the elytra has this many uses or fewer left (gliding costs one a second), so
    /// it can still be repaired.
    pub min_durability: i32,
    /// Land early when fewer rockets than this are left (Baritone's
    /// `elytraMinFireworksBeforeLanding`); taking off needs at least this many.
    pub min_fireworks: u32,
    /// Ticks of gliding simulated for each pitch tried (Baritone's `elytraSimulationTicks`).
    pub simulation_ticks: u32,
    /// Pitches tried this many degrees either side of the line to the next point (Baritone's
    /// `elytraPitchRange`).
    pub pitch_range: f32,
}

impl Default for Elytra {
    fn default() -> Self {
        Elytra {
            enabled: true,
            min_distance: 200.,
            require_fireworks: true,
            cruise_y: 0,
            cruise_above: 30,
            firework_interval_ticks: 10,
            firework_speed: 1.2,
            min_durability: 10,
            min_fireworks: 5,
            simulation_ticks: 20,
            pitch_range: 25.,
        }
    }
}

/// Written above the settings when botswarm.toml is created, or saved without a header.
const HEADER: &str = "# botswarm settings. Delete a line to get its default back.\n\n";

/// The settings in force. Each runtime change leaks one new Config (they're rare and small)
/// so `get` can keep handing out plain `&'static` references that never go stale.
static CONFIG: RwLock<Option<&'static Config>> = RwLock::new(None);

/// Read (or create) the config file. Call once at startup.
pub fn load() -> Result<&'static Config, String> {
    Ok(replace(load_from(Path::new(FILE))?))
}

/// Read a config file; a missing one is written out with the defaults.
pub fn load_from(path: &Path) -> Result<Config, String> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(_) => {
            let config = Config::default();
            let _ = save_to(&config, path);
            Ok(config)
        }
    }
}

/// Re-read botswarm.toml (Baritone's `set load`), replacing every runtime change.
pub fn reload() -> Result<(), String> {
    replace(load_from(Path::new(FILE))?);
    Ok(())
}

/// Write the settings in force to botswarm.toml.
pub fn save() -> eyre::Result<()> {
    save_to(get(), Path::new(FILE))
}

/// Write `config` to `path`, keeping the comment lines at the top of the old file.
pub fn save_to(config: &Config, path: &Path) -> eyre::Result<()> {
    let old = fs::read_to_string(path).unwrap_or_default();
    let header: String = old.lines().take_while(|l| l.trim().is_empty() || l.starts_with('#')).map(|l| format!("{l}\n")).collect();
    let header = if header.contains('#') { header } else { HEADER.to_owned() };
    fs::write(path, format!("{header}{}", toml::to_string_pretty(config)?))?;
    Ok(())
}

/// Put `config` in force for every later `get`.
pub fn replace(config: Config) -> &'static Config {
    let config: &'static Config = Box::leak(Box::new(config));
    *CONFIG.write() = Some(config);
    config
}

/// The config in force (defaults if `load` never ran, as in tests).
pub fn get() -> &'static Config {
    if let Some(config) = *CONFIG.read() {
        return config;
    }
    *CONFIG.write().get_or_insert_with(|| Box::leak(Box::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_files_keep_defaults() {
        let c: Config = toml::from_str("[creative]\nmode = \"on\"\n[build]\nmax_failures = 9\n").unwrap();
        assert_eq!(c.creative.mode, CreativeMode::On);
        assert!(c.creative.fly);
        assert_eq!(c.creative.max_flight_altitude, None);
        let capped: Config = toml::from_str("[creative]\nmax_flight_altitude = 200\n").unwrap();
        assert_eq!(capped.creative.max_flight_altitude, Some(200));
        assert_eq!(c.build.max_failures, 9);
        assert_eq!(c.build.claim_lease_secs, Build::default().claim_lease_secs);
        assert_eq!(c.pathing.stuck_seconds, Pathing::default().stuck_seconds);
    }

    #[test]
    fn defaults_round_trip() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.chat.pace_ticks, Chat::default().pace_ticks);
    }
}
