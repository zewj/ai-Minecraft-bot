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
    /// Blocks per tick while flying (vanilla accepts up to about 1).
    pub fly_speed: f64,
    /// Place against thin air in survival too. Vanilla allows it; anti-cheats often don't.
    pub airplace_in_survival: bool,
}

impl Default for Creative {
    fn default() -> Self {
        Creative { mode: CreativeMode::Auto, fly: true, fly_speed: 0.9, airplace_in_survival: false }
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
}

impl Default for Build {
    fn default() -> Self {
        Build { claim_lease_secs: 45, max_failures: 5, auto_resume: true, restock_per_item: 256 }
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
    pub flee_below_health: f32,
    /// Bots go and fight mobs attacking another bot nearby.
    pub help_allies: bool,
    pub help_radius: f64,
}

impl Default for Combat {
    fn default() -> Self {
        Combat { flee_below_health: 8., help_allies: true, help_radius: 24. }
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
