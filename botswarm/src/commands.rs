//! Reading orders from chat and answering them. See PROTOCOL.md for the full list.

use std::{
    collections::HashMap,
    path::Path,
    str::FromStr,
    sync::{Arc, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use azalea::{BlockPos, Vec3, client_chat::ChatPacket, prelude::*};

use crate::{
    Mode, SCHEMATICS, State, SwarmState, Trip, TripGoal,
    auth::{Role, valid_player_name},
    build, find_player, mine, say,
    schematic::{self, Mirror, Transform},
    start_trip, stop,
    upload::{self, Answer},
};

/// Who to answer, and how.
#[derive(Clone, Debug)]
pub struct ReplyTo {
    pub name: String,
    /// Came by `/msg`, so answer by `/msg`.
    pub whisper: bool,
    /// Came from the mod (`@bc`), so answer in its format.
    pub machine: bool,
}

impl ReplyTo {
    pub fn send(&self, state: &State, text: &str) {
        if self.machine {
            say(state, format!("/msg {} @bc msg {text}", self.name));
        } else if self.whisper {
            say(state, format!("/msg {} {text}", self.name));
        } else {
            say(state, text);
        }
    }

    /// A raw `@bc ...` line for the mod, or `human` for everyone else.
    fn send_either(&self, state: &State, machine: &str, human: &str) {
        if self.machine {
            say(state, format!("/msg {} {machine}", self.name));
        } else {
            self.send(state, human);
        }
    }
}

/// Jobs that several bots work on together, so an order sent to every bot starts one job.
#[derive(Default)]
pub struct SharedJobs {
    builds: HashMap<String, Arc<build::Build>>,
    quotas: HashMap<String, (Arc<mine::Quota>, Instant)>,
}

pub fn bots_line(swarm: &SwarmState, role: Role) -> String {
    format!("@bc bots role={} names={}", role.as_str(), swarm.bots.join(","))
}

/// The sender's real name. Player chat carries a UUID, which can't be faked with a nickname
/// or a chat prefix, so the tab list's name for it wins over the name shown in the text.
fn sender_name(bot: &Client, chat: &ChatPacket) -> Option<String> {
    if let Some(uuid) = chat.sender_uuid()
        && let Ok(tab) = bot.tab_list()
        && let Some(info) = tab.get(&uuid)
    {
        return Some(info.profile.name.to_string());
    }
    chat.split_sender_and_content().0
}

pub fn on_chat(bot: &Client, state: &State, chat: &ChatPacket) {
    let (_, content) = chat.split_sender_and_content();
    let Some(sender) = sender_name(bot, chat) else { return };
    let swarm = bot.resource::<SwarmState>();
    if swarm.is_bot(&sender) {
        return;
    }
    let whisper = chat.is_whisper();
    let text = content.trim();
    let (machine, command) = if whisper {
        match text.strip_prefix("@bc ") {
            Some(rest) => (true, rest.trim()),
            None => (false, text.trim_start_matches('!')),
        }
    } else {
        match text.strip_prefix('!') {
            Some(rest) => (false, rest.trim()),
            None => return,
        }
    };
    let Some(role) = swarm.auth.lock().role(&sender) else {
        if machine {
            say(state, format!("/msg {sender} @bc msg You aren't authorized. Ask {} to send: !auth {sender}", swarm.auth.lock().owner()));
        }
        return;
    };
    let reply = ReplyTo { name: sender.clone(), whisper, machine };
    if machine {
        crate::add_watcher(state, &sender);
    }
    let order = Order { bot, state, swarm: &swarm, reply, role, group: !whisper, sender };
    if let Err(e) = order.run(command) {
        order.reply.send(state, &format!("Error: {e}"));
    }
}

struct Order<'a> {
    bot: &'a Client,
    state: &'a State,
    swarm: &'a SwarmState,
    reply: ReplyTo,
    role: Role,
    /// Sent to every bot in public chat: only the leader acknowledges.
    group: bool,
    sender: String,
}

const HELP: &str = "Commands: status stop come [x y z] | follow [player] | goto x y z / x z / y | mine <blocks|alias> [count] | chop | \
    give [player] | build <file> [x y z] [rot=90] [mirror=lr|fb] | clear x1 y1 z1 x2 y2 z2 | supply add|remove x y z, list, clear | \
    materials <file> | schematics | bots | auth/unauth <player> | authlist";

impl Order<'_> {
    fn is_leader(&self) -> bool {
        self.bot.username() == *self.swarm.leader
    }

    /// Acknowledge a job: every bot when whispered, only the leader for a group order.
    fn ack(&self, text: &str) {
        if !self.group || self.is_leader() {
            let text = if self.group && self.swarm.bots.len() > 1 {
                format!("{text} ({} bots)", self.swarm.bots.len())
            } else {
                text.to_string()
            };
            self.reply.send(self.state, &text);
        }
    }

    /// Answers that would be the same from every bot come only from the leader.
    fn once(&self) -> bool {
        !self.group || self.is_leader()
    }

    fn sender_pos(&self) -> Option<Vec3> {
        find_player(self.bot, &self.sender).and_then(|p| p.position().ok())
    }

    fn run(&self, command: &str) -> eyre::Result<()> {
        let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
        let rest = rest.trim();
        let args: Vec<&str> = rest.split_whitespace().collect();
        let (bot, state) = (self.bot, self.state);
        match word.to_ascii_lowercase().as_str() {
            "help" if self.once() => self.reply.send(state, HELP),
            "bots" | "hello" if self.once() => {
                say(state, format!("/msg {} {}", self.sender, bots_line(self.swarm, self.role)));
            }
            "status" => {
                let (human, machine) = crate::status(bot, state)?;
                self.reply.send_either(state, &machine, &human);
            }
            "stop" => {
                stop(bot, state);
                self.ack("Stopped.");
            }
            "come" => {
                let target = match parse_coords(&args)? {
                    Some(Coords::Xyz(x, y, z)) => Vec3::new(x as f64 + 0.5, y as f64, z as f64 + 0.5),
                    Some(_) => eyre::bail!("come takes x y z, or nothing to come to you"),
                    // Bots only see players within view distance; far away, send coordinates.
                    None => self.sender_pos().ok_or_else(|| eyre::eyre!("I can't see you. Send your coordinates: come x y z"))?,
                };
                self.trip(TripGoal::Near(target), false, "On my way.");
            }
            "goto" => {
                let goal = match parse_coords(&args)? {
                    Some(Coords::Xyz(x, y, z)) => TripGoal::Block(BlockPos::new(x, y, z)),
                    Some(Coords::Xz(x, z)) => TripGoal::XZ(x, z),
                    Some(Coords::Y(y)) => TripGoal::Y(y),
                    None => eyre::bail!("goto x y z, goto x z, or goto y"),
                };
                self.trip(goal, true, "Going there.");
            }
            "follow" => {
                let target = args.first().map_or(self.sender.as_str(), |s| s);
                if !valid_player_name(target) {
                    eyre::bail!("that isn't a player name");
                }
                if find_player(bot, target).is_none() {
                    eyre::bail!("I can't see {target}");
                }
                stop(bot, state);
                *state.follow_target.lock() = Some(target.to_string());
                *state.mode.lock() = Mode::Follow;
                self.ack(&format!("Following {target}."));
            }
            "chop" => self.mine("logs", None)?,
            "mine" => {
                let Some(targets) = args.first() else { eyre::bail!("mine <blocks or alias> [count], e.g. mine diamonds 10") };
                let count = args.get(1).map(|c| c.parse::<u32>()).transpose().map_err(|_| eyre::eyre!("count must be a number"))?;
                self.mine(targets, count)?;
            }
            "give" => {
                let to = args.first().map_or(self.sender.clone(), |s| s.to_string());
                let job = stop(bot, state);
                self.ack(&format!("Bringing {to} what I've got."));
                tokio::spawn(crate::give_items(bot.clone(), state.clone(), job, to, self.reply.clone()));
            }
            "build" => self.build(&args)?,
            "clear" => {
                let n: Vec<i32> = args.iter().map(|a| a.parse()).collect::<Result<_, _>>().map_err(|_| eyre::eyre!("clear x1 y1 z1 x2 y2 z2"))?;
                let [x1, y1, z1, x2, y2, z2] = n[..] else { eyre::bail!("clear x1 y1 z1 x2 y2 z2") };
                let (a, b) = (BlockPos::new(x1, y1, z1), BlockPos::new(x2, y2, z2));
                let volume = ((x1 - x2).abs() + 1) as i64 * ((y1 - y2).abs() + 1) as i64 * ((z1 - z2).abs() + 1) as i64;
                if volume > 2_000_000 {
                    eyre::bail!("that box is {volume} blocks; keep it under 2 million");
                }
                let key = format!("clear {a:?} {b:?}");
                let job = self.shared_build(&key, || Ok(build::Build::clear_box(a, b)))?;
                self.start_build(job, &format!("Clearing {volume} blocks."));
            }
            "supply" => self.supply(&args)?,
            "materials" if self.once() => {
                let summary = show_materials(rest)?;
                self.reply.send(state, &summary);
            }
            "schematics" if self.once() => {
                let names = list_schematics();
                self.reply.send_either(
                    state,
                    &format!("@bc schem {}", names.join(",")),
                    &if names.is_empty() { "No schematics yet.".into() } else { format!("Schematics: {}", names.join(", ")) },
                );
            }
            "auth" | "unauth" | "authlist" if self.role != Role::Owner => {
                if self.once() {
                    eyre::bail!("only {} can change who controls the bots", self.swarm.auth.lock().owner());
                }
            }
            "auth" if self.once() => {
                let Some(name) = args.first() else { eyre::bail!("auth <player>") };
                if !self.swarm.auth.lock().add(name)? {
                    eyre::bail!("that isn't a player name");
                }
                self.reply.send(state, &format!("{name} can now control the bots."));
                // Let their mod know about the bots right away.
                say(state, format!("/msg {name} {}", bots_line(self.swarm, Role::User)));
            }
            "unauth" if self.once() => {
                let Some(name) = args.first() else { eyre::bail!("unauth <player>") };
                let removed = self.swarm.auth.lock().remove(name)?;
                self.reply.send(state, &if removed { format!("{name} can no longer control the bots.") } else { format!("{name} wasn't on the list.") });
            }
            "authlist" if self.once() => {
                let users: Vec<String> = self.swarm.auth.lock().users().map(String::from).collect();
                self.reply.send_either(
                    state,
                    &format!("@bc auth {}", users.join(",")),
                    &if users.is_empty() { "Only you control the bots.".into() } else { format!("Authorized: {}", users.join(", ")) },
                );
            }
            // Uploads come by whisper from the mod, to one bot; all bots share the folder.
            "ub" if self.reply.machine => {
                let id = args.first().copied().unwrap_or_default().to_string();
                let answer = self.swarm.uploads.lock().begin(&args, Path::new(SCHEMATICS));
                self.upload_answer(&id, answer);
            }
            "uc" if self.reply.machine => {
                if let [id, index, data] = args[..] {
                    self.swarm.uploads.lock().chunk(id, index, data);
                }
            }
            "ue" if self.reply.machine => {
                let id = args.first().copied().unwrap_or_default();
                let answer = self.swarm.uploads.lock().end(id, Path::new(SCHEMATICS));
                self.upload_answer(id, answer);
            }
            _ if self.once() && !self.group => self.reply.send(state, "I don't know that command. Send help for the list."),
            _ => {}
        }
        Ok(())
    }

    fn upload_answer(&self, id: &str, answer: Answer) {
        let line = match answer {
            Answer::Quiet => return,
            Answer::Ok => format!("@bc up ok {id}"),
            Answer::Need(missing) => {
                format!("@bc up need {id} {}", missing.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(","))
            }
            Answer::Err(reason) => format!("@bc up err {id} {reason}"),
        };
        say(self.state, format!("/msg {} {line}", self.sender));
    }

    fn trip(&self, goal: TripGoal, dig: bool, ack: &str) {
        stop(self.bot, self.state);
        let trip = Trip { goal, dig, reply: (!self.group || self.is_leader()).then(|| self.reply.clone()) };
        start_trip(self.bot, self.state, &trip);
        *self.state.trip.lock() = Some(trip);
        if dig {
            *self.state.mode.lock() = Mode::Goto;
        }
        self.ack(ack);
    }

    fn mine(&self, targets: &str, count: Option<u32>) -> eyre::Result<()> {
        let targets = Arc::new(mine::Targets::parse(targets).map_err(|e| eyre::eyre!(e))?);
        // Every bot that gets the same order within a few seconds shares one count.
        let key = format!("{} {count:?}", targets.label);
        let quota = {
            let mut shared = self.swarm.shared.lock();
            shared.quotas.retain(|_, (q, at)| at.elapsed() < Duration::from_secs(10) || !q.done());
            match shared.quotas.get(&key) {
                Some((q, at)) if at.elapsed() < Duration::from_secs(10) => q.clone(),
                _ => {
                    let q = Arc::new(mine::Quota::new(count));
                    shared.quotas.insert(key, (q.clone(), Instant::now()));
                    q
                }
            }
        };
        let job = stop(self.bot, self.state);
        *self.state.mode.lock() = Mode::Mine;
        let what = match count {
            Some(n) => format!("Mining {n} {}.", targets.label),
            None => format!("Mining {}.", targets.label),
        };
        self.ack(&what);
        let reply = (!self.group || self.is_leader()).then(|| self.reply.clone());
        tokio::spawn(mine::run(self.bot.clone(), self.state.clone(), job, targets, quota, reply));
        Ok(())
    }

    fn build(&self, args: &[&str]) -> eyre::Result<()> {
        let Some(file) = args.first() else { eyre::bail!("build <file> [x y z] [rot=0|90|180|270] [mirror=none|lr|fb]") };
        let name = file.trim_end_matches(".litematic");
        if !upload::valid_name(name) {
            eyre::bail!("send a file name from the schematics folder, like: build house");
        }
        let mut transform = Transform::default();
        let mut coords = Vec::new();
        for arg in &args[1..] {
            if let Some(r) = arg.strip_prefix("rot=") {
                transform.quarter_turns = match r {
                    "0" => 0,
                    "90" => 1,
                    "180" => 2,
                    "270" | "-90" => 3,
                    _ => eyre::bail!("rot must be 0, 90, 180 or 270"),
                };
            } else if let Some(m) = arg.strip_prefix("mirror=") {
                transform.mirror = match m {
                    "none" => Mirror::None,
                    "lr" => Mirror::LeftRight,
                    "fb" => Mirror::FrontBack,
                    _ => eyre::bail!("mirror must be none, lr or fb"),
                };
            } else {
                coords.push(*arg);
            }
        }
        let origin = match parse_coords(&coords)? {
            Some(Coords::Xyz(x, y, z)) => BlockPos::new(x, y, z),
            Some(_) => eyre::bail!("the build origin needs x y z"),
            None => BlockPos::from(self.sender_pos().ok_or_else(|| eyre::eyre!("I can't see you; add the origin: build {name} x y z"))?),
        };
        let path = format!("{SCHEMATICS}/{name}.litematic");
        if !Path::new(&path).exists() {
            eyre::bail!("there's no {name}.litematic; upload it with the mod or copy it into the schematics folder");
        }
        let key = format!("{name} {origin:?} {transform:?}");
        let job = self.shared_build(&key, || {
            let (plan, unknown) = schematic::load_plan(&path, origin, transform)?;
            if !unknown.is_empty() {
                self.reply.send(self.state, &format!("Skipping blocks this version doesn't know: {}", unknown.join(", ")));
            }
            Ok(build::Build::new(name.to_string(), plan))
        })?;
        let total = job.total();
        self.start_build(job, &format!("Building {name} at {} {} {} ({total} blocks to check).", origin.x, origin.y, origin.z));
        Ok(())
    }

    /// Join the matching build in progress, or start it.
    fn shared_build(&self, key: &str, make: impl FnOnce() -> eyre::Result<build::Build>) -> eyre::Result<Arc<build::Build>> {
        let mut shared = self.swarm.shared.lock();
        shared.builds.retain(|_, b| !b.finished());
        if let Some(b) = shared.builds.get(key) {
            return Ok(b.clone());
        }
        let b = Arc::new(make()?);
        shared.builds.insert(key.to_string(), b.clone());
        Ok(b)
    }

    fn start_build(&self, job_data: Arc<build::Build>, ack: &str) {
        let job = stop(self.bot, self.state);
        *self.state.mode.lock() = Mode::Build;
        self.ack(ack);
        let reply = (!self.group || self.is_leader()).then(|| self.reply.clone());
        tokio::spawn(build::run(self.bot.clone(), self.state.clone(), job, job_data, reply));
    }

    fn supply(&self, args: &[&str]) -> eyre::Result<()> {
        if !self.once() {
            return Ok(());
        }
        let pos = || -> eyre::Result<BlockPos> {
            match parse_coords(&args[1..])? {
                Some(Coords::Xyz(x, y, z)) => Ok(BlockPos::new(x, y, z)),
                _ => eyre::bail!("supply add|remove x y z"),
            }
        };
        let mut chests = self.swarm.supply.lock();
        let text = match args.first().copied() {
            Some("add") => {
                let p = pos()?;
                chests.add(p)?;
                format!("Supply chest added at {} {} {} ({} total).", p.x, p.y, p.z, chests.list().len())
            }
            Some("remove") => {
                let p = pos()?;
                if chests.remove(p)? { "Supply chest removed.".into() } else { "That wasn't a supply chest.".into() }
            }
            Some("clear") => {
                chests.clear()?;
                "Supply chests cleared.".into()
            }
            Some("list") | None => {
                let list: Vec<String> = chests.list().iter().map(|p| format!("{} {} {}", p.x, p.y, p.z)).collect();
                if list.is_empty() { "No supply chests. Add one: supply add x y z".into() } else { format!("Supply chests: {}", list.join("; ")) }
            }
            _ => eyre::bail!("supply add|remove x y z, supply list, supply clear"),
        };
        self.reply.send(self.state, &text);
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
enum Coords {
    Xyz(i32, i32, i32),
    Xz(i32, i32),
    Y(i32),
}

/// Whole-block coordinates; decimals (from F3) are floored. `~` isn't supported: the bot can't
/// know where the sender is standing unless it can see them.
fn parse_coords(args: &[&str]) -> eyre::Result<Option<Coords>> {
    let n: Vec<i32> = args
        .iter()
        .map(|a| f64::from_str(a).map(|v| v.floor() as i32))
        .collect::<Result<_, _>>()
        .map_err(|_| eyre::eyre!("coordinates must be numbers"))?;
    Ok(match n[..] {
        [] => None,
        [y] => Some(Coords::Y(y)),
        [x, z] => Some(Coords::Xz(x, z)),
        [x, y, z] => Some(Coords::Xyz(x, y, z)),
        _ => eyre::bail!("too many numbers"),
    })
}

fn list_schematics() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(SCHEMATICS)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".litematic").map(String::from))
        .collect();
    names.sort();
    names
}

/// Read schematics/<name>.litematic, print and save its full material list, and return a
/// one-line summary for chat.
fn show_materials(name: &str) -> eyre::Result<String> {
    let name = name.trim().trim_end_matches(".litematic");
    if !upload::valid_name(name) {
        eyre::bail!("send a file name from the schematics folder, like: materials house");
    }
    let materials = schematic::load_materials(&format!("{SCHEMATICS}/{name}.litematic"))?;
    let list: String = materials.iter().map(|(item, n)| format!("{n:>6}  {}\n", item.trim_start_matches("minecraft:"))).collect();
    println!("Material list for {name}:\n{list}");
    let list_file = format!("{SCHEMATICS}/{name}.materials.txt");
    std::fs::write(&list_file, &list)?;
    let total: u32 = materials.iter().map(|(_, n)| n).sum();
    let top: Vec<String> = materials.iter().take(6).map(|(item, n)| format!("{n} {}", item.trim_start_matches("minecraft:"))).collect();
    Ok(format!("{name}: {total} items, {} kinds. Most: {}. Full list in {list_file}", materials.len(), top.join(", ")))
}

/// The job counter, for jobs that check whether they've been replaced.
pub fn current(state: &State, job: u64) -> bool {
    state.job.load(SeqCst) == job && !state.fleeing.load(SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_parse_like_baritone() {
        assert_eq!(parse_coords(&[]).unwrap(), None);
        assert_eq!(parse_coords(&["64"]).unwrap(), Some(Coords::Y(64)));
        assert_eq!(parse_coords(&["10", "-20"]).unwrap(), Some(Coords::Xz(10, -20)));
        assert_eq!(parse_coords(&["10.7", "64", "-0.5"]).unwrap(), Some(Coords::Xyz(10, 64, -1)));
        assert!(parse_coords(&["a"]).is_err());
        assert!(parse_coords(&["1", "2", "3", "4"]).is_err());
    }
}
