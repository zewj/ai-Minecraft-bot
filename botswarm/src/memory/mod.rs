//! World memory (Baritone's chunk cache and world scanner): where ores, chests, beds, portals
//! and the other blocks worth walking to were seen, per dimension, kept after their chunks
//! unload and across restarts. Chunks are scanned as they arrive, on a thread of their own;
//! block updates keep the entries current, so broken blocks are forgotten.
//!
//! - [`explore`]: `explore [x z]`, the outward chunk spiral also used to look for blocks
//! - [`goto`]: `goto <block>` and `find <block>`

mod explore;
mod goto;

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock, mpsc},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos,
    app::{App, Plugin, Update},
    block::{BlockState, BlockStates, fluid_state::FluidState},
    block_update::{QueuedServerBlockUpdates, handle_block_update_event},
    chunks::{ReceiveChunkEvent, handle_receive_chunk_event},
    core::position::ChunkPos,
    ecs::prelude::*,
    local_player::WorldHolder,
    physics::collision::BlockWithShape,
    prelude::*,
    registry::builtin::BlockKind,
    world::{Chunk, WorldName, palette::Palette},
};
pub use explore::{Spiral, explore, explore_step};
pub use goto::{find_line, goto_block};
use parking_lot::{Mutex, RwLock};

use crate::config;

/// Where the memory files go: `memory/<server>-<dimension>.txt`.
const DIR: &str = "memory";
const HEADER: &str = "# botswarm world memory 1";

/// A chunk's (x, z).
pub type ChunkKey = (i32, i32);

pub fn chunk_of(pos: BlockPos) -> ChunkKey {
    (pos.x >> 4, pos.z >> 4)
}

/// Remembered from every chunk: ores, Baritone's tracked blocks and the work blocks our jobs
/// look for. Beds and shulker boxes come in every colour (added in [`BASE`]).
const BASE_IDS: &[&str] = &[
    "coal_ore", "deepslate_coal_ore", "iron_ore", "deepslate_iron_ore", "copper_ore", "deepslate_copper_ore",
    "gold_ore", "deepslate_gold_ore", "redstone_ore", "deepslate_redstone_ore", "lapis_ore", "deepslate_lapis_ore",
    "diamond_ore", "deepslate_diamond_ore", "emerald_ore", "deepslate_emerald_ore", "nether_quartz_ore",
    "nether_gold_ore", "ancient_debris", "chest", "trapped_chest", "barrel", "crafting_table", "furnace",
    "blast_furnace", "smoker", "ender_chest", "spawner", "trial_spawner", "nether_portal", "end_portal",
    "end_portal_frame", "end_gateway", "hopper", "beacon", "brewing_stand", "enchanting_table", "anvil",
    "chipped_anvil", "damaged_anvil", "jukebox", "dragon_egg", "respawn_anchor", "shulker_box",
];

const COLORS: [&str; 16] = [
    "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray", "light_gray", "cyan", "purple",
    "blue", "brown", "green", "red", "black",
];

fn base_ids() -> Vec<String> {
    let mut ids: Vec<String> = BASE_IDS.iter().map(|s| s.to_string()).collect();
    for c in COLORS {
        ids.push(format!("{c}_bed"));
        ids.push(format!("{c}_shulker_box"));
    }
    ids
}

static BASE: LazyLock<HashSet<BlockKind>> =
    LazyLock::new(|| base_ids().iter().filter_map(|id| BlockKind::from_str(id).ok()).collect());

/// Every bed colour, for `goto bed`.
pub fn beds() -> HashSet<BlockKind> {
    COLORS.iter().filter_map(|c| BlockKind::from_str(&format!("{c}_bed")).ok()).collect()
}

/// Blocks so common that remembering them would only push out everything else; a mine order
/// for them finds plenty in the loaded chunks.
fn too_common(kind: BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Air | BlockKind::CaveAir | BlockKind::VoidAir | BlockKind::Stone | BlockKind::Deepslate
            | BlockKind::Cobblestone | BlockKind::CobbledDeepslate | BlockKind::Dirt | BlockKind::GrassBlock
            | BlockKind::Netherrack | BlockKind::Sand | BlockKind::Gravel | BlockKind::Water | BlockKind::Lava
            | BlockKind::Andesite | BlockKind::Diorite | BlockKind::Granite | BlockKind::Tuff | BlockKind::Blackstone
            | BlockKind::Basalt | BlockKind::EndStone | BlockKind::Sandstone | BlockKind::Bedrock
            | BlockKind::ShortGrass | BlockKind::TallGrass | BlockKind::Snow | BlockKind::Ice
    )
}

/// Kinds remembered on top of [`BASE`] because a running order wants them, with how many
/// orders want each, and a generation that changes whenever the set does.
static EXTRA: LazyLock<RwLock<(u64, HashMap<BlockKind, u32>)>> = LazyLock::new(|| RwLock::new((0, HashMap::new())));

fn tracked(kind: BlockKind, extra: &HashMap<BlockKind, u32>) -> bool {
    BASE.contains(&kind) || extra.contains_key(&kind)
}

/// What one dimension remembers.
#[derive(Debug, Default)]
pub struct WorldMemory {
    /// Remembered blocks by chunk.
    blocks: HashMap<ChunkKey, Vec<(BlockPos, BlockKind)>>,
    /// Chunks that have been seen (and scanned), remembered blocks or not.
    scanned: HashSet<ChunkKey>,
    count: usize,
    /// Changed since the last save.
    dirty: bool,
}

fn dist2(a: BlockPos, b: BlockPos) -> i64 {
    let (x, y, z) = ((a.x - b.x) as i64, (a.y - b.y) as i64, (a.z - b.z) as i64);
    x * x + y * y + z * z
}

impl WorldMemory {
    /// Replace what a freshly scanned chunk holds, which forgets whatever is gone from it.
    pub fn set_chunk(&mut self, key: ChunkKey, found: Vec<(BlockPos, BlockKind)>, max: usize) {
        let added = found.len();
        let old = if found.is_empty() { self.blocks.remove(&key) } else { self.blocks.insert(key, found) };
        let removed = old.map_or(0, |v| v.len());
        if added != 0 || removed != 0 || !self.scanned.contains(&key) {
            self.dirty = true;
        }
        self.count = self.count + added - removed;
        self.scanned.insert(key);
        self.evict(key, max);
    }

    /// A tracked block appeared (or changed kind) at `pos`.
    pub fn set_block(&mut self, pos: BlockPos, kind: BlockKind, max: usize) {
        let key = chunk_of(pos);
        let list = self.blocks.entry(key).or_default();
        match list.iter_mut().find(|(p, _)| *p == pos) {
            Some(entry) if entry.1 == kind => return,
            Some(entry) => entry.1 = kind,
            None => {
                list.push((pos, kind));
                self.count += 1;
            }
        }
        self.dirty = true;
        self.evict(key, max);
    }

    /// Forget `pos`. True if it was remembered.
    pub fn forget(&mut self, pos: BlockPos) -> bool {
        let key = chunk_of(pos);
        let Some(list) = self.blocks.get_mut(&key) else { return false };
        let Some(i) = list.iter().position(|(p, _)| *p == pos) else { return false };
        list.swap_remove(i);
        if list.is_empty() {
            self.blocks.remove(&key);
        }
        self.count -= 1;
        self.dirty = true;
        true
    }

    #[cfg(test)]
    pub fn get(&self, pos: BlockPos) -> Option<BlockKind> {
        self.blocks.get(&chunk_of(pos))?.iter().find(|(p, _)| *p == pos).map(|(_, k)| *k)
    }

    pub fn scanned(&self, key: ChunkKey) -> bool {
        self.scanned.contains(&key)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.count
    }

    /// Up to `max` remembered blocks of `kinds`, nearest `from` first.
    pub fn nearest(&self, kinds: &HashSet<BlockKind>, from: BlockPos, max: usize) -> Vec<BlockPos> {
        let mut found: Vec<(i64, BlockPos)> = self
            .blocks
            .values()
            .flatten()
            .filter(|(_, k)| kinds.contains(k))
            .map(|&(p, _)| (dist2(p, from), p))
            .collect();
        found.sort_unstable_by_key(|&(d, p)| (d, p.x, p.y, p.z));
        found.into_iter().take(max).map(|(_, p)| p).collect()
    }

    /// Over the cap: forget whole chunks, farthest from `near` first, down to 90% of it so
    /// this doesn't run again for every new block.
    fn evict(&mut self, near: ChunkKey, max: usize) {
        if self.count <= max {
            return;
        }
        let target = max - max / 10;
        let mut keys: Vec<ChunkKey> = self.blocks.keys().copied().collect();
        let far = |k: &ChunkKey| {
            let (dx, dz) = ((k.0 - near.0) as i64, (k.1 - near.1) as i64);
            dx * dx + dz * dz
        };
        keys.sort_unstable_by_key(|k| std::cmp::Reverse(far(k)));
        for k in keys {
            if self.count <= target {
                break;
            }
            if let Some(list) = self.blocks.remove(&k) {
                self.count -= list.len();
            }
        }
        self.dirty = true;
    }

    fn to_text(&self) -> String {
        let mut out = String::with_capacity(32 + self.scanned.len() * 12 + self.count * 32);
        out.push_str(HEADER);
        out.push('\n');
        for (x, z) in &self.scanned {
            out.push_str(&format!("c {x} {z}\n"));
        }
        for (p, k) in self.blocks.values().flatten() {
            out.push_str(&format!("b {} {} {} {}\n", p.x, p.y, p.z, k.to_str().trim_start_matches("minecraft:")));
        }
        out
    }

    /// The memory written by [`Self::to_text`]; `None` for a damaged or foreign file.
    fn from_text(text: &str) -> Option<WorldMemory> {
        let mut lines = text.lines();
        if lines.next()?.trim() != HEADER {
            return None;
        }
        let mut memory = WorldMemory::default();
        for line in lines.map(str::trim).filter(|l| !l.is_empty()) {
            let parts: Vec<&str> = line.split(' ').collect();
            let num = |i: usize| parts.get(i).and_then(|s| s.parse::<i32>().ok());
            match (parts.first().copied(), parts.len()) {
                (Some("c"), 3) => {
                    memory.scanned.insert((num(1)?, num(2)?));
                }
                (Some("b"), 5) => {
                    let pos = BlockPos::new(num(1)?, num(2)?, num(3)?);
                    let kind = BlockKind::from_str(parts[4]).ok()?;
                    let list = memory.blocks.entry(chunk_of(pos)).or_default();
                    if !list.iter().any(|(p, _)| *p == pos) {
                        list.push((pos, kind));
                        memory.count += 1;
                    }
                    memory.scanned.insert(chunk_of(pos));
                }
                _ => return None,
            }
        }
        Some(memory)
    }
}

/// `server` and `dimension` made safe for a file name: `mc.example.com:25565` and
/// `minecraft:the_nether` give `memory/mc.example.com_25565-the_nether.txt`.
pub fn file_for(dir: &Path, server: &str, dimension: &str) -> PathBuf {
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect::<String>();
    let dim = dimension.strip_prefix("minecraft:").unwrap_or(dimension);
    dir.join(format!("{}-{}.txt", clean(server), clean(dim)))
}

fn load_file(path: &Path) -> WorldMemory {
    let Ok(text) = fs::read_to_string(path) else { return WorldMemory::default() };
    WorldMemory::from_text(&text).unwrap_or_else(|| {
        tracing::warn!("{} is damaged; starting that memory afresh", path.display());
        WorldMemory::default()
    })
}

/// Write to a temporary file first, so a crash mid-write never leaves half a file.
fn write_file(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("txt.tmp");
    if let Err(e) = fs::write(&tmp, text).and_then(|_| fs::rename(&tmp, path)) {
        tracing::warn!("couldn't save {}: {e}", path.display());
    }
}

struct Store {
    worlds: HashMap<String, WorldMemory>,
    /// The server address, set by [`MemoryPlugin`]; without one (tests) nothing touches disk.
    server: Option<String>,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store { worlds: HashMap::new(), server: None }));

fn enabled() -> bool {
    config::get().memory.enabled
}

/// Run `f` on a dimension's memory, reading its file the first time.
fn with_world<R>(dimension: &str, f: impl FnOnce(&mut WorldMemory) -> R) -> R {
    let mut store = STORE.lock();
    let file = store.server.as_deref().filter(|_| config::get().memory.save).map(|s| file_for(Path::new(DIR), s, dimension));
    let world = store.worlds.entry(dimension.to_string()).or_insert_with(|| file.map(|f| load_file(&f)).unwrap_or_default());
    f(world)
}

/// Write every dimension that changed since its last save; in the background unless `wait`.
fn save_all(wait: bool) {
    if !enabled() || !config::get().memory.save {
        return;
    }
    let files: Vec<(PathBuf, String)> = {
        let mut store = STORE.lock();
        let Some(server) = store.server.clone() else { return };
        store
            .worlds
            .iter_mut()
            .filter(|(_, w)| w.dirty)
            .map(|(dim, w)| {
                w.dirty = false;
                (file_for(Path::new(DIR), &server, dim), w.to_text())
            })
            .collect()
    };
    if files.is_empty() {
        return;
    }
    let write = move || files.iter().for_each(|(path, text)| write_file(path, text));
    if wait {
        write();
    } else {
        std::thread::spawn(write);
    }
}

/// The dimension the bot is in, like `minecraft:overworld`.
pub fn dimension(bot: &Client) -> Option<String> {
    bot.component::<WorldName>().ok().map(|n| n.to_string())
}

/// Up to `max` remembered blocks of `kinds` in the bot's dimension, nearest `from` first.
/// Entries in loaded chunks that no longer hold one of `kinds` are forgotten on the way.
pub fn nearest_known(bot: &Client, kinds: &HashSet<BlockKind>, from: BlockPos, max: usize) -> Vec<BlockPos> {
    if !enabled() || max == 0 {
        return Vec::new();
    }
    let Some(dim) = dimension(bot) else { return Vec::new() };
    let Ok(world) = bot.world() else { return Vec::new() };
    for _ in 0..4 {
        let found = with_world(&dim, |w| w.nearest(kinds, from, max));
        let stale: Vec<BlockPos> = {
            let world = world.read();
            found
                .iter()
                .copied()
                .filter(|&p| world.get_block_state(p).is_some_and(|s| !kinds.contains(&BlockKind::from(s))))
                .collect()
        };
        if stale.is_empty() {
            return found;
        }
        with_world(&dim, |w| stale.iter().for_each(|&p| _ = w.forget(p)));
    }
    with_world(&dim, |w| w.nearest(kinds, from, max))
}

/// Forget a remembered block that turned out to be gone.
pub fn forget(bot: &Client, pos: BlockPos) {
    if let Some(dim) = dimension(bot) {
        with_world(&dim, |w| w.forget(pos));
    }
}

/// Remember `kinds` too while an order wants them (pair with [`untrack`]). The loaded chunks
/// are scanned again for kinds nobody wanted before.
pub fn track(bot: &Client, kinds: &HashSet<BlockKind>) {
    if !enabled() {
        return;
    }
    let mut fresh = false;
    {
        let mut extra = EXTRA.write();
        for &k in kinds.iter().filter(|k| !BASE.contains(k) && !too_common(**k)) {
            let n = extra.1.entry(k).or_insert(0);
            fresh |= *n == 0;
            *n += 1;
        }
        if fresh {
            extra.0 += 1;
        }
    }
    if !fresh {
        return;
    }
    let (Some(dim), Ok(world)) = (dimension(bot), bot.world()) else { return };
    let world = world.read();
    let min_y = world.chunks.min_y();
    for pos in world.chunks.chunks() {
        if let Some(chunk) = world.chunks.get(pos) {
            send(Job { dimension: dim.clone(), pos: *pos, chunk, min_y });
        }
    }
}

/// The order that called [`track`] with `kinds` is over.
pub fn untrack(kinds: &HashSet<BlockKind>) {
    let mut extra = EXTRA.write();
    let mut changed = false;
    for k in kinds {
        if let Some(n) = extra.1.get_mut(k) {
            *n -= 1;
            if *n == 0 {
                extra.1.remove(k);
                changed = true;
            }
        }
    }
    if changed {
        extra.0 += 1;
    }
}

/// `memory`: how much is remembered, per dimension.
pub fn memory_line() -> String {
    if !enabled() {
        return "World memory is off (memory.enabled in botswarm.toml).".into();
    }
    let store = STORE.lock();
    let mut worlds: Vec<(&String, &WorldMemory)> = store.worlds.iter().filter(|(_, w)| !w.scanned.is_empty()).collect();
    if worlds.is_empty() {
        return "I haven't seen any chunks yet.".into();
    }
    worlds.sort_by_key(|(d, _)| *d);
    let parts: Vec<String> = worlds
        .iter()
        .map(|(d, w)| format!("{} {} blocks in {} chunks", d.trim_start_matches("minecraft:"), w.count, w.scanned.len()))
        .collect();
    format!("Remembering {}.", parts.join(", "))
}

/// Whether a block can be seen: a face touches air, fluid or another block with no collision
/// box (Baritone's legitMine and allowOnlyExposedOres check). Unloaded neighbours don't count.
pub fn exposed(pos: BlockPos, state_at: impl Fn(BlockPos) -> Option<BlockState>) -> bool {
    [(0, 1, 0), (0, -1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)].iter().any(|&(x, y, z)| {
        state_at(BlockPos::new(pos.x + x, pos.y + y, pos.z + z))
            .is_some_and(|s| s.is_collision_shape_empty() || !FluidState::from(s).is_empty())
    })
}

/// A chunk to scan, handed to the scanning thread.
struct Job {
    dimension: String,
    pos: ChunkPos,
    chunk: Arc<parking_lot::RwLock<Chunk>>,
    min_y: i32,
}

/// The scanning thread, started with the first chunk.
static WORKER: LazyLock<mpsc::Sender<Job>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("memory-scan".into()).spawn(move || scan_loop(rx));
    if let Err(e) = spawned {
        tracing::warn!("couldn't start the chunk scanner: {e}");
    }
    tx
});

fn send(job: Job) {
    let _ = WORKER.send(job);
}

fn tracked_states() -> BlockStates {
    let mut kinds = BASE.clone();
    kinds.extend(EXTRA.read().1.keys().copied());
    BlockStates::from(&kinds)
}

fn scan_loop(rx: mpsc::Receiver<Job>) {
    let mut states: Option<(u64, BlockStates)> = None;
    for job in rx {
        let generation = EXTRA.read().0;
        if states.as_ref().is_none_or(|(g, _)| *g != generation) {
            states = Some((generation, tracked_states()));
        }
        let Some((_, wanted)) = &states else { continue };
        let found = scan_chunk(&job.chunk.read(), job.pos, job.min_y, wanted);
        let max = config::get().memory.max_positions;
        with_world(&job.dimension, |w| w.set_chunk((job.pos.x, job.pos.z), found, max));
    }
}

/// Every block of `wanted` in a chunk. Sections whose palette has none of them are skipped
/// without looking at their blocks.
fn scan_chunk(chunk: &Chunk, pos: ChunkPos, min_y: i32, wanted: &BlockStates) -> Vec<(BlockPos, BlockKind)> {
    let mut out = Vec::new();
    for (i, section) in chunk.sections.iter().enumerate() {
        let maybe = match &section.states.palette {
            Palette::SingleValue(id) => wanted.contains(id),
            Palette::Linear(ids) | Palette::Hashmap(ids) => ids.iter().any(|id| wanted.contains(id)),
            Palette::Global => true,
        };
        if !maybe || section.block_count == 0 {
            continue;
        }
        for index in 0..4096 {
            let state = section.states.get_at_index(index);
            if wanted.contains(&state) {
                let p = section.states.pos_from_index(index);
                let at = BlockPos::new(pos.x * 16 + p.x as i32, min_y + i as i32 * 16 + p.y as i32, pos.z * 16 + p.z as i32);
                out.push((at, BlockKind::from(state)));
            }
        }
    }
    out
}

/// Scans chunks as they arrive, follows block updates, saves now and then and on shutdown.
pub struct MemoryPlugin {
    server: String,
}

impl MemoryPlugin {
    /// `server` is the address the bots join, which names the memory files.
    pub fn new(server: &str) -> Self {
        MemoryPlugin { server: server.to_string() }
    }
}

impl Plugin for MemoryPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            return;
        }
        STORE.lock().server = Some(self.server.clone());
        app.insert_resource(Saver { last: Instant::now() }).add_systems(
            Update,
            (
                // Once the chunk is in the world, so the scanner can read it.
                queue_chunks.after(handle_receive_chunk_event),
                // While the server's updates are still queued.
                watch_updates.before(handle_block_update_event),
                save_now_and_then,
            ),
        );
    }
}

/// When the last save was; dropping it (the app shutting down) saves once more.
#[derive(Resource)]
struct Saver {
    last: Instant,
}

impl Drop for Saver {
    fn drop(&mut self) {
        save_all(true);
    }
}

fn queue_chunks(mut events: MessageReader<ReceiveChunkEvent>, query: Query<(&WorldHolder, &WorldName)>) {
    // Bots sharing a world all get the same chunks.
    let mut seen: HashSet<(Entity, ChunkPos)> = HashSet::new();
    let mut sent: HashSet<(String, ChunkPos)> = HashSet::new();
    for event in events.read() {
        let pos = ChunkPos::new(event.packet.x, event.packet.z);
        if !seen.insert((event.entity, pos)) {
            continue;
        }
        let Ok((holder, name)) = query.get(event.entity) else { continue };
        let dimension = name.to_string();
        if !sent.insert((dimension.clone(), pos)) {
            continue;
        }
        let world = holder.shared.read();
        if let Some(chunk) = world.chunks.get(&pos) {
            send(Job { dimension, pos, chunk, min_y: world.chunks.min_y() });
        }
    }
}

fn watch_updates(query: Query<(&QueuedServerBlockUpdates, &WorldName)>) {
    for (queued, name) in &query {
        if queued.list.is_empty() {
            continue;
        }
        let max = config::get().memory.max_positions;
        let extra = EXTRA.read();
        with_world(&name.to_string(), |w| {
            for &(pos, state) in &queued.list {
                let kind = BlockKind::from(state);
                if tracked(kind, &extra.1) {
                    w.set_block(pos, kind, max);
                } else {
                    w.forget(pos);
                }
            }
        });
    }
}

fn save_now_and_then(mut saver: ResMut<Saver>) {
    if saver.last.elapsed() >= Duration::from_secs(config::get().memory.save_every_secs.max(10)) {
        saver.last = Instant::now();
        save_all(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(list: &[BlockKind]) -> HashSet<BlockKind> {
        list.iter().copied().collect()
    }

    #[test]
    fn every_base_id_is_a_block() {
        assert_eq!(BASE.len(), base_ids().len());
        assert!(BASE.contains(&BlockKind::RedBed));
        assert!(BASE.contains(&BlockKind::DeepslateDiamondOre));
    }

    #[test]
    fn insert_forget_and_nearest_order() {
        let mut w = WorldMemory::default();
        let o = BlockPos::new(0, 0, 0);
        w.set_block(BlockPos::new(30, 0, 0), BlockKind::DiamondOre, 100);
        w.set_block(BlockPos::new(5, 0, 0), BlockKind::DiamondOre, 100);
        w.set_block(BlockPos::new(-100, 0, 3), BlockKind::DiamondOre, 100);
        w.set_block(BlockPos::new(1, 0, 0), BlockKind::Chest, 100);
        let d = kinds(&[BlockKind::DiamondOre]);
        assert_eq!(w.nearest(&d, o, 10), vec![BlockPos::new(5, 0, 0), BlockPos::new(30, 0, 0), BlockPos::new(-100, 0, 3)]);
        assert_eq!(w.nearest(&d, o, 1), vec![BlockPos::new(5, 0, 0)]);
        assert_eq!(w.len(), 4);
        assert!(w.forget(BlockPos::new(5, 0, 0)));
        assert!(!w.forget(BlockPos::new(5, 0, 0)));
        assert_eq!(w.nearest(&d, o, 10)[0], BlockPos::new(30, 0, 0));
        // A rescan of the chunk replaces what it held.
        w.set_chunk((1, 0), vec![], 100);
        assert_eq!(w.get(BlockPos::new(30, 0, 0)), None);
        assert!(w.scanned((1, 0)));
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn dimensions_are_separate() {
        let dim_a = "test:dims_a";
        let dim_b = "test:dims_b";
        with_world(dim_a, |w| w.set_block(BlockPos::new(1, 2, 3), BlockKind::Chest, 100));
        assert_eq!(with_world(dim_a, |w| w.get(BlockPos::new(1, 2, 3))), Some(BlockKind::Chest));
        assert_eq!(with_world(dim_b, |w| w.get(BlockPos::new(1, 2, 3))), None);
        assert!(with_world(dim_b, |w| w.nearest(&kinds(&[BlockKind::Chest]), BlockPos::new(0, 0, 0), 5)).is_empty());
    }

    #[test]
    fn cap_forgets_the_farthest_chunks() {
        let mut w = WorldMemory::default();
        for i in 0..10 {
            w.set_block(BlockPos::new(i * 16, 0, 0), BlockKind::IronOre, 10);
        }
        assert_eq!(w.len(), 10);
        // The 11th goes over the cap, measured from its own chunk (the bot is there).
        w.set_chunk((0, 1), vec![(BlockPos::new(0, 0, 16), BlockKind::IronOre)], 10);
        assert_eq!(w.len(), 9);
        assert!(w.get(BlockPos::new(0, 0, 16)).is_some());
        assert!(w.get(BlockPos::new(0, 0, 0)).is_some());
        assert!(w.get(BlockPos::new(144, 0, 0)).is_none());
        assert!(w.get(BlockPos::new(128, 0, 0)).is_none());
    }

    #[test]
    fn saves_and_loads_back() {
        let dir = std::env::temp_dir().join(format!("botswarm-memory-test-{}", std::process::id()));
        let path = file_for(&dir, "mc.example.com:25565", "minecraft:the_nether");
        assert!(path.ends_with("mc.example.com_25565-the_nether.txt"));
        let mut w = WorldMemory::default();
        w.set_chunk((2, -3), vec![(BlockPos::new(33, -40, -45), BlockKind::AncientDebris)], 100);
        w.set_chunk((7, 7), vec![], 100);
        write_file(&path, &w.to_text());
        let back = load_file(&path);
        assert_eq!(back.get(BlockPos::new(33, -40, -45)), Some(BlockKind::AncientDebris));
        assert!(back.scanned((7, 7)) && back.scanned((2, -3)));
        assert_eq!(back.len(), 1);
        // A damaged file is ignored, not half-read.
        fs::write(&path, format!("{HEADER}\nb 1 2 x stone\n")).unwrap();
        assert_eq!(load_file(&path).len(), 0);
        fs::write(&path, "garbage").unwrap();
        assert!(!load_file(&path).scanned((7, 7)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exposure_needs_an_open_face() {
        let air: HashSet<BlockPos> = [BlockPos::new(0, 1, 0)].into_iter().collect();
        let at = |p: BlockPos| {
            if p.x.abs() > 3 {
                None
            } else if air.contains(&p) {
                Some(BlockState::AIR)
            } else {
                Some(BlockState::from(BlockKind::Stone))
            }
        };
        assert!(exposed(BlockPos::new(0, 0, 0), at));
        assert!(!exposed(BlockPos::new(2, 0, 0), at));
        // Unloaded neighbours don't count as open.
        assert!(!exposed(BlockPos::new(3, 0, 0), at));
        let water = |p: BlockPos| Some(if p.y == 1 { BlockState::from(BlockKind::Water) } else { BlockState::from(BlockKind::Stone) });
        assert!(exposed(BlockPos::new(0, 0, 0), water));
    }

    #[test]
    fn common_blocks_are_never_tracked() {
        assert!(too_common(BlockKind::Stone));
        assert!(!too_common(BlockKind::OakLog));
    }
}
