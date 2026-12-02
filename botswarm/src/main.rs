//! Headless Minecraft 26.3 bots on real Microsoft accounts: a Baritone-style swarm you
//! control from chat or from the botcontrol Fabric mod.
//!
//! Usage: botswarm <server-address> <your-player-name>
//! Bot accounts go in accounts.txt, one Microsoft email per line. Players the owner
//! authorizes (`!auth <name>`) are kept in authorized.txt. Settings are in botswarm.toml.
//! See PROTOCOL.md for every command.

use std::{
    env, fs,
    sync::{Arc, atomic::Ordering::SeqCst},
    time::Duration,
};

use azalea::{prelude::*, swarm::prelude::*};
use parking_lot::Mutex;
use tracing_subscriber::{EnvFilter, Layer, fmt, layer::SubscriberExt, util::SubscriberInitExt};

mod auth;
mod build;
mod cheats;
mod combat;
mod commands;
mod config;
mod craft;
mod elytra;
mod entities;
mod farm;
mod fly;
mod gamemode;
mod guard;
mod inventory;
mod jobs;
mod memory;
mod mine;
mod nav;
mod outbox;
mod pathing;
mod place;
mod schematic;
mod selection;
mod settings;
mod state;
mod supply;
mod survival;
mod upload;
mod waypoints;

use state::{CreativeOverride, Mode, State, SwarmState};

pub const SCHEMATICS: &str = "schematics";

#[tokio::main]
async fn main() -> AppExit {
    let config = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return AppExit::from_code(1);
        }
    };
    init_logging(config);

    let args: Vec<String> = env::args().collect();
    let [_, server, owner] = args.as_slice() else {
        eprintln!("Usage: botswarm <server-address> <your-player-name>");
        return AppExit::from_code(1);
    };
    let emails: Vec<String> = fs::read_to_string("accounts.txt")
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    if emails.is_empty() {
        eprintln!("Put one Microsoft account email per line in accounts.txt first.");
        return AppExit::from_code(1);
    }

    let mut builder = SwarmBuilder::new()
        .set_handler(handle)
        .set_swarm_handler(swarm_handle)
        .add_plugins((
            cheats::CheatsPlugin,
            pathing::SwimPlugin,
            pathing::PlaceMovesPlugin,
            pathing::PathingPlugin,
            flight_speed,
            fly::FlightPlugin,
            elytra::ElytraPlugin,
            memory::MemoryPlugin::new(server),
        ));
    let mut names = Vec::new();
    for email in &emails {
        // First run prints a microsoft.com link per account; after that the login is cached.
        match Account::microsoft(email).await {
            Ok(account) => {
                tracing::info!("signed in {email} as {}", account.username());
                names.push(account.username().to_string());
                builder = builder.add_account_with_state(account, State::default());
            }
            Err(e) => tracing::error!("couldn't sign in {email}: {e}"),
        }
    }
    let Some(leader) = names.first().cloned() else {
        eprintln!("No accounts signed in, so there are no bots to start.");
        return AppExit::from_code(1);
    };
    let _ = fs::create_dir_all(SCHEMATICS);

    let creative = match config.creative.mode {
        config::CreativeMode::Auto => CreativeOverride::Auto,
        config::CreativeMode::On => CreativeOverride::On,
        config::CreativeMode::Off => CreativeOverride::Off,
    };
    builder
        // A few seconds between joins looks less like a bot attack to anti-cheat plugins.
        .join_delay(Duration::from_secs(5))
        .set_swarm_state(SwarmState {
            auth: Arc::new(Mutex::new(auth::Auth::load(owner))),
            leader: leader.into(),
            bots: names.into(),
            supply: Arc::new(Mutex::new(supply::Chests::load())),
            placement: Arc::new(Mutex::new(place::Rules::load())),
            creative: Arc::new((creative as u8).into()),
            ..Default::default()
        })
        .start(server.as_str())
        .await
}

/// Flight speed from botswarm.toml: `creative.fly_speed` scales the base speed, capped at what
/// a vanilla client flies at.
fn flight_speed(app: &mut azalea::app::App) {
    app.insert_resource(fly::FlightSpeed::from_multiplier(config::get().creative.fly_speed));
}

/// Console output plus, if configured, a log file. `RUST_LOG` overrides the configured level.
fn init_logging(config: &config::Config) {
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&config.log.level));
    let console = fmt::layer().with_target(false).with_filter(filter());
    let file = (!config.log.file.is_empty())
        .then(|| fs::OpenOptions::new().create(true).append(true).open(&config.log.file).ok())
        .flatten()
        .map(|f| fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(f)).with_filter(filter()));
    let _ = tracing_subscriber::registry().with(console).with(file).try_init();
}

async fn handle(bot: Client, event: azalea::Event, state: State) -> eyre::Result<()> {
    match event {
        azalea::Event::Chat(chat) => commands::on_chat(&bot, &state, &chat),
        azalea::Event::AddPlayer(info) => {
            // Tell an authorized player who just came online which bots are here, so their mod
            // can list them without asking.
            let swarm = bot.resource::<SwarmState>();
            let name = info.profile.name.to_string();
            let role = swarm.auth.lock().role(&name);
            if bot.username() == *swarm.leader && !swarm.is_bot(&name) && let Some(role) = role {
                outbox::say(&state, format!("/msg {name} {}", commands::bots_line(&swarm, role)));
            }
        }
        azalea::Event::Spawn => jobs::on_spawn(&bot, &state),
        azalea::Event::Death(_) => {
            if let Ok(pos) = bot.position() {
                let _ = waypoints::on_death(pos.into(), &waypoints::dimension(&bot));
            }
        }
        azalea::Event::Tick => on_tick(&bot, &state)?,
        _ => {}
    }
    Ok(())
}

fn on_tick(bot: &Client, state: &State) -> eyre::Result<()> {
    let tick = bot.ticks_connected();
    outbox::flush(bot, state, tick);
    let _ = combat::survive(bot, state, tick);
    // Positions and fight reports only matter when there are other bots to share them with.
    let solo = bot.resource::<SwarmState>().solo();
    if !solo
        && tick.is_multiple_of(10)
        && let Ok(pos) = bot.position()
    {
        bot.resource::<SwarmState>().positions.lock().insert(bot.username(), pos);
    }
    // Eating takes 32 ticks, so checking every 40 never interrupts a bite.
    if tick.is_multiple_of(40) {
        survival::warn_about_health(bot, state)?;
        let mode = state.mode();
        if !matches!(mode, Mode::Build | Mode::Mine | Mode::Farm) {
            combat::manage_gear(bot, state);
        }
        // Jobs eat between steps themselves; otherwise only eat while standing still,
        // because switching slots to mine would cancel the bite.
        let busy_job = matches!(mode, Mode::Mine | Mode::Build | Mode::Give | Mode::Farm);
        if !busy_job && !bot.is_mining() && !bot.is_executing_path() {
            tokio::spawn(survival::eat_if_needed(bot.clone(), state.clone()));
        }
        if !solo && state.mode() == Mode::Idle && !state.fleeing.load(SeqCst) {
            combat::help_allies(bot);
        }
    }
    if tick.is_multiple_of(20) {
        outbox::push_status(bot, state, tick);
    }
    Ok(())
}

async fn swarm_handle(_swarm: Swarm, event: SwarmEvent, _state: SwarmState) -> eyre::Result<()> {
    match event {
        SwarmEvent::Disconnect(account, reason) => {
            tracing::warn!("{} got disconnected ({reason:?}); reconnecting", account.username())
        }
        SwarmEvent::Chat(chat) => tracing::info!(target: "chat", "{}", chat.message().to_ansi()),
        _ => {}
    }
    Ok(())
}
