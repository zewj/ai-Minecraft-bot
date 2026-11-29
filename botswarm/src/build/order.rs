//! What each planned block needs done, and what has to be in place before it: the block a
//! torch hangs on, the one sand rests on, the pistons redstone could fire, the first chest of
//! a double chest. Also which spots let liquid into a block that gets dug out.

use std::collections::HashSet;

use azalea::{
    BlockPos,
    block::BlockState,
    physics::collision::BlockWithShape,
    registry::builtin::{BlockKind, ItemKind},
};

use super::classify::{auto_block, clearable, is_air, item_for, replaceable};
use crate::place::{self, block_id, chest_partner, offset};

/// What a planned block needs, from what's there now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Done,
    Dig,
    Place,
    /// A right-click (open, repeater delay, comparator mode, lever).
    Toggle,
    /// Empty this bucket there: into the block itself (waterlogging it) if `into`.
    Pour { bucket: ItemKind, into: bool },
}

/// What the block at a spot needs so it matches `target`.
pub fn need(current: BlockState, target: BlockState) -> Need {
    if is_fluid(target) {
        // Flowing water and lava come from the sources; only sources are poured.
        let Some(bucket) = bucket_for(target) else { return Need::Done };
        if current.as_block_kind() == target.as_block_kind() {
            return Need::Done;
        }
        if clearable(current) && !replaceable(current) {
            return Need::Dig;
        }
        return Need::Pour { bucket, into: false };
    }
    if place::matches(current, target) {
        return if place::needs_water(current, target) { Need::Pour { bucket: ItemKind::WaterBucket, into: true } } else { Need::Done };
    }
    if is_air(target) {
        // Fluids and unbreakable blocks stay; anything else, grass included, is cleared.
        return if clearable(current) { Need::Dig } else { Need::Done };
    }
    if auto_block(target) {
        // Door tops, bed heads, piston heads come with another block: only make room for them.
        return if clearable(current) && !replaceable(current) { Need::Dig } else { Need::Done };
    }
    if place::needs_toggle(current, target) {
        return Need::Toggle;
    }
    // The right block in the wrong state (facing, half...; an interrupted run, or someone
    // else's): clicks can't turn it, so it's dug out and placed again.
    let wrong_state = current.as_block_kind() == target.as_block_kind() && !place::completes_double_slab(current, target);
    if clearable(current) && (wrong_state || (!replaceable(current) && current.as_block_kind() != target.as_block_kind())) {
        return Need::Dig;
    }
    if item_for(target).is_none() { Need::Done } else { Need::Place }
}

pub fn is_fluid(s: BlockState) -> bool {
    matches!(s.as_block_kind(), BlockKind::Water | BlockKind::Lava)
}

/// The bucket that places a planned fluid source.
pub fn bucket_for(target: BlockState) -> Option<ItemKind> {
    if target.get_property("level").is_some_and(|l| l != "0") {
        return None;
    }
    match target.as_block_kind() {
        BlockKind::Water => Some(ItemKind::WaterBucket),
        BlockKind::Lava => Some(ItemKind::LavaBucket),
        _ => None,
    }
}

/// Blocks that drop as soon as nothing holds them up.
pub fn falls(target: BlockState) -> bool {
    let id = block_id(target);
    matches!(id, "sand" | "red_sand" | "gravel" | "suspicious_sand" | "suspicious_gravel" | "anvil" | "chipped_anvil" | "damaged_anvil" | "dragon_egg")
        || id.ends_with("_concrete_powder")
}

/// Whether a falling block on top of `below` would drop (vanilla: air, fire, fluids and
/// anything a placement replaces).
pub fn free_below(below: BlockState) -> bool {
    replaceable(below) || matches!(below.as_block_kind(), BlockKind::BubbleColumn)
}

/// The block `target` at `pos` stands on, hangs from or is attached to, which has to be in
/// place first.
pub fn support(pos: BlockPos, target: BlockState) -> Option<BlockPos> {
    let id = block_id(target);
    let prop = |k: &str| target.get_property(k);
    let facing = prop("facing").and_then(crate::place::parse_dir);
    if falls(target) || id == "scaffolding" {
        return Some(pos.down(1));
    }
    if id == "grindstone" || id == "bell" {
        return None;
    }
    if let Some(face) = prop("face") {
        // Buttons and levers: on the floor, the ceiling, or the wall behind them.
        return Some(match face {
            "floor" => pos.down(1),
            "ceiling" => pos.up(1),
            _ => offset(pos, crate::place::opposite(facing?)),
        });
    }
    if id == "pointed_dripstone" {
        return Some(if prop("vertical_direction") == Some("down") { pos.up(1) } else { pos.down(1) });
    }
    if let Some(hanging) = prop("hanging").filter(|_| id.ends_with("lantern")) {
        return Some(if hanging == "true" { pos.up(1) } else { pos.down(1) });
    }
    if id == "cocoa" {
        // Cocoa faces the log it grows on.
        return Some(offset(pos, facing?));
    }
    let on_wall = id.ends_with("wall_torch") || id.ends_with("_wall_sign") || id.ends_with("_wall_banner") || id.ends_with("_wall_fan")
        || id == "ladder" || id == "tripwire_hook" || id.contains("amethyst_bud") || id == "amethyst_cluster";
    if on_wall {
        // Faces away from what it's attached to.
        return Some(offset(pos, crate::place::opposite(facing?)));
    }
    if matches!(id, "weeping_vines" | "weeping_vines_plant" | "cave_vines" | "cave_vines_plant" | "spore_blossom" | "hanging_roots")
        || (id.ends_with("_hanging_sign") && !id.ends_with("_wall_hanging_sign"))
    {
        return Some(pos.up(1));
    }
    if id.ends_with("_wall_hanging_sign") || id.ends_with("_wall_head") || id.ends_with("_wall_skull") || id == "tripwire" || id == "cobweb" {
        return None;
    }
    let on_floor = target.is_collision_shape_empty()
        || matches!(id, "repeater" | "comparator" | "snow" | "cake" | "sea_pickle")
        || id.ends_with("_carpet")
        || id.ends_with("_door")
        || id.ends_with("candle");
    (on_floor && !is_air(target)).then(|| pos.down(1))
}

/// The block in front of an observer: placing it later would make the observer fire.
pub fn watched(pos: BlockPos, target: BlockState) -> Option<BlockPos> {
    (block_id(target) == "observer").then_some(())?;
    Some(offset(pos, target.get_property("facing").and_then(crate::place::parse_dir)?))
}

pub fn is_piston(target: BlockState) -> bool {
    matches!(target.as_block_kind(), BlockKind::Piston | BlockKind::StickyPiston)
}

/// Parts that give off or pass on redstone power as soon as they're placed. Next to a piston
/// that isn't in yet, they wait: the piston would fire as it's placed and shove the build
/// around.
pub fn powers(target: BlockState) -> bool {
    matches!(
        block_id(target),
        "redstone_block" | "redstone_torch" | "redstone_wall_torch" | "lever" | "observer" | "redstone_wire" | "repeater" | "comparator"
            | "daylight_detector" | "target" | "sculk_sensor" | "calibrated_sculk_sensor"
    )
}

/// Whether a piston from `pistons` is within two blocks of `pos` on every axis (close enough to
/// be powered through a block, or from above).
pub fn near_piston(pos: BlockPos, pistons: &HashSet<BlockPos>) -> bool {
    if pistons.is_empty() {
        return false;
    }
    (-2..=2).any(|dx| (-2..=2).any(|dy| (-2..=2).any(|dz| pistons.contains(&BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)))))
}

/// The other planned positions `target` at `pos` must wait for, besides pistons: its support,
/// the block an observer watches (unless that one hangs on the observer), and for the right
/// half of a double chest the left half, so it can be joined on. `plan_at` looks up the plan.
pub fn waits_for(pos: BlockPos, target: BlockState, plan_at: impl Fn(BlockPos) -> Option<BlockState>) -> Vec<BlockPos> {
    let mut deps = Vec::new();
    if let Some(s) = support(pos, target) {
        deps.push(s);
    }
    if let Some(w) = watched(pos, target)
        && plan_at(w).is_none_or(|t| support(w, t) != Some(pos))
    {
        deps.push(w);
    }
    if target.get_property("type") == Some("right")
        && let Some(partner) = chest_partner(pos, target)
    {
        deps.push(partner);
    }
    deps
}

/// Where liquid could flow into `pos` from once it's dug out: above it and its sides.
pub fn flood_sources(pos: BlockPos) -> [BlockPos; 5] {
    [pos.up(1), pos.north(1), pos.east(1), pos.south(1), pos.west(1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;

    #[test]
    fn what_each_block_needs() {
        let air = state("air", &[]);
        let stone = state("stone", &[]);
        assert_eq!(need(stone, stone), Need::Done);
        assert_eq!(need(air, stone), Need::Place);
        assert_eq!(need(stone, air), Need::Dig);
        assert_eq!(need(state("short_grass", &[]), air), Need::Dig, "grass where air is planned is cleared");
        assert_eq!(need(state("short_grass", &[]), stone), Need::Place, "grass is simply replaced");
        assert_eq!(need(state("bedrock", &[]), air), Need::Done);
        let door_top = state("oak_door", &[("half", "upper"), ("facing", "north")]);
        assert_eq!(need(air, door_top), Need::Done, "comes with the lower half");
        assert_eq!(need(stone, door_top), Need::Dig, "but needs the room");
        assert_eq!(need(state("oak_door", &[("half", "upper"), ("facing", "east")]), door_top), Need::Done);
        let east = state("oak_stairs", &[("facing", "east")]);
        assert_eq!(need(east, state("oak_stairs", &[("facing", "north")])), Need::Dig);
        let lever = |on| state("lever", &[("face", "floor"), ("powered", on)]);
        assert_eq!(need(lever("false"), lever("true")), Need::Toggle);
    }

    #[test]
    fn liquids() {
        let air = state("air", &[]);
        let water = state("water", &[("level", "0")]);
        let flowing = state("water", &[("level", "3")]);
        assert_eq!(need(air, water), Need::Pour { bucket: ItemKind::WaterBucket, into: false });
        assert_eq!(need(air, flowing), Need::Done, "flowing states aren't placed");
        assert_eq!(need(flowing, water), Need::Done);
        assert_eq!(need(state("stone", &[]), water), Need::Dig);
        assert_eq!(need(air, state("lava", &[])), Need::Pour { bucket: ItemKind::LavaBucket, into: false });
        let slab = |w| state("oak_slab", &[("type", "bottom"), ("waterlogged", w)]);
        assert_eq!(need(slab("false"), slab("true")), Need::Pour { bucket: ItemKind::WaterBucket, into: true });
        assert_eq!(need(slab("true"), slab("false")), Need::Done, "can't drain it; not worth digging");
        assert_eq!(need(water, air), Need::Done, "water isn't dug");
    }

    #[test]
    fn gravity_blocks_rest_on_the_block_below() {
        let pos = BlockPos::new(0, 64, 0);
        for name in ["sand", "gravel", "red_concrete_powder", "anvil", "scaffolding"] {
            assert_eq!(support(pos, state(name, &[])), Some(pos.down(1)), "{name}");
        }
        assert!(falls(state("sand", &[])) && !falls(state("scaffolding", &[])) && !falls(state("stone", &[])));
        assert!(free_below(state("air", &[])) && free_below(state("water", &[])) && free_below(state("short_grass", &[])));
        assert!(!free_below(state("stone", &[])) && !free_below(state("torch", &[])));
        let hanging = state("pointed_dripstone", &[("vertical_direction", "down")]);
        assert_eq!(support(pos, hanging), Some(pos.up(1)));
    }

    #[test]
    fn attachments_wait_for_what_holds_them() {
        let pos = BlockPos::new(0, 64, 0);
        assert_eq!(support(pos, state("wall_torch", &[("facing", "east")])), Some(BlockPos::new(-1, 64, 0)));
        assert_eq!(support(pos, state("torch", &[])), Some(pos.down(1)));
        assert_eq!(support(pos, state("redstone_wire", &[])), Some(pos.down(1)));
        assert_eq!(support(pos, state("repeater", &[("facing", "north")])), Some(pos.down(1)));
        assert_eq!(support(pos, state("lever", &[("face", "wall"), ("facing", "south")])), Some(BlockPos::new(0, 64, -1)));
        assert_eq!(support(pos, state("stone_button", &[("face", "ceiling")])), Some(pos.up(1)));
        assert_eq!(support(pos, state("oak_door", &[("half", "lower")])), Some(pos.down(1)));
        assert_eq!(support(pos, state("lantern", &[("hanging", "true")])), Some(pos.up(1)));
        assert_eq!(support(pos, state("white_carpet", &[])), Some(pos.down(1)));
        assert_eq!(support(pos, state("stone", &[])), None);
        assert_eq!(support(pos, state("piston", &[("facing", "up")])), None);
        assert_eq!(support(pos, state("skeleton_wall_skull", &[("facing", "east")])), None);
    }

    #[test]
    fn redstone_and_chests_wait_their_turn() {
        let pos = BlockPos::new(0, 64, 0);
        let nothing = |_| None;
        // An observer waits for the block it watches, unless that block hangs on it.
        let observer = state("observer", &[("facing", "up")]);
        assert_eq!(waits_for(pos, observer, nothing), vec![pos.up(1)]);
        let torch_on_top = |p: BlockPos| (p == pos.up(1)).then(|| state("torch", &[]));
        assert!(waits_for(pos, observer, torch_on_top).is_empty());
        // The right half of a double chest waits for the left one; the left one doesn't wait.
        let right = state("chest", &[("facing", "north"), ("type", "right")]);
        let left = state("chest", &[("facing", "north"), ("type", "left")]);
        assert_eq!(waits_for(BlockPos::new(1, 64, 0), right, nothing), vec![pos]);
        assert!(waits_for(pos, left, nothing).is_empty());
        // Power sources near a piston that isn't in yet wait for it.
        let pistons = HashSet::from([BlockPos::new(2, 65, -1)]);
        assert!(powers(state("redstone_block", &[])) && powers(state("redstone_wall_torch", &[])));
        assert!(!powers(state("stone", &[])) && is_piston(state("sticky_piston", &[])));
        assert!(near_piston(pos, &pistons));
        assert!(!near_piston(BlockPos::new(-1, 64, 0), &pistons));
    }
}
