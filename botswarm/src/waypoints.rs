//! Named saved spots, after Baritone's `#waypoints`: kept in waypoints.txt, one
//! `name x y z dimension [tag]` per line, oldest first. `home` is the waypoint named home;
//! deaths are recorded automatically (the last few only).

use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

use azalea::{BlockPos, Client};
use parking_lot::Mutex;

use crate::config;

const FILE: &str = "waypoints.txt";
/// Where `sethome` used to keep its one spot; folded into waypoints.txt on first use.
const LEGACY_HOME: &str = "home.txt";
/// Dimension for waypoints whose world isn't known (the old home file had none).
pub const OVERWORLD: &str = "minecraft:overworld";
/// Death waypoints kept; older ones are dropped as new deaths come in.
const DEATHS_KEPT: usize = 5;

/// Every bot shares the file: one read-modify-write at a time.
static LOCK: Mutex<()> = Mutex::new(());

/// What a waypoint is for, as in Baritone. Deaths pile up (newest wins on lookup); the
/// others replace an older waypoint of the same name in the same dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Home,
    Death,
    Bed,
    User,
}

impl Tag {
    pub const ALL: [Tag; 4] = [Tag::Home, Tag::Death, Tag::Bed, Tag::User];

    pub fn parse(text: &str) -> Option<Tag> {
        Tag::ALL.into_iter().find(|t| t.name().eq_ignore_ascii_case(text))
    }

    pub fn name(self) -> &'static str {
        match self {
            Tag::Home => "home",
            Tag::Death => "death",
            Tag::Bed => "bed",
            Tag::User => "user",
        }
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waypoint {
    pub name: String,
    pub pos: BlockPos,
    /// Dimension id, like `minecraft:the_nether`.
    pub dim: String,
    pub tag: Tag,
}

/// Chat form: `home 10 64 -3 overworld (home)`.
impl fmt::Display for Waypoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dim = self.dim.strip_prefix("minecraft:").unwrap_or(&self.dim);
        write!(f, "{} {} {} {} {dim} ({})", self.name, self.pos.x, self.pos.y, self.pos.z, self.tag)
    }
}

/// The dimension the bot is in, as waypoints record it.
pub fn dimension(bot: &Client) -> String {
    bot.world_name().map(|w| w.to_string()).unwrap_or_else(|_| OVERWORLD.into())
}

/// Save a waypoint. A death is added to the others (the oldest beyond the last few go);
/// any other tag replaces a waypoint of the same name in the same dimension.
pub fn save(name: &str, pos: BlockPos, dim: &str, tag: Tag) -> eyre::Result<()> {
    check_name(name)?;
    edit(Path::new("."), |list| add(list, Waypoint { name: name.into(), pos, dim: dim.into(), tag }))
}

/// The newest waypoint called `name` (or, failing that, tagged `name`, so `bed` finds the
/// bed whatever it's called), only in `dim` if given.
pub fn get(name: &str, dim: Option<&str>) -> Option<Waypoint> {
    find(&load(Path::new(".")), name, dim).cloned()
}

/// The waypoint to travel to from `dim`, or why there isn't one.
pub fn resolve(name: &str, dim: &str) -> Result<Waypoint, String> {
    let list = load(Path::new("."));
    match find(&list, name, Some(dim)) {
        Some(w) => Ok(w.clone()),
        None => Err(match find(&list, name, None) {
            Some(w) => format!("waypoint {name} is in {}", w.dim),
            None => format!("no waypoint named {name}"),
        }),
    }
}

/// All waypoints (only those with `tag`, if given), oldest first.
pub fn list(tag: Option<Tag>) -> Vec<Waypoint> {
    let mut list = load(Path::new("."));
    list.retain(|w| tag.is_none_or(|t| w.tag == t));
    list
}

/// Delete every waypoint called `name` (in any dimension); returns how many went.
pub fn delete(name: &str) -> eyre::Result<usize> {
    let mut removed = 0;
    edit(Path::new("."), |list| {
        let before = list.len();
        list.retain(|w| !w.name.eq_ignore_ascii_case(name));
        removed = before - list.len();
    })?;
    Ok(removed)
}

/// Delete every waypoint with `tag` (Baritone's `wp clear`); returns how many went.
pub fn clear(tag: Tag) -> eyre::Result<usize> {
    let mut removed = 0;
    edit(Path::new("."), |list| {
        let before = list.len();
        list.retain(|w| w.tag != tag);
        removed = before - list.len();
    })?;
    Ok(removed)
}

/// Record where a bot died (Baritone's `doDeathWaypoints`), so `wp goto death` leads back
/// to the dropped items.
pub fn on_death(pos: BlockPos, dim: &str) -> eyre::Result<()> {
    if !config::get().waypoints.death_waypoints {
        return Ok(());
    }
    save(Tag::Death.name(), pos, dim, Tag::Death)
}

/// The saved home, if any (newest, in any dimension).
pub fn home() -> Option<BlockPos> {
    get("home", None).map(|w| w.pos)
}

fn check_name(name: &str) -> eyre::Result<()> {
    if name.is_empty() || name.starts_with('#') || name.contains(char::is_whitespace) {
        eyre::bail!("a waypoint name is one word, not starting with #");
    }
    Ok(())
}

fn find<'a>(list: &'a [Waypoint], name: &str, dim: Option<&str>) -> Option<&'a Waypoint> {
    let in_dim = |w: &&Waypoint| dim.is_none_or(|d| w.dim == d);
    let tag = Tag::parse(name);
    list.iter().rev().filter(in_dim).find(|w| w.name.eq_ignore_ascii_case(name)).or_else(|| {
        let tag = tag?;
        list.iter().rev().filter(in_dim).find(|w| w.tag == tag)
    })
}

fn add(list: &mut Vec<Waypoint>, waypoint: Waypoint) {
    if waypoint.tag == Tag::Death {
        list.push(waypoint);
        let deaths = list.iter().filter(|w| w.tag == Tag::Death).count();
        let mut excess = deaths.saturating_sub(DEATHS_KEPT);
        list.retain(|w| {
            let drop = excess > 0 && w.tag == Tag::Death;
            excess -= usize::from(drop);
            !drop
        });
    } else {
        list.retain(|w| !(w.name.eq_ignore_ascii_case(&waypoint.name) && w.dim == waypoint.dim && w.tag != Tag::Death));
        list.push(waypoint);
    }
}

fn edit(dir: &Path, change: impl FnOnce(&mut Vec<Waypoint>)) -> eyre::Result<()> {
    let _guard = LOCK.lock();
    let mut list = load_locked(dir);
    change(&mut list);
    write(dir, &list)
}

fn load(dir: &Path) -> Vec<Waypoint> {
    let _guard = LOCK.lock();
    load_locked(dir)
}

/// Read the list, first folding in an old home.txt (then removed) if one is left over.
fn load_locked(dir: &Path) -> Vec<Waypoint> {
    let mut list = fs::read_to_string(dir.join(FILE)).map(|t| parse(&t)).unwrap_or_default();
    let legacy: PathBuf = dir.join(LEGACY_HOME);
    if let Ok(text) = fs::read_to_string(&legacy) {
        let migrated = migrate(&mut list, &text);
        if !migrated || write(dir, &list).is_ok() {
            let _ = fs::remove_file(&legacy);
        }
    }
    list
}

/// Add the home from an old home.txt (`x y z`) unless a home is already saved. Returns
/// whether the list changed.
fn migrate(list: &mut Vec<Waypoint>, home_text: &str) -> bool {
    let n: Vec<i32> = match home_text.split_whitespace().map(str::parse).collect() {
        Ok(n) => n,
        Err(_) => return false,
    };
    let [x, y, z] = n[..] else { return false };
    if find(list, "home", None).is_some() {
        return false;
    }
    list.push(Waypoint { name: "home".into(), pos: BlockPos::new(x, y, z), dim: OVERWORLD.into(), tag: Tag::Home });
    true
}

fn write(dir: &Path, list: &[Waypoint]) -> eyre::Result<()> {
    fs::write(dir.join(FILE), format(list))?;
    Ok(())
}

/// Lines that don't parse (and `#` comments) are skipped; a missing tag means `user`.
fn parse(text: &str) -> Vec<Waypoint> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Waypoint> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let mut words = line.split_whitespace();
    let name = words.next()?.to_owned();
    let mut coord = || words.next()?.parse::<i32>().ok();
    let pos = BlockPos::new(coord()?, coord()?, coord()?);
    let dim = words.next()?.to_owned();
    let tag = match words.next() {
        Some(t) => Tag::parse(t)?,
        None => Tag::User,
    };
    words.next().is_none().then_some(Waypoint { name, pos, dim, tag })
}

fn format(list: &[Waypoint]) -> String {
    list.iter().map(|w| format!("{} {} {} {} {} {}\n", w.name, w.pos.x, w.pos.y, w.pos.z, w.dim, w.tag)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wp(name: &str, x: i32, dim: &str, tag: Tag) -> Waypoint {
        Waypoint { name: name.into(), pos: BlockPos::new(x, 64, 0), dim: dim.into(), tag }
    }

    #[test]
    fn file_round_trips() {
        let list = vec![wp("base", 1, OVERWORLD, Tag::User), wp("home", -5, "minecraft:the_nether", Tag::Home)];
        assert_eq!(parse(&format(&list)), list);
        let read = parse("# comment\n\nmine 1 2 3 minecraft:overworld\nbad 1 2\nx 1 2 3 d nosuchtag\nbed 4 5 6 d bed\n");
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].tag, Tag::User);
        assert_eq!(read[0].pos, BlockPos::new(1, 2, 3));
        assert_eq!(read[1].tag, Tag::Bed);
    }

    #[test]
    fn same_name_replaces_per_dimension() {
        let mut list = Vec::new();
        add(&mut list, wp("home", 1, OVERWORLD, Tag::Home));
        add(&mut list, wp("home", 2, "minecraft:the_nether", Tag::Home));
        add(&mut list, wp("home", 3, OVERWORLD, Tag::Home));
        assert_eq!(list.len(), 2);
        assert_eq!(find(&list, "home", Some(OVERWORLD)).unwrap().pos.x, 3);
        assert_eq!(find(&list, "HOME", None).unwrap().pos.x, 3);
        assert_eq!(find(&list, "home", Some("minecraft:the_end")), None);
    }

    #[test]
    fn deaths_rotate() {
        let mut list = vec![wp("base", 0, OVERWORLD, Tag::User)];
        for x in 1..=7 {
            add(&mut list, wp("death", x, OVERWORLD, Tag::Death));
        }
        let deaths: Vec<i32> = list.iter().filter(|w| w.tag == Tag::Death).map(|w| w.pos.x).collect();
        assert_eq!(deaths, [3, 4, 5, 6, 7]);
        assert_eq!(list[0].name, "base");
        assert_eq!(find(&list, "death", None).unwrap().pos.x, 7);
    }

    #[test]
    fn lookup_falls_back_to_tag() {
        let list = vec![wp("mybed", 9, OVERWORLD, Tag::Bed)];
        assert_eq!(find(&list, "bed", None).unwrap().name, "mybed");
        assert_eq!(find(&list, "user", None), None);
    }

    #[test]
    fn old_home_file_migrates() {
        let mut list = Vec::new();
        assert!(migrate(&mut list, "10 64 -3\n"));
        assert_eq!(list, [Waypoint { name: "home".into(), pos: BlockPos::new(10, 64, -3), dim: OVERWORLD.into(), tag: Tag::Home }]);
        assert!(!migrate(&mut list, "1 2 3"), "an existing home wins");
        assert!(!migrate(&mut Vec::new(), "1 2"));
        assert!(!migrate(&mut Vec::new(), "a b c"));

        let dir = std::env::temp_dir().join(format!("botswarm-wp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(LEGACY_HOME), "7 70 -7\n").unwrap();
        fs::write(dir.join(FILE), "mine 1 2 3 minecraft:overworld user\n").unwrap();
        let list = load(&dir);
        assert_eq!(list.len(), 2);
        assert_eq!(find(&list, "home", None).unwrap().pos, BlockPos::new(7, 70, -7));
        assert!(!dir.join(LEGACY_HOME).exists());
        assert_eq!(parse(&fs::read_to_string(dir.join(FILE)).unwrap()), list);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_are_one_word() {
        assert!(check_name("base").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name("my base").is_err());
        assert!(check_name("#x").is_err());
    }
}
