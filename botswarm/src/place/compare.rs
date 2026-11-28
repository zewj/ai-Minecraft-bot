//! Deciding whether a block in the world is "right": only the properties that placement
//! decides are compared.

use azalea::block::BlockState;

use super::rules::block_id;

/// Properties whose value comes from how the block is placed. Everything else (connections,
/// power, waterlogging, stair shape) follows from the surroundings, so it's not compared.
const PLACED_PROPS: [&str; 7] = ["facing", "axis", "half", "face", "rotation", "hanging", "type"];
/// Properties a right-click cycles after placing.
const TOGGLE_PROPS: [&str; 3] = ["open", "delay", "mode"];

/// Whether `current` is close enough to `target` that the builder leaves it alone.
pub fn matches(current: BlockState, target: BlockState) -> bool {
    if current.as_block_kind() != target.as_block_kind() {
        return false;
    }
    PLACED_PROPS.iter().chain(TOGGLE_PROPS.iter()).all(|p| !relevant(target, p) || current.get_property(p) == target.get_property(p))
}

fn relevant(target: BlockState, prop: &str) -> bool {
    let id = block_id(target);
    let relevant = match prop {
        // Chests also have a "type" (single/left/right), which depends on their neighbours.
        "type" => id.ends_with("_slab"),
        // Iron doors and trapdoors only open with redstone.
        "open" => !id.starts_with("iron_"),
        // Structure blocks have a "mode" too; only comparators get it cycled.
        "mode" => id == "comparator",
        // Doors and tall plants: the builder only places the lower half.
        "half" => !id.ends_with("_door") && target.get_property("half").is_some_and(|h| h == "top" || h == "bottom"),
        _ => true,
    };
    relevant && target.get_property(prop).is_some()
}

/// Which placement-decided property differs, for failure logs.
pub fn first_difference(current: BlockState, target: BlockState) -> Option<&'static str> {
    if current.as_block_kind() != target.as_block_kind() {
        return Some("kind");
    }
    PLACED_PROPS.iter().chain(TOGGLE_PROPS.iter()).copied().find(|p| relevant(target, p) && current.get_property(p) != target.get_property(p))
}

/// Same kind, right placement, but a toggle (open, repeater delay, comparator mode) differs.
pub fn needs_toggle(current: BlockState, target: BlockState) -> bool {
    current.as_block_kind() == target.as_block_kind()
        && PLACED_PROPS.iter().all(|p| !relevant(target, p) || current.get_property(p) == target.get_property(p))
        && TOGGLE_PROPS.iter().any(|p| relevant(target, p) && current.get_property(p) != target.get_property(p))
}

/// A bottom/top slab where the plan wants a double slab: place a second slab onto it.
pub fn completes_double_slab(current: BlockState, target: BlockState) -> bool {
    current.as_block_kind() == target.as_block_kind()
        && target.get_property("type") == Some("double")
        && current.get_property("type").is_some_and(|t| t != "double")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;

    #[test]
    fn comparison_ignores_connections_but_not_facing() {
        let a = state("oak_stairs", &[("facing", "north"), ("shape", "straight")]);
        let b = state("oak_stairs", &[("facing", "north"), ("shape", "outer_left")]);
        let c = state("oak_stairs", &[("facing", "east")]);
        assert!(matches(a, b));
        assert!(!matches(a, c));
        assert_eq!(first_difference(a, c), Some("facing"));
        let fence = state("oak_fence", &[("north", "true")]);
        assert!(matches(fence, state("oak_fence", &[])));
    }

    #[test]
    fn slab_and_trapdoor_details() {
        let bottom = state("stone_slab", &[("type", "bottom")]);
        let double = state("stone_slab", &[("type", "double")]);
        assert!(!matches(bottom, double));
        assert!(completes_double_slab(bottom, double));
        let closed = state("oak_trapdoor", &[("open", "false"), ("facing", "north"), ("half", "bottom")]);
        let open = state("oak_trapdoor", &[("open", "true"), ("facing", "north"), ("half", "bottom")]);
        assert!(needs_toggle(closed, open));
        let iron_closed = state("iron_trapdoor", &[("open", "false")]);
        assert!(matches(iron_closed, state("iron_trapdoor", &[("open", "true")])));
    }
}
