//! Read schematics: Litematica `.litematic`, Sponge `.schem` (versions 1 to 3, what WorldEdit
//! and most tools write today) and MCEdit/Schematica `.schematic` (pre-1.13 numeric block ids).
//! From any of them: the material list (like Litematica's own Material List) and the full
//! block plan the builder works from. `sel copy` also writes `.schem` files (see [`write_schem`]).

mod legacy;
mod mcedit;
mod sponge;

use std::{collections::HashMap, fs, io::Cursor, io::Read, path::Path, str::FromStr};

use azalea::{
    BlockPos,
    block::{BlockState, BlockTrait},
    registry::builtin::BlockKind,
};
use simdnbt::owned::NbtCompound;

pub use sponge::write as write_schem;

/// Item name (e.g. "minecraft:oak_planks") → how many the build needs, most first.
pub type Materials = Vec<(String, u32)>;

/// File extensions the loader understands, in the order `build <name>` looks for them.
pub const EXTENSIONS: [&str; 3] = ["litematic", "schem", "schematic"];

/// One box of blocks: its lowest corner relative to the schematic's origin, its size, and per
/// block (x fastest, then z, then y) an index into the palette. `None` palette entries are
/// left out of the plan: blocks that couldn't be mapped, and structure voids ("leave this
/// spot as it is").
struct Region {
    min: [i32; 3],
    size: [usize; 3],
    palette: Vec<Option<Entry>>,
    blocks: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    props: Vec<(String, String)>,
}

impl Entry {
    fn prop(&self, key: &str) -> Option<String> {
        self.props.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }
}

/// A parsed file: its regions, and the names of blocks no format mapping knew.
struct Schematic {
    regions: Vec<Region>,
    unknown: Vec<String>,
}

/// The schematic file called `name` in the schematics folder, with whichever known extension
/// exists (`.litematic` first). `name` may already carry one.
pub fn find(name: &str) -> Option<String> {
    let name = base_name(name);
    EXTENSIONS.iter().map(|ext| format!("{}/{name}.{ext}", crate::SCHEMATICS)).find(|p| Path::new(p).is_file())
}

/// `name` without a known schematic extension ("house.schem" → "house").
pub fn base_name(name: &str) -> &str {
    EXTENSIONS
        .iter()
        .find_map(|ext| name.strip_suffix(ext).and_then(|n| n.strip_suffix('.')))
        .unwrap_or(name)
}

/// Names of every schematic in the schematics folder, sorted, each once.
pub fn list() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(crate::SCHEMATICS)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_str()?.to_string();
            let base = base_name(&file);
            (base.len() < file.len()).then(|| base.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The NBT root of a file's bytes: gzip-compressed (as every tool writes them) or plain.
fn nbt_root(data: &[u8]) -> eyre::Result<NbtCompound> {
    let mut raw = Vec::new();
    let data = if data.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(data).read_to_end(&mut raw)?;
        &raw[..]
    } else {
        data
    };
    match simdnbt::owned::read(&mut Cursor::new(data))? {
        simdnbt::owned::Nbt::Some(root) => Ok(root.as_compound()),
        simdnbt::owned::Nbt::None => eyre::bail!("the file is empty"),
    }
}

fn read(path: &str) -> eyre::Result<Schematic> {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    parse(&ext, &fs::read(path)?).map_err(|e| eyre::eyre!("{path}: {e}"))
}

/// A schematic from the bytes of a file with extension `ext`.
fn parse(ext: &str, data: &[u8]) -> eyre::Result<Schematic> {
    let root = nbt_root(data)?;
    let parsed = match ext {
        "schem" => sponge::read(&root)?,
        "schematic" => mcedit::read(&root)?,
        _ => read_litematic(&root)?,
    };
    for region in &parsed.regions {
        if region.blocks.iter().any(|&i| i as usize >= region.palette.len()) {
            eyre::bail!("block data points past its palette; the file may be corrupt");
        }
    }
    Ok(parsed)
}

fn read_litematic(root: &NbtCompound) -> eyre::Result<Schematic> {
    let regions = root.compound("Regions").ok_or_else(|| eyre::eyre!("no Regions; is it a .litematic file?"))?;
    let mut out = Vec::new();
    for (_, region) in regions.iter() {
        let Some(region) = region.compound() else { continue };
        let int3 = |name: &str| -> eyre::Result<[i32; 3]> {
            let c = region.compound(name).ok_or_else(|| eyre::eyre!("region without {name}"))?;
            Ok([c.int("x").unwrap_or(0), c.int("y").unwrap_or(0), c.int("z").unwrap_or(0)])
        };
        let (position, size) = (int3("Position")?, int3("Size")?);
        // A negative size means the region extends the other way from its position.
        let min: [i32; 3] = std::array::from_fn(|i| if size[i] < 0 { position[i] + size[i] + 1 } else { position[i] });
        let size = size.map(|s| s.unsigned_abs() as usize);
        let palette: Vec<Option<Entry>> = region
            .list("BlockStatePalette")
            .and_then(|l| l.compounds())
            .unwrap_or(&[])
            .iter()
            .map(|entry| {
                let name = entry.string("Name").map(|s| s.to_str().into_owned()).unwrap_or_default();
                let props = entry
                    .compound("Properties")
                    .map(|p| p.iter().filter_map(|(k, v)| Some((k.to_str().into_owned(), v.string()?.to_str().into_owned()))).collect())
                    .unwrap_or_default();
                entry_unless_void(name, props)
            })
            .collect();
        let volume = size.iter().product::<usize>();
        if palette.is_empty() || volume == 0 {
            continue;
        }
        let states = region.long_array("BlockStates").unwrap_or(&[]);
        let bits = bits_per_entry(palette.len());
        let blocks = (0..volume as u64).map(|i| read_packed(states, bits, i) as u32).collect();
        out.push(Region { min, size, palette, blocks });
    }
    Ok(Schematic { regions: out, unknown: Vec::new() })
}

/// A palette entry, or `None` for a structure void: the spot is left as it is.
fn entry_unless_void(name: String, props: Vec<(String, String)>) -> Option<Entry> {
    (name.strip_prefix("minecraft:").unwrap_or(&name) != "structure_void").then_some(Entry { name, props })
}

pub fn load_materials(path: &str) -> eyre::Result<Materials> {
    let schematic = read(path)?;
    let mut counts: HashMap<String, u32> = HashMap::new();
    for region in &schematic.regions {
        count_region(region, &mut counts);
    }
    let mut materials: Materials = counts.into_iter().collect();
    materials.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(materials)
}

/// How a placement is turned, the same as Litematica's placement settings: mirror first,
/// then `quarter_turns` clockwise, both around the schematic's origin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Transform {
    pub quarter_turns: u8,
    pub mirror: Mirror,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mirror {
    #[default]
    None,
    /// Litematica/vanilla LEFT_RIGHT: flips z.
    LeftRight,
    /// FRONT_BACK: flips x.
    FrontBack,
}

impl Transform {
    pub fn pos(self, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
        let (mut x, mut z) = match self.mirror {
            Mirror::None => (x, z),
            Mirror::LeftRight => (x, -z),
            Mirror::FrontBack => (-x, z),
        };
        for _ in 0..self.quarter_turns % 4 {
            (x, z) = (-z, x);
        }
        (x, y, z)
    }

    /// North, east, south, west as 0..4 (clockwise).
    fn horizontal(self, dir: usize) -> usize {
        let mirrored = match (self.mirror, dir) {
            (Mirror::LeftRight, 0 | 2) | (Mirror::FrontBack, 1 | 3) => (dir + 2) % 4,
            _ => dir,
        };
        (mirrored + self.quarter_turns as usize) % 4
    }

    /// A property after the transform; values it doesn't affect come back unchanged.
    fn property(self, key: &str, value: &str) -> (String, String) {
        const DIRS: [&str; 4] = ["north", "east", "south", "west"];
        let dir_index = |s: &str| DIRS.iter().position(|d| *d == s);
        match key {
            "facing" => match dir_index(value) {
                Some(i) => (key.into(), DIRS[self.horizontal(i)].into()),
                None => (key.into(), value.into()),
            },
            "axis" if self.quarter_turns % 2 == 1 && value != "y" => {
                (key.into(), if value == "x" { "z" } else { "x" }.into())
            }
            "rotation" => {
                let Ok(r) = value.parse::<i32>() else { return (key.into(), value.into()) };
                let r = match self.mirror {
                    Mirror::None => r,
                    Mirror::LeftRight => (8 - r).rem_euclid(16),
                    Mirror::FrontBack => (16 - r).rem_euclid(16),
                };
                (key.into(), ((r + 4 * self.quarter_turns as i32) % 16).to_string())
            }
            "hinge" if self.mirror != Mirror::None => {
                (key.into(), if value == "left" { "right" } else { "left" }.into())
            }
            // Fence, wall, pane, vine and redstone connections are keyed by direction.
            _ => match dir_index(key) {
                Some(i) => (DIRS[self.horizontal(i)].into(), value.into()),
                None => (key.into(), value.into()),
            },
        }
    }
}

/// Every block of the schematic in world coordinates, air included (the builder clears
/// whatever is in the way there); structure voids are left out. Also returns the names of
/// blocks this Minecraft version doesn't know, which are left out too.
pub fn load_plan(path: &str, origin: BlockPos, transform: Transform) -> eyre::Result<(Vec<(BlockPos, BlockState)>, Vec<String>)> {
    Ok(plan_of(read(path)?, origin, transform))
}

fn plan_of(schematic: Schematic, origin: BlockPos, transform: Transform) -> (Vec<(BlockPos, BlockState)>, Vec<String>) {
    let mut plan = Vec::new();
    let mut unknown = schematic.unknown;
    for region in &schematic.regions {
        let converted: Vec<Option<BlockState>> = region
            .palette
            .iter()
            .map(|entry| {
                let entry = entry.as_ref()?;
                let state = block_state(&entry.name, &entry.props, transform);
                if state.is_none() && !unknown.contains(&entry.name) {
                    unknown.push(entry.name.clone());
                }
                state
            })
            .collect();
        let [sx, _, sz] = region.size;
        for (i, &index) in region.blocks.iter().enumerate() {
            let Some(&Some(state)) = converted.get(index as usize) else { continue };
            let (x, z, y) = (i % sx, (i / sx) % sz, i / (sx * sz));
            let (wx, wy, wz) = transform.pos(region.min[0] + x as i32, region.min[1] + y as i32, region.min[2] + z as i32);
            plan.push((BlockPos::new(origin.x + wx, origin.y + wy, origin.z + wz), state));
        }
    }
    (plan, unknown)
}

/// The azalea block state for a palette entry, after the transform. Names may leave out the
/// "minecraft:" namespace.
pub fn block_state(name: &str, props: &[(String, String)], transform: Transform) -> Option<BlockState> {
    let kind = BlockKind::from_str(name).or_else(|_| BlockKind::from_str(name.strip_prefix("minecraft:").unwrap_or(name))).ok()?;
    let mut block: Box<dyn BlockTrait> = kind.into();
    for (k, v) in props {
        let (k, v) = transform.property(k, v);
        // Properties this version doesn't have keep their default.
        let _ = block.set_property(&k, &v);
    }
    Some(block.as_block_state())
}

/// A block written the way commands and Sponge palettes do: `stone`, `minecraft:oak_log[axis=x]`.
/// Unknown blocks are `None`; unknown properties keep their default.
pub fn parse_block(text: &str) -> Option<BlockState> {
    let (name, props) = split_block_string(text)?;
    block_state(&name, &props, Transform::default())
}

/// `name[key=value,...]` → the name (namespaced) and its properties.
fn split_block_string(text: &str) -> Option<(String, Vec<(String, String)>)> {
    let text = text.trim();
    let (name, rest) = match text.split_once('[') {
        Some((name, rest)) => (name, Some(rest.strip_suffix(']')?)),
        None => (text, None),
    };
    if name.is_empty() {
        return None;
    }
    let name = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
    let props = match rest {
        Some(rest) => rest
            .split(',')
            .filter(|p| !p.is_empty())
            .map(|p| p.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
            .collect::<Option<Vec<_>>>()?,
        None => Vec::new(),
    };
    Some((name, props))
}

/// A block state as `minecraft:name[key=value,...]` (keys sorted), as Sponge palettes store it.
pub fn block_string(state: BlockState) -> String {
    let mut props: Vec<(&str, &str)> = state.property_map().into_iter().collect();
    props.sort();
    let name = state.as_block_kind().to_str();
    let name = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
    if props.is_empty() {
        return name;
    }
    let list: Vec<String> = props.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{name}[{}]", list.join(","))
}

fn count_region(region: &Region, counts: &mut HashMap<String, u32>) {
    let mut per_palette = vec![0u32; region.palette.len()];
    for &index in &region.blocks {
        if let Some(slot) = per_palette.get_mut(index as usize) {
            *slot += 1;
        }
    }
    for (entry, &n) in region.palette.iter().zip(&per_palette) {
        let Some(entry) = entry else { continue };
        if n == 0 {
            continue;
        }
        for (item, per_block) in items_for_block(&entry.name, |key| entry.prop(key)) {
            *counts.entry(item).or_default() += per_block * n;
        }
    }
}

#[cfg(test)]
mod transform_tests {
    use super::*;

    #[test]
    fn clockwise_turn_matches_vanilla() {
        let t = Transform { quarter_turns: 1, mirror: Mirror::None };
        // Vanilla CLOCKWISE_90: (x, z) -> (-z, x); north turns to east.
        assert_eq!(t.pos(1, 5, 2), (-2, 5, 1));
        assert_eq!(t.property("facing", "north"), ("facing".into(), "east".into()));
        assert_eq!(t.property("axis", "x"), ("axis".into(), "z".into()));
        assert_eq!(t.property("north", "true"), ("east".into(), "true".into()));
        assert_eq!(t.property("rotation", "14"), ("rotation".into(), "2".into()));
    }

    #[test]
    fn mirror_applies_before_rotation() {
        let t = Transform { quarter_turns: 1, mirror: Mirror::LeftRight };
        // Flip z first: (1, 0, 2) -> (1, 0, -2), then turn: -> (2, 0, 1).
        assert_eq!(t.pos(1, 0, 2), (2, 0, 1));
        // North flips to south, then turns to west.
        assert_eq!(t.property("facing", "north"), ("facing".into(), "west".into()));
        assert_eq!(t.property("hinge", "left"), ("hinge".into(), "right".into()));
        let fb = Transform { quarter_turns: 0, mirror: Mirror::FrontBack };
        assert_eq!(fb.property("rotation", "4"), ("rotation".into(), "12".into()));
        assert_eq!(fb.property("facing", "up"), ("facing".into(), "up".into()));
    }

    #[test]
    fn palette_entries_become_block_states() {
        let props = vec![("facing".to_string(), "north".to_string()), ("half".to_string(), "top".to_string())];
        let t = Transform { quarter_turns: 2, mirror: Mirror::None };
        let state = block_state("minecraft:oak_stairs", &props, t).unwrap();
        assert_eq!(state.get_property("facing"), Some("south"));
        assert_eq!(state.get_property("half"), Some("top"));
        assert!(block_state("minecraft:not_a_block", &[], t).is_none());
    }
}

/// Litematica uses at least 2 bits per block, enough to number every palette entry.
fn bits_per_entry(palette_len: usize) -> u32 {
    (usize::BITS - (palette_len.max(1) - 1).leading_zeros()).max(2)
}

/// Entry `index` from Litematica's bit-packed array. Unlike vanilla chunks, entries can
/// straddle two longs.
fn read_packed(data: &[i64], bits: u32, index: u64) -> u64 {
    let mask = (1u64 << bits) - 1;
    let start_bit = index * bits as u64;
    let (word, offset) = ((start_bit / 64) as usize, (start_bit % 64) as u32);
    let low = data.get(word).copied().unwrap_or(0) as u64 >> offset;
    let value = if offset + bits > 64 {
        low | ((data.get(word + 1).copied().unwrap_or(0) as u64) << (64 - offset))
    } else {
        low
    };
    value & mask
}

/// Which items a placed block costs. Most blocks are their own item; this covers the
/// common exceptions (blocks that take no item, two-block-tall blocks counted once, wall
/// variants, crops placed from seeds, double slabs, potted plants...).
pub fn items_for_block(name: &str, prop: impl Fn(&str) -> Option<String>) -> Vec<(String, u32)> {
    let id = name.strip_prefix("minecraft:").unwrap_or(name);
    let one = |item: &str| vec![(format!("minecraft:{item}"), 1)];

    const NO_ITEM: [&str; 13] = [
        "air", "cave_air", "void_air", "water", "lava", "bubble_column", "fire", "soul_fire",
        "piston_head", "moving_piston", "nether_portal", "end_portal", "end_gateway",
    ];
    if NO_ITEM.contains(&id) {
        return vec![];
    }
    // The second half of doors, tall plants and beds comes free with the first.
    if prop("half").as_deref() == Some("upper") || prop("part").as_deref() == Some("head") {
        return vec![];
    }
    if id.ends_with("_slab") && prop("type").as_deref() == Some("double") {
        return vec![(name.to_string(), 2)];
    }
    if let Some(plant) = id.strip_prefix("potted_") {
        return vec![("minecraft:flower_pot".into(), 1), (format!("minecraft:{plant}"), 1)];
    }
    for (count_prop, item_ids) in [("layers", "snow"), ("pickles", "sea_pickle"), ("candles", "candle")] {
        if id == item_ids || (count_prop == "candles" && id.ends_with("_candle")) {
            let n = prop(count_prop).and_then(|v| v.parse().ok()).unwrap_or(1);
            return vec![(name.to_string(), n)];
        }
    }
    let renamed = match id {
        "wall_torch" => "torch",
        "soul_wall_torch" => "soul_torch",
        "redstone_wall_torch" => "redstone_torch",
        "redstone_wire" => "redstone",
        "tripwire" => "string",
        "wheat" => "wheat_seeds",
        "carrots" => "carrot",
        "potatoes" => "potato",
        "beetroots" => "beetroot_seeds",
        "cocoa" => "cocoa_beans",
        "sweet_berry_bush" => "sweet_berries",
        "pumpkin_stem" | "attached_pumpkin_stem" => "pumpkin_seeds",
        "melon_stem" | "attached_melon_stem" => "melon_seeds",
        "cave_vines" | "cave_vines_plant" => "glow_berries",
        "bamboo_sapling" => "bamboo",
        "kelp_plant" => "kelp",
        "twisting_vines_plant" => "twisting_vines",
        "weeping_vines_plant" => "weeping_vines",
        "tall_seagrass" => "seagrass",
        "big_dripleaf_stem" => "big_dripleaf",
        "frosted_ice" => return vec![],
        _ => "",
    };
    if !renamed.is_empty() {
        return one(renamed);
    }
    // Wall-mounted signs, banners, heads and coral fans use the standing item.
    for (wall, standing) in [("_wall_hanging_sign", "_hanging_sign"), ("_wall_sign", "_sign"), ("_wall_banner", "_banner"),
        ("_wall_head", "_head"), ("_wall_skull", "_skull"), ("_wall_fan", "_fan")]
    {
        if let Some(base) = id.strip_suffix(wall) {
            return one(&format!("{base}{standing}"));
        }
    }
    one(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pack values the way Litematica does (entries may straddle longs) for the decoder to read back.
    fn pack(values: &[u64], bits: u32) -> Vec<i64> {
        let mut data = vec![0u64; (values.len() * bits as usize).div_ceil(64)];
        for (i, &v) in values.iter().enumerate() {
            let start = i * bits as usize;
            let (word, offset) = (start / 64, start % 64);
            data[word] |= v << offset;
            if offset + bits as usize > 64 {
                data[word + 1] |= v >> (64 - offset);
            }
        }
        data.into_iter().map(|w| w as i64).collect()
    }

    #[test]
    fn packed_values_round_trip_including_ones_that_straddle_longs() {
        for bits in [2, 3, 5, 7, 13] {
            let values: Vec<u64> = (0..200).map(|i| (i * 7 + 3) % (1 << bits)).collect();
            let data = pack(&values, bits);
            for (i, &v) in values.iter().enumerate() {
                assert_eq!(read_packed(&data, bits, i as u64), v, "bits={bits} index={i}");
            }
        }
    }

    #[test]
    fn bits_per_entry_matches_litematica() {
        assert_eq!(bits_per_entry(1), 2);
        assert_eq!(bits_per_entry(4), 2);
        assert_eq!(bits_per_entry(5), 3);
        assert_eq!(bits_per_entry(17), 5);
    }

    #[test]
    fn block_to_item_exceptions() {
        let none = |_: &str| None;
        assert!(items_for_block("minecraft:air", none).is_empty());
        assert_eq!(items_for_block("minecraft:wall_torch", none), vec![("minecraft:torch".into(), 1)]);
        assert_eq!(items_for_block("minecraft:oak_wall_sign", none), vec![("minecraft:oak_sign".into(), 1)]);
        let upper = |k: &str| (k == "half").then(|| "upper".to_string());
        assert!(items_for_block("minecraft:oak_door", upper).is_empty());
        let double = |k: &str| (k == "type").then(|| "double".to_string());
        assert_eq!(items_for_block("minecraft:stone_slab", double), vec![("minecraft:stone_slab".into(), 2)]);
        assert_eq!(items_for_block("minecraft:stone", none), vec![("minecraft:stone".into(), 1)]);
    }

    #[test]
    fn names_lose_any_known_extension() {
        assert_eq!(base_name("house.litematic"), "house");
        assert_eq!(base_name("house.schem"), "house");
        assert_eq!(base_name("house.schematic"), "house");
        assert_eq!(base_name("house"), "house");
        assert_eq!(base_name("my.house"), "my.house");
    }

    #[test]
    fn block_strings_round_trip() {
        let log = parse_block("oak_log[axis=x]").unwrap();
        assert_eq!(log.get_property("axis"), Some("x"));
        assert_eq!(parse_block("minecraft:stone"), parse_block("stone"));
        assert_eq!(block_string(log), "minecraft:oak_log[axis=x]");
        assert_eq!(parse_block(&block_string(log)), Some(log));
        assert!(parse_block("no_such_block").is_none());
        assert!(parse_block("oak_log[axis=x").is_none());
    }

    #[test]
    fn litematic_from_handmade_bytes() {
        use fixture::*;
        let palette = list_of_compounds(
            "BlockStatePalette",
            &[vec![string("Name", "minecraft:air")], vec![string("Name", "minecraft:stone")], vec![string("Name", "minecraft:structure_void")]],
        );
        // 2x1x1 region at x=-1 (negative size), blocks: stone, void (2 bits each).
        let packed = (1u64 | (2 << 2)) as i64;
        let region = child(
            "main",
            &[
                child("Position", &[int("x", 0), int("y", 0), int("z", 0)]),
                child("Size", &[int("x", -2), int("y", 1), int("z", 1)]),
                palette,
                long_array("BlockStates", &[packed]),
            ],
        );
        let data = gzip(&root("", &[int("Version", 7), child("Regions", &[region])]));
        let (plan, unknown) = plan_of(parse("litematic", &data).unwrap(), BlockPos::new(10, 64, 10), Transform::default());
        assert!(unknown.is_empty());
        assert_eq!(plan, vec![(BlockPos::new(9, 64, 10), parse_block("stone").unwrap())], "the structure void is left out");
    }
}

/// Hand-written NBT bytes, so the readers are checked against the formats themselves rather
/// than against our own writer.
#[cfg(test)]
mod fixture {
    fn named(id: u8, name: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        out.extend((name.len() as u16).to_be_bytes());
        out.extend(name.as_bytes());
        out.extend(payload);
        out
    }

    fn fields(fields: &[Vec<u8>]) -> Vec<u8> {
        let mut out: Vec<u8> = fields.concat();
        out.push(0);
        out
    }

    pub fn short(name: &str, v: i16) -> Vec<u8> {
        named(2, name, &v.to_be_bytes())
    }

    pub fn int(name: &str, v: i32) -> Vec<u8> {
        named(3, name, &v.to_be_bytes())
    }

    pub fn bytes(name: &str, data: &[u8]) -> Vec<u8> {
        let mut payload = (data.len() as i32).to_be_bytes().to_vec();
        payload.extend(data);
        named(7, name, &payload)
    }

    pub fn string(name: &str, s: &str) -> Vec<u8> {
        let mut payload = (s.len() as u16).to_be_bytes().to_vec();
        payload.extend(s.as_bytes());
        named(8, name, &payload)
    }

    pub fn list_of_compounds(name: &str, items: &[Vec<Vec<u8>>]) -> Vec<u8> {
        let mut payload = vec![10];
        payload.extend((items.len() as i32).to_be_bytes());
        for item in items {
            payload.extend(fields(item));
        }
        named(9, name, &payload)
    }

    pub fn child(name: &str, children: &[Vec<u8>]) -> Vec<u8> {
        named(10, name, &fields(children))
    }

    pub fn long_array(name: &str, values: &[i64]) -> Vec<u8> {
        let mut payload = (values.len() as i32).to_be_bytes().to_vec();
        for v in values {
            payload.extend(v.to_be_bytes());
        }
        named(12, name, &payload)
    }

    pub fn root(name: &str, children: &[Vec<u8>]) -> Vec<u8> {
        child(name, children)
    }

    pub fn gzip(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }
}
