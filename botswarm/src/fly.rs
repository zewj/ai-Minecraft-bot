//! Creative flight.
//!
//! Azalea's physics has no flying travel, so a flying bot's movement is done here: every tick,
//! after physics has run, the bot's position is replaced by a step from where it started the
//! tick toward the next waypoint. The vanilla server only rejects moves that are far too fast
//! (about 10 blocks per tick) or that end inside blocks, so steps of under a block through air
//! are accepted from a player that may fly.
//!
//! Routes come from [`plan_flight`], an A* over the cells the player's 0.6×1.8 box fits in.

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, VecDeque},
    hash::{BuildHasherDefault, Hasher},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Client, Vec3,
    app::{App, Plugin},
    bot::direction_looking_at,
    core::{aabb::Aabb, tick::GameTick},
    ecs::prelude::*,
    entity::{Dead, LocalEntity, LookDirection, Physics, PlayerAbilities, Position, dimensions::EntityDimensions},
    local_player::WorldHolder,
    movement::send_sprinting_if_needed,
    packet::game::SendGamePacketEvent,
    pathfinder::PathfinderClientExt,
    physics::{PhysicsSystems, collision::BlockWithShape},
    prelude::*,
    protocol::packets::game::ServerboundPlayerAbilities,
    registry::builtin::BlockKind,
    world::World,
};

/// Node budget for [`plan_flight`] when [`fly_to`] plans.
pub const DEFAULT_MAX_NODES: usize = 20_000;
/// How many times [`fly_to`] plans again after its first route gets blocked or stuck.
const MAX_REPLANS: u32 = 3;
/// Ticks without moving before [`fly_to`] gives up on the current route.
const STUCK_TICKS: u32 = 10;

/// Half the player's width, and its height.
const HALF_WIDTH: f64 = 0.3;
const HEIGHT: f64 = 1.8;
/// Spacing of the boxes the planner checks along a segment (it checks the hull of each pair).
const PLAN_SAMPLE: f64 = 0.5;
/// Spacing of the boxes checked along each tick's step.
const STEP_SAMPLE: f64 = 0.25;

/// Flying speed in blocks per tick. Insert this resource before adding [`FlightPlugin`] to
/// change it. The server rejects moves of about 10 blocks per tick, so stay well under that.
#[derive(Clone, Copy, Debug, Resource)]
pub struct FlightSpeed {
    pub horizontal: f64,
    pub vertical: f64,
}

impl Default for FlightSpeed {
    fn default() -> Self {
        Self { horizontal: 0.9, vertical: 0.6 }
    }
}

/// Present while a bot is flying. An empty route means hovering in place.
#[derive(Component, Debug, Default)]
pub struct Flight {
    /// Feet positions still to reach, in order.
    route: VecDeque<Vec3>,
    /// The next step would have entered a block (the world changed, or the server moved us).
    blocked: bool,
}

pub struct FlightPlugin;

impl Plugin for FlightPlugin {
    fn build(&self, app: &mut App) {
        add_flight_systems(app);
    }
}

fn add_flight_systems(app: &mut App) {
    app.init_resource::<FlightSpeed>().add_systems(
        GameTick,
        // After physics has moved the bot, so this overrides it, and before anything that
        // reports the movement to the server (sprint state, then the position packet).
        fly.after(PhysicsSystems).before(send_sprinting_if_needed),
    );
}

#[allow(clippy::type_complexity)]
fn fly(
    mut query: Query<
        (
            Entity,
            &mut Flight,
            &mut Physics,
            &mut Position,
            &mut LookDirection,
            &mut PlayerAbilities,
            &EntityDimensions,
            &WorldHolder,
            Has<Dead>,
        ),
        With<LocalEntity>,
    >,
    speed: Res<FlightSpeed>,
    mut commands: Commands,
) {
    for (entity, mut flight, mut physics, mut position, mut look, mut abilities, dimensions, world, dead) in &mut query {
        if dead || !abilities.can_fly {
            // The server took flight away (game mode change) or the bot died; it already knows
            // we aren't flying.
            abilities.flying = false;
            commands.entity(entity).remove::<Flight>();
            continue;
        }
        if !abilities.flying {
            // Starting, or the server reset our abilities (respawn, game mode packet).
            abilities.flying = true;
            commands.trigger(SendGamePacketEvent::new(entity, ServerboundPlayerAbilities { is_flying: true }));
        }

        // Start from where the bot was before physics ran this tick, so gravity and walking
        // don't leak in. A server teleport has already been applied to this.
        let start = physics.old_position;
        let pos = flight.advance(&world.shared.read(), start, &speed);

        **position = pos;
        physics.bounding_box = dimensions.make_bounding_box(pos);
        physics.velocity = Vec3::ZERO;
        physics.fall_distance = 0.;
        physics.set_on_ground(false);
        physics.horizontal_collision = false;
        physics.minor_horizontal_collision = false;
        physics.vertical_collision = false;

        // Face where we're going. Hovering leaves the look direction to whoever is aiming.
        if let Some(&next) = flight.route.front()
            && next.horizontal_distance_squared_to(pos) > 0.01
        {
            look.update(direction_looking_at(pos, next));
        }
    }
}

impl Flight {
    fn new(route: VecDeque<Vec3>) -> Self {
        Self { route, blocked: false }
    }

    /// Move from `pos` along the route for one tick and return the new position. Waypoints
    /// reached are dropped; leftover movement carries on toward the next one.
    fn advance(&mut self, world: &World, mut pos: Vec3, speed: &FlightSpeed) -> Vec3 {
        let horizontal = speed.horizontal.max(0.01);
        let vertical = speed.vertical.max(0.01);
        let mut budget = 1.;
        while let Some(&target) = self.route.front() {
            let delta = target - pos;
            // Fraction of a tick needed to get there, limited by whichever axis is slower.
            let need = (delta.horizontal_distance() / horizontal).max(delta.y.abs() / vertical);
            let reached = need <= budget;
            // Scale the whole step so it stays on the checked segment.
            let next = if reached { target } else { pos + delta * (budget / need) };
            if !boxes_clear_along(world, pos, next) {
                self.blocked = true;
                break;
            }
            pos = next;
            if !reached {
                break;
            }
            budget -= need;
            self.route.pop_front();
        }
        pos
    }
}

/// Whether the server lets this bot fly (creative or spectator, or a plugin allowing it).
pub fn can_fly(bot: &Client) -> bool {
    bot.component::<PlayerAbilities>().is_ok_and(|abilities| abilities.can_fly)
}

/// Whether the bot is flying (moving or hovering) under this module's control.
pub fn is_flying(bot: &Client) -> bool {
    bot.component::<Flight>().is_ok()
}

/// Fly in place: no falling, so a creative builder can place blocks from the air. The look
/// direction is left alone so placement code can aim. Does nothing if the bot can't fly.
///
/// Azalea's pathfinder is stopped, since a flying bot can't walk; call [`land`] before using it.
pub fn hover(bot: &Client) {
    if !can_fly(bot) {
        return;
    }
    // Forced, so a move in progress doesn't keep turning the bot's head.
    bot.force_stop_pathfinding();
    set_route(bot, VecDeque::new());
}

/// Stop flying; the bot falls from where it is.
pub fn land(bot: &Client) {
    let was_flying = {
        let mut ecs = bot.ecs.write();
        let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return };
        entity.remove::<Flight>();
        entity.get_mut::<PlayerAbilities>().is_some_and(|mut abilities| std::mem::replace(&mut abilities.flying, false))
    };
    // Outside the ECS lock: sending a packet takes it again.
    if was_flying {
        bot.write_packet(ServerboundPlayerAbilities { is_flying: false });
    }
}

/// Fly to a cell whose center is within `within` blocks of `to`'s center. Returns true on
/// arrival, and leaves the bot hovering there.
///
/// Plans again (up to 3 times) if the route gets blocked or the bot stops moving. Returns false
/// without flying if the bot can't fly or there's no route; once in the air, giving up, timing
/// out or `keep_going()` turning false leaves the bot hovering where it is.
pub async fn fly_to(bot: &Client, to: BlockPos, within: f64, timeout: Duration, keep_going: &impl Fn() -> bool) -> bool {
    if !can_fly(bot) {
        return false;
    }
    bot.force_stop_pathfinding();
    let deadline = Instant::now() + timeout;
    let mut replans = 0;
    loop {
        if !keep_going() || Instant::now() >= deadline {
            hover(bot);
            return false;
        }
        let (Ok(world), Ok(pos)) = (bot.world(), bot.position()) else { return false };
        let path = {
            let world = world.read();
            if arrived(&world, pos, to, within) {
                hover(bot);
                return true;
            }
            plan_flight(&world, pos, to, within, DEFAULT_MAX_NODES)
        };
        let Some(path) = path else {
            if is_flying(bot) {
                hover(bot);
            }
            return false;
        };
        set_route(bot, path.into_iter().skip(1).collect());

        match follow_route(bot, deadline, keep_going).await {
            Follow::Done => {} // The top of the loop checks that we really arrived.
            Follow::Stuck => {}
            Follow::Cancelled => {
                hover(bot);
                return false;
            }
            Follow::Lost => return false,
        }
        if replans == MAX_REPLANS {
            // Done or stuck without arriving, with no re-plans left.
            let there = bot.world().is_ok_and(|w| bot.position().is_ok_and(|p| arrived(&w.read(), p, to, within)));
            hover(bot);
            return there;
        }
        replans += 1;
    }
}

enum Follow {
    /// The route ran out.
    Done,
    /// Blocked, or not moving.
    Stuck,
    /// `keep_going()` turned false or the deadline passed.
    Cancelled,
    /// Flight ended under us: landed, lost the ability to fly, or died.
    Lost,
}

async fn follow_route(bot: &Client, deadline: Instant, keep_going: &impl Fn() -> bool) -> Follow {
    let mut last = bot.position().unwrap_or_default();
    let mut still = 0;
    loop {
        bot.wait_ticks(1).await;
        if !keep_going() || Instant::now() >= deadline {
            return Follow::Cancelled;
        }
        let Some((done, blocked)) = bot.component::<Flight>().ok().map(|f| (f.route.is_empty(), f.blocked)) else {
            return Follow::Lost;
        };
        if blocked {
            return Follow::Stuck;
        }
        if done {
            return Follow::Done;
        }
        let Ok(pos) = bot.position() else { return Follow::Lost };
        if pos.distance_squared_to(last) < 1e-4 {
            still += 1;
            if still >= STUCK_TICKS {
                return Follow::Stuck;
            }
        } else {
            still = 0;
            last = pos;
        }
    }
}

/// Start flying along `route`, or replace the current route.
fn set_route(bot: &Client, route: VecDeque<Vec3>) {
    let mut ecs = bot.ecs.write();
    let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return };
    entity.insert(Flight::new(route));
}

fn arrived(world: &World, pos: Vec3, to: BlockPos, within: f64) -> bool {
    let mut grid = Grid::new(world);
    let cell = grid.start_cell(pos).unwrap_or(BlockPos::from(pos));
    in_goal(cell, to, within)
}

/// Plan a flight from feet position `from` to any cell whose center is within `within` of
/// `to`'s center. Returns feet positions starting with `from`, where the straight line between
/// each pair is clear for the player's box. Unloaded chunks count as solid.
///
/// Gives up after expanding `max_nodes` cells, or early when no goal cell is reachable from
/// a small flood around the goal (it's sealed in).
pub fn plan_flight(world: &World, from: Vec3, to: BlockPos, within: f64, max_nodes: usize) -> Option<Vec<Vec3>> {
    let mut grid = Grid::new(world);
    let start = grid.start_cell(from)?;
    if in_goal(start, to, within) {
        return Some(vec![from]);
    }
    if grid.goal_enclosed(start, to, within, max_nodes / 4) {
        return None;
    }
    let cells = grid.astar(start, to, within, max_nodes)?;
    let mut points = Vec::with_capacity(cells.len() + 1);
    points.push(from);
    points.extend(cells.into_iter().map(feet_center));
    Some(smooth(world, points))
}

fn feet_center(cell: BlockPos) -> Vec3 {
    Vec3::new(cell.x as f64 + 0.5, cell.y as f64, cell.z as f64 + 0.5)
}

fn in_goal(cell: BlockPos, to: BlockPos, within: f64) -> bool {
    cell.center().distance_squared_to(to.center()) <= within * within
}

/// Octile distance: the cost of the cheapest 26-neighbour path with no obstacles.
fn octile(a: BlockPos, b: BlockPos) -> f32 {
    let mut d = [(a.x - b.x).abs() as f32, (a.y - b.y).abs() as f32, (a.z - b.z).abs() as f32];
    d.sort_unstable_by(|a, b| b.total_cmp(a));
    d[0] + (SQRT2 - 1.) * d[1] + (SQRT3 - SQRT2) * d[2]
}

const SQRT2: f32 = std::f32::consts::SQRT_2;
const SQRT3: f32 = 1.732_050_8;

/// One of the 26 moves to a neighbouring cell.
struct Move {
    offset: BlockPos,
    cost: f32,
    /// Cells that must be open: the target and, for diagonals, every cell the corner could be
    /// cut through (each partial combination of the axes moved along).
    needs: Vec<BlockPos>,
}

fn moves() -> Vec<Move> {
    let mut moves = Vec::with_capacity(26);
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                let axes = (x != 0) as usize + (y != 0) as usize + (z != 0) as usize;
                if axes == 0 {
                    continue;
                }
                let mut needs = Vec::new();
                for mx in [0, x] {
                    for my in [0, y] {
                        for mz in [0, z] {
                            let part = BlockPos::new(mx, my, mz);
                            if part != BlockPos::new(0, 0, 0) && !needs.contains(&part) {
                                needs.push(part);
                            }
                        }
                    }
                }
                let cost = [1., SQRT2, SQRT3][axes - 1];
                moves.push(Move { offset: BlockPos::new(x, y, z), cost, needs });
            }
        }
    }
    moves
}

/// Fast hasher for block positions (FxHash's mixing).
#[derive(Default)]
struct PosHasher(u64);

impl Hasher for PosHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.add(b as u64);
        }
    }
    fn write_i32(&mut self, i: i32) {
        self.add(i as u32 as u64);
    }
}

impl PosHasher {
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

type PosMap<V> = HashMap<BlockPos, V, BuildHasherDefault<PosHasher>>;

/// Cells (feet block positions) and whether the player's box fits there, cached.
struct Grid<'a> {
    world: &'a World,
    open: PosMap<bool>,
}

struct Node {
    g: f32,
    parent: BlockPos,
    closed: bool,
}

struct Open {
    f: f32,
    h: f32,
    pos: BlockPos,
}

impl PartialEq for Open {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Open {}
impl PartialOrd for Open {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Open {
    /// Reversed, so the max-heap pops the lowest f, then the lowest h.
    fn cmp(&self, other: &Self) -> Ordering {
        other.f.total_cmp(&self.f).then(other.h.total_cmp(&self.h))
    }
}

impl<'a> Grid<'a> {
    fn new(world: &'a World) -> Self {
        Self { world, open: PosMap::default() }
    }

    fn passable(&mut self, cell: BlockPos) -> bool {
        let world = self.world;
        *self.open.entry(cell).or_insert_with(|| box_clear(world, &player_box(feet_center(cell))))
    }

    fn can_move(&mut self, from: BlockPos, mv: &Move) -> bool {
        mv.needs.iter().all(|&part| self.passable(from + part))
    }

    /// The cell a bot at `pos` flies from: its feet block, or the one above when standing on
    /// something shorter than a block (slab, carpet, fence top).
    fn start_cell(&mut self, pos: Vec3) -> Option<BlockPos> {
        let feet = BlockPos::from(pos);
        [feet, feet.up(1)].into_iter().find(|&cell| self.passable(cell))
    }

    /// True when the open cells around the goal form a small closed pocket that doesn't
    /// include `start` (or there are no open goal cells at all). Only checked for small
    /// goal regions; a big one is never worth flooding.
    fn goal_enclosed(&mut self, start: BlockPos, to: BlockPos, within: f64, budget: usize) -> bool {
        if within > 6. {
            return false;
        }
        let r = within.ceil() as i32;
        let mut queue = VecDeque::new();
        let mut seen = PosMap::default();
        for x in -r..=r {
            for y in -r..=r {
                for z in -r..=r {
                    let cell = to + BlockPos::new(x, y, z);
                    if in_goal(cell, to, within) && self.passable(cell) {
                        seen.insert(cell, ());
                        queue.push_back(cell);
                    }
                }
            }
        }
        let moves = moves();
        while let Some(cell) = queue.pop_front() {
            if cell == start || seen.len() > budget {
                return false;
            }
            for mv in &moves {
                let next = cell + mv.offset;
                if !seen.contains_key(&next) && self.can_move(cell, mv) {
                    seen.insert(next, ());
                    queue.push_back(next);
                }
            }
        }
        true
    }

    /// Cells from `start` to the first goal cell, inclusive.
    fn astar(&mut self, start: BlockPos, to: BlockPos, within: f64, max_nodes: usize) -> Option<Vec<BlockPos>> {
        let heuristic = |cell: BlockPos| (octile(cell, to) - within as f32).max(0.);
        let moves = moves();
        let mut nodes: PosMap<Node> = PosMap::default();
        let mut heap = BinaryHeap::new();
        nodes.insert(start, Node { g: 0., parent: start, closed: false });
        let h = heuristic(start);
        heap.push(Open { f: h, h, pos: start });
        let mut expanded = 0;

        while let Some(Open { pos, .. }) = heap.pop() {
            let node = nodes.get_mut(&pos).expect("pushed cells have nodes");
            if node.closed {
                continue;
            }
            node.closed = true;
            let g = node.g;
            if in_goal(pos, to, within) {
                let mut cells = vec![pos];
                let mut cell = pos;
                while cell != start {
                    cell = nodes[&cell].parent;
                    cells.push(cell);
                }
                cells.reverse();
                return Some(cells);
            }
            expanded += 1;
            if expanded > max_nodes {
                return None;
            }
            for mv in &moves {
                let next = pos + mv.offset;
                let next_g = g + mv.cost;
                if nodes.get(&next).is_some_and(|n| n.closed || n.g <= next_g) || !self.can_move(pos, mv) {
                    continue;
                }
                nodes.insert(next, Node { g: next_g, parent: pos, closed: false });
                let h = heuristic(next);
                heap.push(Open { f: next_g + h, h, pos: next });
            }
        }
        None
    }
}

/// Drop waypoints that a straight, clear line can skip. The first and last points are kept.
fn smooth(world: &World, points: Vec<Vec3>) -> Vec<Vec3> {
    let n = points.len();
    if n <= 2 {
        return points;
    }
    let mut out = vec![points[0]];
    let mut i = 0;
    while i < n - 1 {
        // The next point is always reachable; gallop outward, then binary search, for the
        // farthest one with a clear line. Any clear line is safe even if it's not the farthest.
        let mut good = i + 1;
        let mut bad = n;
        let mut probe = i + 2;
        while probe < n {
            if box_path_clear(world, points[i], points[probe]) {
                good = probe;
                if probe == n - 1 {
                    break;
                }
                probe = (i + (probe - i) * 2).min(n - 1);
            } else {
                bad = probe;
                break;
            }
        }
        while good + 1 < bad.min(n) {
            let mid = (good + bad) / 2;
            if box_path_clear(world, points[i], points[mid]) {
                good = mid;
            } else {
                bad = mid;
            }
        }
        out.push(points[good]);
        i = good;
    }
    out
}

fn player_box(feet: Vec3) -> Aabb {
    Aabb {
        min: Vec3::new(feet.x - HALF_WIDTH, feet.y, feet.z - HALF_WIDTH),
        max: Vec3::new(feet.x + HALF_WIDTH, feet.y + HEIGHT, feet.z + HALF_WIDTH),
    }
}

/// Whether the box can slide from feet position `a` to `b`. Conservative: checks the hull of
/// each pair of boxes sampled along the line, which contains everything swept between them.
fn box_path_clear(world: &World, a: Vec3, b: Vec3) -> bool {
    let delta = b - a;
    let steps = (delta.length() / PLAN_SAMPLE).ceil().max(1.);
    let mut prev = a;
    for i in 1..=steps as u32 {
        let next = a + delta * (i as f64 / steps);
        // The hull of the player boxes at both points. (Azalea's `Aabb::minmax` isn't
        // per-axis, so it's built here.)
        let hull = Aabb {
            min: Vec3::new(prev.x.min(next.x) - HALF_WIDTH, prev.y.min(next.y), prev.z.min(next.z) - HALF_WIDTH),
            max: Vec3::new(prev.x.max(next.x) + HALF_WIDTH, prev.y.max(next.y) + HEIGHT, prev.z.max(next.z) + HALF_WIDTH),
        };
        if !box_clear(world, &hull) {
            return false;
        }
        prev = next;
    }
    true
}

/// Whether the box is clear at points along a short step from `a` to `b` (excluding `a`).
/// Every box tested lies inside a hull [`box_path_clear`] accepted, so a planned route only
/// fails this if the world changed.
fn boxes_clear_along(world: &World, a: Vec3, b: Vec3) -> bool {
    let delta = b - a;
    let steps = (delta.length() / STEP_SAMPLE).ceil().max(1.);
    (1..=steps as u32).all(|i| box_clear(world, &player_box(a + delta * (i as f64 / steps))))
}

/// Whether no block's collision shape overlaps the box (touching is fine), and the box avoids
/// blocks that trap flyers. Blocks in unloaded chunks count as solid. The row under the box is
/// included for shapes taller than a block (fences, walls).
fn box_clear(world: &World, aabb: &Aabb) -> bool {
    const EPS: f64 = 1e-7;
    let min = BlockPos::new(
        (aabb.min.x + EPS).floor() as i32,
        (aabb.min.y + EPS).floor() as i32 - 1,
        (aabb.min.z + EPS).floor() as i32,
    );
    let max = BlockPos::new(
        (aabb.max.x - EPS).floor() as i32,
        (aabb.max.y - EPS).floor() as i32,
        (aabb.max.z - EPS).floor() as i32,
    );
    for x in min.x..=max.x {
        for z in min.z..=max.z {
            for y in min.y..=max.y {
                let pos = BlockPos::new(x, y, z);
                let below = y == min.y;
                let Some(state) = world.get_block_state(pos) else {
                    if below {
                        continue; // Under the world, or already caught by the rows above.
                    }
                    return false;
                };
                if !below && matches!(BlockKind::from(state), BlockKind::Cobweb | BlockKind::SweetBerryBush | BlockKind::PowderSnow) {
                    return false;
                }
                if state.is_collision_shape_empty() {
                    continue;
                }
                if !below && state.is_collision_shape_full() {
                    return false;
                }
                let origin = Vec3::new(x as f64, y as f64, z as f64);
                let mut hit = false;
                state.collision_shape(pos).for_all_boxes(|x0, y0, z0, x1, y1, z1| {
                    let part = Aabb { min: origin + Vec3::new(x0, y0, z0), max: origin + Vec3::new(x1, y1, z1) };
                    hit |= part.intersects_aabb(aabb);
                });
                if hit {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use azalea::{
        core::position::ChunkPos,
        pathfinder::simulation::{SimulatedPlayerBundle, Simulation},
        world::{Chunk, ChunkStorage, PartialChunkStorage},
    };

    use super::*;

    /// Air from chunk -2 to 2 on both axes, with stone at `solid`. The partial storage holds
    /// the chunks alive, so keep it as long as the storage is used.
    fn chunks_with(solid: impl IntoIterator<Item = BlockPos>) -> (PartialChunkStorage, ChunkStorage) {
        let mut partial = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        for x in -2..=2 {
            for z in -2..=2 {
                partial.set(&ChunkPos::new(x, z), Some(Chunk::default()), &mut chunks);
            }
        }
        for pos in solid {
            chunks.set_block_state(pos, BlockKind::Stone.into());
        }
        (partial, chunks)
    }

    fn cuboid(min: BlockPos, max: BlockPos) -> impl Iterator<Item = BlockPos> {
        (min.x..=max.x)
            .flat_map(move |x| (min.y..=max.y).flat_map(move |y| (min.z..=max.z).map(move |z| BlockPos::new(x, y, z))))
    }

    /// Plan, then check the route is clear end to end and finishes in the goal.
    fn plan_ok(world: &World, from: Vec3, to: BlockPos, within: f64) -> Vec<Vec3> {
        let path = plan_flight(world, from, to, within, DEFAULT_MAX_NODES).expect("a route");
        assert_eq!(path[0], from);
        for pair in path.windows(2) {
            assert!(box_path_clear(world, pair[0], pair[1]), "segment {pair:?} clips a block");
        }
        assert!(in_goal(BlockPos::from(*path.last().unwrap()), to, within));
        path
    }

    #[test]
    fn fly_around_wall() {
        // A wall 7 wide and 40 tall: going around is far shorter than over or under.
        let (_partial, chunks) = chunks_with(cuboid(BlockPos::new(3, 50, -3), BlockPos::new(3, 90, 3)));
        let world = World::from(chunks);
        let path = plan_ok(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(6, 70, 0), 0.5);
        assert!(path.iter().any(|p| p.z.abs() > 3.5), "should pass the wall's end: {path:?}");
        assert!(path.iter().all(|p| (50. ..90.).contains(&p.y)), "shouldn't go over or under: {path:?}");
    }

    #[test]
    fn fly_over_wall() {
        // A wide wall reaching down far: going over (3 up) is the short way.
        let (_partial, chunks) = chunks_with(cuboid(BlockPos::new(3, 40, -20), BlockPos::new(3, 72, 20)));
        let world = World::from(chunks);
        let path = plan_ok(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(6, 70, 0), 0.5);
        assert!(path.iter().any(|p| p.y >= 73.), "should rise over the wall: {path:?}");
        assert!(path.iter().all(|p| p.z.abs() < 20.), "shouldn't go around: {path:?}");
    }

    #[test]
    fn fly_sealed_box_has_no_route() {
        let shell = cuboid(BlockPos::new(10, 67, 10), BlockPos::new(14, 73, 14))
            .filter(|p| p.x == 10 || p.x == 14 || p.y == 67 || p.y == 73 || p.z == 10 || p.z == 14);
        let (_partial, chunks) = chunks_with(shell);
        let world = World::from(chunks);
        let started = Instant::now();
        assert_eq!(plan_flight(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(12, 70, 12), 1., DEFAULT_MAX_NODES), None);
        // The pocket is found by the flood, without searching the whole budget.
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn fly_open_air_is_one_segment() {
        let (_partial, chunks) = chunks_with([]);
        let world = World::from(chunks);
        let from = Vec3::new(0.5, 70., 0.5);
        let path = plan_ok(&world, from, BlockPos::new(15, 75, 9), 0.5);
        assert_eq!(path, vec![from, Vec3::new(15.5, 75., 9.5)]);
    }

    #[test]
    fn fly_unloaded_chunks_are_solid() {
        let (_partial, chunks) = chunks_with([]);
        let world = World::from(chunks);
        // Chunk 5 isn't loaded.
        assert_eq!(plan_flight(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(90, 70, 0), 0.5, 5000), None);
    }

    #[test]
    fn fly_simulated_twenty_blocks() {
        let (_partial, chunks) = chunks_with(cuboid(BlockPos::new(-1, 69, -1), BlockPos::new(1, 69, 1)));
        let start = Vec3::new(0.5, 70., 0.5);
        let mut sim = Simulation::new(chunks, SimulatedPlayerBundle::new(start));
        add_flight_systems(&mut sim.app);
        sim.app.world_mut().get_mut::<PlayerAbilities>(sim.entity).unwrap().can_fly = true;

        let to = BlockPos::new(20, 74, 3);
        let path = plan_flight(&sim.world.read(), start, to, 0.5, DEFAULT_MAX_NODES).unwrap();
        let end = *path.last().unwrap();
        sim.app.world_mut().entity_mut(sim.entity).insert(Flight::new(path.into_iter().skip(1).collect()));

        // About 21 blocks at 0.9 per tick, plus a few ticks for the bot to load in.
        for _ in 0..40 {
            sim.tick();
        }
        assert_eq!(sim.position(), end);
        assert!(sim.component::<PlayerAbilities>().flying);
        assert!(sim.app.world().get::<Flight>(sim.entity).is_some_and(|f| f.route.is_empty() && !f.blocked));

        // Hovering: gravity doesn't pull the bot down.
        for _ in 0..20 {
            sim.tick();
        }
        assert_eq!(sim.position(), end);
        assert_eq!(sim.physics().velocity, Vec3::ZERO);

        // Without flight, physics takes over again and the bot falls.
        sim.app.world_mut().entity_mut(sim.entity).remove::<Flight>();
        for _ in 0..10 {
            sim.tick();
        }
        assert!(sim.position().y < end.y - 1.);
    }
}
