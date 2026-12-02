//! Runtime settings, after Baritone's `#set`: read and change botswarm.toml keys while the
//! swarm runs. Keys are `section.key`; a bare key works when only one section has it, and
//! Baritone's setting names work too (`allowParkour`, case and underscores ignored). Every
//! change is saved to the file right away, as Baritone does.

use std::collections::BTreeMap;

use parking_lot::Mutex;
use toml::{Table, Value};

use crate::config::{self, Config};

/// Baritone setting names whose botswarm key isn't simply their snake_case form (those are
/// found without a table entry: `allowBreak` finds `pathing.allow_break`).
const ALIASES: &[(&str, &str)] = &[
    ("primaryTimeoutMS", "pathing.min_timeout_ms"),
    ("failureTimeoutMS", "pathing.max_timeout_ms"),
    ("planAheadPrimaryTimeoutMS", "pathing.stuck_min_timeout_ms"),
    ("planAheadFailureTimeoutMS", "pathing.stuck_max_timeout_ms"),
    ("allowPlace", "pathing.allow_building"),
    ("autoTool", "survival.auto_tool"),
    ("itemSaver", "survival.save_tools"),
    ("doDeathWaypoints", "waypoints.death_waypoints"),
    ("blocksToAvoidBreaking", "pathing.avoid_breaking"),
    ("blocksToAvoid", "pathing.avoid"),
    ("avoidance", "pathing.avoid_mobs"),
    ("backtrackCostFavoringCoefficient", "pathing.backtrack_cost_favoring"),
    ("walkOnWaterOnePenalty", "pathing.walk_on_water_penalty"),
    ("minYLevelWhileMining", "mining.min_y"),
    ("maxYLevelWhileMining", "mining.max_y"),
    ("mineScanDroppedItems", "mining.scan_dropped_items"),
    ("chunkCaching", "memory.enabled"),
    ("elytraFireworkSpeed", "elytra.firework_speed"),
    ("elytraMinimumDurability", "elytra.min_durability"),
    ("elytraMinFireworksBeforeLanding", "elytra.min_fireworks"),
    ("elytraSimulationTicks", "elytra.simulation_ticks"),
    ("elytraPitchRange", "elytra.pitch_range"),
];

/// One change at a time, so two orders can't each overwrite the other's edit.
static EDIT: Mutex<()> = Mutex::new(());

/// Set a key from its text form (TOML: `true`, `12`, `1.5`, `"text"`; plain words are fine
/// for text keys). Returns `section.key = value` as stored.
pub fn set(name: &str, value: &str) -> Result<String, String> {
    change(name, |config, path| {
        let current = lookup(&to_table(config)?, path).or(lookup(&to_table(&Config::default())?, path)).cloned();
        apply(config, path, Some(parse_value(value, current.as_ref())))
    })
}

/// Flip a true/false key (Baritone's `set toggle`).
pub fn toggle(name: &str) -> Result<String, String> {
    change(name, flip)
}

/// Put a key back to its default; `all` resets every key.
pub fn reset(name: &str) -> Result<String, String> {
    if name.eq_ignore_ascii_case("all") {
        let _edit = EDIT.lock();
        config::replace(Config::default());
        save_quietly();
        return Ok("all settings reset".into());
    }
    change(name, |config, path| apply(config, path, None))
}

/// Keys that differ from their defaults, with their current values, sorted.
pub fn modified() -> Vec<(String, String)> {
    modified_in(config::get())
}

/// `section.key = value (default …)` for a key, or None if there's no such key.
pub fn describe(name: &str) -> Option<String> {
    let config = config::get();
    describe_in(config, &resolve(config, name).ok()?)
}

fn change(name: &str, edit: impl FnOnce(&Config, &str) -> Result<Config, String>) -> Result<String, String> {
    let _edit = EDIT.lock();
    let config = config::get();
    let path = resolve(config, name)?;
    let new = edit(config, &path)?;
    let text = format!("{path} = {}", value_text(lookup(&to_table(&new)?, &path)));
    config::replace(new);
    save_quietly();
    Ok(text)
}

/// The change stands for this run even if the file can't be written.
fn save_quietly() {
    if let Err(e) = config::save() {
        tracing::warn!("couldn't save {}: {e}", config::FILE);
    }
}

fn to_table(config: &Config) -> Result<Table, String> {
    Table::try_from(config).map_err(|e| e.to_string())
}

/// Lowercase without underscores, so `allowBreak`, `allowbreak` and `allow_break` match.
fn squash(name: &str) -> String {
    name.chars().filter(|&c| c != '_').flat_map(char::to_lowercase).collect()
}

/// Every `section.key` with its value.
fn leaves(table: &Table) -> BTreeMap<String, &Value> {
    let mut out = BTreeMap::new();
    for (section, value) in table {
        match value.as_table() {
            Some(keys) => out.extend(keys.iter().map(|(key, v)| (format!("{section}.{key}"), v))),
            None => {
                out.insert(section.clone(), value);
            }
        }
    }
    out
}

fn lookup<'a>(table: &'a Table, path: &str) -> Option<&'a Value> {
    match path.split_once('.') {
        Some((section, key)) => table.get(section)?.as_table()?.get(key),
        None => table.get(path),
    }
}

/// The `section.key` a setting name means: a dotted path (matched loosely), a Baritone
/// alias, or a key only one section has.
pub fn resolve(config: &Config, name: &str) -> Result<String, String> {
    let current = to_table(config)?;
    let defaults = to_table(&Config::default())?;
    let mut known = leaves(&defaults);
    known.extend(leaves(&current));
    let wanted = squash(name);
    if let Some((section, key)) = name.split_once('.') {
        let Some(section) = defaults.keys().find(|s| squash(s) == squash(section)) else {
            return Err(format!("unknown setting {name}"));
        };
        let prefix = format!("{section}.");
        let key = known
            .keys()
            .filter_map(|path| path.strip_prefix(&prefix))
            .find(|k| squash(k) == squash(key))
            // Unset optional keys aren't listed; `apply` rejects a name serde doesn't know.
            .unwrap_or(key);
        return Ok(format!("{section}.{key}"));
    }
    let hits: Vec<&String> =
        known.keys().filter(|path| path.split_once('.').is_some_and(|(_, key)| squash(key) == wanted)).collect();
    match hits[..] {
        [path] => Ok(path.clone()),
        // A real key wins over an alias, so a key added later under Baritone's name takes over.
        [] => match ALIASES.iter().find(|(alias, _)| squash(alias) == wanted) {
            Some((_, path)) => Ok((*path).into()),
            None => Err(format!("unknown setting {name}")),
        },
        _ => Err(format!("{name} could be {}", hits.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

/// Read a value typed in chat. Text keys take the words as they are (quotes optional), so
/// `set log.level debug` works; anything else is parsed as TOML.
fn parse_value(text: &str, current: Option<&Value>) -> Value {
    match (current, text.parse::<Value>()) {
        (Some(Value::String(_)), Ok(Value::String(s))) => Value::String(s),
        (Some(Value::String(_)), _) | (_, Err(_)) => Value::String(text.to_owned()),
        (_, Ok(v)) => v,
    }
}

/// `config` with `path` set to `value` (None: back to its default), checked by reading the
/// whole thing back as a Config.
fn apply(config: &Config, path: &str, value: Option<Value>) -> Result<Config, String> {
    let mut table = to_table(config)?;
    let (section, key) = path.split_once('.').ok_or_else(|| format!("unknown setting {path}"))?;
    let keys = table.get_mut(section).and_then(Value::as_table_mut).ok_or_else(|| format!("unknown setting {path}"))?;
    let setting = value.is_some();
    match value {
        Some(v) => keys.insert(key.to_owned(), v),
        None => keys.remove(key),
    };
    let new: Config = Value::Table(table).try_into().map_err(|e| format!("bad value for {path}: {e}"))?;
    // Unknown keys are ignored when reading (old files keep working), so a misspelt key
    // would vanish silently: it has to survive the round trip.
    if setting && lookup(&to_table(&new)?, path).is_none() {
        return Err(format!("unknown setting {path}"));
    }
    Ok(new)
}

fn value_text(value: Option<&Value>) -> String {
    value.map_or_else(|| "unset".into(), Value::to_string)
}

fn flip(config: &Config, path: &str) -> Result<Config, String> {
    let Some(Value::Boolean(on)) = lookup(&to_table(config)?, path).cloned() else {
        return Err(format!("{path} isn't a true/false setting"));
    };
    apply(config, path, Some(Value::Boolean(!on)))
}

fn modified_in(config: &Config) -> Vec<(String, String)> {
    let (Ok(current), Ok(defaults)) = (to_table(config), to_table(&Config::default())) else { return Vec::new() };
    let (current, defaults) = (leaves(&current), leaves(&defaults));
    let mut paths: Vec<&String> = current.keys().chain(defaults.keys()).collect();
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .filter(|path| current.get(*path) != defaults.get(*path))
        .map(|path| (path.clone(), value_text(current.get(path).copied())))
        .collect()
}

fn describe_in(config: &Config, path: &str) -> Option<String> {
    let current = to_table(config).ok()?;
    let defaults = to_table(&Config::default()).ok()?;
    let (now, default) = (lookup(&current, path), lookup(&defaults, path));
    if now.is_none() && default.is_none() {
        // Unset optional keys can't be told from unknown ones; check the section at least.
        lookup(&defaults, path.split_once('.')?.0)?;
    }
    Some(if now == default {
        format!("{path} = {} (default)", value_text(now))
    } else {
        format!("{path} = {} (default {})", value_text(now), value_text(default))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Build;

    fn set_in(config: &Config, name: &str, value: &str) -> Result<Config, String> {
        let path = resolve(config, name)?;
        let current = lookup(&to_table(config)?, &path).cloned();
        apply(config, &path, Some(parse_value(value, current.as_ref())))
    }

    #[test]
    fn set_validates_and_resets() {
        let base = Config::default();
        let c = set_in(&base, "build.max_failures", "9").unwrap();
        assert_eq!(c.build.max_failures, 9);
        assert_eq!(modified_in(&c), [("build.max_failures".to_owned(), "9".to_owned())]);
        assert_eq!(describe_in(&c, "build.max_failures").unwrap(), "build.max_failures = 9 (default 5)");

        assert!(set_in(&base, "build.max_failures", "-1").is_err(), "u32 can't be negative");
        assert!(set_in(&base, "build.max_failures", "lots").is_err());
        assert!(set_in(&base, "build.max_failurez", "3").is_err(), "typo");
        assert!(set_in(&base, "nosuch.key", "3").is_err());

        // Integers are fine for float keys, plain words for text and enum keys.
        assert_eq!(set_in(&base, "combat.guard_radius", "20").unwrap().combat.guard_radius, 20.);
        assert_eq!(set_in(&base, "log.level", "debug").unwrap().log.level, "debug");
        assert_eq!(set_in(&base, "creative.mode", "on").unwrap().creative.mode, config::CreativeMode::On);
        assert!(set_in(&base, "creative.mode", "sideways").is_err());

        // Optional keys missing from the file can still be set, and reset to unset.
        let capped = set_in(&base, "creative.max_flight_altitude", "200").unwrap();
        assert_eq!(capped.creative.max_flight_altitude, Some(200));
        let back = apply(&capped, "creative.max_flight_altitude", None).unwrap();
        assert_eq!(back.creative.max_flight_altitude, None);
        assert!(modified_in(&back).is_empty());

        let reset = apply(&c, "build.max_failures", None).unwrap();
        assert_eq!(reset.build.max_failures, Build::default().max_failures);
    }

    #[test]
    fn names_resolve() {
        let c = Config::default();
        assert_eq!(resolve(&c, "pathing.allow_building").unwrap(), "pathing.allow_building");
        assert_eq!(resolve(&c, "Pathing.AllowBuilding").unwrap(), "pathing.allow_building");
        assert_eq!(resolve(&c, "allowBuilding").unwrap(), "pathing.allow_building");
        assert_eq!(resolve(&c, "itemSaver").unwrap(), "survival.save_tools");
        assert_eq!(resolve(&c, "primarytimeoutms").unwrap(), "pathing.min_timeout_ms");
        assert_eq!(resolve(&c, "vein_limit").unwrap(), "mining.vein_limit");
        assert_eq!(resolve(&c, "allowBreak").unwrap(), "pathing.allow_break");
        assert_eq!(resolve(&c, "legitmine").unwrap(), "mining.legit_mine");
        assert_eq!(resolve(&c, "buildInLayers").unwrap(), "build.build_in_layers");
        assert_eq!(resolve(&c, "minYLevelWhileMining").unwrap(), "mining.min_y");
        assert!(resolve(&c, "enabled").unwrap_err().contains("could be"), "memory.enabled or elytra.enabled");
        assert!(resolve(&c, "nonsense").is_err());
        // Every alias points at a real key.
        let keys = leaves(&to_table(&c).unwrap()).into_keys().collect::<Vec<_>>();
        for (alias, path) in ALIASES {
            assert!(keys.iter().any(|k| k == path), "{alias} -> {path}");
        }
    }

    #[test]
    fn toggling_needs_a_flag() {
        let c = Config::default();
        let off = flip(&c, "pathing.allow_building").unwrap();
        assert!(!off.pathing.allow_building);
        assert!(flip(&off, "pathing.allow_building").unwrap().pathing.allow_building);
        assert!(flip(&c, "build.max_failures").is_err());
    }

    #[test]
    fn saved_file_reads_back() {
        let path = std::env::temp_dir().join(format!("botswarm-settings-{}.toml", std::process::id()));
        std::fs::write(&path, "# my notes\n# second line\n\n[build]\nmax_failures = 2\n").unwrap();
        let c = set_in(&config::load_from(&path).unwrap(), "survival.auto_tool", "false").unwrap();
        assert_eq!(c.build.max_failures, 2);
        config::save_to(&c, &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# my notes\n# second line\n\n["), "{text}");
        let back = config::load_from(&path).unwrap();
        assert!(!back.survival.auto_tool);
        assert_eq!(back.build.max_failures, 2);
        std::fs::remove_file(&path).unwrap();
    }
}
