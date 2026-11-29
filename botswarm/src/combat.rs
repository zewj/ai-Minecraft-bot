//! Staying alive: fight or flee, crits, armor, totem and shield.

use std::{sync::atomic::Ordering::SeqCst, time::Duration};

use azalea::{
    BlockPos, Vec3,
    attack::TicksSinceLastAttack,
    entity::inventory::Inventory,
    ecs::prelude::*,
    entity::{
        Dead, LocalEntity, Position,
        metadata::{
            AbstractMonster, AbstractPiglin, Creaking, Creeper, Enderman, Hoglin, MagmaCube, Phantom, PiglinBrute, Slime,
            Aggressive, Warden, ZombifiedPiglin, Skeleton, Stray, Bogged, Parched, Pillager, Witch, Blaze, Breeze, Ghast,
        },
    },
    pathfinder::{
        PathfinderOpts,
        goals::{Goal, RadiusGoal},
    },
    prelude::*,
    protocol::{
        packets::game::{
            ServerboundPlayerAction, ServerboundUseItem,
            s_interact::InteractionHand,
            s_player_action::Action,
        },
    },
    registry::{
        builtin::ItemKind,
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

use crate::{nav::clear_path, outbox::say, state::State};

/// Mobs worth fighting. Endermen, piglins and zombified piglins are left alone: hitting one
/// angers it (or its whole group). Creaking can't be hurt by hits and a Warden can't be beaten.
/// Piglin brutes are always hostile, so they're added back.
type Hostile = (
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
fn flee_below_health() -> f32 {
    crate::config::get().combat.flee_below_health
}
const CREEPER_PANIC_RANGE: f64 = 6.;
const DANGER_RANGE: f64 = 10.;
/// A flee keeps going while a hostile is this close and the bot is still on the move.
const SAFE_RANGE: f64 = 14.;
const REACH: f64 = 3.5;
const SHIELD_RANGE: f64 = 5.;

/// Runs every tick.
pub fn survive(bot: &Client, state: &State, tick: u64) -> eyre::Result<()> {
    // Creative players can't be hurt by mobs, and a flying bot would only fight its route.
    if crate::gamemode::creative(bot) || crate::fly::is_flying(bot) {
        state.fleeing.store(false, SeqCst);
        return Ok(());
    }
    let me = bot.position()?;
    let health = bot.health()?;
    if health <= 0. {
        state.fleeing.store(false, SeqCst);
        state.blocking.store(false, SeqCst);
        return Ok(());
    }
    let hostile_within = |range: f64| bot.nearest_entity_by::<&Position, Hostile>(move |p: &Position| me.distance_to(**p) < range);
    let creeper = bot.nearest_entity_by::<&Position, (With<Creeper>, Without<Dead>)>(|p: &Position| {
        me.distance_to(**p) < CREEPER_PANIC_RANGE
    })?;
    let ranged_within =
        |range: f64| bot.nearest_entity_by::<&Position, Ranged>(move |p: &Position| me.distance_to(**p) < range);
    let equipped = well_equipped(bot);
    let hurt = health <= flee_below_health();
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
        if state.mode() == crate::state::Mode::Idle {
            clear_path(bot);
        }
    }

    // While actually running, keep running. Standing still (cornered, or no escape path found)
    // means fighting back is the only option left, even when hurt.
    if state.fleeing.load(SeqCst) && bot.is_executing_path() {
        release_shield(bot, state);
        return Ok(());
    }
    let Some(enemy) = hostile_within(SHIELD_RANGE)? else {
        // Nothing close, but an archer is drawing on us: face it with the shield up to block arrows.
        // Only while standing still (turning would steer a walk off course), only when geared up
        // (a raised shield blocks eating and putting on armor), and only while it's actually
        // aiming, so a skeleton behind a wall doesn't keep the shield up forever.
        let can_block = equipped && !bot.is_executing_path() && !bot.is_mining();
        let archer = if can_block {
            bot.nearest_entity_by::<(&Position, &Aggressive), Ranged>(move |(p, aiming): (&Position, &Aggressive)| {
                **aiming && me.distance_to(**p) < RANGED_RANGE
            })?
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
        return Ok(());
    };
    // Let the other bots know there's a fight here.
    let swarm = bot.resource::<crate::state::SwarmState>();
    if !swarm.solo() {
        swarm.under_attack.lock().insert(bot.username(), (me, std::time::Instant::now()));
    }
    let in_reach = enemy.position().is_ok_and(|p| me.distance_to(p) < REACH);
    if !in_reach {
        // Start the next crit attempt fresh, not with jumps left over from an earlier fight.
        state.crit_jumps.store(0, SeqCst);
    }

    if bot.has_attack_cooldown() || !in_reach {
        raise_shield(bot, state);
        return Ok(());
    }
    // Can't swing while blocking; drop the shield this tick and hit on the next.
    if release_shield(bot, state) {
        return Ok(());
    }
    // Switching items mid-bite cancels eating, and mid-mine wastes the log.
    if !state.eating.load(SeqCst) && !bot.is_mining() && equip_best_weapon(bot) {
        // The server resets attack charge when the held item changes, so wait a full charge.
        if let Some(mut ticks) = bot.ecs.write().get_mut::<TicksSinceLastAttack>(bot.entity) {
            ticks.0 = 0;
        }
        return Ok(());
    }
    enemy.look_at()?;
    if !ready_for_crit(bot, state) {
        return Ok(());
    }
    state.crit_jumps.store(0, SeqCst);
    enemy.attack();
    Ok(())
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
fn well_equipped(bot: &Client) -> bool {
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
fn release_shield(bot: &Client, state: &State) -> bool {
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

/// Wear the best armor it has, and keep a totem (or else a shield) in the off-hand.
/// Called every couple of seconds while the bot isn't busy.
pub fn manage_gear(bot: &Client, state: &State) {
    if state.eating.load(SeqCst) || state.blocking.load(SeqCst) || bot.is_mining() {
        return;
    }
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
