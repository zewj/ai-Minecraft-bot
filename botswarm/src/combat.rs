//! Staying alive: fight or flee, crits, armor, totem and shield.

use std::{sync::atomic::Ordering::SeqCst, time::Duration};

use azalea::{
    BlockPos, Vec3, WalkDirection,
    block::BlockState,
    attack::TicksSinceLastAttack,
    entity::inventory::Inventory,
    ecs::prelude::*,
    entity::{
        Dead, EntityKindComponent, LocalEntity, Position,
        metadata::{
            AbstractMonster, AbstractPiglin, Creaking, Creeper, Enderman, Hoglin, IsIgnited, MagmaCube, Phantom, PiglinBrute,
            Slime, SwellDir, Aggressive, Warden, ZombifiedPiglin, Skeleton, Stray, Bogged, Parched, Pillager, Witch, Blaze,
            Breeze, Ghast,
        },
    },
    pathfinder::{
        PathfinderOpts,
        goals::{Goal, RadiusGoal},
    },
    physics::collision::BlockWithShape,
    prelude::*,
    protocol::{
        packets::game::{
            ServerboundPlayerAction, ServerboundUseItem,
            s_interact::InteractionHand,
            s_player_action::Action,
        },
    },
    registry::{
        builtin::{BlockKind, EntityKind, ItemKind},
        data::EnchantmentKey,
        data_registry::DataRegistryWithKey,
        item::{
            ItemStack,
            components::{Enchantments, EquipmentSlot, Equippable},
        },
        registry_holder::RegistryHolder,
        tags::items::{AXES, SWORDS},
    },
};

use crate::{
    entities::nearest,
    nav::clear_path,
    outbox::say,
    state::{Mode, State},
};

/// Mobs worth fighting. Endermen, piglins and zombified piglins are left alone: hitting one
/// angers it (or its whole group). Creaking can't be hurt by hits and a Warden can't be beaten.
/// Piglin brutes are always hostile, so they're added back.
pub(crate) type Hostile = (
    Or<(
        (
            With<AbstractMonster>,
            Without<Enderman>,
            Without<AbstractPiglin>,
            Without<ZombifiedPiglin>,
            Without<Creaking>,
            Without<Warden>,
        ),
        With<PiglinBrute>,
        With<Slime>,
        With<MagmaCube>,
        With<Phantom>,
        With<Hoglin>,
    )>,
    Without<LocalEntity>,
    Without<Dead>,
);

/// Mobs that attack from a distance, so staying out of melee range doesn't keep the bot safe.
type Ranged = (
    Or<(
        With<Skeleton>,
        With<Stray>,
        With<Bogged>,
        With<Parched>,
        With<Pillager>,
        With<Witch>,
        With<Blaze>,
        With<Breeze>,
        With<Ghast>,
    )>,
    Without<Dead>,
);

/// Skeletons shoot from about 16 blocks.
const RANGED_RANGE: f64 = 16.;
pub(crate) fn flee_below_health() -> f32 {
    crate::config::get().combat.flee_below_health
}
const CREEPER_PANIC_RANGE: f64 = 6.;
const DANGER_RANGE: f64 = 10.;
/// A flee keeps going while a hostile is this close and the bot is still on the move.
const SAFE_RANGE: f64 = 14.;
const REACH: f64 = 3.5;
const SHIELD_RANGE: f64 = 5.;
/// A kiting bot takes on archers, creepers and heavy hitters from this far.
pub(crate) const KITE_RANGE: f64 = 12.;

/// How a mob fights, which decides how to fight it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MobClass {
    Melee,
    /// Shoots or casts from a distance: close in fast, dodging.
    Ranged,
    /// Explodes: hit it, then get clear before it blows.
    Creeper,
    /// Hits hard up close: strike when the sword is charged, back off while it recharges.
    Brute,
}

pub(crate) fn mob_class(kind: EntityKind) -> MobClass {
    match kind {
        EntityKind::Skeleton
        | EntityKind::Stray
        | EntityKind::Bogged
        | EntityKind::Parched
        | EntityKind::Pillager
        | EntityKind::Witch
        | EntityKind::Blaze
        | EntityKind::Breeze
        | EntityKind::Evoker
        | EntityKind::Illusioner => MobClass::Ranged,
        EntityKind::Creeper => MobClass::Creeper,
        EntityKind::Vindicator | EntityKind::Ravager | EntityKind::PiglinBrute | EntityKind::Hoglin | EntityKind::Zoglin => MobClass::Brute,
        _ => MobClass::Melee,
    }
}

/// What a kiting bot does this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tactic {
    /// Stand and fight: hit when charged, shield up while recharging.
    Attack,
    Approach,
    /// Approach weaving left and right, so arrows and fireballs miss.
    Zigzag,
    /// Sidestep in reach while the sword recharges.
    Strafe,
    /// Back away.
    Retreat,
    /// Stay put behind the shield.
    Hold,
}

pub(crate) fn kite_tactic(class: MobClass, dist: f64, fusing: bool, ready: bool) -> Tactic {
    let in_reach = dist < REACH;
    match class {
        MobClass::Creeper if fusing => Tactic::Retreat,
        MobClass::Creeper | MobClass::Brute => match (ready, in_reach) {
            (true, true) => Tactic::Attack,
            (true, false) => Tactic::Approach,
            (false, _) if dist < 4.5 => Tactic::Retreat,
            (false, _) => Tactic::Hold,
        },
        MobClass::Ranged => match (ready, in_reach) {
            (true, true) => Tactic::Attack,
            (false, true) => Tactic::Strafe,
            (_, false) => Tactic::Zigzag,
        },
        MobClass::Melee if in_reach => Tactic::Attack,
        MobClass::Melee => Tactic::Hold,
    }
}

fn creeper_fusing(creeper: &azalea::EntityRef) -> bool {
    creeper.get_component::<SwellDir>().is_some_and(|s| **s > 0) || creeper.get_component::<IsIgnited>().is_some_and(|i| **i)
}

/// Kiting moves the bot itself, so only when nothing else is steering it: idle or guarding,
/// not mining, and (checked by the caller) not following a path.
fn kite_allowed(bot: &Client, state: &State) -> bool {
    crate::config::get().combat.kite && matches!(state.mode(), Mode::Idle | Mode::Guard) && !bot.is_mining()
}

/// Present while `survive` walks the bot around a fight, so it knows to stop the walk after.
#[derive(Component)]
struct Kiting;

fn steer(bot: &Client, dir: Option<WalkDirection>) {
    let kiting = bot.component::<Kiting>().is_ok();
    match dir {
        Some(dir) => {
            if !kiting {
                bot.ecs.write().entity_mut(bot.entity).insert(Kiting);
            }
            bot.walk(dir);
        }
        None if kiting => {
            bot.walk(WalkDirection::None);
            bot.ecs.write().entity_mut(bot.entity).remove::<Kiting>();
        }
        None => {}
    }
}

/// What a block means for a step onto it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ground {
    Open,
    Solid,
    Water,
    /// Lava, fire, cactus, unloaded chunks and the like.
    Hazard,
}

fn ground_of(state: Option<BlockState>) -> Ground {
    let Some(state) = state else { return Ground::Hazard };
    match BlockKind::from(state) {
        BlockKind::Lava
        | BlockKind::Fire
        | BlockKind::SoulFire
        | BlockKind::MagmaBlock
        | BlockKind::Cactus
        | BlockKind::SweetBerryBush
        | BlockKind::PowderSnow
        | BlockKind::Campfire
        | BlockKind::SoulCampfire
        | BlockKind::WitherRose
        | BlockKind::PointedDripstone
        | BlockKind::Cobweb => Ground::Hazard,
        BlockKind::Water | BlockKind::BubbleColumn => Ground::Water,
        _ if state.is_collision_shape_empty() => Ground::Open,
        _ => Ground::Solid,
    }
}

/// Whether a column (head, feet, then three blocks below) is a safe place to step: nothing
/// harmful where the bot would be, room to stand, and ground (or water) within a short drop.
fn column_safe(cells: [Ground; 5]) -> bool {
    let [head, feet, below @ ..] = cells;
    if [head, feet, below[0]].contains(&Ground::Hazard) || head == Ground::Solid || feet == Ground::Solid {
        return false;
    }
    for cell in below {
        match cell {
            Ground::Solid | Ground::Water => return true,
            Ground::Hazard => return false,
            Ground::Open => {}
        }
    }
    false
}

/// The horizontal direction (x, z) a walk direction moves in, for a bot facing `yaw` degrees.
fn walk_vector(yaw: f32, dir: WalkDirection) -> (f64, f64) {
    let yaw = (yaw as f64).to_radians();
    let forward = (-yaw.sin(), yaw.cos());
    let left = (yaw.cos(), yaw.sin());
    let (f, l) = match dir {
        WalkDirection::None => (0., 0.),
        WalkDirection::Forward => (1., 0.),
        WalkDirection::Backward => (-1., 0.),
        WalkDirection::Left => (0., 1.),
        WalkDirection::Right => (0., -1.),
        WalkDirection::ForwardLeft => (1., 1.),
        WalkDirection::ForwardRight => (1., -1.),
        WalkDirection::BackwardLeft => (-1., 1.),
        WalkDirection::BackwardRight => (-1., -1.),
    };
    let (x, z) = (forward.0 * f + left.0 * l, forward.1 * f + left.1 * l);
    let len = (x * x + z * z).sqrt();
    if len == 0. { (0., 0.) } else { (x / len, z / len) }
}

/// Whether walking this way for the next block and a half stays clear of lava, fire and drops.
fn step_is_safe(bot: &Client, dir: WalkDirection) -> bool {
    let (Ok(me), Ok(look), Ok(world)) = (bot.position(), bot.direction(), bot.world()) else { return false };
    let (dx, dz) = walk_vector(look.y_rot(), dir);
    let world = world.read();
    let feet_y = (me.y + 0.01).floor() as i32;
    [0.8, 1.6].iter().all(|d| {
        let (x, z) = ((me.x + dx * d).floor() as i32, (me.z + dz * d).floor() as i32);
        let at = |dy: i32| ground_of(world.get_block_state(BlockPos::new(x, feet_y + dy, z)));
        column_safe([at(1), at(0), at(-1), at(-2), at(-3)])
    })
}

/// Runs every tick.
pub fn survive(bot: &Client, state: &State, tick: u64) -> eyre::Result<()> {
    let walk = fight(bot, state, tick);
    steer(bot, walk.as_ref().ok().copied().flatten());
    walk.map(|_| ())
}

/// Fight, flee or stand guard. Returns the way to walk this tick when kiting.
fn fight(bot: &Client, state: &State, tick: u64) -> eyre::Result<Option<WalkDirection>> {
    // Creative players can't be hurt by mobs, and a flying bot would only fight its route.
    if crate::gamemode::creative(bot) || crate::fly::is_flying(bot) {
        state.fleeing.store(false, SeqCst);
        return Ok(None);
    }
    let me = bot.position()?;
    let health = bot.health()?;
    if health <= 0. {
        state.fleeing.store(false, SeqCst);
        state.blocking.store(false, SeqCst);
        return Ok(None);
    }
    let hostile_within =
        |range: f64| Ok::<_, eyre::Report>(nearest::<&Position, Hostile>(bot, move |p: &Position| me.distance_to(**p) < range));
    if tick.is_multiple_of(5) {
        let fighting = hostile_within(SHIELD_RANGE + 1.)?.is_some();
        crate::survival::use_potion_if_needed(bot, state, fighting);
    }
    let creeper = nearest::<&Position, (With<Creeper>, Without<Dead>)>(bot, |p: &Position| me.distance_to(**p) < CREEPER_PANIC_RANGE);
    let ranged_within =
        |range: f64| Ok::<_, eyre::Report>(nearest::<&Position, Ranged>(bot, move |p: &Position| me.distance_to(**p) < range));
    let equipped = well_equipped(bot);
    let hurt = health <= flee_below_health();
    let kite = kite_allowed(bot, state) && equipped && !hurt;
    // A kiting bot takes on a creeper that isn't fusing yet; a fusing one is run from.
    let creeper = creeper.filter(|c| !kite || creeper_fusing(c));
    let is_creeper = creeper.is_some();
    let (danger, reason) = match creeper {
        Some(c) => (Some(c), "Creeper! Backing off."),
        // Hurt or badly geared: keep away from everything, archers from further off.
        None if hurt || !equipped => (
            hostile_within(DANGER_RANGE)?.or(ranged_within(RANGED_RANGE)?),
            if hurt { "Too hurt to fight, running!" } else { "I need a sword and armor to fight, staying away!" },
        ),
        None => (None, ""),
    };

    if equipped {
        state.warned_no_gear.store(false, SeqCst);
    }
    if let Some(threat) = danger {
        let just_started = !state.fleeing.swap(true, SeqCst);
        let gear_reason = !hurt && !is_creeper;
        // The "need gear" line would repeat with every mob all night, so say it once until geared;
        // the others at most every 10 seconds.
        let last_msg = state.last_flee_msg_tick.load(SeqCst);
        let quiet = tick >= last_msg && tick - last_msg < 200;
        if just_started && !quiet && !(gear_reason && state.warned_no_gear.swap(true, SeqCst)) {
            say(state, reason);
            state.last_flee_msg_tick.store(tick, SeqCst);
        }
        // Don't restart a path search that's still running; that would throw it away. When the last
        // search found no way out, wait a second before trying again instead of searching nonstop.
        let retry_every = if bot.is_executing_path() { 10 } else { 20 };
        if !bot.is_calculating_path() && (just_started || tick.is_multiple_of(retry_every)) {
            run_from(bot, threat.position()?);
        }
    } else if state.fleeing.load(SeqCst)
        // Archers start a flee at 16 blocks, so keep running until they're well past that,
        // or the flee would stop and restart at the edge of their range.
        && !(bot.is_executing_path()
            && (hostile_within(SAFE_RANGE)?.is_some() || ranged_within(RANGED_RANGE + 6.)?.is_some()))
    {
        state.fleeing.store(false, SeqCst);
        // A job picks its own route back up; an idle bot just stops running.
        if state.mode() == Mode::Idle {
            clear_path(bot);
        }
    }

    // While actually running, keep running. Standing still (cornered, or no escape path found)
    // means fighting back is the only option left, even when hurt.
    if state.fleeing.load(SeqCst) && bot.is_executing_path() {
        release_shield(bot, state);
        return Ok(None);
    }
    let moving = kite && !state.fleeing.load(SeqCst) && !bot.is_executing_path();
    let enemy = if moving {
        nearest::<(&Position, &EntityKindComponent), Hostile>(bot, move |(p, kind): (&Position, &EntityKindComponent)| {
            let d = me.distance_to(**p);
            d < SHIELD_RANGE || (d < KITE_RANGE && mob_class(**kind) != MobClass::Melee)
        })
    } else {
        hostile_within(SHIELD_RANGE)?
    };
    let Some(enemy) = enemy else {
        // Nothing close, but an archer is drawing on us: face it with the shield up to block arrows.
        // Only while standing still (turning would steer a walk off course), only when geared up
        // (a raised shield blocks eating and putting on armor), and only while it's actually
        // aiming, so a skeleton behind a wall doesn't keep the shield up forever.
        let can_block = equipped && !bot.is_executing_path() && !bot.is_mining();
        let archer = if can_block {
            nearest::<(&Position, &Aggressive), Ranged>(bot, move |(p, aiming): (&Position, &Aggressive)| {
                **aiming && me.distance_to(**p) < RANGED_RANGE
            })
        } else {
            None
        };
        match archer {
            Some(archer) if offhand_item(bot) == ItemKind::Shield => {
                archer.look_at()?;
                raise_shield(bot, state);
            }
            _ => {
                release_shield(bot, state);
            }
        }
        return Ok(None);
    };
    // Let the other bots know there's a fight here.
    let swarm = bot.resource::<crate::state::SwarmState>();
    if !swarm.solo() {
        swarm.under_attack.lock().insert(bot.username(), (me, std::time::Instant::now()));
    }
    let enemy_pos = enemy.position()?;
    let dist = me.distance_to(enemy_pos);
    let in_reach = dist < REACH;
    if !in_reach {
        // Start the next crit attempt fresh, not with jumps left over from an earlier fight.
        state.crit_jumps.store(0, SeqCst);
    }

    if moving {
        let class = enemy.kind().map_or(MobClass::Melee, mob_class);
        let mut tactic = kite_tactic(class, dist, creeper_fusing(&enemy), !bot.has_attack_cooldown());
        // Walking can't reach a blaze overhead or a skeleton on a ledge.
        if matches!(tactic, Tactic::Approach | Tactic::Zigzag) && (enemy_pos.y - me.y).abs() > 2.5 {
            tactic = Tactic::Hold;
        }
        if tactic != Tactic::Attack {
            enemy.look_at()?;
            // Weave every 8 ticks, sidestep every 20.
            let (weave, side) = (tick / 8 % 2 == 0, tick / 20 % 2 == 0);
            let options: &[WalkDirection] = match tactic {
                Tactic::Approach => &[WalkDirection::Forward],
                Tactic::Zigzag if weave => &[WalkDirection::ForwardLeft, WalkDirection::Forward],
                Tactic::Zigzag => &[WalkDirection::ForwardRight, WalkDirection::Forward],
                Tactic::Strafe if side => &[WalkDirection::Left, WalkDirection::Right],
                Tactic::Strafe => &[WalkDirection::Right, WalkDirection::Left],
                Tactic::Retreat => &[WalkDirection::Backward, WalkDirection::BackwardLeft, WalkDirection::BackwardRight],
                Tactic::Hold | Tactic::Attack => &[],
            };
            let dir = options.iter().copied().find(|&d| step_is_safe(bot, d));
            // Blocking slows a walk to a crawl, so the shield only goes up when standing.
            if dir.is_some() {
                release_shield(bot, state);
            } else {
                raise_shield(bot, state);
            }
            return Ok(dir);
        }
    }

    if bot.has_attack_cooldown() || !in_reach {
        raise_shield(bot, state);
        return Ok(None);
    }
    // Can't swing while blocking; drop the shield this tick and hit on the next.
    if release_shield(bot, state) {
        return Ok(None);
    }
    // Switching items mid-bite cancels eating, and mid-mine wastes the log.
    if !state.eating.load(SeqCst) && !bot.is_mining() && equip_best_weapon(bot) {
        // The server resets attack charge when the held item changes, so wait a full charge.
        if let Some(mut ticks) = bot.ecs.write().get_mut::<TicksSinceLastAttack>(bot.entity) {
            ticks.0 = 0;
        }
        return Ok(None);
    }
    enemy.look_at()?;
    if !ready_for_crit(bot, state) {
        return Ok(None);
    }
    state.crit_jumps.store(0, SeqCst);
    enemy.attack();
    Ok(None)
}

/// An idle, armed bot goes to help another bot that's fighting nearby; once there, `survive`
/// takes on the mobs. Runs every couple of seconds.
pub fn help_allies(bot: &Client) {
    let cfg = &crate::config::get().combat;
    if !cfg.help_allies || crate::gamemode::creative(bot) || !well_equipped(bot) || bot.is_executing_path() {
        return;
    }
    let (Ok(me), Ok(health)) = (bot.position(), bot.health()) else { return };
    if health <= flee_below_health() + 4. {
        return;
    }
    let swarm = bot.resource::<crate::state::SwarmState>();
    let name = bot.username();
    let fight = {
        let mut attacks = swarm.under_attack.lock();
        attacks.retain(|_, (_, at)| at.elapsed() < std::time::Duration::from_secs(5));
        attacks
            .iter()
            .filter(|(who, (pos, _))| !who.eq_ignore_ascii_case(&name) && pos.distance_to(me) < cfg.help_radius && pos.distance_to(me) > 4.)
            .map(|(_, (pos, _))| *pos)
            .min_by(|a, b| a.distance_to(me).total_cmp(&b.distance_to(me)))
    };
    if let Some(pos) = fight {
        tracing::info!(bot = %name, "going to help a bot in a fight");
        bot.start_goto_with_opts(
            RadiusGoal::new(pos, 3.),
            PathfinderOpts::new().allow_mining(false).retry_on_no_path(false).successors_fn(crate::pathing::bot_moves),
        );
    }
}

/// Jump, then hit on the way down: vanilla counts hits while falling as critical.
/// (26.3 kicks clients that fake extra position packets, so this does it the real way.)
/// Returns true when it's time to swing.
fn ready_for_crit(bot: &Client, state: &State) -> bool {
    // Copy the values out so the component lock is released immediately.
    let Ok((on_ground, falling, in_liquid)) = bot
        .component::<azalea::entity::Physics>()
        // Fall distance, not velocity: velocity turns negative at the top of the jump, a tick
        // before the server has seen any downward movement.
        .map(|p| (p.on_ground(), p.fall_distance > 0., p.is_in_water() || p.is_in_lava()))
    else {
        return true;
    };
    if in_liquid {
        return true; // Can't crit while swimming.
    }
    if !on_ground {
        return falling;
    }
    // On the ground: jump. If several ticks pass without leaving the ground (low ceiling,
    // cobweb), give up on the crit and just hit.
    if state.crit_jumps.fetch_add(1, SeqCst) < 6 {
        bot.jump();
        false
    } else {
        true
    }
}

/// Go about 16 blocks directly away from the threat, at whatever height the ground is.
fn run_from(bot: &Client, threat: Vec3) {
    let Ok(me) = bot.position() else { return };
    let (mut dx, dz) = (me.x - threat.x, me.z - threat.z);
    if dx.abs() + dz.abs() < 0.01 {
        // Threat straight above or below: any direction will do.
        dx = 1.;
    }
    let len = (dx * dx + dz * dz).sqrt();
    let goal = HorizontalRadiusGoal { x: me.x + dx / len * 16., z: me.z + dz / len * 16., radius: 4. };
    bot.start_goto_with_opts(
        goal,
        PathfinderOpts::new()
            .retry_on_no_path(false)
            .allow_mining(false)
            .successors_fn(crate::pathing::bot_moves)
            .min_timeout(Duration::from_millis(200))
            .max_timeout(Duration::from_millis(500)),
    );
}

/// Reach anywhere within `radius` blocks of (x, z), at any height.
#[derive(Debug)]
struct HorizontalRadiusGoal {
    x: f64,
    z: f64,
    radius: f64,
}
impl Goal for HorizontalRadiusGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        let (dx, dz) = (n.x as f64 + 0.5 - self.x, n.z as f64 + 0.5 - self.z);
        ((dx * dx + dz * dz).sqrt() - self.radius).max(0.) as f32
    }
    fn success(&self, n: BlockPos) -> bool {
        let (dx, dz) = (n.x as f64 + 0.5 - self.x, n.z as f64 + 0.5 - self.z);
        dx * dx + dz * dz <= self.radius * self.radius
    }
}

/// Geared up enough to pick fights: a sword in the hotbar and at least two armor pieces on.
pub(crate) fn well_equipped(bot: &Client) -> bool {
    let Some(menu) = player_menu(bot) else { return false };
    let slots = menu.slots();
    let has_sword = slots[menu.hotbar_slots_range()].iter().any(|i| SWORDS.contains(&i.kind()));
    // Player inventory slots 5-8 are the armor slots.
    let armor_pieces = slots[5..=8].iter().filter(|i| !i.is_empty()).count();
    has_sword && armor_pieces >= 2
}

/// Hold a sword if there is one in the hotbar, otherwise an axe. Returns true if it switched.
fn equip_best_weapon(bot: &Client) -> bool {
    let Some(menu) = player_menu(bot) else { return false };
    let hotbar = &menu.slots()[menu.hotbar_slots_range()];
    let slot = hotbar
        .iter()
        .position(|i| SWORDS.contains(&i.kind()))
        .or_else(|| hotbar.iter().position(|i| AXES.contains(&i.kind())));
    match slot {
        Some(slot) if bot.selected_hotbar_slot().is_ok_and(|s| s as usize != slot) => {
            bot.set_selected_hotbar_slot(slot as u8);
            true
        }
        _ => false,
    }
}

const OFFHAND_SLOT: usize = 45;

fn offhand_item(bot: &Client) -> ItemKind {
    player_menu(bot).map(|m| m.slots()[OFFHAND_SLOT].kind()).unwrap_or(ItemKind::Air)
}

fn raise_shield(bot: &Client, state: &State) {
    if offhand_item(bot) != ItemKind::Shield || state.eating.load(SeqCst) || state.blocking.swap(true, SeqCst) {
        return;
    }
    let Ok(dir) = bot.direction() else { return };
    bot.write_packet(ServerboundUseItem { hand: InteractionHand::OffHand, seq: 0, y_rot: dir.y_rot(), x_rot: dir.x_rot() });
}

/// Returns true if the shield was up.
pub(crate) fn release_shield(bot: &Client, state: &State) -> bool {
    if !state.blocking.swap(false, SeqCst) {
        return false;
    }
    bot.write_packet(ServerboundPlayerAction {
        action: Action::ReleaseUseItem,
        pos: BlockPos::default(),
        direction: Default::default(),
        seq: 0,
    });
    true
}

/// Rough worth of each armor material, about 10 per armor point (diamond and netherite get
/// extra for toughness). Elytra, pumpkins and mob heads aren't listed, so the bot never swaps
/// armor for them, and never takes them off for armor either.
const ARMOR_MATERIALS: [(&str, i32); 8] = [
    ("Leather", 30),
    ("Copper", 40),
    ("Golden", 50),
    ("Chainmail", 50),
    ("Turtle", 60),
    ("Iron", 60),
    ("Diamond", 90),
    ("Netherite", 100),
];

/// How good this item is as armor for `slot`, counting material and enchantments.
/// Each Protection level is worth about one armor point (4% less damage).
fn armor_score(item: &ItemStack, slot: EquipmentSlot, registries: &RegistryHolder) -> Option<i32> {
    if !item.get_component::<Equippable>().is_some_and(|e| e.slot == slot) {
        return None;
    }
    let name = format!("{:?}", item.kind());
    let &(_, mut score) = ARMOR_MATERIALS.iter().find(|(m, _)| name.starts_with(m))?;
    if let Some(enchants) = item.get_component::<Enchantments>() {
        for (enchant, &level) in &enchants.levels {
            score += match enchant.key_owned(registries) {
                Some(EnchantmentKey::Protection) => 10 * level,
                Some(EnchantmentKey::BlastProtection | EnchantmentKey::FireProtection | EnchantmentKey::ProjectileProtection) => 5 * level,
                Some(EnchantmentKey::Unbreaking | EnchantmentKey::Mending | EnchantmentKey::Thorns) => level,
                // Can never be taken off again, so never put it on.
                Some(EnchantmentKey::BindingCurse) => return None,
                _ => 0,
            };
        }
    }
    Some(score)
}

/// Wear the best armor it has, keep a totem (or else a shield) in the off-hand, and repair
/// worn armor when that's turned on. Called every couple of seconds while the bot isn't busy.
pub fn manage_gear(bot: &Client, state: &State) {
    if state.eating.load(SeqCst) || state.blocking.load(SeqCst) || bot.is_mining() {
        return;
    }
    crate::survival::repair_armor_if_needed(bot, state);
    let Some(menu) = player_menu(bot) else { return };
    let slots = menu.slots();
    let inventory = 9..=44;
    if tools_to_hotbar(bot) {
        return;
    }

    // Player inventory slots 5-8 are head, chest, legs, feet.
    let armor_slots = [(5, EquipmentSlot::Head), (6, EquipmentSlot::Chest), (7, EquipmentSlot::Legs), (8, EquipmentSlot::Feet)];
    for (armor_slot, kind) in armor_slots {
        let worn = &slots[armor_slot];
        let Ok((worn_score, best)) = bot.with_registry_holder(|registries| {
            let worn_score = armor_score(worn, kind, registries);
            let best = inventory
                .clone()
                .filter_map(|i| armor_score(&slots[i], kind, registries).map(|s| (s, i)))
                .filter(|&(s, _)| worn_score.is_none_or(|w| s > w))
                .max();
            (worn_score, best)
        }) else {
            return;
        };
        if !worn.is_empty() && worn_score.is_none() {
            continue; // Wearing something special (elytra, pumpkin, cursed); leave it.
        }
        let Some((_, piece)) = best else { continue };
        let Ok(Some(inv)) = bot.open_inventory() else { return };
        // Pick the piece up, click it onto the armor slot (the old piece comes back on the cursor),
        // then drop the old piece where the new one was. Works even with a full inventory.
        inv.left_click(piece);
        inv.left_click(armor_slot);
        if !worn.is_empty() {
            inv.left_click(piece);
        }
        return;
    }

    let wanted = if offhand_item(bot) == ItemKind::TotemOfUndying {
        return;
    } else if let Some(totem) = inventory.clone().find(|&i| slots[i].kind() == ItemKind::TotemOfUndying) {
        Some(totem)
    } else if offhand_item(bot) == ItemKind::Air {
        inventory.clone().find(|&i| slots[i].kind() == ItemKind::Shield)
    } else {
        None
    };
    if let Some(item) = wanted {
        // Off-hand is slot 45 of the player menu.
        swap_slots(bot, item, 45);
    }
}

/// Swap two slots of the bot's own inventory menu with pickup clicks, which works even when
/// a slot is full. (Azalea simulates "swap" clicks with the hotbar number as a menu slot, so
/// its idea of the inventory would be wrong until the server corrected it.)
pub fn swap_slots(bot: &Client, a: usize, b: usize) -> bool {
    let Some(menu) = player_menu(bot) else { return false };
    let b_empty = menu.slots()[b].is_empty();
    let Ok(Some(inv)) = bot.open_inventory() else { return false };
    inv.left_click(a);
    inv.left_click(b);
    if !b_empty {
        inv.left_click(a);
    }
    true
}

/// The bot's own inventory, even while some other container is open
/// (`bot.menu()` would return that container instead).
pub fn player_menu(bot: &Client) -> Option<azalea_inventory::Menu> {
    bot.component::<Inventory>().ok().map(|inv| (*inv.inventory_menu).clone())
}

/// Keep the best pickaxe, axe and shovel in the hotbar, where mining can use them (auto-tool
/// only looks at the hotbar). Moves at most one per call. Returns true if it moved one.
fn tools_to_hotbar(bot: &Client) -> bool {
    use azalea::registry::tags::items::{PICKAXES, SHOVELS};
    let Some(menu) = player_menu(bot) else { return false };
    let slots = menu.slots();
    let hotbar = menu.hotbar_slots_range();
    let rank = |kind: ItemKind| -> i32 {
        let id = kind.to_str().trim_start_matches("minecraft:");
        ["wooden", "golden", "stone", "copper", "iron", "diamond", "netherite"].iter().position(|m| id.starts_with(m)).unwrap_or(0) as i32
    };
    for tag in [&*PICKAXES, &*AXES, &*SHOVELS] {
        let best_in = |range: std::ops::RangeInclusive<usize>| {
            range.filter(|&i| tag.contains(&slots[i].kind())).max_by_key(|&i| rank(slots[i].kind()))
        };
        let in_hotbar = best_in(hotbar.clone()).map(|i| rank(slots[i].kind()));
        let Some(stored) = best_in(9..=35) else { continue };
        if in_hotbar.is_some_and(|r| r >= rank(slots[stored].kind())) {
            continue;
        }
        // Replace the worse tool, else use an empty hotbar slot, else one holding something
        // that isn't gear or food.
        let target = hotbar
            .clone()
            .find(|&i| tag.contains(&slots[i].kind()))
            .or_else(|| hotbar.clone().find(|&i| slots[i].is_empty()))
            .or_else(|| hotbar.clone().rev().find(|&i| !crate::survival::is_kept(&slots[i])));
        let Some(target) = target else { return false };
        return swap_slots(bot, stored, target);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat_mob_classes() {
        assert_eq!(mob_class(EntityKind::Skeleton), MobClass::Ranged);
        assert_eq!(mob_class(EntityKind::Evoker), MobClass::Ranged);
        assert_eq!(mob_class(EntityKind::Creeper), MobClass::Creeper);
        assert_eq!(mob_class(EntityKind::Vindicator), MobClass::Brute);
        assert_eq!(mob_class(EntityKind::Zombie), MobClass::Melee);
    }

    #[test]
    fn combat_kite_distance_bands() {
        use MobClass::*;
        // Archers: rush in weaving, hit when charged, sidestep while recharging.
        assert_eq!(kite_tactic(Ranged, 10., false, true), Tactic::Zigzag);
        assert_eq!(kite_tactic(Ranged, 10., false, false), Tactic::Zigzag);
        assert_eq!(kite_tactic(Ranged, 3., false, true), Tactic::Attack);
        assert_eq!(kite_tactic(Ranged, 3., false, false), Tactic::Strafe);
        // Creepers: a fusing one is always backed away from, near or far.
        assert_eq!(kite_tactic(Creeper, 2., true, true), Tactic::Retreat);
        assert_eq!(kite_tactic(Creeper, 9., true, true), Tactic::Retreat);
        assert_eq!(kite_tactic(Creeper, 3., false, true), Tactic::Attack);
        assert_eq!(kite_tactic(Creeper, 8., false, true), Tactic::Approach);
        assert_eq!(kite_tactic(Creeper, 3., false, false), Tactic::Retreat);
        assert_eq!(kite_tactic(Creeper, 6., false, false), Tactic::Hold);
        // Heavy hitters: in when charged, out while not.
        assert_eq!(kite_tactic(Brute, 3., false, true), Tactic::Attack);
        assert_eq!(kite_tactic(Brute, 2., false, false), Tactic::Retreat);
        assert_eq!(kite_tactic(Brute, 6., false, true), Tactic::Approach);
        // Ordinary mobs come to the bot.
        assert_eq!(kite_tactic(Melee, 4.5, false, true), Tactic::Hold);
        assert_eq!(kite_tactic(Melee, 2., false, false), Tactic::Attack);
    }

    #[test]
    fn combat_kiting_avoids_lava_and_drops() {
        use Ground::*;
        assert!(column_safe([Open, Open, Solid, Solid, Solid]));
        // A two-block drop is fine, a cliff isn't.
        assert!(column_safe([Open, Open, Open, Open, Solid]));
        assert!(!column_safe([Open, Open, Open, Open, Open]));
        // Lava underfoot, or at the bottom of a short drop.
        assert!(!column_safe([Open, Open, Hazard, Solid, Solid]));
        assert!(!column_safe([Open, Open, Open, Hazard, Solid]));
        // A wall in the way, or water to land in.
        assert!(!column_safe([Open, Solid, Solid, Solid, Solid]));
        assert!(column_safe([Open, Open, Open, Water, Solid]));
    }

    #[test]
    fn combat_walk_vectors() {
        let close = |(x, z): (f64, f64), (ex, ez): (f64, f64)| (x - ex).abs() < 1e-9 && (z - ez).abs() < 1e-9;
        // Facing south (+z): forward is +z, left is +x (east).
        assert!(close(walk_vector(0., WalkDirection::Forward), (0., 1.)));
        assert!(close(walk_vector(0., WalkDirection::Left), (1., 0.)));
        assert!(close(walk_vector(0., WalkDirection::Backward), (0., -1.)));
        // Facing west (-x).
        assert!(close(walk_vector(90., WalkDirection::Forward), (-1., 0.)));
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!(close(walk_vector(0., WalkDirection::ForwardRight), (-h, h)));
    }
}
