//! Picking work back up: the order a bot was on before a reconnect, and builds saved to
//! jobs.txt so a restart (or `resume`) carries on with them. The scaffolding each saved
//! build put up is kept in jobs.scaffold, so a resumed build still takes it down at the end.

use std::{fs, sync::atomic::Ordering::SeqCst};

use azalea::{BlockPos, prelude::*};

use crate::{
    commands, config,
    state::{Mode, State},
};

const FILE: &str = "jobs.txt";
/// One scaffold block per line: `x y z command`.
const SCAFFOLD_FILE: &str = "jobs.scaffold";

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
    save_scaffold(command, &[]);
}

fn parse_scaffold(text: &str) -> Vec<(BlockPos, String)> {
    text.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(4, ' ');
            let mut n = || parts.next()?.parse::<i32>().ok();
            let pos = BlockPos::new(n()?, n()?, n()?);
            let command = parts.next()?.trim();
            (!command.is_empty()).then(|| (pos, command.to_string()))
        })
        .collect()
}

fn format_scaffold(entries: &[(BlockPos, String)]) -> String {
    entries.iter().map(|(p, command)| format!("{} {} {} {command}\n", p.x, p.y, p.z)).collect()
}

/// Scaffolding the build started by `command` has put up and not yet taken down.
pub fn scaffold(command: &str) -> Vec<BlockPos> {
    let text = fs::read_to_string(SCAFFOLD_FILE).unwrap_or_default();
    parse_scaffold(&text).into_iter().filter(|(_, c)| c == command).map(|(p, _)| p).collect()
}

/// Record the build's scaffolding (replacing what was recorded for it; empty clears it).
pub fn save_scaffold(command: &str, blocks: &[BlockPos]) {
    let text = fs::read_to_string(SCAFFOLD_FILE).unwrap_or_default();
    let mut entries = parse_scaffold(&text);
    let before = entries.len();
    entries.retain(|(_, c)| c != command);
    if entries.len() == before && blocks.is_empty() {
        return;
    }
    entries.extend(blocks.iter().map(|p| (*p, command.to_string())));
    let result = if entries.is_empty() { fs::remove_file(SCAFFOLD_FILE) } else { fs::write(SCAFFOLD_FILE, format_scaffold(&entries)) };
    if let Err(e) = result {
        tracing::warn!("couldn't save {SCAFFOLD_FILE}: {e}");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffold_lines_round_trip() {
        let key = "build house 10 64 -20 rot=90 mirror=none".to_string();
        let entries = vec![(BlockPos::new(10, 64, -20), key.clone()), (BlockPos::new(-3, -60, 7), "clear 0 0 0 1 1 1".to_string())];
        let text = format_scaffold(&entries);
        assert_eq!(text.lines().next(), Some("10 64 -20 build house 10 64 -20 rot=90 mirror=none"));
        assert_eq!(parse_scaffold(&text), entries);
        // Damaged lines are skipped, not fatal.
        assert_eq!(parse_scaffold("1 2\nx 1 2 build a\n1 2 3 \n4 5 6 build b\n"), vec![(BlockPos::new(4, 5, 6), "build b".to_string())]);
    }
}
