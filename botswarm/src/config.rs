//! `botswarm.toml`: the settings worth changing without recompiling. A missing file is
//! written out with the defaults; missing keys take their defaults.

use std::{fs, sync::OnceLock};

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
        }
    }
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
}

impl Default for Mining {
    fn default() -> Self {
        Mining { branch_length: 64, branch_spacing: 3, side_branch_length: 16, strip_count: 5, torch_every: 8, vein_limit: 32 }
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

static CONFIG: OnceLock<Config> = OnceLock::new();

/// Read (or create) the config file. Call once at startup.
pub fn load() -> Result<&'static Config, String> {
    let config = match fs::read_to_string(FILE) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{FILE}: {e}"))?,
        Err(_) => {
            let config = Config::default();
            if let Ok(text) = toml::to_string_pretty(&config) {
                let _ = fs::write(FILE, format!("# botswarm settings. Delete a line to get its default back.\n\n{text}"));
            }
            config
        }
    };
    Ok(CONFIG.get_or_init(|| config))
}

/// The loaded config (defaults if `load` never ran, as in tests).
pub fn get() -> &'static Config {
    CONFIG.get_or_init(Config::default)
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
