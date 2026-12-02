//! Deciding whether a block in the world is "right": only the properties that placement
//! decides are compared (and with `build_ignore_direction`, not even the orientation).

use azalea::block::BlockState;

use super::rules::block_id;
use crate::config;

/// Properties whose value comes from how the block is placed. Everything else follows from
/// the surroundings or from use, so it's not compared: connections (fences, walls, panes,
/// redstone wire), stair and rail shape, power, waterlogging, a door's hinge (its neighbours
/// can override it), chest type (two chests join when the second is placed against the first),
/// note block pitch and instrument, piston extension, dripstone thickness.
const PLACED_PROPS: [&str; 8] = ["facing", "axis", "half", "face", "rotation", "hanging", "type", "vertical_direction"];
/// Properties a right-click cycles after placing.
const TOGGLE_PROPS: [&str; 5] = ["open", "delay", "mode", "powered", "inverted"];

/// Whether `current` is close enough to `target` that the builder leaves it alone.
pub fn matches(current: BlockState, target: BlockState) -> bool {
    matches_as(current, target, ignore_direction())
}

/// [`matches`], with orientation compared or not.
fn matches_as(current: BlockState, target: BlockState, ignore_direction: bool) -> bool {
    if current.as_block_kind() != target.as_block_kind() {
        return false;
    }
    PLACED_PROPS.iter().chain(TOGGLE_PROPS.iter()).all(|p| !relevant(target, p, ignore_direction) || current.get_property(p) == target.get_property(p))
}

fn ignore_direction() -> bool {
    config::get().build.build_ignore_direction
}

/// Which way a block points, as Baritone's buildIgnoreDirection sees it: facing, axis,
/// rotation, a stair's or trapdoor's half, and whether a trapdoor is open.
fn orientation(target: BlockState, prop: &str) -> bool {
    match prop {
        "facing" | "axis" | "rotation" => true,
        "half" => target.get_property("half").is_some_and(|h| h == "top" || h == "bottom"),
        "open" => block_id(target).ends_with("_trapdoor"),
        _ => false,
    }
}

/// The half of a two-block structure that comes with the other one: a door's or tall plant's
/// upper half, a bed's head. It's right as soon as it's there; its looks follow the first half.
pub fn second_half(target: BlockState) -> bool {
    target.get_property("half") == Some("upper") || target.get_property("part") == Some("head")
}

fn relevant(target: BlockState, prop: &str, ignore_direction: bool) -> bool {
    if second_half(target) || (ignore_direction && orientation(target, prop)) {
        return false;
    }
    let id = block_id(target);
    let relevant = match prop {
        // Chests also have a "type" (single/left/right), which depends on their neighbours.
        "type" => id.ends_with("_slab"),
        // Iron doors and trapdoors only open with redstone.
        "open" => !id.starts_with("iron_"),
        // Structure blocks have a "mode" too; only comparators get it cycled.
        "mode" => id == "comparator",
        // Only a lever stays the way it was flipped; everything else is powered by its circuit.
        "powered" => id == "lever",
        "inverted" => id == "daylight_detector",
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
    let loose = ignore_direction();
    PLACED_PROPS.iter().chain(TOGGLE_PROPS.iter()).copied().find(|p| relevant(target, p, loose) && current.get_property(p) != target.get_property(p))
}

/// Same kind, right placement, but a toggle (open, repeater delay, comparator mode, lever)
/// differs.
pub fn needs_toggle(current: BlockState, target: BlockState) -> bool {
    let loose = ignore_direction();
    current.as_block_kind() == target.as_block_kind()
        && PLACED_PROPS.iter().all(|p| !relevant(target, p, loose) || current.get_property(p) == target.get_property(p))
        && TOGGLE_PROPS.iter().any(|p| relevant(target, p, loose) && current.get_property(p) != target.get_property(p))
}

/// A bottom/top slab where the plan wants a double slab: place a second slab onto it.
pub fn completes_double_slab(current: BlockState, target: BlockState) -> bool {
    current.as_block_kind() == target.as_block_kind()
        && target.get_property("type") == Some("double")
        && current.get_property("type").is_some_and(|t| t != "double")
}

/// The right block, but the plan wants it waterlogged and it isn't (a water bucket fixes it).
pub fn needs_water(current: BlockState, target: BlockState) -> bool {
    target.get_property("waterlogged") == Some("true") && current.get_property("waterlogged") == Some("false") && matches(current, target)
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
    fn ignoring_direction_accepts_wrong_facing_but_not_wrong_blocks() {
        let north = state("oak_stairs", &[("facing", "north"), ("half", "bottom")]);
        let east_top = state("oak_stairs", &[("facing", "east"), ("half", "top")]);
        assert!(!matches_as(north, east_top, false));
        assert!(matches_as(north, east_top, true));
        let x = state("oak_log", &[("axis", "x")]);
        assert!(matches_as(x, state("oak_log", &[("axis", "y")]), true));
        assert!(!matches_as(x, state("birch_log", &[("axis", "x")]), true));
        let bottom = state("stone_slab", &[("type", "bottom")]);
        assert!(!matches_as(bottom, state("stone_slab", &[("type", "top")]), true), "slab halves aren't a direction");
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

    #[test]
    fn neighbour_derived_properties_are_ignored() {
        let wall = state("cobblestone_wall", &[("up", "true"), ("north", "tall"), ("east", "none")]);
        assert!(matches(wall, state("cobblestone_wall", &[("up", "false"), ("north", "low"), ("east", "low")])));
        let pane = state("glass_pane", &[("north", "true"), ("west", "false")]);
        assert!(matches(pane, state("glass_pane", &[("north", "false"), ("west", "true")])));
        let wire = state("redstone_wire", &[("power", "0"), ("north", "none")]);
        assert!(matches(wire, state("redstone_wire", &[("power", "15"), ("north", "side"), ("east", "up")])));
        let note = state("note_block", &[("note", "0"), ("instrument", "harp")]);
        assert!(matches(note, state("note_block", &[("note", "12"), ("instrument", "bass")])));
        let rail = state("rail", &[("shape", "north_south")]);
        assert!(matches(rail, state("rail", &[("shape", "south_east")])));
    }

    #[test]
    fn redstone_components() {
        let repeater = |facing, delay| state("repeater", &[("facing", facing), ("delay", delay), ("locked", "false")]);
        assert!(needs_toggle(repeater("north", "1"), repeater("north", "3")));
        assert!(!needs_toggle(repeater("east", "1"), repeater("north", "3")), "a wrong facing needs digging, not clicks");
        let locked = state("repeater", &[("facing", "north"), ("delay", "2"), ("locked", "true"), ("powered", "true")]);
        assert!(matches(repeater("north", "2"), locked), "lock and power come from the circuit");
        let cmp = |mode| state("comparator", &[("facing", "west"), ("mode", mode)]);
        assert!(needs_toggle(cmp("compare"), cmp("subtract")));
        let lever = |on| state("lever", &[("face", "wall"), ("facing", "east"), ("powered", on)]);
        assert!(needs_toggle(lever("false"), lever("true")));
        let button = |on| state("stone_button", &[("face", "floor"), ("facing", "east"), ("powered", on)]);
        assert!(matches(button("false"), button("true")), "a pressed button pops back out");
        let wall_lever = state("lever", &[("face", "floor"), ("facing", "east")]);
        assert_eq!(first_difference(wall_lever, lever("false")), Some("face"));
        let piston = |ext| state("sticky_piston", &[("facing", "up"), ("extended", ext)]);
        assert!(matches(piston("false"), piston("true")));
        assert!(!matches(piston("false"), state("sticky_piston", &[("facing", "down")])));
        let observer = |f, p| state("observer", &[("facing", f), ("powered", p)]);
        assert!(matches(observer("up", "true"), observer("up", "false")));
        assert!(!matches(observer("up", "false"), observer("down", "false")));
        let hopper = |f, en| state("hopper", &[("facing", f), ("enabled", en)]);
        assert!(matches(hopper("down", "false"), hopper("down", "true")));
        assert!(!matches(hopper("down", "true"), hopper("east", "true")));
        let dropper = |f, t| state("dropper", &[("facing", f), ("triggered", t)]);
        assert!(matches(dropper("up", "true"), dropper("up", "false")));
        let detector = |inv| state("daylight_detector", &[("inverted", inv), ("power", "3")]);
        assert!(needs_toggle(detector("false"), detector("true")));
    }

    #[test]
    fn multi_block_structures() {
        // The upper half of a door follows the lower one: there only has to be a door.
        let upper = |f| state("oak_door", &[("half", "upper"), ("facing", f), ("hinge", "left")]);
        assert!(second_half(upper("north")));
        assert!(matches(upper("east"), upper("north")));
        assert!(!matches(state("stone", &[]), upper("north")));
        let lower = |f, hinge| state("oak_door", &[("half", "lower"), ("facing", f), ("hinge", hinge)]);
        assert!(matches(lower("north", "right"), lower("north", "left")), "neighbours can override the hinge");
        assert!(!matches(lower("south", "left"), lower("north", "left")));
        let bed = |part, f| state("red_bed", &[("part", part), ("facing", f), ("occupied", "false")]);
        assert!(matches(bed("head", "west"), bed("head", "north")));
        assert!(!matches(bed("foot", "west"), bed("foot", "north")));
        let flower = |half| state("sunflower", &[("half", half)]);
        assert!(matches(flower("upper"), flower("upper")));
        assert!(!matches(state("air", &[]), flower("upper")));
        // Chests join up by themselves when the second one goes in next to the first.
        let chest = |t| state("chest", &[("facing", "north"), ("type", t)]);
        assert!(matches(chest("single"), chest("left")));
        assert!(!matches(state("chest", &[("facing", "east")]), chest("left")));
        let head = state("piston_head", &[("facing", "up"), ("short", "true")]);
        assert!(matches(head, state("piston_head", &[("facing", "up"), ("short", "false")])));
    }

    #[test]
    fn dripstone_and_water() {
        let drip = |dir, thick| state("pointed_dripstone", &[("vertical_direction", dir), ("thickness", thick)]);
        assert!(matches(drip("down", "tip"), drip("down", "base")));
        assert_eq!(first_difference(drip("up", "tip"), drip("down", "tip")), Some("vertical_direction"));
        let slab = |w| state("stone_slab", &[("type", "bottom"), ("waterlogged", w)]);
        assert!(matches(slab("false"), slab("true")), "no bucket: still counts as right");
        assert!(needs_water(slab("false"), slab("true")));
        assert!(!needs_water(slab("true"), slab("false")));
        assert!(!needs_water(state("stone_slab", &[("type", "top"), ("waterlogged", "false")]), slab("true")));
    }
}
