//! Movement tricks the vanilla server trusts the client about (allowed by the server owner).
//!
//! - No-fall: once a fall gets longer than 2 blocks, report "on the ground". The server
//!   resets fall distance whenever the client says it's on the ground, so damage (which
//!   starts at 3 blocks) never builds up. Shorter drops and jumps are reported honestly,
//!   because jump crits need the server to see the bot in the air.
//! - No sprint hunger: never tell the server we started sprinting. Movement speed is
//!   simulated by the client, so the bot still moves at full sprint speed.

use azalea::{
    app::{App, Plugin},
    ecs::prelude::*,
    entity::{LocalEntity, Physics, metadata::Sprinting},
    movement::{send_position, send_sprinting_if_needed, update_pose},
    pathfinder::PathfinderSystems,
    physics::client_movement::ClientMovementState,
    prelude::*,
};

pub struct CheatsPlugin;

impl Plugin for CheatsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            GameTick,
            (
                // After everything that turns sprinting on or off this tick (physics, attacking).
                hide_sprinting.after(update_pose).before(send_sprinting_if_needed),
                claim_on_ground.after(send_sprinting_if_needed).before(send_position),
                // Before the pathfinder, which needs the real value to know when a jump has landed.
                restore_on_ground.after(send_position).before(PathfinderSystems),
            ),
        );
    }
}

/// The real on-ground value, put back after the position packet is sent so the
/// bot's own physics (jumping, falling) keeps working normally.
#[derive(Component)]
struct RealOnGround(bool);

fn hide_sprinting(mut query: Query<(&Sprinting, &mut ClientMovementState)>) {
    for (sprinting, mut movement) in &mut query {
        // Azalea sends "start sprinting" when these differ; keeping them equal means it never does.
        movement.was_sprinting = **sprinting;
    }
}

fn claim_on_ground(mut query: Query<(Entity, &mut Physics), With<LocalEntity>>, mut commands: Commands) {
    for (entity, mut physics) in &mut query {
        commands.entity(entity).insert(RealOnGround(physics.on_ground()));
        if physics.fall_distance > 2. {
            physics.set_on_ground(true);
        }
    }
}

fn restore_on_ground(mut query: Query<(&RealOnGround, &mut Physics)>) {
    for (real, mut physics) in &mut query {
        physics.set_on_ground(real.0);
        physics.set_last_on_ground(real.0);
    }
}
