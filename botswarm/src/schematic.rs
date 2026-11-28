//! Read a Litematica `.litematic` file: the material list (like Litematica's own Material
//! List) and the full block plan the builder works from.

use std::{collections::HashMap, fs, io::Cursor, io::Read, str::FromStr};

use azalea::{
    BlockPos,
    block::{BlockState, BlockTrait},
    registry::builtin::BlockKind,
};
use simdnbt::owned::NbtCompound;

/// Item name (e.g. "minecraft:oak_planks") → how many the build needs, most first.
pub type Materials = Vec<(String, u32)>;

fn read_regions(path: &str) -> eyre::Result<NbtCompound> {
    // .litematic files are gzip-compressed NBT.
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(fs::File::open(path)?).read_to_end(&mut raw)?;
    let simdnbt::owned::Nbt::Some(root) = simdnbt::owned::read(&mut Cursor::new(&raw[..]))? else {
        eyre::bail!("{path} is empty");
    };
    let regions = root.compound("Regions").ok_or_else(|| eyre::eyre!("{path} has no Regions; is it a .litematic file?"))?;
    Ok(regions.clone())
}

pub fn load_materials(path: &str) -> eyre::Result<Materials> {
    let regions = read_regions(path)?;
    let mut counts: HashMap<String, u32> = HashMap::new();
    for (_, region) in regions.iter() {
        let Some(region) = region.compound() else { continue };
        count_region(region, &mut counts)?;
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
/// whatever is in the way there). Also returns the names of blocks this Minecraft version
/// doesn't know, which are left out.
pub fn load_plan(path: &str, origin: BlockPos, transform: Transform) -> eyre::Result<(Vec<(BlockPos, BlockState)>, Vec<String>)> {
    let regions = read_regions(path)?;
    let mut plan = Vec::new();
    let mut unknown = Vec::new();
    for (_, region) in regions.iter() {
        let Some(region) = region.compound() else { continue };
        let int3 = |name: &str| -> eyre::Result<[i32; 3]> {
            let c = region.compound(name).ok_or_else(|| eyre::eyre!("region without {name}"))?;
            Ok([c.int("x").unwrap_or(0), c.int("y").unwrap_or(0), c.int("z").unwrap_or(0)])
        };
        let (position, size) = (int3("Position")?, int3("Size")?);
        // A negative size means the region extends the other way from its position.
        let min: [i32; 3] = std::array::from_fn(|i| if size[i] < 0 { position[i] + size[i] + 1 } else { position[i] });
        let [sx, sy, sz] = size.map(|s| s.unsigned_abs() as u64);
        let palette = region.list("BlockStatePalette").and_then(|l| l.compounds()).unwrap_or(&[]);
        let states = region.long_array("BlockStates").unwrap_or(&[]);
        if palette.is_empty() || sx * sy * sz == 0 {
            continue;
        }
        let converted: Vec<Option<BlockState>> = palette
            .iter()
            .map(|entry| {
                let name = entry.string("Name").map(|s| s.to_str().into_owned()).unwrap_or_default();
                let props: Vec<(String, String)> = entry
                    .compound("Properties")
                    .map(|p| {
                        p.iter()
                            .filter_map(|(k, v)| Some((k.to_str().into_owned(), v.string()?.to_str().into_owned())))
                            .collect()
                    })
                    .unwrap_or_default();
                let state = block_state(&name, &props, transform);
                if state.is_none() && !unknown.contains(&name) {
                    unknown.push(name);
                }
                state
            })
            .collect();
        let bits = bits_per_entry(palette.len());
        let mut i = 0u64;
        for y in 0..sy {
            for z in 0..sz {
                for x in 0..sx {
                    let index = read_packed(states, bits, i) as usize;
                    i += 1;
                    let Some(&Some(state)) = converted.get(index) else { continue };
                    let (wx, wy, wz) = transform.pos(min[0] + x as i32, min[1] + y as i32, min[2] + z as i32);
                    plan.push((BlockPos::new(origin.x + wx, origin.y + wy, origin.z + wz), state));
                }
            }
        }
    }
    Ok((plan, unknown))
}

/// The azalea block state for a Litematica palette entry, after the transform.
pub fn block_state(name: &str, props: &[(String, String)], transform: Transform) -> Option<BlockState> {
    let kind = BlockKind::from_str(name).ok()?;
    let mut block: Box<dyn BlockTrait> = kind.into();
    for (k, v) in props {
        let (k, v) = transform.property(k, v);
        // Properties this version doesn't have keep their default.
        let _ = block.set_property(&k, &v);
    }
    Some(block.as_block_state())
}

fn count_region(region: &NbtCompound, counts: &mut HashMap<String, u32>) -> eyre::Result<()> {
    let size = region.compound("Size").ok_or_else(|| eyre::eyre!("region without Size"))?;
    // Sizes can be negative (the region extends the other way); only the magnitude matters here.
    let volume: u64 = ["x", "y", "z"].iter().map(|k| size.int(k).unwrap_or(0).unsigned_abs() as u64).product();
    let palette = region.list("BlockStatePalette").and_then(|l| l.compounds()).unwrap_or(&[]);
    let states = region.long_array("BlockStates").unwrap_or(&[]);
    if palette.is_empty() || volume == 0 {
        return Ok(());
    }

    let bits = bits_per_entry(palette.len());
    let mut per_palette = vec![0u32; palette.len()];
    for i in 0..volume {
        let index = read_packed(states, bits, i) as usize;
        let Some(slot) = per_palette.get_mut(index) else {
            eyre::bail!("schematic block data points past its palette; the file may be corrupt");
        };
        *slot += 1;
    }

    for (entry, &n) in palette.iter().zip(&per_palette) {
        if n == 0 {
            continue;
        }
        let name = entry.string("Name").map(|s| s.to_str().into_owned()).unwrap_or_default();
        let prop = |key: &str| {
            entry.compound("Properties").and_then(|p| p.string(key)).map(|s| s.to_str().into_owned())
        };
        for (item, per_block) in items_for_block(&name, prop) {
            *counts.entry(item).or_default() += per_block * n;
        }
    }
    Ok(())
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
}
