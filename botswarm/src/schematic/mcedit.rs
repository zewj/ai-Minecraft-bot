//! MCEdit and Schematica `.schematic` files (Minecraft 1.12 and older): numeric block ids
//! (`Blocks`, plus a high nibble from `AddBlocks`) and 4-bit data values (`Data`), mapped to
//! current blocks by [`super::legacy`]. Schematica also stores its own id → name mapping
//! (`SchematicaMapping`), which is used to undo modded id shifts.

use std::collections::HashMap;

use simdnbt::owned::NbtCompound;

use super::{
    Entry, Region, Schematic,
    legacy::{Legacy, flatten, id_for_name},
};

pub(super) fn read(root: &NbtCompound) -> eyre::Result<Schematic> {
    match root.string("Materials").map(|s| s.to_str()) {
        Some(m) if m == "Alpha" => {}
        Some(m) => eyre::bail!("\"{m}\" .schematic files aren't supported (only Alpha, the usual kind)"),
        None => eyre::bail!("no Materials; is it an MCEdit .schematic file?"),
    }
    let dim = |key: &str| root.short(key).map(|v| v as u16 as usize).ok_or_else(|| eyre::eyre!("no {key}"));
    let size = [dim("Width")?, dim("Height")?, dim("Length")?];
    let volume: usize = size.iter().product();
    let ids = root.byte_array("Blocks").ok_or_else(|| eyre::eyre!("no Blocks"))?;
    let data = root.byte_array("Data").unwrap_or(&[]);
    if ids.len() < volume {
        eyre::bail!("block data ends early; the file may be corrupt");
    }
    // Two 4-bit high parts per byte, the first block's in the high nibble (as WorldEdit writes).
    let add = root.byte_array("AddBlocks").unwrap_or(&[]);
    let high = |i: usize| -> u16 {
        let Some(&b) = add.get(i / 2) else { return 0 };
        (if i % 2 == 0 { b >> 4 } else { b & 0xf }) as u16
    };
    // Schematica: the file's ids → vanilla ids, by name.
    let mapping: Option<HashMap<u16, Option<u16>>> = root.compound("SchematicaMapping").map(|m| {
        m.iter().filter_map(|(name, id)| Some((id.short()? as u16, id_for_name(&name.to_str())))).collect()
    });

    let mut palette: Vec<Option<Entry>> = Vec::new();
    let mut index: HashMap<(u16, u8), u32> = HashMap::new();
    let mut unknown = Vec::new();
    let mut blocks = Vec::with_capacity(volume);
    for i in 0..volume {
        let file_id = ids[i] as u16 | (high(i) << 8);
        let meta = data.get(i).map_or(0, |d| d & 0xf);
        let slot = *index.entry((file_id, meta)).or_insert_with(|| {
            let id = match &mapping {
                Some(m) => m.get(&file_id).copied().flatten(),
                None => Some(file_id),
            };
            let entry = match id.map(|id| flatten(id, meta)) {
                Some(Legacy::Block(e)) if e.name != "minecraft:structure_void" => Some(e),
                Some(Legacy::Block(_) | Legacy::Skip) => None,
                Some(Legacy::Unknown) | None => {
                    let name = format!("legacy block {file_id}:{meta}");
                    if !unknown.contains(&name) {
                        unknown.push(name);
                    }
                    None
                }
            };
            palette.push(entry);
            palette.len() as u32 - 1
        });
        blocks.push(slot);
    }
    Ok(Schematic { regions: vec![Region { min: [0; 3], size, palette, blocks }], unknown })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use azalea::BlockPos;

    use super::super::{Transform, count_region, fixture::*, parse, parse_block, plan_of};

    fn schematic(extra: Vec<Vec<u8>>, ids: &[u8], data: &[u8]) -> Vec<u8> {
        let mut fields = vec![string("Materials", "Alpha"), short("Width", 2), short("Height", 1), short("Length", 2), bytes("Blocks", ids), bytes("Data", data)];
        fields.extend(extra);
        gzip(&root("Schematic", &fields))
    }

    #[test]
    fn ids_and_data_values_become_blocks() {
        // red wool, spruce planks / air, an id nothing knows.
        let data = schematic(vec![], &[35, 5, 0, 253], &[14, 1, 0, 0]);
        let parsed = parse("schematic", &data).unwrap();
        let mut counts = HashMap::new();
        count_region(&parsed.regions[0], &mut counts);
        assert_eq!(counts.get("minecraft:red_wool"), Some(&1));
        let (plan, unknown) = plan_of(parsed, BlockPos::new(0, 0, 0), Transform::default());
        assert_eq!(
            plan,
            vec![
                (BlockPos::new(0, 0, 0), parse_block("red_wool").unwrap()),
                (BlockPos::new(1, 0, 0), parse_block("spruce_planks").unwrap()),
                (BlockPos::new(0, 0, 1), parse_block("air").unwrap()),
            ]
        );
        assert_eq!(unknown, vec!["legacy block 253:0".to_string()]);
    }

    #[test]
    fn add_blocks_and_schematica_mapping() {
        // The file numbers wool 300 (a high nibble of 1 on 44) and maps that back by name.
        let mapping = child("SchematicaMapping", &[short("minecraft:wool", 300), short("minecraft:air", 0)]);
        let data = schematic(vec![bytes("AddBlocks", &[0x10, 0x00]), mapping], &[44, 0, 0, 0], &[5, 0, 0, 0]);
        let (plan, unknown) = plan_of(parse("schematic", &data).unwrap(), BlockPos::new(0, 0, 0), Transform::default());
        assert!(unknown.is_empty());
        assert_eq!(plan[0].1, parse_block("lime_wool").unwrap());
    }

    #[test]
    fn other_materials_are_refused() {
        let data = gzip(&root("Schematic", &[string("Materials", "Pocket"), short("Width", 1), short("Height", 1), short("Length", 1)]));
        assert!(parse("schematic", &data).is_err());
    }
}
