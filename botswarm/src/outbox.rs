//! Everything the bots say: paced chat, status lines, and status pushed to mod users.

use std::{
    sync::atomic::Ordering::SeqCst,
    time::{Duration, Instant},
};

use azalea::prelude::*;

use crate::{combat, config, gamemode, state::State, survival::is_kept};

/// Queue a chat line (or a `/command`). Long lines are split so each fits in one message.
pub fn say(state: &State, text: impl Into<String>) {
    let text = text.into();
    let mut outbox = state.outbox.lock();
    // A whisper's prefix ("/msg name @bc msg ") has to be repeated on every piece.
    let (prefix, body) = match text.strip_prefix("/msg ").and_then(|rest| rest.split_once(' ')) {
        Some((name, rest)) => {
            let tag = if rest.starts_with("@bc msg ") { "@bc msg " } else { "" };
            (format!("/msg {name} {tag}"), rest.strip_prefix(tag).unwrap_or(rest).to_string())
        }
        None => (String::new(), text.clone()),
    };
    // 256 is the server's limit for the message text; leave room for the prefix.
    let room = 240 - prefix.len().min(60);
    for piece in split_message(&body, room) {
        if outbox.len() >= 40 {
            outbox.pop_front();
        }
        outbox.push_back(format!("{prefix}{piece}"));
    }
}

pub fn split_message(text: &str, room: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        if !current.is_empty() && current.chars().count() + 1 + word.chars().count() > room {
            pieces.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
        // A single word longer than the room (unlikely) gets cut.
        while current.chars().count() > room {
            let cut: String = current.chars().take(room).collect();
            current = current.chars().skip(room).collect();
            pieces.push(cut);
        }
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

/// Vanilla adds 20 to a spam counter per message, takes 1 off per tick and kicks above 200.
/// One message every 22 ticks (the default pace) keeps it falling.
pub fn flush(bot: &Client, state: &State, tick: u64) {
    let last = state.last_sent_tick.load(SeqCst);
    if tick >= last && tick - last < config::get().chat.pace_ticks {
        return;
    }
    if let Some(line) = state.outbox.lock().pop_front() {
        tracing::debug!(bot = %bot.username(), "say: {line}");
        match line.strip_prefix("/msg ").and_then(|rest| rest.split_once(' ')) {
            Some((name, text)) => whisper(bot, name, text),
            None => bot.chat(line),
        }
        state.last_sent_tick.store(tick, SeqCst);
    }
}

/// Send `/msg name text` with its message signed, the way the vanilla client does. Azalea
/// sends every command unsigned, and servers refuse an unsigned `/msg` ("The command had
/// unexpected or missing command argument signatures"). Without a signing key (offline-mode
/// servers) it goes out unsigned, which those servers accept.
fn whisper(bot: &Client, name: &str, text: &str) {
    use std::time::{SystemTime, UNIX_EPOCH};

    use azalea::{
        account::Account,
        chat_signing::ChatSigningSession,
        client_chat::handler::create_signature,
        protocol::packets::game::{
            ServerboundChatCommand, ServerboundChatCommandSigned, s_chat::LastSeenMessagesUpdate,
            s_chat_command_signed::ArgumentSignature,
        },
    };

    // The same clean-up azalea gives chat: no control characters or section signs.
    let text: String = text.chars().filter(|c| !matches!(c, '\x00'..='\x1F' | '\x7F' | '§')).collect();
    let command = format!("msg {name} {text}");
    let timestamp = SystemTime::now();
    let salt = salt();
    let signature = {
        let mut ecs = bot.ecs.write();
        let mut query = ecs.query::<(&Account, &mut ChatSigningSession)>();
        match query.get_mut(&mut ecs, bot.entity) {
            Ok((account, mut session)) if account.certs().is_some() => {
                Some(create_signature(account, &mut session, salt, timestamp, &text))
            }
            _ => None,
        }
    };
    match signature {
        Some(signature) => bot.write_packet(ServerboundChatCommandSigned {
            command,
            timestamp: timestamp.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
            salt,
            // Vanilla's `msg` command calls its signed argument "message".
            argument_signatures: vec![ArgumentSignature { name: "message".into(), signature }],
            last_seen_messages: LastSeenMessagesUpdate::default(),
        }),
        None => bot.write_packet(ServerboundChatCommand { command }),
    }
}

/// A random salt for a signed message.
fn salt() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::time::SystemTime::now())
}

/// Remember a mod user, so status gets pushed to them.
pub fn add_watcher(state: &State, name: &str) {
    let mut watchers = state.watchers.lock();
    watchers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    watchers.push((name.to_string(), Instant::now()));
}

/// Push `@bc st` to mod users when the mode or navigation state changes, and regularly while busy.
pub fn push_status(bot: &Client, state: &State, tick: u64) {
    state.watchers.lock().retain(|(_, since)| since.elapsed() < Duration::from_secs(30 * 60));
    if state.watchers.lock().is_empty() {
        return;
    }
    let mode = mode_label(state);
    let changed = state.pushed_mode.lock().replace(mode) != Some(mode);
    let every = config::get().chat.status_push_secs.max(5) * 20;
    if !changed && (mode == "idle" || !tick.is_multiple_of(every)) {
        return;
    }
    let Ok((_, line)) = status(bot, state) else { return };
    let names: Vec<String> = state.watchers.lock().iter().map(|(n, _)| n.clone()).collect();
    for name in names {
        say(state, format!("/msg {name} {line}"));
    }
}

/// The mode, with fleeing and navigation trouble folded in so a change in either is noticed.
fn mode_label(state: &State) -> &'static str {
    if state.fleeing.load(SeqCst) {
        return "flee";
    }
    match (state.mode().as_str(), state.nav()) {
        (m, crate::state::NavStatus::Ok) => m,
        (_, crate::state::NavStatus::Stuck) => "stuck",
        (m, crate::state::NavStatus::Flying) => match m {
            "build" => "build+fly",
            "goto" => "goto+fly",
            "follow" => "follow+fly",
            other => other,
        },
    }
}

/// One line about what the bot is doing and how it's holding up: (for people, for the mod).
pub fn status(bot: &Client, state: &State) -> eyre::Result<(String, String)> {
    let mode = if state.fleeing.load(SeqCst) { "flee" } else { state.mode().as_str() };
    let mut doing = state.activity.lock().clone();
    if doing.is_empty() {
        doing = match mode {
            "flee" => "running from a mob".into(),
            "follow" => format!("following {}", state.follow_target.lock().clone().unwrap_or_default()),
            m => m.into(),
        };
    }
    let (pos, health, food) = (bot.position()?, bot.health()?, bot.hunger()?.food);
    let loot: i32 = combat::player_menu(bot)
        .map(|m| m.slots()[9..=44].iter().filter(|i| !i.is_empty() && !is_kept(i)).map(|i| i.count()).sum())
        .unwrap_or(0);
    let gm = gamemode::name(bot);
    // What the bot acts like, which can differ from the server's gamemode (`creative on|off`).
    let behaviour = if gamemode::creative(bot) { "creative" } else { "survival" };
    let nav = state.nav().as_str();
    let rate = *state.rate.lock();
    let human = format!(
        "{doing}, {health:.0}/20 health, {food}/20 food, at {:.0} {:.0} {:.0}, carrying {loot} items ({gm}{}{})",
        pos.x,
        pos.y,
        pos.z,
        if behaviour == gm { String::new() } else { format!(", acting {behaviour}") },
        if nav == "ok" { String::new() } else { format!(", {nav}") }
    );
    let mut fields = format!("mode={mode} gm={gm} beh={behaviour} nav={nav} hp={health:.0} food={food} pos={:.0},{:.0},{:.0}", pos.x, pos.y, pos.z);
    if let Some(r) = rate {
        fields.push_str(&format!(" bpm={:.0}", r.per_min));
        if let Some(eta) = r.eta {
            fields.push_str(&format!(" eta={}", eta.as_secs()));
        }
    }
    let machine = format!("@bc st {} {fields} | {doing}, carrying {loot} items", bot.username());
    Ok((human, machine))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_messages_split_on_words() {
        let text = "word ".repeat(100);
        let pieces = split_message(text.trim(), 50);
        assert!(pieces.iter().all(|p| p.chars().count() <= 50));
        assert_eq!(pieces.join(" "), text.trim());
    }

    #[test]
    fn whisper_prefix_is_repeated_on_every_piece() {
        let state = State::default();
        say(&state, format!("/msg Steve @bc msg {}", "x ".repeat(200)));
        let outbox = state.outbox.lock();
        assert!(outbox.len() >= 2);
        assert!(outbox.iter().all(|l| l.starts_with("/msg Steve @bc msg ") && l.chars().count() <= 256));
    }
}
