//! Working out the click that places a block in the wanted state: which face of which block,
//! where on it, and which way to look.

use azalea::{BlockPos, Vec3, block::BlockState, core::direction::Direction, physics::collision::BlockWithShape, world::World};

use super::{
    compare::completes_double_slab,
    rules::{FACING_RULES, FacingRule, ROTATION_OFFSETS, block_id},
};

/// Exactly how to click: which block, which face of it, where, looking which way.
#[derive(Clone, Copy, Debug)]
pub struct Click {
    pub block: BlockPos,
    pub face: Direction,
    pub hit: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    /// Clicking the empty target space itself (no block to place against).
    pub airplace: bool,
}

fn normal(d: Direction) -> (i32, i32, i32) {
    match d {
        Direction::Down => (0, -1, 0),
        Direction::Up => (0, 1, 0),
        Direction::North => (0, 0, -1),
        Direction::South => (0, 0, 1),
        Direction::West => (-1, 0, 0),
        Direction::East => (1, 0, 0),
    }
}

pub fn opposite(d: Direction) -> Direction {
    match d {
        Direction::Down => Direction::Up,
        Direction::Up => Direction::Down,
        Direction::North => Direction::South,
        Direction::South => Direction::North,
        Direction::West => Direction::East,
        Direction::East => Direction::West,
    }
}

pub fn clockwise(d: Direction) -> Direction {
    match d {
        Direction::North => Direction::East,
        Direction::East => Direction::South,
        Direction::South => Direction::West,
        Direction::West => Direction::North,
        v => v,
    }
}

pub fn counter_clockwise(d: Direction) -> Direction {
    clockwise(clockwise(clockwise(d)))
}

/// The neighbouring position in direction `d`.
pub fn offset(pos: BlockPos, d: Direction) -> BlockPos {
    let (x, y, z) = normal(d);
    BlockPos::new(pos.x + x, pos.y + y, pos.z + z)
}

pub fn parse_dir(s: &str) -> Option<Direction> {
    Some(match s {
        "down" => Direction::Down,
        "up" => Direction::Up,
        "north" => Direction::North,
        "south" => Direction::South,
        "west" => Direction::West,
        "east" => Direction::East,
        _ => return None,
    })
}

/// Yaw that looks toward a horizontal direction (Minecraft: 0 = south, 90 = west).
pub fn yaw_of(d: Direction) -> f32 {
    match d {
        Direction::South => 0.,
        Direction::West => 90.,
        Direction::North => 180.,
        _ => -90.,
    }
}

const SIDES: [Direction; 4] = [Direction::North, Direction::East, Direction::South, Direction::West];

/// Something a block can be placed against.
fn is_support(world: &World, pos: BlockPos) -> bool {
    world.get_block_state(pos).is_some_and(|s| !s.is_collision_shape_empty())
}

/// Where on the face of the block at `pos - normal(face)` to click, for a side face at
/// `height` (fraction of the block) or the middle of a top/bottom face.
pub(super) fn hit_point(pos: BlockPos, face: Direction, height: f64) -> Vec3 {
    let (nx, ny, nz) = normal(face);
    let block = BlockPos::new(pos.x - nx, pos.y - ny, pos.z - nz);
    if matches!(face, Direction::Up | Direction::Down) {
        Vec3::new(block.x as f64 + 0.5, block.y as f64 + 0.5 + ny as f64 * 0.5, block.z as f64 + 0.5)
    } else {
        Vec3::new(block.x as f64 + 0.5 + nx as f64 * 0.5, pos.y as f64 + height, block.z as f64 + 0.5 + nz as f64 * 0.5)
    }
}

/// Where the other chest of a double chest goes: clockwise from its facing for a left chest,
/// counter-clockwise for a right one.
pub fn chest_partner(pos: BlockPos, target: BlockState) -> Option<BlockPos> {
    let facing = target.get_property("facing").and_then(parse_dir)?;
    let side = match target.get_property("type")? {
        "left" => clockwise(facing),
        "right" => counter_clockwise(facing),
        _ => return None,
    };
    Some(offset(pos, side))
}

/// The second chest of a double chest, with the first already in place: click the side of the
/// first one. The placer always sneaks, and a sneaking click on a lone chest's side joins the
/// new chest to it (with its facing); otherwise sneaking keeps chests apart.
fn join_chest(world: &World, pos: BlockPos, target: BlockState, yaw: f32) -> Option<Click> {
    let side = chest_partner(pos, target)?;
    let partner = world.get_block_state(side)?;
    if partner.as_block_kind() != target.as_block_kind()
        || partner.get_property("facing") != target.get_property("facing")
        || partner.get_property("type") != Some("single")
    {
        return None;
    }
    let face = [Direction::North, Direction::East, Direction::South, Direction::West].into_iter().find(|&d| offset(side, d) == pos)?;
    Some(Click { block: side, face, hit: hit_point(pos, face, 0.5), yaw, pitch: 0., airplace: false })
}

/// Where on the floor to click for a door's hinge: vanilla puts it on the right when the click
/// is right of the middle, seen along the door's facing (unless neighbours decide).
fn door_hinge_hit(hit: Vec3, target: BlockState) -> Vec3 {
    let Some(facing) = target.get_property("facing").and_then(parse_dir) else { return hit };
    let (x, _, z) = normal(clockwise(facing));
    let shift = if target.get_property("hinge") == Some("right") { 0.25 } else { -0.25 };
    Vec3::new(hit.x + x as f64 * shift, hit.y, hit.z + z as f64 * shift)
}

/// Work out the click that places `target` at `pos`. With `airplace`, a block with nothing to
/// place against is placed by clicking its own (empty) space, which vanilla accepts: the click
/// replaces the air, and the face and hit point still decide the orientation.
/// `eye` picks the nearest of equally good faces and the natural yaw.
pub fn plan(world: &World, pos: BlockPos, target: BlockState, current: BlockState, rule: usize, eye: Vec3, airplace: bool) -> Option<Click> {
    let prop = |k: &str| target.get_property(k);
    let natural_yaw = {
        let (dx, dz) = (pos.x as f64 + 0.5 - eye.x, pos.z as f64 + 0.5 - eye.z);
        (-dx.atan2(dz).to_degrees()) as f32
    };

    // A second slab onto the first one: click the slab itself.
    if completes_double_slab(current, target) {
        let face = if current.get_property("type") == Some("top") { Direction::Down } else { Direction::Up };
        // Both a bottom slab's top and a top slab's underside are at mid-height.
        let hit = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        return Some(Click { block: pos, face, hit, yaw: natural_yaw, pitch: 0., airplace: false });
    }
    if let Some(click) = join_chest(world, pos, target, natural_yaw) {
        return Some(click);
    }

    // Candidate faces to click (the face is the side of the neighbour that touches `pos`),
    // with where on the face to hit (fraction of the height, for side faces).
    let mut faces: Vec<(Direction, f64)> = Vec::new();
    let mut yaw = natural_yaw;
    let mut pitch = 0.;
    let all = [Direction::Up, Direction::North, Direction::East, Direction::South, Direction::West, Direction::Down];

    let half_top = match (prop("half"), prop("type")) {
        (Some("top"), _) | (_, Some("top")) => Some(true),
        (Some("bottom"), _) | (_, Some("bottom") | Some("double")) => Some(false),
        _ => None,
    };
    let facing = prop("facing").and_then(parse_dir);

    if let Some(axis) = prop("axis") {
        faces = match axis {
            "y" => vec![(Direction::Up, 0.5), (Direction::Down, 0.5)],
            "x" => vec![(Direction::East, 0.5), (Direction::West, 0.5)],
            _ => vec![(Direction::South, 0.5), (Direction::North, 0.5)],
        };
    } else if let Some(face) = prop("face") {
        // Buttons, levers, grindstones: floor, wall or ceiling, then a horizontal facing.
        let f = facing.unwrap_or(Direction::North);
        match face {
            "floor" => {
                faces = vec![(Direction::Up, 0.5)];
                pitch = 90.;
                yaw = yaw_of(f);
            }
            "ceiling" => {
                faces = vec![(Direction::Down, 0.5)];
                pitch = -90.;
                yaw = yaw_of(f);
            }
            _ => {
                faces = vec![(f, 0.5)];
                yaw = yaw_of(opposite(f));
            }
        }
    } else if let Some(rotation) = prop("rotation").and_then(|r| r.parse::<f32>().ok()) {
        faces = vec![(Direction::Up, 0.5)];
        yaw = rotation * 22.5 + ROTATION_OFFSETS[rule % ROTATION_OFFSETS.len()];
    } else if let Some(hanging) = prop("hanging") {
        faces = vec![if hanging == "true" { (Direction::Down, 0.5) } else { (Direction::Up, 0.5) }];
    } else if let Some(dir) = prop("vertical_direction") {
        // Pointed dripstone: tip up stands on the block below (placed looking down), tip down
        // hangs from the block above.
        let up = dir == "up";
        faces = vec![if up { (Direction::Up, 0.5) } else { (Direction::Down, 0.5) }];
        pitch = if up { 90. } else { -90. };
    } else if let Some(f) = facing {
        let vertical = matches!(f, Direction::Up | Direction::Down);
        match FACING_RULES[rule % FACING_RULES.len()] {
            FacingRule::Clicked => faces = vec![(f, 0.5)],
            // A hopper clicked on the top or the underside of a block points down either way.
            FacingRule::IntoClicked if f == Direction::Down => faces = vec![(Direction::Up, 0.5), (Direction::Down, 0.5)],
            FacingRule::IntoClicked => faces = vec![(opposite(f), 0.5)],
            rule => {
                let look = match rule {
                    FacingRule::Opposite => opposite(f),
                    FacingRule::Clockwise => clockwise(clockwise(clockwise(f))),
                    FacingRule::CounterClockwise => clockwise(f),
                    _ => f,
                };
                if vertical {
                    pitch = if look == Direction::Down { 90. } else { -90. };
                } else {
                    yaw = yaw_of(look);
                }
            }
        }
    }
    if faces.is_empty() {
        // Anything works; prefer the top of the block below, then the sides.
        faces = all.iter().map(|&d| (d, 0.5)).collect();
    }
    let door = block_id(target).ends_with("_door");
    if door {
        // Doors stand on the block below, and the spot on it sets the hinge.
        faces = vec![(Direction::Up, 0.5)];
    }
    // Top/bottom halves (stairs, slabs, trapdoors clicked on a side): click the matching
    // vertical face, or a side face high or low.
    if let Some(top) = half_top {
        let vertical = if top { Direction::Down } else { Direction::Up };
        let height = if top { 0.85 } else { 0.15 };
        let restricted = faces.len() < all.len();
        let mut fixed: Vec<(Direction, f64)> = Vec::new();
        for (d, _) in &faces {
            if *d == vertical {
                fixed.push((*d, 0.5));
            } else if SIDES.contains(d) {
                fixed.push((*d, height));
            }
        }
        if !restricted {
            fixed.sort_by_key(|(d, _)| *d != vertical);
        }
        faces = fixed;
    }

    let mut best: Option<(f64, Click)> = None;
    for &(face, height) in &faces {
        let (nx, ny, nz) = normal(face);
        let block = BlockPos::new(pos.x - nx, pos.y - ny, pos.z - nz);
        if !is_support(world, block) {
            continue;
        }
        let hit = if door { door_hinge_hit(hit_point(pos, face, height), target) } else { hit_point(pos, face, height) };
        let distance = hit.distance_to(eye);
        if best.as_ref().is_none_or(|(d, _)| distance < *d) {
            best = Some((distance, Click { block, face, hit, yaw, pitch, airplace: false }));
        }
    }
    if best.is_none() && airplace {
        // Nothing to click against: click the target space itself with the preferred face.
        let &(face, height) = faces.first()?;
        return Some(Click { block: pos, face, hit: hit_point(pos, face, height), yaw, pitch, airplace: true });
    }
    best.map(|(_, c)| c)
}

/// Whether some face of `pos` could be clicked at all (ignoring orientation).
pub fn has_support(world: &World, pos: BlockPos) -> bool {
    [(0, -1, 0), (0, 1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)]
        .iter()
        .any(|(x, y, z)| is_support(world, BlockPos::new(pos.x + x, pos.y + y, pos.z + z)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaw_points_the_right_way() {
        assert_eq!(yaw_of(Direction::South), 0.);
        assert_eq!(yaw_of(Direction::North), 180.);
        // Facing rule "Look" toward east means a yaw of -90.
        assert_eq!(yaw_of(clockwise(Direction::North)), -90.);
    }

    #[test]
    fn airplace_hit_stays_inside_the_target_block() {
        // The server rejects hit points more than a block from the clicked block's center.
        let pos = BlockPos::new(10, 70, -3);
        for face in [Direction::Up, Direction::Down, Direction::North, Direction::East] {
            for h in [0.15, 0.5, 0.85] {
                let hit = hit_point(pos, face, h);
                let c = pos.center();
                assert!((hit.x - c.x).abs() <= 1.0 && (hit.y - c.y).abs() <= 1.0 && (hit.z - c.z).abs() <= 1.0, "{face:?} {h}");
            }
        }
        // Clicking "the top of the block below" lands on the target's floor: a bottom half.
        assert_eq!(hit_point(pos, Direction::Up, 0.5).y, 70.);
        assert_eq!(hit_point(pos, Direction::Down, 0.5).y, 71.);
    }

    #[test]
    fn double_chest_partners_face_each_other() {
        use crate::place::tests::state;
        let pos = BlockPos::new(0, 64, 0);
        let left = state("chest", &[("facing", "north"), ("type", "left")]);
        let right = state("chest", &[("facing", "north"), ("type", "right")]);
        // Facing north, the left half's partner is east of it and the right half's west.
        assert_eq!(chest_partner(pos, left), Some(BlockPos::new(1, 64, 0)));
        assert_eq!(chest_partner(BlockPos::new(1, 64, 0), right), Some(pos));
        assert_eq!(chest_partner(pos, state("chest", &[("facing", "north"), ("type", "single")])), None);
    }

    #[test]
    fn door_hinge_follows_the_click_spot() {
        use crate::place::tests::state;
        let door = |facing, hinge| state("oak_door", &[("half", "lower"), ("facing", facing), ("hinge", hinge)]);
        let mid = Vec3::new(0.5, 64., 0.5);
        // Vanilla: facing north, a click east of the middle (x > 0.5) gives a right hinge.
        assert!(door_hinge_hit(mid, door("north", "right")).x > 0.5);
        assert!(door_hinge_hit(mid, door("north", "left")).x < 0.5);
        assert!(door_hinge_hit(mid, door("south", "right")).x < 0.5);
        assert!(door_hinge_hit(mid, door("east", "right")).z > 0.5);
        assert!(door_hinge_hit(mid, door("west", "right")).z < 0.5);
        assert_eq!(door_hinge_hit(mid, door("west", "right")).y, 64.);
    }
}
