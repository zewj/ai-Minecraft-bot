//! Sponge schematics (`.schem`), versions 1 to 3: a palette of block-state strings and one
//! varint palette index per block. WorldEdit, FAWE, Amulet and Axiom write these.
//! The file's `Offset` is ignored, as Baritone does: the lowest corner goes at the origin.

use std::{collections::HashMap, io::Write, path::Path};

use azalea::block::BlockState;
use simdnbt::owned::{BaseNbt, NbtCompound, NbtTag};

use super::{Entry, Region, Schematic, block_string, entry_unless_void, split_block_string};

/// The data version written into `.schem` files (1.21.4). Readers only use it to upgrade old
/// block names, and the names written are current ones.
const DATA_VERSION: i32 = 4189;

pub(super) fn read(root: &NbtCompound) -> eyre::Result<Schematic> {
    // Version 3 wraps everything in a "Schematic" compound.
    let c = root.compound("Schematic").unwrap_or(root);
    let version = c.int("Version").unwrap_or(1);
    let dim = |key: &str| -> eyre::Result<usize> {
        c.short(key)
            .map(|v| v as u16 as usize)
            .or_else(|| c.int(key).map(|v| v.max(0) as usize))
            .ok_or_else(|| eyre::eyre!("no {key}; is it a Sponge .schem file?"))
    };
    let size = [dim("Width")?, dim("Height")?, dim("Length")?];
    let (palette_tag, data) = match version {
        1 | 2 => (c.compound("Palette"), c.byte_array("BlockData")),
        3 => {
            let blocks = c.compound("Blocks").ok_or_else(|| eyre::eyre!("version 3 schematic without Blocks"))?;
            (blocks.compound("Palette"), blocks.byte_array("Data"))
        }
        v => eyre::bail!("Sponge schematic version {v} isn't supported (1 to 3 are)"),
    };
    let palette_tag = palette_tag.ok_or_else(|| eyre::eyre!("schematic without a block palette"))?;
    let data = data.ok_or_else(|| eyre::eyre!("schematic without block data"))?;

    let mut palette: Vec<Option<Entry>> = Vec::new();
    let mut unknown = Vec::new();
    for (key, index) in palette_tag.iter() {
        let Some(index) = index.int().filter(|i| *i >= 0) else { continue };
        let text = key.to_str();
        let entry = match split_block_string(&text) {
            Some((name, props)) => entry_unless_void(name, props),
            None => {
                unknown.push(text.into_owned());
                None
            }
        };
        let index = index as usize;
        if palette.len() <= index {
            palette.resize(index + 1, None);
        }
        palette[index] = entry;
    }

    let volume: usize = size.iter().product();
    let blocks = read_varints(data, volume)?;
    Ok(Schematic { regions: vec![Region { min: [0; 3], size, palette, blocks }], unknown })
}

/// `count` varints (7 bits a byte, low bits first).
fn read_varints(data: &[u8], count: usize) -> eyre::Result<Vec<u32>> {
    let mut out = Vec::with_capacity(count);
    let mut bytes = data.iter();
    for _ in 0..count {
        let mut value = 0u32;
        let mut shift = 0;
        loop {
            let Some(&b) = bytes.next() else { eyre::bail!("block data ends early; the file may be corrupt") };
            value |= ((b & 0x7f) as u32) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 28 {
                eyre::bail!("bad block data; the file may be corrupt");
            }
        }
        out.push(value);
    }
    Ok(out)
}

fn write_varint(out: &mut Vec<u8>, mut value: u32) {
    loop {
        if value < 0x80 {
            out.push(value as u8);
            return;
        }
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
}

/// Write a gzipped Sponge version 2 schematic of `size` (x, y, z) blocks; `blocks` holds one
/// state per block, x fastest, then z, then y. Spots to leave alone hold a structure void.
pub fn write(path: &Path, size: [u16; 3], blocks: &[BlockState]) -> eyre::Result<()> {
    std::fs::write(path, encode(size, blocks)?)?;
    Ok(())
}

fn encode(size: [u16; 3], blocks: &[BlockState]) -> eyre::Result<Vec<u8>> {
    let volume: usize = size.iter().map(|&s| s as usize).product();
    if blocks.len() != volume {
        eyre::bail!("{} blocks for a {}x{}x{} schematic", blocks.len(), size[0], size[1], size[2]);
    }
    let mut ids: HashMap<BlockState, u32> = HashMap::new();
    let mut palette = NbtCompound::new();
    let mut data = Vec::with_capacity(volume);
    for &state in blocks {
        let next = ids.len() as u32;
        let id = *ids.entry(state).or_insert_with(|| {
            palette.insert(block_string(state), NbtTag::Int(next as i32));
            next
        });
        write_varint(&mut data, id);
    }
    let mut c = NbtCompound::new();
    c.insert("Version", NbtTag::Int(2));
    c.insert("DataVersion", NbtTag::Int(DATA_VERSION));
    c.insert("Width", NbtTag::Short(size[0] as i16));
    c.insert("Height", NbtTag::Short(size[1] as i16));
    c.insert("Length", NbtTag::Short(size[2] as i16));
    c.insert("PaletteMax", NbtTag::Int(ids.len() as i32));
    c.insert("Palette", NbtTag::Compound(palette));
    c.insert("BlockData", NbtTag::ByteArray(data));
    c.insert("Offset", NbtTag::IntArray(vec![0, 0, 0]));
    let mut raw = Vec::new();
    BaseNbt::new("Schematic", c).write(&mut raw);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw)?;
    Ok(encoder.finish()?)
}

#[cfg(test)]
mod tests {
    use azalea::BlockPos;

    use super::super::{Transform, fixture::*, parse, parse_block, plan_of};
    use super::*;

    fn varints(values: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        for &v in values {
            write_varint(&mut out, v);
        }
        out
    }

    #[test]
    fn varints_round_trip_across_byte_boundaries() {
        let values = [0, 1, 127, 128, 300, 16_384, 2_000_000];
        assert_eq!(read_varints(&varints(&values), values.len()).unwrap(), values);
        assert_eq!(varints(&[300]), vec![0xac, 0x02]);
        assert!(read_varints(&[0x80], 1).is_err());
    }

    #[test]
    fn version_2_from_handmade_bytes() {
        // 2 wide, 1 high, 2 long: stone, stairs / air, structure void. Index 200 needs two bytes.
        let palette = child(
            "Palette",
            &[
                int("minecraft:stone", 0),
                int("minecraft:oak_stairs[facing=east,half=top]", 200),
                int("minecraft:air", 2),
                int("minecraft:structure_void", 3),
            ],
        );
        let data = gzip(&root(
            "Schematic",
            &[int("Version", 2), short("Width", 2), short("Height", 1), short("Length", 2), palette, bytes("BlockData", &varints(&[0, 200, 2, 3]))],
        ));
        let (plan, unknown) = plan_of(parse("schem", &data).unwrap(), BlockPos::new(0, 64, 0), Transform::default());
        assert!(unknown.is_empty());
        let stairs = parse_block("oak_stairs[facing=east,half=top]").unwrap();
        assert_eq!(
            plan,
            vec![
                (BlockPos::new(0, 64, 0), parse_block("stone").unwrap()),
                (BlockPos::new(1, 64, 0), stairs),
                (BlockPos::new(0, 64, 1), BlockState::AIR),
            ]
        );
    }

    #[test]
    fn version_3_wraps_blocks_and_counts_materials() {
        let blocks = child("Blocks", &[child("Palette", &[int("minecraft:glass", 0), int("minecraft:no_such_block", 1)]), bytes("Data", &[0, 0, 1])]);
        let schem = child("Schematic", &[int("Version", 3), short("Width", 1), short("Height", 3), short("Length", 1), blocks]);
        // Uncompressed files load too.
        let data = root("", &[schem]);
        let parsed = parse("schem", &data).unwrap();
        let mut counts = HashMap::new();
        super::super::count_region(&parsed.regions[0], &mut counts);
        assert_eq!(counts.get("minecraft:glass"), Some(&2));
        let (plan, unknown) = plan_of(parsed, BlockPos::new(0, 0, 0), Transform::default());
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[1].0, BlockPos::new(0, 1, 0), "y grows slowest");
        assert_eq!(unknown, vec!["minecraft:no_such_block".to_string()]);
    }

    #[test]
    fn unsupported_versions_and_short_data_are_refused() {
        let v9 = root("", &[int("Version", 9), short("Width", 1), short("Height", 1), short("Length", 1)]);
        assert!(parse("schem", &v9).is_err());
        let short_data = root(
            "",
            &[int("Version", 2), short("Width", 2), short("Height", 1), short("Length", 1), child("Palette", &[int("minecraft:stone", 0)]), bytes("BlockData", &[0])],
        );
        assert!(parse("schem", &short_data).is_err());
    }

    #[test]
    fn written_files_read_back() {
        let stone = parse_block("stone").unwrap();
        let log = parse_block("oak_log[axis=z]").unwrap();
        let void = parse_block("structure_void").unwrap();
        let blocks = vec![stone, log, void, BlockState::AIR, stone, stone];
        let data = encode([2, 3, 1], &blocks).unwrap();
        let (plan, unknown) = plan_of(parse("schem", &data).unwrap(), BlockPos::new(5, 0, 5), Transform::default());
        assert!(unknown.is_empty());
        assert_eq!(plan.len(), 5, "the structure void stays out");
        assert!(plan.contains(&(BlockPos::new(6, 0, 5), log)));
        assert!(plan.contains(&(BlockPos::new(6, 1, 5), BlockState::AIR)));
        assert!(plan.contains(&(BlockPos::new(6, 2, 5), stone)));
        assert!(encode([2, 2, 2], &blocks).is_err());
    }
}
