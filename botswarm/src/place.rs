//! Placing a block in the exact state a schematic asks for: facing, axis, top or bottom
//! half, wall or floor, sign rotation...
//!
//! Vanilla decides those from how the player places the block: which face they click,
//! where on it, and which way they look. Each kind of block has its own rule (stairs face the
//! way you look, furnaces face you, torches face away from the wall...). A short table covers
//! the common cases. For anything it gets wrong, the bot notices the wrong result, breaks the
//! block and tries the next rule. What works is remembered in placement_rules.txt, so each
//! kind is learned once.

use std::{collections::HashMap, fs};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    core::direction::Direction,
    interact::BlockStatePredictionHandler,
    physics::collision::BlockWithShape,
    prelude::*,
    protocol::packets::game::{
        ServerboundUseItemOn, s_interact::InteractionHand, s_use_item_on::BlockHit,
    },
    world::World,
};

const RULES_FILE: &str = "placement_rules.txt";
/// Reach for placing, a little under vanilla's 4.5 so packets are never rejected.
pub const REACH: f64 = 4.3;

/// How a block's `facing` comes out, relative to the player.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FacingRule {
    /// Faces away from where the player looks from (furnaces, chests, pistons).
    Opposite,
    /// Faces the way the player looks (stairs, doors, observers).
    Look,
    /// Faces out of the clicked face (torches, ladders, wall signs, end rods).
    Clicked,
    /// Faces into the clicked face (hoppers).
    IntoClicked,
    /// The look direction turned clockwise (anvils).
    Clockwise,
    CounterClockwise,
}

const FACING_RULES: [FacingRule; 6] = [
    FacingRule::Opposite,
    FacingRule::Look,
    FacingRule::Clicked,
    FacingRule::IntoClicked,
    FacingRule::Clockwise,
    FacingRule::CounterClockwise,
];

/// Yaw added to rotation × 22.5° for 16-way blocks: signs and banners face the player, heads
/// face away.
const ROTATION_OFFSETS: [f32; 2] = [180., 0.];

/// Learned rule index per block id.
#[derive(Default)]
pub struct Rules {
    learned: HashMap<String, usize>,
}

impl Rules {
    pub fn load() -> Self {
        let learned = fs::read_to_string(RULES_FILE)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (id, n) = l.split_once(' ')?;
                Some((id.to_string(), n.trim().parse().ok()?))
            })
            .collect();
        Rules { learned }
    }

    fn get(&self, state: BlockState) -> usize {
        let id = block_id(state);
        self.learned.get(id).copied().unwrap_or_else(|| prior_rule(id, state))
    }

    /// The last rule gave the wrong result: try the next one from now on.
    fn advance(&mut self, state: BlockState) {
        let count = rule_count(state).max(1);
        let next = (self.get(state) + 1) % count;
        self.learned.insert(block_id(state).to_string(), next);
        let text: String = self.learned.iter().map(|(id, n)| format!("{id} {n}\n")).collect();
        let _ = fs::write(RULES_FILE, text);
    }
}

/// The block's id without the namespace, like "oak_stairs".
pub fn block_id(state: BlockState) -> &'static str {
    let id = state.as_block_kind().to_str();
    id.strip_prefix("minecraft:").unwrap_or(id)
}

fn rule_count(state: BlockState) -> usize {
    if state.get_property("rotation").is_some() {
        ROTATION_OFFSETS.len()
    } else if state.get_property("facing").is_some() {
        FACING_RULES.len()
    } else {
        1
    }
}

/// The best first guess, from what vanilla does for common blocks.
fn prior_rule(id: &str, state: BlockState) -> usize {
    if state.get_property("rotation").is_some() {
        return if id.ends_with("_head") || id.ends_with("_skull") { 1 } else { 0 };
    }
    let rule = if id.ends_with("_stairs") || id.ends_with("_door") || id.ends_with("_fence_gate") || id.ends_with("_bed")
        || id == "observer"
    {
        FacingRule::Look
    } else if id.contains("wall_") || id.ends_with("_trapdoor") || id == "ladder" || id.ends_with("end_rod")
        || id.ends_with("lightning_rod") || id.contains("amethyst_bud") || id == "amethyst_cluster" || id == "tripwire_hook"
        || id.ends_with("_button") || id == "lever"
    {
        FacingRule::Clicked
    } else if id == "hopper" {
        FacingRule::IntoClicked
    } else if id.ends_with("anvil") {
        FacingRule::Clockwise
    } else {
        FacingRule::Opposite
    };
    FACING_RULES.iter().position(|r| *r == rule).unwrap_or(0)
}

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

/// Same kind, right placement, but a toggle (open, repeater delay, comparator mode) differs.
pub fn needs_toggle(current: BlockState, target: BlockState) -> bool {
    current.as_block_kind() == target.as_block_kind()
        && PLACED_PROPS.iter().all(|p| !relevant(target, p) || current.get_property(p) == target.get_property(p))
        && TOGGLE_PROPS.iter().any(|p| relevant(target, p) && current.get_property(p) != target.get_property(p))
}

/// A bottom/top slab where the plan wants a double slab: place a second slab onto it.
fn completes_double_slab(current: BlockState, target: BlockState) -> bool {
    current.as_block_kind() == target.as_block_kind()
        && target.get_property("type") == Some("double")
        && current.get_property("type").is_some_and(|t| t != "double")
}

/// Exactly how to click: which block, which face of it, where, looking which way.
#[derive(Clone, Copy, Debug)]
pub struct Click {
    pub block: BlockPos,
    pub face: Direction,
    pub hit: Vec3,
    pub yaw: f32,
    pub pitch: f32,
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

fn opposite(d: Direction) -> Direction {
    match d {
        Direction::Down => Direction::Up,
        Direction::Up => Direction::Down,
        Direction::North => Direction::South,
        Direction::South => Direction::North,
        Direction::West => Direction::East,
        Direction::East => Direction::West,
    }
}

fn clockwise(d: Direction) -> Direction {
    match d {
        Direction::North => Direction::East,
        Direction::East => Direction::South,
        Direction::South => Direction::West,
        Direction::West => Direction::North,
        v => v,
    }
}

fn parse_dir(s: &str) -> Option<Direction> {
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
fn yaw_of(d: Direction) -> f32 {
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

/// Work out the click that places `target` at `pos`, if there's something to click on.
/// `eye` picks the nearest of equally good faces and the natural yaw.
pub fn plan(world: &World, pos: BlockPos, target: BlockState, current: BlockState, rule: usize, eye: Vec3) -> Option<Click> {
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
        return Some(Click { block: pos, face, hit, yaw: natural_yaw, pitch: 0. });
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
    } else if let Some(f) = facing {
        let vertical = matches!(f, Direction::Up | Direction::Down);
        match FACING_RULES[rule % FACING_RULES.len()] {
            FacingRule::Clicked => faces = vec![(f, 0.5)],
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
    for (face, height) in faces {
        let (nx, ny, nz) = normal(face);
        let block = BlockPos::new(pos.x - nx, pos.y - ny, pos.z - nz);
        if !is_support(world, block) {
            continue;
        }
        let hit = if matches!(face, Direction::Up | Direction::Down) {
            Vec3::new(block.x as f64 + 0.5, block.y as f64 + 0.5 + ny as f64 * 0.5, block.z as f64 + 0.5)
        } else {
            Vec3::new(block.x as f64 + 0.5 + nx as f64 * 0.5, pos.y as f64 + height, block.z as f64 + 0.5 + nz as f64 * 0.5)
        };
        let distance = hit.distance_to(eye);
        if best.as_ref().is_none_or(|(d, _)| distance < *d) {
            best = Some((distance, Click { block, face, hit, yaw, pitch }));
        }
    }
    best.map(|(_, c)| c)
}

/// Whether some face of `pos` could be clicked at all (ignoring orientation).
pub fn has_support(world: &World, pos: BlockPos) -> bool {
    [(0, -1, 0), (0, 1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)]
        .iter()
        .any(|(x, y, z)| is_support(world, BlockPos::new(pos.x + x, pos.y + y, pos.z + z)))
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Placed,
    /// Placed, but in the wrong state; the rule for this kind has been advanced.
    Wrong,
    /// Nothing to click against with the needed orientation.
    NoSupport,
    TooFar,
    /// The bot (or someone) is standing where the block goes.
    InTheWay,
    /// The server didn't place it (protection, lag, wrong item).
    Failed,
}

pub fn eye_pos(bot: &Client) -> Option<Vec3> {
    bot.position().ok().map(|p| p.up(1.62))
}

/// Whether the bot's own hitbox overlaps the block space.
fn bot_inside(bot: &Client, pos: BlockPos) -> bool {
    bot.position().is_ok_and(|p| {
        let overlap = |lo: f64, hi: f64, b: i32| lo < b as f64 + 1. && hi > b as f64;
        overlap(p.x - 0.3, p.x + 0.3, pos.x) && overlap(p.y, p.y + 1.8, pos.y) && overlap(p.z - 0.3, p.z + 0.3, pos.z)
    })
}

/// Right-click: send the look, then the click packet, the way a real client does.
async fn click(bot: &Client, c: Click, sneak: bool) {
    let _ = bot.set_crouching(sneak);
    let _ = bot.set_direction(c.yaw, c.pitch);
    // The rotation and sneak state go out with the next tick's movement packets, and the
    // server uses them when it handles the click.
    bot.wait_ticks(1).await;
    let seq = bot
        .ecs
        .write()
        .get_mut::<BlockStatePredictionHandler>(bot.entity)
        .map(|mut h| h.start_predicting())
        .unwrap_or(0);
    bot.write_packet(ServerboundUseItemOn {
        hand: InteractionHand::MainHand,
        block_hit: BlockHit { block_pos: c.block, direction: c.face, location: c.hit, inside: false, world_border: false },
        seq,
    });
    bot.ecs.write().trigger(azalea::interact::SwingArmEvent { entity: bot.entity });
    bot.wait_ticks(1).await;
    if sneak {
        let _ = bot.set_crouching(false);
    }
}

/// Wait (up to ~half a second) for the server to report the block at `pos` changed.
async fn wait_change(bot: &Client, pos: BlockPos, before: BlockState) -> BlockState {
    for _ in 0..10 {
        bot.wait_ticks(1).await;
        if let Some(now) = bot.world().ok().and_then(|w| w.read().get_block_state(pos))
            && now != before
        {
            return now;
        }
    }
    before
}

/// Place `target` at `pos` with the item already in the hand.
pub async fn place(bot: &Client, pos: BlockPos, target: BlockState, rules: &parking_lot::Mutex<Rules>) -> Outcome {
    let Ok(world) = bot.world() else { return Outcome::Failed };
    let Some(eye) = eye_pos(bot) else { return Outcome::Failed };
    let current = world.read().get_block_state(pos).unwrap_or_default();
    let rule = rules.lock().get(target);
    let Some(c) = plan(&world.read(), pos, target, current, rule, eye) else { return Outcome::NoSupport };
    if c.hit.distance_to(eye) > REACH {
        return Outcome::TooFar;
    }
    if !target.is_collision_shape_empty() && bot_inside(bot, pos) {
        return Outcome::InTheWay;
    }
    click(bot, c, true).await;
    let now = wait_change(bot, pos, current).await;
    if matches(now, target) {
        Outcome::Placed
    } else if now.as_block_kind() == target.as_block_kind() && !completes_double_slab(now, target) && !needs_toggle(now, target) {
        rules.lock().advance(target);
        Outcome::Wrong
    } else if now != current {
        // A slab waiting for its second half, or a trapdoor that only needs opening.
        Outcome::Placed
    } else {
        Outcome::Failed
    }
}

/// Right-click a placed block once to cycle a toggle (open a trapdoor, set repeater delay).
pub async fn toggle(bot: &Client, pos: BlockPos) -> bool {
    let Some(eye) = eye_pos(bot) else { return false };
    if pos.center().distance_to(eye) > REACH {
        return false;
    }
    let Ok(world) = bot.world() else { return false };
    let before = world.read().get_block_state(pos).unwrap_or_default();
    let (dx, dz) = (pos.x as f64 + 0.5 - eye.x, pos.z as f64 + 0.5 - eye.z);
    let yaw = (-dx.atan2(dz).to_degrees()) as f32;
    let hit = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    // Empty-handed is safest: holding a block would place it if the click didn't toggle.
    click(bot, Click { block: pos, face: Direction::Up, hit, yaw, pitch: 30. }, false).await;
    wait_change(bot, pos, before).await != before
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::schematic::{Transform, block_state};

    fn state(name: &str, props: &[(&str, &str)]) -> BlockState {
        let props: Vec<(String, String)> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        block_state(name, &props, Transform::default()).unwrap()
    }

    #[test]
    fn comparison_ignores_connections_but_not_facing() {
        let a = state("oak_stairs", &[("facing", "north"), ("shape", "straight")]);
        let b = state("oak_stairs", &[("facing", "north"), ("shape", "outer_left")]);
        let c = state("oak_stairs", &[("facing", "east")]);
        assert!(matches(a, b));
        assert!(!matches(a, c));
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

    #[test]
    fn prior_rules_match_vanilla_for_common_blocks() {
        let rule = |name: &str| FACING_RULES[prior_rule(name, state(name, &[("facing", "north")]))];
        assert_eq!(rule("oak_stairs"), FacingRule::Look);
        assert_eq!(rule("furnace"), FacingRule::Opposite);
        assert_eq!(rule("wall_torch"), FacingRule::Clicked);
        assert_eq!(rule("hopper"), FacingRule::IntoClicked);
        assert_eq!(rule("anvil"), FacingRule::Clockwise);
        let _ = azalea::registry::builtin::BlockKind::from_str("stone").unwrap();
    }

    #[test]
    fn yaw_points_the_right_way() {
        assert_eq!(yaw_of(Direction::South), 0.);
        assert_eq!(yaw_of(Direction::North), 180.);
        // Facing rule "Look" toward east means a yaw of -90.
        assert_eq!(yaw_of(clockwise(Direction::North)), -90.);
    }
}
