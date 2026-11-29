//! `guard [radius] [x y z]`: hold an area, fight the hostile mobs that come into it and pick
//! up what they drop. `combat::survive` does the fighting itself; this keeps the bot on its
//! post and walks it to whatever needs attention there.

use std::{collections::HashSet, sync::atomic::Ordering::SeqCst};

use azalea::{
    EntityRef, Vec3,
    ecs::prelude::*,
    entity::{Position, metadata::Item},
    prelude::*,
};

use crate::{
    combat::{self, Hostile, MobClass},
    commands::ReplyTo,
    config, nav,
    outbox::say,
    state::{Mode, State},
    supply, survival,
};

/// Mobs this far above or below the post are someone else's problem (a cave under it).
const GUARD_HEIGHT: f64 = 8.;
/// Melee mobs this close are left to `combat::survive`, which fights from where it stands.
const ENGAGE: f64 = 4.5;
/// A mob that vanished this close was almost certainly killed by the bot.
const KILL_RANGE: f64 = 8.;

/// Whether a position is inside the guarded area: a cylinder around the post.
pub(crate) fn in_area(center: Vec3, radius: f64, p: Vec3) -> bool {
    let (dx, dz) = (p.x - center.x, p.z - center.z);
    dx * dx + dz * dz <= radius * radius && (p.y - center.y).abs() <= GUARD_HEIGHT
}

fn activity(center: Vec3, radius: f64, kills: u32) -> String {
    let s = if kills == 1 { "" } else { "s" };
    format!("guarding {radius:.0} blocks around {:.0} {:.0} {:.0}, {kills} kill{s}", center.x, center.y, center.z)
}

/// Guard the area within `radius` of `center` until another order replaces the job.
pub async fn guard(bot: Client, state: State, job: u64, center: Vec3, radius: f64, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let tell = |msg: &str| match &reply {
        Some(r) => r.send(&state, msg),
        None => say(&state, msg),
    };
    *state.mode.lock() = Mode::Guard;
    let cfg = &config::get().combat;
    let mut kills = 0u32;
    // The mob being fought and how far away it was last seen.
    let mut target: Option<(Entity, f64)> = None;
    let mut skip_items: HashSet<Entity> = HashSet::new();
    let mut warned_gear = false;
    let mut idle = 0u32;
    loop {
        if state.job.load(SeqCst) != job {
            return;
        }
        let Ok(me) = bot.position() else {
            state.end_job(job, false);
            return;
        };
        if let Some((mob, last_dist)) = target {
            let mob = EntityRef::new(bot.clone(), mob);
            if !mob.exists() || !mob.is_alive() {
                if last_dist < KILL_RANGE {
                    kills += 1;
                }
                target = None;
            }
        }
        *state.activity.lock() = activity(center, radius, kills);
        if state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
            continue;
        }

        let equipped = combat::well_equipped(&bot);
        if !equipped && !warned_gear {
            tell("I need a sword and two pieces of armor to fight. Keeping watch from here.");
        }
        warned_gear = !equipped;
        // Hurt: stay on the post and let the bot heal; survive still defends it.
        let healthy = bot.health().is_ok_and(|h| h > combat::flee_below_health() + 4.);
        let mob = if equipped && healthy {
            bot.nearest_entity_by::<&Position, Hostile>(|p: &Position| in_area(center, radius, **p)).ok().flatten()
        } else {
            None
        };
        if let Some(mob) = mob
            && let Ok(pos) = mob.position()
        {
            idle = 0;
            let dist = me.distance_to(pos);
            target = Some((mob.id(), dist));
            // Kiting takes on archers and creepers from further off; melee mobs come to the bot.
            let class = mob.kind().map_or(MobClass::Melee, combat::mob_class);
            let engage = if cfg.kite && class != MobClass::Melee { combat::KITE_RANGE - 2. } else { ENGAGE };
            if dist > engage {
                // Short legs, so a mob that moves is followed rather than chased to where it was.
                nav::go(&bot, &state, nav::Target::Near(pos, 2.5), nav::Opts::walk(3), &keep_going).await;
            } else {
                bot.wait_ticks(5).await;
            }
            continue;
        }

        if cfg.guard_pickup && !supply::inventory_full(&bot) {
            let item = bot
                .nearest_entity_by::<&Position, With<Item>>(|p: &Position| in_area(center, radius, **p))
                .ok()
                .flatten()
                .filter(|i| !skip_items.contains(&i.id()));
            if let Some(item) = item
                && let Ok(pos) = item.position()
            {
                idle = 0;
                nav::go(&bot, &state, nav::Target::Near(pos, 0.5), nav::Opts::walk(8), &keep_going).await;
                bot.wait_ticks(4).await;
                // Still there: out of reach, or not for us (a full stack type); don't loop on it.
                if item.exists() {
                    skip_items.insert(item.id());
                }
                continue;
            }
        }

        // Nothing to do: back to the post.
        let (dx, dz) = (me.x - center.x, me.z - center.z);
        if (dx * dx + dz * dz).sqrt() > 2.5 || (me.y - center.y).abs() > 3. {
            if nav::go(&bot, &state, nav::Target::Near(center, 1.5), nav::Opts::walk(20), &keep_going).await != nav::Outcome::Arrived {
                bot.wait_ticks(20).await;
            }
            continue;
        }
        survival::eat_if_needed(bot.clone(), state.clone()).await;
        // Look around now and then, like a sentry.
        idle += 1;
        if idle.is_multiple_of(6) {
            let _ = bot.set_direction((idle / 6 % 4) as f32 * 90., 0.);
        }
        if idle.is_multiple_of(60) {
            skip_items.clear();
        }
        bot.wait_ticks(10).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_area_is_a_cylinder() {
        let c = Vec3::new(100.5, 64., -20.5);
        assert!(in_area(c, 12., Vec3::new(110., 64., -20.)));
        assert!(in_area(c, 12., Vec3::new(100., 70., -10.)));
        assert!(!in_area(c, 12., Vec3::new(113., 64., -20.5)));
        // Under the post, in a cave: left alone.
        assert!(!in_area(c, 12., Vec3::new(100.5, 50., -20.5)));
        assert!(!in_area(c, 12., Vec3::new(109., 64., -11.)));
    }

    #[test]
    fn guard_activity_line() {
        assert_eq!(activity(Vec3::new(10.4, 64., -3.6), 12., 3), "guarding 12 blocks around 10 64 -4, 3 kills");
        assert_eq!(activity(Vec3::new(0., 70., 0.), 8., 1), "guarding 8 blocks around 0 70 0, 1 kill");
    }
}
