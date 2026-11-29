//! What kind of block something is, as far as the builder cares.

use std::{collections::HashSet, str::FromStr};

use azalea::{
    BlockPos,
    block::BlockState,
    physics::collision::BlockWithShape,
    registry::builtin::{BlockKind, ItemKind},
    world::World,
};

use crate::{place::block_id, schematic::items_for_block};

/// Blocks the builder may use for scaffolding (the same set pathing uses for pillaring).
pub const THROWAWAY: [ItemKind; 12] = [
    ItemKind::Dirt,
    ItemKind::Cobblestone,
    ItemKind::CobbledDeepslate,
    ItemKind::Netherrack,
    ItemKind::Stone,
    ItemKind::Andesite,
    ItemKind::Diorite,
    ItemKind::Granite,
    ItemKind::Tuff,
    ItemKind::Blackstone,
    ItemKind::EndStone,
    ItemKind::Basalt,
];

pub fn is_air(s: BlockState) -> bool {
    matches!(s.as_block_kind(), BlockKind::Air | BlockKind::CaveAir | BlockKind::VoidAir)
}

/// Blocks the builder never places itself: they come with another block (door tops, bed
/// heads) or can't be placed by hand (fluids, fire, portals).
pub fn auto_block(target: BlockState) -> bool {
    !is_air(target) && item_for(target).is_none()
}

pub fn item_for(target: BlockState) -> Option<ItemKind> {
    let name = format!("minecraft:{}", block_id(target));
    let items = items_for_block(&name, |k| target.get_property(k).map(String::from));
    // Potted plants need two items; the builder places the pot and leaves the plant to the player.
    items.first().and_then(|(item, _)| ItemKind::from_str(item).ok())
}

/// The block a scaffolding item places.
pub fn scaffold_state(item: ItemKind) -> BlockState {
    BlockState::from(BlockKind::from_str(item.to_str()).unwrap_or(BlockKind::Dirt))
}

/// Whether a block is of a kind the builder uses for scaffolding (anything else at a recorded
/// scaffold spot was put there since, and is left alone).
pub fn is_scaffold(s: BlockState) -> bool {
    THROWAWAY.iter().any(|k| scaffold_state(*k).as_block_kind() == s.as_block_kind())
}

/// Things a placed block simply replaces: no need to dig them first.
pub fn replaceable(s: BlockState) -> bool {
    is_air(s)
        || matches!(
            s.as_block_kind(),
            BlockKind::Water | BlockKind::Lava | BlockKind::ShortGrass | BlockKind::TallGrass | BlockKind::Fern
                | BlockKind::LargeFern | BlockKind::DeadBush | BlockKind::Snow | BlockKind::Vine | BlockKind::Seagrass
                | BlockKind::TallSeagrass | BlockKind::Fire | BlockKind::SoulFire | BlockKind::StructureVoid
        )
}

/// Whether a bot can dig this block out: not air or fluid, not unbreakable.
pub fn clearable(s: BlockState) -> bool {
    if is_air(s) || matches!(s.as_block_kind(), BlockKind::Water | BlockKind::Lava | BlockKind::BubbleColumn) {
        return false;
    }
    s.behavior().destroy_time >= 0.
}

/// Scaffold positions from the first solid block under `pos` up to just below it, if the
/// ground is within 32 blocks and the column doesn't cross blocks the plan wants.
pub fn scaffold_column(world: &World, pos: BlockPos, planned: &HashSet<BlockPos>) -> Option<Vec<BlockPos>> {
    let mut column = Vec::new();
    for depth in 1..=32 {
        let p = pos.down(depth);
        let state = world.get_block_state(p)?;
        if !state.is_collision_shape_empty() {
            column.reverse();
            return (!column.is_empty()).then_some(column);
        }
        if planned.contains(&p) {
            // A planned block below: it'll be placed first, and then supports this one.
            return None;
        }
        column.push(p);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;

    #[test]
    fn items_for_planned_blocks() {
        assert_eq!(item_for(state("oak_planks", &[])), Some(ItemKind::OakPlanks));
        assert_eq!(item_for(state("wall_torch", &[("facing", "east")])), Some(ItemKind::Torch));
        assert!(auto_block(state("oak_door", &[("half", "upper")])));
        assert!(auto_block(state("water", &[])));
        assert!(!auto_block(state("air", &[])));
    }

    #[test]
    fn what_needs_digging() {
        assert!(clearable(state("stone", &[])));
        assert!(!clearable(state("bedrock", &[])));
        assert!(!clearable(state("water", &[])));
        assert!(replaceable(state("short_grass", &[])));
        assert!(!replaceable(state("dirt", &[])));
    }

    #[test]
    fn scaffolding_kinds() {
        assert_eq!(scaffold_state(ItemKind::Cobblestone).as_block_kind(), BlockKind::Cobblestone);
        assert!(is_scaffold(state("dirt", &[])));
        assert!(is_scaffold(state("cobbled_deepslate", &[])));
        assert!(!is_scaffold(state("oak_planks", &[])));
    }
}
