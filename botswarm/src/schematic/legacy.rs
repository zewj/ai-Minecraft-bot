//! Pre-1.13 blocks: a numeric id and a 4-bit data value, as MCEdit and Schematica
//! `.schematic` files store them. This maps every vanilla 1.12 block that still exists to its
//! current name, with the data value turned into the colour, wood, variant and the common
//! orientation properties (logs, stairs, slabs, torches, doors, chests and the like).
//! Baritone keeps only the id; the data value matters for most builds (wool colours, planks).

use super::Entry;

pub(super) enum Legacy {
    Block(Entry),
    /// Part of another block that comes with it (the top of a tall flower), left out.
    Skip,
    Unknown,
}

const COLORS: [&str; 16] = [
    "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray", "light_gray", "cyan", "purple", "blue", "brown",
    "green", "red", "black",
];
const WOODS: [&str; 6] = ["oak", "spruce", "birch", "jungle", "acacia", "dark_oak"];

/// 1.12 names by id (ids 0 to 218, 251, 252, 255); shulker boxes (219-234) and glazed
/// terracotta (235-250) are named by colour.
const NAMES: [&str; 219] = [
    "air", "stone", "grass", "dirt", "cobblestone", "planks", "sapling", "bedrock", "flowing_water", "water", "flowing_lava", "lava",
    "sand", "gravel", "gold_ore", "iron_ore", "coal_ore", "log", "leaves", "sponge", "glass", "lapis_ore", "lapis_block", "dispenser",
    "sandstone", "noteblock", "bed", "golden_rail", "detector_rail", "sticky_piston", "web", "tallgrass", "deadbush", "piston",
    "piston_head", "wool", "piston_extension", "yellow_flower", "red_flower", "brown_mushroom", "red_mushroom", "gold_block",
    "iron_block", "double_stone_slab", "stone_slab", "brick_block", "tnt", "bookshelf", "mossy_cobblestone", "obsidian", "torch",
    "fire", "mob_spawner", "oak_stairs", "chest", "redstone_wire", "diamond_ore", "diamond_block", "crafting_table", "wheat",
    "farmland", "furnace", "lit_furnace", "standing_sign", "wooden_door", "ladder", "rail", "stone_stairs", "wall_sign", "lever",
    "stone_pressure_plate", "iron_door", "wooden_pressure_plate", "redstone_ore", "lit_redstone_ore", "unlit_redstone_torch",
    "redstone_torch", "stone_button", "snow_layer", "ice", "snow", "cactus", "clay", "reeds", "jukebox", "fence", "pumpkin",
    "netherrack", "soul_sand", "glowstone", "portal", "lit_pumpkin", "cake", "unpowered_repeater", "powered_repeater",
    "stained_glass", "trapdoor", "monster_egg", "stonebrick", "brown_mushroom_block", "red_mushroom_block", "iron_bars",
    "glass_pane", "melon_block", "pumpkin_stem", "melon_stem", "vine", "fence_gate", "brick_stairs", "stone_brick_stairs",
    "mycelium", "waterlily", "nether_brick", "nether_brick_fence", "nether_brick_stairs", "nether_wart", "enchanting_table",
    "brewing_stand", "cauldron", "end_portal", "end_portal_frame", "end_stone", "dragon_egg", "redstone_lamp", "lit_redstone_lamp",
    "double_wooden_slab", "wooden_slab", "cocoa", "sandstone_stairs", "emerald_ore", "ender_chest", "tripwire_hook", "tripwire",
    "emerald_block", "spruce_stairs", "birch_stairs", "jungle_stairs", "command_block", "beacon", "cobblestone_wall", "flower_pot",
    "carrots", "potatoes", "wooden_button", "skull", "anvil", "trapped_chest", "light_weighted_pressure_plate",
    "heavy_weighted_pressure_plate", "unpowered_comparator", "powered_comparator", "daylight_detector", "redstone_block",
    "quartz_ore", "hopper", "quartz_block", "quartz_stairs", "activator_rail", "dropper", "stained_hardened_clay",
    "stained_glass_pane", "leaves2", "log2", "acacia_stairs", "dark_oak_stairs", "slime", "barrier", "iron_trapdoor", "prismarine",
    "sea_lantern", "hay_block", "carpet", "hardened_clay", "coal_block", "packed_ice", "double_plant", "standing_banner",
    "wall_banner", "daylight_detector_inverted", "red_sandstone", "red_sandstone_stairs", "double_stone_slab2", "stone_slab2",
    "spruce_fence_gate", "birch_fence_gate", "jungle_fence_gate", "dark_oak_fence_gate", "acacia_fence_gate", "spruce_fence",
    "birch_fence", "jungle_fence", "dark_oak_fence", "acacia_fence", "spruce_door", "birch_door", "jungle_door", "acacia_door",
    "dark_oak_door", "end_rod", "chorus_plant", "chorus_flower", "purpur_block", "purpur_pillar", "purpur_stairs",
    "purpur_double_slab", "purpur_slab", "end_bricks", "beetroots", "grass_path", "end_gateway", "repeating_command_block",
    "chain_command_block", "frosted_ice", "magma", "nether_wart_block", "red_nether_brick", "bone_block", "structure_void",
    "observer",
];

/// 1.12 colour names ("silver" became light gray), as in shulker box and glazed terracotta ids.
fn legacy_color(i: usize) -> &'static str {
    if i == 8 { "silver" } else { COLORS[i] }
}

/// The vanilla 1.12 id of a block name (namespaced or not), for Schematica's id mapping.
pub(super) fn id_for_name(name: &str) -> Option<u16> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    if let Some(i) = NAMES.iter().position(|n| *n == name) {
        return Some(i as u16);
    }
    match name {
        "concrete" => return Some(251),
        "concrete_powder" => return Some(252),
        "structure_block" => return Some(255),
        _ => {}
    }
    (0..16).find_map(|i| {
        let color = legacy_color(i);
        if name.strip_prefix(color)? == "_shulker_box" {
            Some(219 + i as u16)
        } else if name.strip_prefix(color)? == "_glazed_terracotta" {
            Some(235 + i as u16)
        } else {
            None
        }
    })
}

/// 0 down, 1 up, 2 north, 3 south, 4 west, 5 east.
fn front(meta: u8) -> &'static str {
    ["down", "up", "north", "south", "west", "east"].get(meta as usize & 7).copied().unwrap_or("north")
}

/// 0 south, 1 west, 2 north, 3 east.
fn horizontal(meta: u8) -> &'static str {
    ["south", "west", "north", "east"][meta as usize & 3]
}

fn pillar_axis(bits: u8) -> &'static str {
    match bits & 3 {
        1 => "x",
        2 => "z",
        _ => "y",
    }
}

/// The current block for a 1.12 id and data value.
pub(super) fn flatten(id: u16, meta: u8) -> Legacy {
    let m = meta as usize & 15;
    let color = COLORS[m];
    let wood = |i: usize| WOODS.get(i).copied();
    let mut props: Vec<(&str, String)> = Vec::new();
    let name: String = match id {
        0 => "air".into(),
        1 => ["stone", "granite", "polished_granite", "diorite", "polished_diorite", "andesite", "polished_andesite"].get(m).unwrap_or(&"stone").to_string(),
        2 => "grass_block".into(),
        3 => ["dirt", "coarse_dirt", "podzol"].get(m).unwrap_or(&"dirt").to_string(),
        4 => "cobblestone".into(),
        5 => format!("{}_planks", wood(m).unwrap_or("oak")),
        6 => format!("{}_sapling", wood(m & 7).unwrap_or("oak")),
        7 => "bedrock".into(),
        8..=11 => {
            props.push(("level", m.to_string()));
            if id <= 9 { "water" } else { "lava" }.into()
        }
        12 => if m == 1 { "red_sand" } else { "sand" }.into(),
        13 => "gravel".into(),
        14 => "gold_ore".into(),
        15 => "iron_ore".into(),
        16 => "coal_ore".into(),
        17 | 162 => {
            let w = if id == 17 { wood(m & 3) } else { wood(4 + (m & 1)) }.unwrap_or("oak");
            match (meta >> 2) & 3 {
                3 => format!("{w}_wood"),
                axis => {
                    props.push(("axis", pillar_axis(axis).into()));
                    format!("{w}_log")
                }
            }
        }
        18 => format!("{}_leaves", wood(m & 3).unwrap_or("oak")),
        161 => format!("{}_leaves", wood(4 + (m & 1)).unwrap_or("acacia")),
        19 => if m == 1 { "wet_sponge" } else { "sponge" }.into(),
        20 => "glass".into(),
        21 => "lapis_ore".into(),
        22 => "lapis_block".into(),
        23 | 158 | 33 | 29 => {
            props.push(("facing", front(meta).into()));
            match id {
                23 => "dispenser",
                158 => "dropper",
                33 => "piston",
                _ => "sticky_piston",
            }
            .into()
        }
        24 => ["sandstone", "chiseled_sandstone", "cut_sandstone"].get(m).unwrap_or(&"sandstone").to_string(),
        179 => ["red_sandstone", "chiseled_red_sandstone", "cut_red_sandstone"].get(m).unwrap_or(&"red_sandstone").to_string(),
        25 => "note_block".into(),
        26 => {
            props.push(("facing", horizontal(meta).into()));
            props.push(("part", if meta & 8 != 0 { "head" } else { "foot" }.into()));
            "red_bed".into()
        }
        27 => "powered_rail".into(),
        28 => "detector_rail".into(),
        30 => "cobweb".into(),
        31 => ["dead_bush", "short_grass", "fern"].get(m).unwrap_or(&"short_grass").to_string(),
        32 => "dead_bush".into(),
        34 => {
            props.push(("facing", front(meta).into()));
            "piston_head".into()
        }
        // A piston in mid-move; the piston itself is planned next to it.
        36 => return Legacy::Skip,
        35 => format!("{color}_wool"),
        37 => "dandelion".into(),
        38 => ["poppy", "blue_orchid", "allium", "azure_bluet", "red_tulip", "orange_tulip", "white_tulip", "pink_tulip", "oxeye_daisy"]
            .get(m)
            .unwrap_or(&"poppy")
            .to_string(),
        39 => "brown_mushroom".into(),
        40 => "red_mushroom".into(),
        41 => "gold_block".into(),
        42 => "iron_block".into(),
        43 | 44 => {
            const STONE_SLABS: [&str; 8] = ["smooth_stone", "sandstone", "petrified_oak", "cobblestone", "brick", "stone_brick", "nether_brick", "quartz"];
            if id == 43 && m >= 8 {
                return block(match m {
                    9 => "smooth_sandstone",
                    15 => "smooth_quartz",
                    _ => "smooth_stone",
                }, vec![]);
            }
            props.push(("type", slab_type(id == 43, meta)));
            format!("{}_slab", STONE_SLABS[m & 7])
        }
        125 | 126 => {
            props.push(("type", slab_type(id == 125, meta)));
            format!("{}_slab", wood(m & 7).unwrap_or("oak"))
        }
        181 | 182 => {
            if id == 181 && m >= 8 {
                return block("smooth_red_sandstone", vec![]);
            }
            props.push(("type", slab_type(id == 181, meta)));
            "red_sandstone_slab".into()
        }
        204 | 205 => {
            props.push(("type", slab_type(id == 204, meta)));
            "purpur_slab".into()
        }
        45 => "bricks".into(),
        46 => "tnt".into(),
        47 => "bookshelf".into(),
        48 => "mossy_cobblestone".into(),
        49 => "obsidian".into(),
        50 | 75 | 76 => {
            let (standing, wall) = if id == 50 { ("torch", "wall_torch") } else { ("redstone_torch", "redstone_wall_torch") };
            match m {
                1..=4 => {
                    props.push(("facing", ["east", "west", "south", "north"][m - 1].into()));
                    wall.into()
                }
                _ => standing.into(),
            }
        }
        51 => "fire".into(),
        52 => "spawner".into(),
        53 | 67 | 108 | 109 | 114 | 128 | 134 | 135 | 136 | 156 | 163 | 164 | 180 | 203 => {
            props.push(("facing", ["east", "west", "south", "north"][m & 3].into()));
            props.push(("half", if meta & 4 != 0 { "top" } else { "bottom" }.into()));
            match id {
                53 => "oak_stairs",
                67 => "cobblestone_stairs",
                108 => "brick_stairs",
                109 => "stone_brick_stairs",
                114 => "nether_brick_stairs",
                128 => "sandstone_stairs",
                134 => "spruce_stairs",
                135 => "birch_stairs",
                136 => "jungle_stairs",
                156 => "quartz_stairs",
                163 => "acacia_stairs",
                164 => "dark_oak_stairs",
                180 => "red_sandstone_stairs",
                _ => "purpur_stairs",
            }
            .into()
        }
        54 | 61 | 62 | 65 | 68 | 130 | 146 | 177 => {
            props.push(("facing", if (2..=5).contains(&m) { front(meta) } else { "north" }.into()));
            match id {
                54 => "chest",
                61 | 62 => "furnace",
                65 => "ladder",
                68 => "oak_wall_sign",
                130 => "ender_chest",
                146 => "trapped_chest",
                _ => "white_wall_banner",
            }
            .into()
        }
        55 => "redstone_wire".into(),
        56 => "diamond_ore".into(),
        57 => "diamond_block".into(),
        58 => "crafting_table".into(),
        59 | 141 | 142 => {
            props.push(("age", (m & 7).to_string()));
            match id {
                59 => "wheat",
                141 => "carrots",
                _ => "potatoes",
            }
            .into()
        }
        207 | 115 => {
            props.push(("age", (m & 3).to_string()));
            if id == 207 { "beetroots" } else { "nether_wart" }.into()
        }
        60 => "farmland".into(),
        63 | 176 => {
            props.push(("rotation", m.to_string()));
            if id == 63 { "oak_sign" } else { "white_banner" }.into()
        }
        64 | 71 | 193..=197 => {
            let name = match id {
                64 => "oak_door",
                71 => "iron_door",
                193 => "spruce_door",
                194 => "birch_door",
                195 => "jungle_door",
                196 => "acacia_door",
                _ => "dark_oak_door",
            };
            if meta & 8 != 0 {
                // The top half only knows its hinge; it comes with the bottom half anyway.
                props.push(("half", "upper".into()));
                props.push(("hinge", if meta & 1 != 0 { "right" } else { "left" }.into()));
            } else {
                props.push(("half", "lower".into()));
                props.push(("facing", ["east", "south", "west", "north"][m & 3].into()));
                props.push(("open", (meta & 4 != 0).to_string()));
            }
            name.into()
        }
        66 => "rail".into(),
        69 => "lever".into(),
        70 => "stone_pressure_plate".into(),
        72 => "oak_pressure_plate".into(),
        73 | 74 => "redstone_ore".into(),
        77 => "stone_button".into(),
        143 => "oak_button".into(),
        78 => {
            props.push(("layers", ((m & 7) + 1).to_string()));
            "snow".into()
        }
        79 => "ice".into(),
        80 => "snow_block".into(),
        81 => "cactus".into(),
        82 => "clay".into(),
        83 => "sugar_cane".into(),
        84 => "jukebox".into(),
        85 => "oak_fence".into(),
        86 | 91 => {
            props.push(("facing", horizontal(meta).into()));
            if id == 86 { "carved_pumpkin" } else { "jack_o_lantern" }.into()
        }
        87 => "netherrack".into(),
        88 => "soul_sand".into(),
        89 => "glowstone".into(),
        90 => "nether_portal".into(),
        92 => "cake".into(),
        93 | 94 => {
            props.push(("facing", horizontal(meta).into()));
            props.push(("delay", ((m >> 2) + 1).to_string()));
            "repeater".into()
        }
        149 | 150 => {
            props.push(("facing", horizontal(meta).into()));
            props.push(("mode", if meta & 4 != 0 { "subtract" } else { "compare" }.into()));
            "comparator".into()
        }
        95 => format!("{color}_stained_glass"),
        160 => format!("{color}_stained_glass_pane"),
        159 => format!("{color}_terracotta"),
        171 => format!("{color}_carpet"),
        251 => format!("{color}_concrete"),
        252 => format!("{color}_concrete_powder"),
        96 | 167 => {
            props.push(("facing", ["north", "south", "west", "east"][m & 3].into()));
            props.push(("open", (meta & 4 != 0).to_string()));
            props.push(("half", if meta & 8 != 0 { "top" } else { "bottom" }.into()));
            if id == 96 { "oak_trapdoor" } else { "iron_trapdoor" }.into()
        }
        97 => ["infested_stone", "infested_cobblestone", "infested_stone_bricks", "infested_mossy_stone_bricks", "infested_cracked_stone_bricks", "infested_chiseled_stone_bricks"]
            .get(m)
            .unwrap_or(&"infested_stone")
            .to_string(),
        98 => ["stone_bricks", "mossy_stone_bricks", "cracked_stone_bricks", "chiseled_stone_bricks"].get(m).unwrap_or(&"stone_bricks").to_string(),
        99 => "brown_mushroom_block".into(),
        100 => "red_mushroom_block".into(),
        101 => "iron_bars".into(),
        102 => "glass_pane".into(),
        103 => "melon".into(),
        104 => "pumpkin_stem".into(),
        105 => "melon_stem".into(),
        106 => "vine".into(),
        107 | 183..=187 => {
            props.push(("facing", horizontal(meta).into()));
            props.push(("open", (meta & 4 != 0).to_string()));
            match id {
                107 => "oak_fence_gate",
                183 => "spruce_fence_gate",
                184 => "birch_fence_gate",
                185 => "jungle_fence_gate",
                186 => "dark_oak_fence_gate",
                _ => "acacia_fence_gate",
            }
            .into()
        }
        188 => "spruce_fence".into(),
        189 => "birch_fence".into(),
        190 => "jungle_fence".into(),
        191 => "dark_oak_fence".into(),
        192 => "acacia_fence".into(),
        110 => "mycelium".into(),
        111 => "lily_pad".into(),
        112 => "nether_bricks".into(),
        113 => "nether_brick_fence".into(),
        116 => "enchanting_table".into(),
        117 => "brewing_stand".into(),
        118 => "cauldron".into(),
        119 => "end_portal".into(),
        120 => {
            props.push(("facing", horizontal(meta).into()));
            props.push(("eye", (meta & 4 != 0).to_string()));
            "end_portal_frame".into()
        }
        121 => "end_stone".into(),
        122 => "dragon_egg".into(),
        123 | 124 => "redstone_lamp".into(),
        127 => "cocoa".into(),
        129 => "emerald_ore".into(),
        131 => "tripwire_hook".into(),
        132 => "tripwire".into(),
        133 => "emerald_block".into(),
        137 => "command_block".into(),
        138 => "beacon".into(),
        139 => if m == 1 { "mossy_cobblestone_wall" } else { "cobblestone_wall" }.into(),
        140 => "flower_pot".into(),
        144 => match m & 7 {
            2..=5 => {
                props.push(("facing", front(meta).into()));
                "skeleton_wall_skull".into()
            }
            _ => "skeleton_skull".into(),
        },
        145 => {
            props.push(("facing", horizontal(meta).into()));
            ["anvil", "chipped_anvil", "damaged_anvil"].get(m >> 2).unwrap_or(&"anvil").to_string()
        }
        147 => "light_weighted_pressure_plate".into(),
        148 => "heavy_weighted_pressure_plate".into(),
        151 | 178 => {
            props.push(("inverted", (id == 178).to_string()));
            "daylight_detector".into()
        }
        152 => "redstone_block".into(),
        153 => "nether_quartz_ore".into(),
        154 => {
            props.push(("facing", if m & 7 == 1 { "down" } else { front(meta) }.into()));
            "hopper".into()
        }
        155 => match m {
            1 => "chiseled_quartz_block".into(),
            2..=4 => {
                props.push(("axis", ["y", "x", "z"][m - 2].into()));
                "quartz_pillar".into()
            }
            _ => "quartz_block".into(),
        },
        157 => "activator_rail".into(),
        165 => "slime_block".into(),
        166 => "barrier".into(),
        168 => ["prismarine", "prismarine_bricks", "dark_prismarine"].get(m).unwrap_or(&"prismarine").to_string(),
        169 => "sea_lantern".into(),
        170 | 202 | 216 => {
            props.push(("axis", pillar_axis(meta >> 2).into()));
            match id {
                170 => "hay_block",
                202 => "purpur_pillar",
                _ => "bone_block",
            }
            .into()
        }
        172 => "terracotta".into(),
        173 => "coal_block".into(),
        174 => "packed_ice".into(),
        175 => {
            if meta & 8 != 0 {
                // The top half doesn't say which plant it belongs to.
                return Legacy::Skip;
            }
            props.push(("half", "lower".into()));
            ["sunflower", "lilac", "tall_grass", "large_fern", "rose_bush", "peony"].get(m).unwrap_or(&"tall_grass").to_string()
        }
        198 | 218 => {
            props.push(("facing", front(meta).into()));
            if id == 198 { "end_rod" } else { "observer" }.into()
        }
        199 => "chorus_plant".into(),
        200 => "chorus_flower".into(),
        201 => "purpur_block".into(),
        206 => "end_stone_bricks".into(),
        208 => "dirt_path".into(),
        209 => "end_gateway".into(),
        210 => "repeating_command_block".into(),
        211 => "chain_command_block".into(),
        212 => "frosted_ice".into(),
        213 => "magma_block".into(),
        214 => "nether_wart_block".into(),
        215 => "red_nether_bricks".into(),
        217 => "structure_void".into(),
        219..=234 => {
            props.push(("facing", front(meta).into()));
            format!("{}_shulker_box", COLORS[id as usize - 219])
        }
        235..=250 => {
            props.push(("facing", horizontal(meta).into()));
            format!("{}_glazed_terracotta", COLORS[id as usize - 235])
        }
        255 => "structure_block".into(),
        _ => return Legacy::Unknown,
    };
    block(&name, props)
}

fn slab_type(double: bool, meta: u8) -> String {
    if double {
        "double"
    } else if meta & 8 != 0 {
        "top"
    } else {
        "bottom"
    }
    .into()
}

fn block(name: &str, props: Vec<(&str, String)>) -> Legacy {
    Legacy::Block(Entry { name: format!("minecraft:{name}"), props: props.into_iter().map(|(k, v)| (k.to_string(), v)).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::{Transform, block_state};

    fn state(id: u16, meta: u8) -> Option<azalea::block::BlockState> {
        match flatten(id, meta) {
            Legacy::Block(e) => block_state(&e.name, &e.props, Transform::default()),
            _ => None,
        }
    }

    #[test]
    fn variants_come_from_the_data_value() {
        assert_eq!(crate::place::block_id(state(35, 14).unwrap()), "red_wool");
        assert_eq!(crate::place::block_id(state(5, 5).unwrap()), "dark_oak_planks");
        assert_eq!(crate::place::block_id(state(159, 8).unwrap()), "light_gray_terracotta");
        assert_eq!(crate::place::block_id(state(1, 3).unwrap()), "diorite");
        let log = state(17, 2 | 4).unwrap();
        assert_eq!((crate::place::block_id(log), log.get_property("axis")), ("birch_log", Some("x")));
        let stairs = state(53, 3 | 4).unwrap();
        assert_eq!((stairs.get_property("facing"), stairs.get_property("half")), (Some("north"), Some("top")));
        let slab = state(44, 3 | 8).unwrap();
        assert_eq!((crate::place::block_id(slab), slab.get_property("type")), ("cobblestone_slab", Some("top")));
        assert_eq!(state(50, 1).unwrap().get_property("facing"), Some("east"));
        assert_eq!(crate::place::block_id(state(50, 5).unwrap()), "torch");
    }

    #[test]
    fn every_mapped_id_is_a_real_block() {
        for id in 0..=255u16 {
            if let Legacy::Block(e) = flatten(id, 0) {
                assert!(block_state(&e.name, &e.props, Transform::default()).is_some(), "id {id} maps to unknown {}", e.name);
            }
        }
        assert!(matches!(flatten(175, 8), Legacy::Skip));
        assert!(matches!(flatten(253, 0), Legacy::Unknown));
    }

    #[test]
    fn names_map_back_to_ids() {
        assert_eq!(id_for_name("minecraft:wool"), Some(35));
        assert_eq!(id_for_name("observer"), Some(218));
        assert_eq!(id_for_name("minecraft:silver_shulker_box"), Some(227));
        assert_eq!(id_for_name("minecraft:black_glazed_terracotta"), Some(250));
        assert_eq!(id_for_name("concrete"), Some(251));
        assert_eq!(id_for_name("modded_thing"), None);
    }
}
