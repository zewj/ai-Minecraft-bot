//! Creative flight.
//!
//! Azalea's physics has no flying travel, so a flying bot's movement is done here: every tick,
//! after physics has run, the bot's position is replaced by a step from where it started the
//! tick toward the next waypoint. The vanilla server only rejects moves that are far too fast
//! (about 10 blocks per tick) or that end inside blocks, so steps of under a block through air
//! are accepted from a player that may fly. Speed builds up gently and drops before sharp
//! corners and the end of a route, the way a player flies, which anti-cheat plugins expect.
//!
//! Routes come from [`plan_flight`], an A* over the cells the player's 0.6×1.8 box fits in,
//! kept inside the world border and the build height. Trips longer than one search covers, or
//! toward chunks that haven't arrived yet, are flown in legs: toward the target through loaded
//! chunks at a cruising height over the terrain, planning again as chunks load.
//!
//! The server may reject a move and pull the bot back. Every correction slows flying for a
//! while ([`Corrections`]) and the route is planned again from where the server put the bot; a
//! trip that keeps getting corrected is abandoned and flying paused, so navigation walks.

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, VecDeque},
    hash::{BuildHasherDefault, Hasher},
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Client, Vec3,
    app::{App, Plugin, Update},
    bot::direction_looking_at,
    core::{aabb::Aabb, heightmap_kind::HeightmapKind, position::ChunkPos, tick::GameTick},
    ecs::prelude::*,
    entity::{Dead, LocalEntity, LookDirection, Physics, PlayerAbilities, Position, dimensions::EntityDimensions},
    local_player::WorldHolder,
    movement::send_sprinting_if_needed,
    packet::game::{ReceiveGamePacketEvent, SendGamePacketEvent},
    pathfinder::{ExecutingPath, PathfinderClientExt},
    physics::{PhysicsSystems, collision::BlockWithShape},
    player::GameProfileComponent,
    prelude::*,
    protocol::packets::game::{ClientboundGamePacket, ServerboundPlayerAbilities},
    registry::builtin::BlockKind,
    world::World,
};

use crate::config;

/// Node budget for one direct [`plan_flight`] search.
pub const MAX_NODES: usize = 40_000;
/// Node budget for planning one leg of a long trip (open sky, usually quick).
const LEG_NODES: usize = 20_000;
/// Targets farther than this (horizontally) are approached in legs, not one search.
const DIRECT_RANGE: f64 = 96.;
/// Longest leg.
const LEG_LENGTH: f64 = 96.;
/// Legs stop this far short of the first chunk that hasn't loaded.
const EDGE_MARGIN: f64 = 12.;
/// A leg shorter than this isn't worth flying: wait for chunks instead.
const MIN_LEG: f64 = 6.;
/// Spacing of the points checked along a leg for loaded chunks and terrain height.
const LEG_SAMPLE: f64 = 4.;
/// How close to a leg's end counts as there.
const LEG_WITHIN: f64 = 3.;
/// A leg's route is replaced by the next one this far before its end, so the bot doesn't
/// brake at every leg.
const LEG_HANDOFF: f64 = 6.;
/// Blocks of air kept between the bot's feet and the highest ground under a leg.
const CRUISE_CLEARANCE: i32 = 3;
/// A bot already flying higher than the cruising height keeps up to this much extra height,
/// rather than diving between legs.
const CRUISE_SLACK: i32 = 12;
/// How long to wait at the edge of the loaded world for more chunks.
const CHUNK_WAIT: Duration = Duration::from_secs(20);
/// Re-plans in a row that bring the bot no closer before [`fly_to`] gives up.
const MAX_REPLANS: u32 = 3;
/// Ticks without moving before [`fly_to`] gives up on the current route.
const STUCK_TICKS: u32 = 10;
/// Ticks between checks that the route ahead is still clear.
const LOOKAHEAD_TICKS: u32 = 5;

/// Half the player's width, and its height.
const HALF_WIDTH: f64 = 0.3;
const HEIGHT: f64 = 1.8;
/// Spacing of the boxes the planner checks along a segment (it checks the hull of each pair).
const PLAN_SAMPLE: f64 = 0.5;
/// Spacing of the boxes checked along each tick's step.
const STEP_SAMPLE: f64 = 0.25;

/// Horizontal flying speed (blocks per tick) that `creative.fly_speed` multiplies.
pub const BASE_SPEED: f64 = 0.9;
/// Fastest horizontal speed whatever the multiplier: about a vanilla client sprint-flying in
/// creative, so the movement looks like a player's.
pub const MAX_SPEED: f64 = 1.0;
const MIN_SPEED: f64 = 0.05;
/// Vertical speed as a share of horizontal.
const VERTICAL_RATIO: f64 = 2. / 3.;
/// Speed gained per tick when setting off (blocks per tick, per tick).
const ACCEL: f64 = 0.15;
/// Braking before corners and stops (blocks per tick, per tick).
const DECEL: f64 = 0.1;
/// Slowest speed toward a stop, so the bot always gets there.
const CREEP: f64 = 0.15;

/// Teleports farther than this are the server moving us on purpose (commands, respawns), not
/// corrections of a rejected move.
const TELEPORT_JUMP: f64 = 16.;
/// Lowest speed multiplier after corrections.
const MIN_THROTTLE: f64 = 0.3;
/// Each correction multiplies the speed by this.
const THROTTLE_BACKOFF: f64 = 0.6;
/// Multiplier regained per tick: from the lowest back to full speed in about 30 seconds.
const THROTTLE_RECOVERY: f64 = (1. - MIN_THROTTLE) / 600.;
/// Corrections during one [`fly_to`] before it gives up on flying.
const MAX_TRIP_CORRECTIONS: u32 = 3;
/// How long flying stays off after that.
const GROUNDED_FOR: Duration = Duration::from_secs(60);
/// Ticks to hold still after a correction, so the server settles before the next move.
const CORRECTION_PAUSE: usize = 5;

/// Flying speed in blocks per tick. Insert this resource before adding [`FlightPlugin`] to
/// change it.
#[derive(Clone, Copy, Debug, PartialEq, Resource)]
pub struct FlightSpeed {
    pub horizontal: f64,
    pub vertical: f64,
}

impl FlightSpeed {
    /// [`BASE_SPEED`] scaled by `multiplier`, kept between a crawl and [`MAX_SPEED`].
    pub fn from_multiplier(multiplier: f64) -> Self {
        let multiplier = if multiplier.is_finite() { multiplier } else { 1. };
        let horizontal = (BASE_SPEED * multiplier).clamp(MIN_SPEED, MAX_SPEED);
        Self { horizontal, vertical: horizontal * VERTICAL_RATIO }
    }
}

impl Default for FlightSpeed {
    fn default() -> Self {
        Self::from_multiplier(1.)
    }
}

/// Present while a bot is flying. An empty route means hovering in place.
#[derive(Component, Debug, Default)]
pub struct Flight {
    /// Feet positions still to reach, in order.
    route: VecDeque<Vec3>,
    /// The next step would have entered a block (the world changed, or the server moved us).
    blocked: bool,
    /// The server moved the bot; the route is stale.
    corrected: bool,
    /// Last tick's speed, for easing in.
    speed: f64,
}

/// The world border, from the server's border packets. Vanilla's default border is the
/// limit of the world.
#[derive(Clone, Copy, Component, Debug, PartialEq)]
pub struct Border {
    pub center_x: f64,
    pub center_z: f64,
    /// Half the side length.
    pub radius: f64,
}

impl Default for Border {
    fn default() -> Self {
        Self { center_x: 0., center_z: 0., radius: 29_999_984. }
    }
}

impl Border {
    /// Room kept between the player's box and the border.
    const MARGIN: f64 = 1.;

    fn new(center_x: f64, center_z: f64, size: f64) -> Self {
        Self { center_x, center_z, radius: size / 2. }
    }

    /// How far the player's center may get from the border's center on each axis.
    fn reach(&self) -> f64 {
        (self.radius - HALF_WIDTH - Self::MARGIN).max(0.)
    }

    /// Whether a player at feet position `pos` keeps clear of the border.
    pub fn holds(&self, pos: Vec3) -> bool {
        let r = self.reach();
        (pos.x - self.center_x).abs() <= r && (pos.z - self.center_z).abs() <= r
    }

    /// The nearest point to (`x`, `z`) a player can stand at inside the border.
    pub fn clamp(&self, x: f64, z: f64) -> (f64, f64) {
        let r = self.reach();
        (x.clamp(self.center_x - r, self.center_x + r), z.clamp(self.center_z - r, self.center_z + r))
    }
}

/// Where a flight may go: inside the border, within the build height, and (when planning)
/// under the altitude cap.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub border: Border,
    /// Lowest feet cell.
    pub min_y: i32,
    /// The build limit: the first height with no blocks.
    pub top: i32,
    /// Highest feet cell routes are planned through.
    pub ceiling: i32,
    /// A cell routes never use: where the bot is about to place a block.
    pub keep_out: Option<BlockPos>,
}

impl Limits {
    /// `altitude_cap` is the highest feet cell to plan through (`creative.max_flight_altitude`).
    pub fn new(world: &World, border: Border, altitude_cap: Option<i32>) -> Self {
        let min_y = world.chunks.min_y();
        let top = min_y + world.chunks.height() as i32;
        let highest = top - 2;
        Self { border, min_y, top, ceiling: altitude_cap.map_or(highest, |cap| cap.min(highest)), keep_out: None }
    }

    /// The same, with the ceiling raised to at least `y` (to start or end above the cap).
    fn raised(mut self, y: i32) -> Self {
        self.ceiling = self.ceiling.max(y.min(self.top - 2));
        self
    }

    fn cell_ok(&self, cell: BlockPos) -> bool {
        cell.y >= self.min_y
            && cell.y <= self.ceiling
            && self.keep_out != Some(cell)
            && self.border.holds(feet_center(cell))
    }

    /// Whether a player at feet position `pos` is inside the border and the build height.
    fn pos_ok(&self, pos: Vec3) -> bool {
        pos.y >= self.min_y as f64 && pos.y + HEIGHT <= self.top as f64 && self.border.holds(pos)
    }
}

/// Server corrections of this bot's movement, and the flight speed backed off because of
/// them. Added to every local player.
#[derive(Component, Debug)]
pub struct Corrections {
    /// Where the bot was at the end of the last tick, to measure the server's jumps.
    last_pos: Option<Vec3>,
    /// Multiplier on the flight speed: drops with each correction, recovers over time.
    throttle: f64,
    /// Corrections so far.
    count: u32,
    /// No flying before this, after flights kept getting corrected.
    grounded_until: Option<Instant>,
}

impl Default for Corrections {
    fn default() -> Self {
        Self { last_pos: None, throttle: 1., count: 0, grounded_until: None }
    }
}

pub struct FlightPlugin;

impl Plugin for FlightPlugin {
    fn build(&self, app: &mut App) {
        add_flight_systems(app);
    }
}

fn add_flight_systems(app: &mut App) {
    app.init_resource::<FlightSpeed>()
        // Registered by Azalea's packet plugin too; adding it again is harmless, and lets this
        // run without it (as in tests).
        .add_message::<ReceiveGamePacketEvent>()
        .add_systems(
            GameTick,
            (
                // After physics has moved the bot, so this overrides it, and before anything that
                // reports the movement to the server (sprint state, then the position packet).
                fly.after(PhysicsSystems).before(send_sprinting_if_needed),
                track_position.after(fly),
            ),
        )
        // Packets are handled before Update, and ticks only run after it, so a teleport seen
        // here is compared with where the last tick left the bot.
        .add_systems(Update, watch_packets);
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
            Option<&Border>,
            Option<&Corrections>,
            Has<Dead>,
        ),
        With<LocalEntity>,
    >,
    speed: Res<FlightSpeed>,
    mut commands: Commands,
) {
    for (entity, mut flight, mut physics, mut position, mut look, mut abilities, dimensions, world, border, corrections, dead) in
        &mut query
    {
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
        let throttle = corrections.map_or(1., |c| c.throttle);
        let pos = {
            let world = world.shared.read();
            let limits = Limits::new(&world, border.copied().unwrap_or_default(), None);
            flight.advance(&world, &limits, start, &speed, throttle)
        };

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

/// Remember where each tick leaves the bot, and let the flight speed recover.
fn track_position(
    mut query: Query<(Entity, &Position, Option<&mut Corrections>, Has<Border>), With<LocalEntity>>,
    mut commands: Commands,
) {
    for (entity, pos, corrections, has_border) in &mut query {
        match corrections {
            Some(mut c) => {
                c.last_pos = Some(**pos);
                c.throttle = recover(c.throttle);
            }
            None => {
                let mut entity = commands.entity(entity);
                entity.insert(Corrections { last_pos: Some(**pos), ..Default::default() });
                if !has_border {
                    entity.insert(Border::default());
                }
            }
        }
    }
}

/// Notice the server moving the bot (a rejected move) and the world border changing.
#[allow(clippy::type_complexity)]
fn watch_packets(
    mut events: MessageReader<ReceiveGamePacketEvent>,
    mut query: Query<(
        &Position,
        Option<&mut Corrections>,
        Option<&mut Flight>,
        Option<&mut Border>,
        Has<ExecutingPath>,
        Option<&GameProfileComponent>,
    )>,
    mut commands: Commands,
) {
    for event in events.read() {
        let Ok((pos, corrections, flight, border, walking, profile)) = query.get_mut(event.entity) else { continue };
        let set_border = |change: &dyn Fn(&mut Border), commands: &mut Commands| match border {
            Some(mut b) => change(&mut b),
            None => {
                let mut b = Border::default();
                change(&mut b);
                commands.entity(event.entity).insert(b);
            }
        };
        match event.packet.as_ref() {
            ClientboundGamePacket::PlayerPosition(_) => {
                // Azalea has already moved the bot to where the packet says.
                let here = **pos;
                let Some(mut corrections) = corrections else { continue };
                let Some(jump) = corrections.last_pos.map(|p| p.distance_to(here)) else { continue };
                corrections.last_pos = Some(here);
                if jump <= 0.01 {
                    continue;
                }
                let flying = flight.is_some();
                if let Some(mut flight) = flight {
                    // Corrected or teleported: either way the route is from somewhere else.
                    flight.corrected = true;
                }
                if is_correction(jump) && (flying || walking) {
                    corrections.count += 1;
                    if flying {
                        corrections.throttle = backoff(corrections.throttle);
                    }
                    let bot = profile.map_or_else(String::new, |p| p.name.to_string());
                    let (jump, throttle) = (format!("{jump:.2}"), format!("{:.2}", corrections.throttle));
                    tracing::info!(bot = %bot, jump = %jump, flying, throttle = %throttle, "server corrected our position");
                    crate::nav::record_correction(flying);
                }
            }
            ClientboundGamePacket::InitializeBorder(p) => {
                // While it's moving, keep to the smaller of the two sizes.
                let size = p.old_size.min(p.new_size);
                set_border(&|b| *b = Border::new(p.new_center_x, p.new_center_z, size), &mut commands);
            }
            ClientboundGamePacket::SetBorderCenter(p) => {
                set_border(
                    &|b| {
                        b.center_x = p.new_center_x;
                        b.center_z = p.new_center_z;
                    },
                    &mut commands,
                );
            }
            ClientboundGamePacket::SetBorderSize(p) => set_border(&|b| b.radius = p.size / 2., &mut commands),
            ClientboundGamePacket::SetBorderLerpSize(p) => {
                set_border(&|b| b.radius = p.old_size.min(p.new_size) / 2., &mut commands);
            }
            _ => {}
        }
    }
}

/// A jump of this many blocks is the server correcting a move (not a teleport, not nothing).
fn is_correction(jump: f64) -> bool {
    jump > 0.01 && jump < TELEPORT_JUMP
}

/// The speed multiplier after a correction.
fn backoff(throttle: f64) -> f64 {
    (throttle * THROTTLE_BACKOFF).max(MIN_THROTTLE)
}

/// The speed multiplier a tick later.
fn recover(throttle: f64) -> f64 {
    (throttle + THROTTLE_RECOVERY).min(1.)
}

/// How fast to pass a waypoint where the route turns from direction `a` to `b`: full speed
/// straight on, slower the sharper the turn.
fn corner_speed(full: f64, a: Vec3, b: Vec3) -> f64 {
    let (la, lb) = (a.length(), b.length());
    if la < 1e-6 || lb < 1e-6 {
        return full;
    }
    let cos = ((a.x * b.x + a.y * b.y + a.z * b.z) / (la * lb)).clamp(-1., 1.);
    full * (0.25 + 0.75 * (1. + cos) / 2.)
}

/// The fastest speed from which braking still gets down to `end` within `dist` blocks.
fn brake_speed(end: f64, dist: f64) -> f64 {
    (end * end + 2. * DECEL * dist).sqrt()
}

impl Flight {
    fn new(route: VecDeque<Vec3>) -> Self {
        Self { route, ..Default::default() }
    }

    /// This tick's speed: building up from last tick's, and low enough to slow down for each
    /// corner ahead and to arrive at a crawl.
    fn speed_cap(&self, pos: Vec3, full: f64) -> f64 {
        let mut cap = (self.speed + ACCEL).min(full);
        // Corners farther than this can't limit the speed yet.
        let horizon = full * full / (2. * DECEL) + 1.;
        let mut dist = 0.;
        let mut prev = pos;
        let mut points = self.route.iter().peekable();
        while let Some(&point) = points.next() {
            dist += point.distance_to(prev);
            if dist > horizon {
                break;
            }
            let end = points.peek().map_or(0., |&&next| corner_speed(full, point - prev, next - point));
            cap = cap.min(brake_speed(end, dist));
            prev = point;
        }
        cap.max(CREEP.min(full))
    }

    /// Move from `pos` along the route for one tick and return the new position. Waypoints
    /// reached are dropped; leftover movement carries on toward the next one.
    fn advance(&mut self, world: &World, limits: &Limits, mut pos: Vec3, speed: &FlightSpeed, throttle: f64) -> Vec3 {
        let top = speed.horizontal.max(0.01);
        let cap = self.speed_cap(pos, top * throttle.clamp(MIN_THROTTLE, 1.));
        let horizontal = cap.max(0.01);
        let vertical = (speed.vertical * cap / top).max(0.01);
        let mut budget = 1.;
        while let Some(&target) = self.route.front() {
            let delta = target - pos;
            // Fraction of a tick needed to get there, limited by whichever axis is slower.
            let need = (delta.horizontal_distance() / horizontal).max(delta.y.abs() / vertical);
            let reached = need <= budget;
            // Scale the whole step so it stays on the checked segment.
            let next = if reached { target } else { pos + delta * (budget / need) };
            // Never cross the border or the build limit (a bot already outside may come back).
            let leaves = limits.pos_ok(pos) && !limits.pos_ok(next);
            if leaves || !boxes_clear_along(world, pos, next) {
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
        self.speed = if self.route.is_empty() || self.blocked { 0. } else { cap };
        pos
    }

    /// Length of the rest of the route from `pos`.
    fn remaining(&self, pos: Vec3) -> f64 {
        let mut prev = pos;
        self.route
            .iter()
            .map(|&p| {
                let d = p.distance_to(prev);
                prev = p;
                d
            })
            .sum()
    }
}

/// Whether the server lets this bot fly (creative or spectator, or a plugin allowing it).
pub fn can_fly(bot: &Client) -> bool {
    bot.component::<PlayerAbilities>().is_ok_and(|abilities| abilities.can_fly)
}

/// False for a while after the server kept correcting this bot's flights.
pub fn flight_allowed(bot: &Client) -> bool {
    bot.component::<Corrections>().map_or(true, |c| c.grounded_until.is_none_or(|t| Instant::now() >= t))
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

/// Stop flying without a long drop: fly straight down to whatever is under the bot first,
/// then let go. Over the void or unloaded chunks it just lets go. Stops (leaving the bot in
/// the air) once `keep_going()` turns false, so a new job's flight isn't cut short.
pub async fn land_safely(bot: &Client, keep_going: &impl Fn() -> bool) {
    if !is_flying(bot) {
        land(bot);
        return;
    }
    let ground = (|| {
        let world = bot.world().ok()?;
        let pos = bot.position().ok()?;
        let world = world.read();
        let limits = Limits::new(&world, border_of(bot), None);
        let feet = ground_below(&world, &limits, pos)?;
        (pos.y - feet.y > 0.5).then_some((pos, feet))
    })();
    if let Some((pos, feet)) = ground {
        set_route(bot, VecDeque::from([feet]));
        let vertical = bot.resource::<FlightSpeed>().vertical.max(0.05);
        // Time for the descent with easing, and some to spare.
        let ticks = ((pos.y - feet.y) / vertical) as u32 + 40;
        for _ in 0..ticks {
            bot.wait_ticks(1).await;
            if !keep_going() {
                return;
            }
            let done = bot.component::<Flight>().map_or(true, |f| f.route.is_empty() || f.blocked || f.corrected);
            if done {
                break;
            }
        }
    }
    land(bot);
}

/// Feet position straight below `pos` resting (within a block) on whatever is there, or None
/// over the void.
fn ground_below(world: &World, limits: &Limits, pos: Vec3) -> Option<Vec3> {
    let mut feet = pos;
    loop {
        let lower = Vec3::new(feet.x, feet.y - 1., feet.z);
        if lower.y < limits.min_y as f64 {
            return None;
        }
        if !box_clear(world, &player_box(lower)) {
            return Some(feet);
        }
        feet = lower;
    }
}

fn border_of(bot: &Client) -> Border {
    bot.component::<Border>().map_or_else(|_| Border::default(), |b| *b)
}

/// Pause flying after repeated corrections, so navigation walks instead.
fn ground(bot: &Client) {
    let mut ecs = bot.ecs.write();
    if let Some(mut c) = ecs.get_mut::<Corrections>(bot.entity) {
        c.grounded_until = Some(Instant::now() + GROUNDED_FOR);
    }
}

/// Fly to a cell whose center is within `within` blocks of `to`'s center, never using the cell
/// `keep_out` (where a block is about to go). Returns true on arrival, and leaves the bot
/// hovering there.
///
/// Far targets, and targets in chunks that haven't loaded, are approached in legs; at the edge
/// of the loaded world the bot hovers and waits (up to 20 seconds at a time) for more chunks.
/// Plans again when the route gets blocked, the bot stops moving, or the server corrects it.
/// Returns false without flying if the bot can't fly or there's no route; once in the air,
/// giving up, timing out or `keep_going()` turning false leaves the bot hovering where it is.
/// Three corrections in one trip give up and pause flying for a minute.
pub async fn fly_to(
    bot: &Client,
    to: BlockPos,
    within: f64,
    keep_out: Option<BlockPos>,
    timeout: Duration,
    keep_going: &impl Fn() -> bool,
) -> bool {
    if !can_fly(bot) || !flight_allowed(bot) {
        return false;
    }
    bot.force_stop_pathfinding();
    let deadline = Instant::now() + timeout;
    let altitude_cap = config::get().creative.max_flight_altitude;
    let mut stalls = 0;
    let mut trip_corrections = 0;
    let mut best = f64::INFINITY;
    let mut waiting_since: Option<Instant> = None;
    loop {
        if !keep_going() || Instant::now() >= deadline {
            hover(bot);
            return false;
        }
        let (Ok(world), Ok(pos)) = (bot.world(), bot.position()) else { return false };
        let border = border_of(bot);
        let started = Instant::now();
        let step = {
            let world = world.read();
            let limits = Limits { keep_out, ..Limits::new(&world, border, altitude_cap) };
            (!arrived(&world, &limits, pos, to, within)).then(|| next_step(&world, &limits, pos, to, within))
        };
        // Out of the world lock first: hovering takes the ECS lock.
        let Some(step) = step else {
            hover(bot);
            return true;
        };
        let ms = started.elapsed().as_secs_f64() * 1000.;
        crate::nav::record_flight_plan(ms, !matches!(step, Step::NoRoute));
        tracing::debug!(bot = %bot.username(), ms = %format!("{ms:.1}"), step = step.kind(), "flight plan");
        let leg = match step {
            Step::NoRoute => {
                if is_flying(bot) {
                    hover(bot);
                }
                return false;
            }
            Step::WaitForChunks => {
                let since = *waiting_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= CHUNK_WAIT {
                    tracing::info!(bot = %bot.username(), x = to.x, z = to.z, "chunks toward the target never loaded");
                    if is_flying(bot) {
                        hover(bot);
                    }
                    return false;
                }
                if is_flying(bot) {
                    hover(bot);
                }
                bot.wait_ticks(10).await;
                continue;
            }
            Step::Fly(path, leg) => {
                waiting_since = None;
                set_route(bot, path.into_iter().skip(1).collect());
                leg
            }
        };

        match follow_route(bot, deadline, keep_going, if leg { LEG_HANDOFF } else { 0. }).await {
            Follow::Done | Follow::Stuck => {}
            Follow::Corrected => {
                trip_corrections += 1;
                hover(bot);
                if trip_corrections >= MAX_TRIP_CORRECTIONS {
                    tracing::info!(bot = %bot.username(), "the server keeps correcting the flight; walking for a while");
                    ground(bot);
                    return false;
                }
                bot.wait_ticks(CORRECTION_PAUSE).await;
                continue;
            }
            Follow::Cancelled => {
                hover(bot);
                return false;
            }
            Follow::Lost => return false,
        }
        // Count re-plans that got no closer; a leg or route that did resets the count.
        let gap = bot.position().map_or(f64::INFINITY, |p| p.distance_to(to.center()));
        if gap < best - 1. {
            best = gap;
            stalls = 0;
        } else {
            stalls += 1;
            if stalls > MAX_REPLANS {
                let there = bot.world().is_ok_and(|w| {
                    let w = w.read();
                    let limits = Limits { keep_out, ..Limits::new(&w, border, altitude_cap) };
                    bot.position().is_ok_and(|p| arrived(&w, &limits, p, to, within))
                });
                hover(bot);
                return there;
            }
        }
    }
}

/// What [`fly_to`] does next.
#[derive(Debug)]
enum Step {
    /// Fly this route (feet positions from the bot's own); `true` for a leg of a longer trip.
    Fly(Vec<Vec3>, bool),
    /// At the edge of the loaded world, with the target beyond it.
    WaitForChunks,
    NoRoute,
}

impl Step {
    fn kind(&self) -> &'static str {
        match self {
            Step::Fly(_, false) => "route",
            Step::Fly(_, true) => "leg",
            Step::WaitForChunks => "waiting for chunks",
            Step::NoRoute => "no route",
        }
    }
}

/// Plan the way to the goal: straight there when it's loaded and near enough to search,
/// otherwise a leg toward it through loaded chunks at cruising height.
fn next_step(world: &World, limits: &Limits, from: Vec3, to: BlockPos, within: f64) -> Step {
    let loaded = |x: i32, z: i32| world.chunks.get(&ChunkPos::new(x >> 4, z >> 4)).is_some();
    let target_loaded = loaded(to.x, to.z);
    let goal = to.center();
    let distance = (goal.x - from.x).hypot(goal.z - from.z);
    if target_loaded && distance <= DIRECT_RANGE {
        match plan_flight(world, from, to, within, limits, MAX_NODES) {
            Ok(path) => return Step::Fly(path, false),
            Err(PlanError::NoStart | PlanError::Enclosed) => return Step::NoRoute,
            // Too far around (or over) for one search: a leg at cruising height may get past.
            Err(PlanError::NotFound) => {}
        }
    }
    let unreachable = if target_loaded { Step::NoRoute } else { Step::WaitForChunks };
    let Some(end) = leg_end((from.x, from.z), (goal.x, goal.z), LEG_LENGTH, EDGE_MARGIN, loaded) else { return unreachable };
    for share in [1., 0.5] {
        let (x, z) = limits.border.clamp(from.x + (end.0 - from.x) * share, from.z + (end.1 - from.z) * share);
        let y = cruise_height(world, limits, from, (x, z));
        let leg_goal = BlockPos::new(x.floor() as i32, y, z.floor() as i32);
        if let Ok(path) = plan_flight(world, from, leg_goal, LEG_WITHIN, limits, LEG_NODES)
            && path.len() > 1
        {
            return Step::Fly(path, true);
        }
    }
    unreachable
}

/// The farthest point toward `to` (horizontal coordinates), at most `max_len` from `from`, on
/// the straight line through loaded columns, kept `margin` short of the first one that isn't.
/// None when that leaves less than [`MIN_LEG`] to fly.
fn leg_end(
    from: (f64, f64),
    to: (f64, f64),
    max_len: f64,
    margin: f64,
    loaded: impl Fn(i32, i32) -> bool,
) -> Option<(f64, f64)> {
    let (dx, dz) = (to.0 - from.0, to.1 - from.1);
    let dist = dx.hypot(dz);
    if dist < 1e-6 {
        return None;
    }
    let (ux, uz) = (dx / dist, dz / dist);
    let reach = dist.min(max_len);
    let mut ok = reach;
    let mut t = 0.;
    while t < reach {
        t = (t + LEG_SAMPLE).min(reach);
        if !loaded((from.0 + ux * t).floor() as i32, (from.1 + uz * t).floor() as i32) {
            ok = (t - LEG_SAMPLE - margin).max(0.);
            break;
        }
    }
    (ok >= MIN_LEG).then(|| (from.0 + ux * ok, from.1 + uz * ok))
}

/// The feet height to fly a leg from `from` to `end` at: clear of the highest ground under it.
fn cruise_height(world: &World, limits: &Limits, from: Vec3, end: (f64, f64)) -> i32 {
    let (dx, dz) = (end.0 - from.x, end.1 - from.z);
    let samples = ((dx.hypot(dz) / LEG_SAMPLE).ceil() as u32).max(1);
    let ground = (0..=samples)
        .filter_map(|i| {
            let t = i as f64 / samples as f64;
            column_top(world, limits, (from.x + dx * t).floor() as i32, (from.z + dz * t).floor() as i32)
        })
        .max();
    let from_y = from.y.floor() as i32;
    pick_cruise(ground, from_y, limits.min_y, limits.raised(from_y).ceiling)
}

/// [`CRUISE_CLEARANCE`] above `ground` (the highest solid block), or a little higher if the bot
/// is already up there, between `floor` and `ceiling`.
fn pick_cruise(ground: Option<i32>, from_y: i32, floor: i32, ceiling: i32) -> i32 {
    let want = ground.map_or(from_y, |g| g + 1 + CRUISE_CLEARANCE);
    want.max(from_y.min(want + CRUISE_SLACK)).clamp(floor, ceiling.max(floor))
}

/// The highest block that stops movement in a loaded column.
fn column_top(world: &World, limits: &Limits, x: i32, z: i32) -> Option<i32> {
    let chunk = world.chunks.get(&ChunkPos::new(x >> 4, z >> 4))?;
    if let Some(map) = chunk.read().heightmaps.get(&HeightmapKind::MotionBlocking) {
        let y = map.get_highest_taken((x & 15) as u8, (z & 15) as u8);
        return (y >= limits.min_y).then_some(y);
    }
    // Chunks without heightmaps (built by hand, as in tests): look down the column.
    (limits.min_y..limits.top)
        .rev()
        .find(|&y| world.get_block_state(BlockPos::new(x, y, z)).is_some_and(|s| !s.is_collision_shape_empty()))
}

enum Follow {
    /// The route ran out (or a leg's route got close enough to its end to plan the next one).
    Done,
    /// Blocked, not moving, or the route ahead is no longer clear.
    Stuck,
    /// The server moved the bot.
    Corrected,
    /// `keep_going()` turned false or the deadline passed.
    Cancelled,
    /// Flight ended under us: landed, lost the ability to fly, or died.
    Lost,
}

/// Wait while the bot flies its route. `handoff`: report Done once this little of the route
/// is left, so the next leg is planned before slowing down.
async fn follow_route(bot: &Client, deadline: Instant, keep_going: &impl Fn() -> bool, handoff: f64) -> Follow {
    let mut last = bot.position().unwrap_or_default();
    let mut still = 0;
    let mut ticks = 0;
    loop {
        bot.wait_ticks(1).await;
        ticks += 1;
        if !keep_going() || Instant::now() >= deadline {
            return Follow::Cancelled;
        }
        let Ok(pos) = bot.position() else { return Follow::Lost };
        let Some((ahead, blocked, corrected, left)) = bot
            .component::<Flight>()
            .ok()
            .map(|f| (f.route.iter().take(2).copied().collect::<Vec<_>>(), f.blocked, f.corrected, f.remaining(pos)))
        else {
            return Follow::Lost;
        };
        if corrected {
            return Follow::Corrected;
        }
        if blocked {
            return Follow::Stuck;
        }
        if ahead.is_empty() || left <= handoff {
            return Follow::Done;
        }
        // Blocks placed in the way: plan again before flying into them. Boxes along the route
        // (not hulls) are checked, since only they are sure to have been clear when planned.
        if ticks % LOOKAHEAD_TICKS == 0
            && let Ok(world) = bot.world()
        {
            let world = world.read();
            let mut prev = pos;
            for &point in &ahead {
                if !boxes_clear_along(&world, prev, point) {
                    return Follow::Stuck;
                }
                prev = point;
            }
        }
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

/// Start flying along `route`, or replace the current route (keeping the speed, so a new leg
/// carries on smoothly).
fn set_route(bot: &Client, route: VecDeque<Vec3>) {
    let mut ecs = bot.ecs.write();
    let Ok(mut entity) = ecs.get_entity_mut(bot.entity) else { return };
    let speed = if route.is_empty() { 0. } else { entity.get::<Flight>().map_or(0., |f| f.speed) };
    entity.insert(Flight { speed, ..Flight::new(route) });
}

fn arrived(world: &World, limits: &Limits, pos: Vec3, to: BlockPos, within: f64) -> bool {
    if limits.keep_out == Some(BlockPos::from(pos)) {
        return false;
    }
    let mut grid = Grid::new(world, limits.raised(BlockPos::from(pos).y + 1));
    let cell = grid.start_cell(pos).unwrap_or(BlockPos::from(pos));
    in_goal(cell, to, within)
}

/// Why [`plan_flight`] found no route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// The bot isn't anywhere a route can start from.
    NoStart,
    /// No goal cell is open, or they're sealed in.
    Enclosed,
    /// No route within the node budget.
    NotFound,
}

/// Plan a flight from feet position `from` to any cell whose center is within `within` of
/// `to`'s center, inside `limits`. Returns feet positions starting with `from`, where the
/// straight line between each pair is clear for the player's box. Unloaded chunks count as
/// solid. The altitude cap is raised as needed to start or end above it.
///
/// Gives up after expanding `max_nodes` cells, or early when no goal cell is reachable from
/// a small flood around the goal (it's sealed in).
pub fn plan_flight(
    world: &World,
    from: Vec3,
    to: BlockPos,
    within: f64,
    limits: &Limits,
    max_nodes: usize,
) -> Result<Vec<Vec3>, PlanError> {
    let limits = limits.raised(BlockPos::from(from).y.max(to.y + within.ceil() as i32));
    let mut grid = Grid::new(world, limits);
    let start = grid.launch_cell(from).ok_or(PlanError::NoStart)?;
    if in_goal(start, to, within) {
        // Already there, unless the bot is in the kept-out cell: then step out of it first.
        let inside = limits.keep_out == Some(BlockPos::from(from));
        return Ok(if inside { vec![from, feet_center(start)] } else { vec![from] });
    }
    if grid.goal_enclosed(start, to, within, max_nodes / 4) {
        return Err(PlanError::Enclosed);
    }
    let cells = grid.astar(start, to, within, max_nodes).ok_or(PlanError::NotFound)?;
    let mut points = Vec::with_capacity(cells.len() + 1);
    points.push(from);
    points.extend(cells.into_iter().map(feet_center));
    Ok(smooth(world, points))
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
    limits: Limits,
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
    fn new(world: &'a World, limits: Limits) -> Self {
        Self { world, limits, open: PosMap::default() }
    }

    fn passable(&mut self, cell: BlockPos) -> bool {
        let (world, limits) = (self.world, &self.limits);
        *self.open.entry(cell).or_insert_with(|| limits.cell_ok(cell) && box_clear(world, &player_box(feet_center(cell))))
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

    /// [`Self::start_cell`], or else the nearest neighbouring cell the bot can slide straight
    /// into: squeezed off-center in a gap, or put there by the server.
    fn launch_cell(&mut self, pos: Vec3) -> Option<BlockPos> {
        if let Some(cell) = self.start_cell(pos) {
            return Some(cell);
        }
        let feet = BlockPos::from(pos);
        let mut near: Vec<BlockPos> = moves().iter().map(|m| feet + m.offset).collect();
        near.sort_by(|&a, &b| feet_center(a).distance_squared_to(pos).total_cmp(&feet_center(b).distance_squared_to(pos)));
        near.into_iter().find(|&cell| self.passable(cell) && box_path_clear(self.world, pos, feet_center(cell)))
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
///
/// String pulling from each kept point to the farthest later point it has a clear line to,
/// then a pass dropping every point the previous kept one can see past (the first pass's
/// binary search can miss lines, since clear points aren't contiguous).
fn smooth(world: &World, points: Vec<Vec3>) -> Vec<Vec3> {
    prune(world, pull(world, points))
}

fn pull(world: &World, points: Vec<Vec3>) -> Vec<Vec3> {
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

/// Drop each interior point when the last kept point has a clear line past it to the next.
/// Every consecutive pair stays clear: a kept point follows either a clear line just checked
/// or a segment of the input.
fn prune(world: &World, points: Vec<Vec3>) -> Vec<Vec3> {
    let n = points.len();
    if n <= 2 {
        return points;
    }
    let mut out = vec![points[0]];
    for i in 1..n - 1 {
        let last = *out.last().expect("starts with the first point");
        if !box_path_clear(world, last, points[i + 1]) {
            out.push(points[i]);
        }
    }
    out.push(points[n - 1]);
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
    use std::sync::Arc;

    use azalea::{
        core::position::ChunkPos,
        pathfinder::simulation::{SimulatedPlayerBundle, Simulation},
        protocol::{
            common::movements::{PositionMoveRotation, RelativeMovements},
            packets::game::ClientboundPlayerPosition,
        },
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

    fn limits(world: &World) -> Limits {
        Limits::new(world, Border::default(), None)
    }

    /// Every segment clear and inside the limits.
    fn assert_route_ok(world: &World, limits: &Limits, path: &[Vec3]) {
        for pair in path.windows(2) {
            assert!(box_path_clear(world, pair[0], pair[1]), "segment {pair:?} clips a block");
        }
        assert!(path.iter().all(|p| limits.pos_ok(*p)), "outside the limits: {path:?}");
    }

    /// Plan, then check the route is clear end to end and finishes in the goal.
    fn plan_ok(world: &World, from: Vec3, to: BlockPos, within: f64) -> Vec<Vec3> {
        let limits = limits(world);
        let path = plan_flight(world, from, to, within, &limits, MAX_NODES).expect("a route");
        assert_eq!(path[0], from);
        assert_route_ok(world, &limits, &path);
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
    fn fly_altitude_cap_goes_around_instead() {
        // The same wall, but flying over it is above the cap.
        let (_partial, chunks) = chunks_with(cuboid(BlockPos::new(3, 40, -20), BlockPos::new(3, 72, 20)));
        let world = World::from(chunks);
        let limits = Limits::new(&world, Border::default(), Some(71));
        let from = Vec3::new(0.5, 70., 0.5);
        let path = plan_flight(&world, from, BlockPos::new(6, 70, 0), 0.5, &limits, MAX_NODES).expect("a route");
        assert_route_ok(&world, &limits, &path);
        assert!(path.iter().all(|p| p.y <= 71.), "above the cap: {path:?}");
        assert!(path.iter().any(|p| p.z.abs() > 20.), "should go around: {path:?}");
    }

    #[test]
    fn fly_respects_world_border() {
        let (_partial, chunks) = chunks_with([]);
        let world = World::from(chunks);
        // Border edges at x = ±10 and z = ±10.
        let limits = Limits::new(&world, Border::new(0., 0., 20.), None);
        let from = Vec3::new(0.5, 70., 0.5);
        assert_eq!(
            plan_flight(&world, from, BlockPos::new(20, 70, 0), 0.5, &limits, MAX_NODES),
            Err(PlanError::Enclosed)
        );
        let path = plan_flight(&world, from, BlockPos::new(7, 70, -7), 0.5, &limits, MAX_NODES).expect("a route");
        assert_route_ok(&world, &limits, &path);
        let (x, z) = limits.border.clamp(30., -2.);
        assert!((x - 8.7).abs() < 1e-9 && z == -2.);
        assert!(limits.border.holds(Vec3::new(8.6, 70., 0.)));
        assert!(!limits.border.holds(Vec3::new(9.5, 70., 0.)));
    }

    #[test]
    fn fly_keeps_out_of_the_block_being_placed() {
        let (_partial, chunks) = chunks_with([]);
        let world = World::from(chunks);
        let spot = BlockPos::new(5, 70, 5);
        let limits = Limits { keep_out: Some(spot), ..limits(&world) };
        // Coming from below, the goal (around the cell above the spot) includes the spot itself.
        let path = plan_flight(&world, Vec3::new(5.5, 64., 5.5), spot.up(1), 1.5, &limits, MAX_NODES).expect("a route");
        assert_route_ok(&world, &limits, &path);
        let end = BlockPos::from(*path.last().unwrap());
        assert_ne!(end, spot);
        assert!(in_goal(end, spot.up(1), 1.5));
        // Standing in the spot: step out of it, and it doesn't count as there.
        let inside = Vec3::new(5.5, 70., 5.5);
        assert!(!arrived(&world, &limits, inside, spot.up(1), 1.5));
        let path = plan_flight(&world, inside, spot.up(1), 1.5, &limits, MAX_NODES).expect("a route");
        assert!(path.len() == 2 && BlockPos::from(path[1]) != spot, "{path:?}");
    }

    #[test]
    fn fly_stays_under_build_limit() {
        let (_partial, chunks) = chunks_with([]);
        let world = World::from(chunks);
        let limits = limits(&world);
        // The default storage builds from -64 up to 320.
        assert_eq!((limits.min_y, limits.top, limits.ceiling), (-64, 320, 318));
        assert!(limits.pos_ok(Vec3::new(0.5, 318., 0.5)));
        assert!(!limits.pos_ok(Vec3::new(0.5, 318.5, 0.5)));
        assert!(plan_flight(&world, Vec3::new(0.5, 300., 0.5), BlockPos::new(0, 330, 0), 0.5, &limits, MAX_NODES).is_err());
    }

    #[test]
    fn fly_sealed_box_has_no_route() {
        let shell = cuboid(BlockPos::new(10, 67, 10), BlockPos::new(14, 73, 14))
            .filter(|p| p.x == 10 || p.x == 14 || p.y == 67 || p.y == 73 || p.z == 10 || p.z == 14);
        let (_partial, chunks) = chunks_with(shell);
        let world = World::from(chunks);
        let started = Instant::now();
        assert_eq!(
            plan_flight(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(12, 70, 12), 1., &limits(&world), MAX_NODES),
            Err(PlanError::Enclosed)
        );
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
        assert!(plan_flight(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(90, 70, 0), 0.5, &limits(&world), 5000).is_err());
    }

    #[test]
    fn fly_starts_from_a_neighbouring_cell_when_squeezed() {
        // A lone glass pane's post fills the middle of the bot's feet and head cells, so their
        // centers don't fit the box; the bot, off to the side of the post, slides into the next
        // cell over.
        let (_partial, chunks) = chunks_with([]);
        for y in [69, 70] {
            chunks.set_block_state(BlockPos::new(1, y, 0), BlockKind::GlassPane.into());
        }
        let world = World::from(chunks);
        let limits = limits(&world);
        let from = Vec3::new(1.95, 69.0, 0.5);
        let mut grid = Grid::new(&world, limits);
        assert_eq!(grid.start_cell(from), None);
        assert_eq!(grid.launch_cell(from), Some(BlockPos::new(2, 69, 0)));
        let path = plan_flight(&world, from, BlockPos::new(-3, 69, 0), 0.5, &limits, MAX_NODES).expect("a route");
        assert_route_ok(&world, &limits, &path);
    }

    #[test]
    fn fly_long_trip_flies_a_leg_through_loaded_chunks() {
        // Loaded: x and z from -32 to 47. Ground at y 60 under the start, a hill at x 20.
        let ground = cuboid(BlockPos::new(-2, 60, -2), BlockPos::new(2, 60, 2));
        let hill = cuboid(BlockPos::new(20, 60, -1), BlockPos::new(21, 80, 1));
        let (_partial, chunks) = chunks_with(ground.chain(hill));
        let world = World::from(chunks);
        let limits = limits(&world);
        let from = Vec3::new(0.5, 61., 0.5);
        let Step::Fly(path, true) = next_step(&world, &limits, from, BlockPos::new(500, 64, 0), 0.5) else {
            panic!("expected a leg")
        };
        assert_route_ok(&world, &limits, &path);
        let end = *path.last().unwrap();
        assert!(end.x > 20. && end.x <= 48. - EDGE_MARGIN, "leg should stop short of unloaded chunks: {end:?}");
        assert!(end.y >= 80. + CRUISE_CLEARANCE as f64 - LEG_WITHIN, "leg should clear the hill: {end:?}");

        // At the edge of what's loaded: wait for chunks.
        let edge = Vec3::new(40.5, 70., 0.5);
        assert!(matches!(next_step(&world, &limits, edge, BlockPos::new(500, 64, 0), 0.5), Step::WaitForChunks));
        // A loaded target nearby is planned directly.
        assert!(matches!(next_step(&world, &limits, from, BlockPos::new(10, 64, 10), 0.5), Step::Fly(_, false)));
    }

    #[test]
    fn fly_leg_end_selection() {
        let all = |_: i32, _: i32| true;
        // Capped at the leg length along the line.
        assert_eq!(leg_end((0., 0.), (300., 0.), 96., 12., all), Some((96., 0.)));
        // A near target is the end.
        assert_eq!(leg_end((0., 0.), (0., 30.), 96., 12., all), Some((0., 30.)));
        // Unloaded from x 48: the last loaded sample is 44, minus the margin.
        let east = |x: i32, _: i32| x < 48;
        assert_eq!(leg_end((0., 0.), (300., 0.), 96., 12., east), Some((32., 0.)));
        // Too close to the edge to bother.
        assert_eq!(leg_end((40., 0.), (300., 0.), 96., 12., east), None);
        assert_eq!(leg_end((5., 5.), (5., 5.), 96., 12., all), None);
    }

    #[test]
    fn fly_cruise_height() {
        // Clear of the ground.
        assert_eq!(pick_cruise(Some(70), 65, -64, 318), 74);
        // Already higher: keep some of it rather than diving.
        assert_eq!(pick_cruise(Some(70), 80, -64, 318), 80);
        assert_eq!(pick_cruise(Some(70), 200, -64, 318), 74 + CRUISE_SLACK);
        // Capped.
        assert_eq!(pick_cruise(Some(150), 65, -64, 120), 120);
        // No ground known: stay level.
        assert_eq!(pick_cruise(None, 90, -64, 318), 90);
    }

    #[test]
    fn fly_speed_multiplier_is_clamped() {
        assert_eq!(FlightSpeed::default(), FlightSpeed { horizontal: BASE_SPEED, vertical: BASE_SPEED * VERTICAL_RATIO });
        assert!((FlightSpeed::from_multiplier(0.5).horizontal - 0.45).abs() < 1e-9);
        assert_eq!(FlightSpeed::from_multiplier(5.).horizontal, MAX_SPEED);
        assert_eq!(FlightSpeed::from_multiplier(-1.).horizontal, MIN_SPEED);
        assert_eq!(FlightSpeed::from_multiplier(f64::NAN), FlightSpeed::default());
    }

    #[test]
    fn fly_throttle_backs_off_and_recovers() {
        let mut t = 1.;
        for _ in 0..10 {
            t = backoff(t);
        }
        assert_eq!(t, MIN_THROTTLE);
        for _ in 0..600 {
            t = recover(t);
        }
        assert!((t - 1.).abs() < 1e-9);
        assert!(!is_correction(0.) && is_correction(0.8) && !is_correction(100.));
    }

    #[test]
    fn fly_eases_into_corners_and_stops() {
        let x = Vec3::new(1., 0., 0.);
        assert_eq!(corner_speed(0.9, x, x), 0.9);
        assert!((corner_speed(0.9, x, Vec3::new(0., 0., 1.)) - 0.9 * 0.625).abs() < 1e-9);
        assert!((corner_speed(0.9, x, Vec3::new(-1., 0., 0.)) - 0.9 * 0.25).abs() < 1e-9);
        assert_eq!(brake_speed(0., 0.), 0.);
        assert!(brake_speed(0.2, 1.) > 0.2);

        // A standing start builds up; nearing the end slows down.
        let flight = Flight::new(VecDeque::from([Vec3::new(20., 0., 0.)]));
        assert_eq!(flight.speed_cap(Vec3::ZERO, 0.9), ACCEL);
        let cruising = Flight { speed: 0.9, ..Flight::new(VecDeque::from([Vec3::new(20., 0., 0.)])) };
        assert_eq!(cruising.speed_cap(Vec3::ZERO, 0.9), 0.9);
        assert!(cruising.speed_cap(Vec3::new(19., 0., 0.), 0.9) < 0.5);
        assert_eq!(cruising.speed_cap(Vec3::new(19.99, 0., 0.), 0.9), CREEP);
    }

    #[test]
    fn fly_smoothing_drops_zigzags() {
        let (_partial, chunks) = chunks_with([]);
        let world = World::from(chunks);
        let zigzag: Vec<Vec3> =
            (0..12).map(|i| Vec3::new(i as f64 + 0.5, 70. + (i % 2) as f64, 0.5 + (i % 3) as f64)).collect();
        let first = zigzag[0];
        let last = *zigzag.last().unwrap();
        assert_eq!(smooth(&world, zigzag), vec![first, last]);

        // Around a wall the corners stay, and each line is clear.
        let (_partial, chunks) = chunks_with(cuboid(BlockPos::new(3, 50, -3), BlockPos::new(3, 90, 3)));
        let world = World::from(chunks);
        let path = plan_ok(&world, Vec3::new(0.5, 70., 0.5), BlockPos::new(6, 70, 0), 0.5);
        assert!(path.len() <= 4, "too many waypoints: {path:?}");
    }

    #[test]
    fn fly_ground_below() {
        let (_partial, chunks) = chunks_with(cuboid(BlockPos::new(-2, 60, -2), BlockPos::new(2, 60, 2)));
        let world = World::from(chunks);
        let limits = limits(&world);
        let feet = ground_below(&world, &limits, Vec3::new(0.5, 70.3, 0.5)).expect("the floor");
        assert!((feet.y - 61.3).abs() < 1e-9 && feet.x == 0.5 && feet.z == 0.5, "{feet:?}");
        // Nothing below until the void.
        assert_eq!(ground_below(&world, &limits, Vec3::new(10.5, 70., 10.5)), None);
    }

    /// A flying-capable bot over a small platform. Keep the partial storage while simulating.
    fn flying_sim(start: Vec3) -> (PartialChunkStorage, Simulation) {
        let (partial, chunks) = chunks_with(cuboid(BlockPos::new(-1, 69, -1), BlockPos::new(1, 69, 1)));
        let mut sim = Simulation::new(chunks, SimulatedPlayerBundle::new(start));
        add_flight_systems(&mut sim.app);
        sim.app.world_mut().get_mut::<PlayerAbilities>(sim.entity).unwrap().can_fly = true;
        (partial, sim)
    }

    #[test]
    fn fly_simulated_twenty_blocks() {
        let start = Vec3::new(0.5, 70., 0.5);
        let (_partial, mut sim) = flying_sim(start);

        let to = BlockPos::new(20, 74, 3);
        let path = {
            let world = sim.world.read();
            plan_flight(&world, start, to, 0.5, &limits(&world), MAX_NODES).unwrap()
        };
        let end = *path.last().unwrap();
        sim.app.world_mut().entity_mut(sim.entity).insert(Flight::new(path.into_iter().skip(1).collect()));

        // About 21 blocks at 0.9 per tick, easing in and out, plus a few ticks for the bot to
        // load in.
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

    #[test]
    fn fly_server_correction_slows_and_flags_the_route() {
        let start = Vec3::new(0.5, 70., 0.5);
        let (_partial, mut sim) = flying_sim(start);
        let route = VecDeque::from([Vec3::new(30.5, 70., 0.5)]);
        sim.app.world_mut().entity_mut(sim.entity).insert(Flight::new(route));
        for _ in 0..15 {
            sim.tick();
        }
        let before = sim.position();
        assert!(before.x > 2.);
        assert!(sim.app.world().get::<Border>(sim.entity).is_some());

        // The server pulls the bot back two blocks (Azalea applies the packet, then reports it).
        let back = Vec3::new(before.x - 2., before.y, before.z);
        **sim.app.world_mut().get_mut::<Position>(sim.entity).unwrap() = back;
        sim.app.world_mut().get_mut::<Physics>(sim.entity).unwrap().old_position = back;
        let packet = ClientboundPlayerPosition {
            id: 1,
            change: PositionMoveRotation { pos: back, delta: Vec3::ZERO, look_direction: LookDirection::default() },
            relative: RelativeMovements::default(),
        };
        let entity = sim.entity;
        sim.app
            .world_mut()
            .write_message(ReceiveGamePacketEvent { entity, packet: Arc::new(ClientboundGamePacket::PlayerPosition(packet)) });
        sim.tick();

        let corrections = sim.app.world().get::<Corrections>(sim.entity).unwrap();
        assert_eq!(corrections.count, 1);
        assert!(corrections.throttle < 0.7);
        assert!(sim.app.world().get::<Flight>(sim.entity).unwrap().corrected);
    }
}
