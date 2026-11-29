//! Finding nearby entities without risking a deadlock.
//!
//! Azalea's `nearest_entity_by` reads the bot's world name and then its position while still
//! holding the first read of the world lock. If another task asks for a write in between (the
//! follow loop turning the bot's head, say), the second read waits behind the write and the
//! write waits for the first read: the bot stops ticking and the server times it out. This takes
//! the lock once at a time.

use azalea::{
    EntityRef, Vec3,
    ecs::{
        entity::Entity,
        query::{QueryData, QueryFilter, ROQueryItem},
    },
    entity::Position,
    prelude::*,
    world::WorldName,
};

/// The nearest entity in the bot's world that matches filter `F` and `predicate`, which gets
/// the query data `Q` (for example `&Position`). The predicate must not touch the bot.
pub fn nearest<Q: QueryData, F: QueryFilter>(bot: &Client, predicate: impl Fn(ROQueryItem<'_, '_, Q>) -> bool) -> Option<EntityRef>
where
    for<'w, 's> <<Q as QueryData>::ReadOnly as QueryData>::Item<'w, 's>: Copy,
{
    // Each of these takes and drops the lock by itself.
    let world_name = bot.component::<WorldName>().ok()?.clone();
    let me: Vec3 = bot.position().ok()?;
    let found = {
        let mut ecs = bot.ecs.write();
        let mut query = ecs.query_filtered::<(Entity, &WorldName, &Position, Q), F>();
        query
            .iter(&ecs)
            .filter(|(_, w, _, q)| **w == world_name && predicate(*q))
            .map(|(e, _, p, _)| (e, me.distance_squared_to(**p)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(e, _)| e)
    };
    found.map(|e| bot.entity_ref_for(e))
}
