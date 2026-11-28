//! Picking work back up: the order a bot was on before a reconnect, and builds saved to
//! jobs.txt so a restart (or `resume`) carries on with them.

use std::{fs, sync::atomic::Ordering::SeqCst};

use azalea::prelude::*;

use crate::{
    commands, config,
    state::{Mode, State},
};

const FILE: &str = "jobs.txt";

/// Saved builds: (who asked, the command that started it).
pub fn saved() -> Vec<(String, String)> {
    fs::read_to_string(FILE)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (who, command) = l.split_once(' ')?;
            Some((who.to_string(), command.trim().to_string()))
        })
        .collect()
}

fn write(list: &[(String, String)]) {
    let text: String = list.iter().map(|(who, cmd)| format!("{who} {cmd}\n")).collect();
    if let Err(e) = fs::write(FILE, text) {
        tracing::warn!("couldn't save {FILE}: {e}");
    }
}

/// Remember a build until it finishes.
pub fn save(requester: &str, command: &str) {
    let mut list = saved();
    if !list.iter().any(|(_, c)| c == command) {
        list.push((requester.to_string(), command.to_string()));
        write(&list);
    }
}

/// The build finished (or was cancelled for good).
pub fn forget(command: &str) {
    let mut list = saved();
    let before = list.len();
    list.retain(|(_, c)| c != command);
    if list.len() != before {
        write(&list);
    }
}

/// After every (re)spawn: carry on with the interrupted order, or on the first spawn of the
/// run, with saved builds.
pub fn on_spawn(bot: &Client, state: &State) {
    let first = !state.spawned_once.swap(true, SeqCst);
    // An order on record means the connection (or the bot's life) cut a job short: start it
    // again. Re-running it replaces whatever is left of the old job.
    if let Some(order) = state.order.lock().clone() {
        tracing::info!(bot = %bot.username(), command = %order.command, "resuming the interrupted order");
        commands::replay(bot, state, order);
        return;
    }
    if first && state.mode() == Mode::Idle && config::get().build.auto_resume {
        resume_saved(bot, state);
    }
}

/// Start every saved build on this bot (the bots of one swarm all join the same build).
pub fn resume_saved(bot: &Client, state: &State) -> usize {
    let list = saved();
    // One job per bot: the first saved build. The rest follow when it's done.
    if let Some((who, command)) = list.first() {
        tracing::info!(bot = %bot.username(), %command, "resuming saved build");
        commands::replay_as(bot, state, who, command);
    }
    list.len()
}
