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
    SCHEMATICS,
    auth::{Role, valid_player_name},
    build, craft, elytra, farm, gamemode, guard, inventory, jobs, memory, mine, selection, settings, waypoints,
    nav::{self, Opts, Target, find_player, stop},
    outbox::{self, add_watcher, say},
    schematic::{self, Mirror, Transform},
    state::{CreativeOverride, Mode, SavedOrder, State, SwarmState},
    supply, survival,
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

impl SharedJobs {
    pub fn builds(&self) -> impl Iterator<Item = &Arc<build::Build>> {
        self.builds.values()
    }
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
        add_watcher(state, &sender);
    }
    // Uploads are noisy; everything else is worth a log line.
    if !command.starts_with("uc ") {
        tracing::info!(bot = %bot.username(), %sender, "order: {command}");
    }
    let order = Order { bot, state, swarm: &swarm, reply, role, group: !whisper, sender };
    if let Err(e) = order.run(command) {
        order.reply.send(state, &format!("Error: {e}"));
    }
}

/// Run a remembered order again (after a reconnect).
pub fn replay(bot: &Client, state: &State, saved: SavedOrder) {
    let swarm = bot.resource::<SwarmState>();
    let sender = saved.reply.name.clone();
    let order = Order { bot, state, swarm: &swarm, reply: saved.reply, role: saved.role, group: false, sender };
    if let Err(e) = order.run(&saved.command) {
        tracing::warn!(bot = %bot.username(), "couldn't resume `{}`: {e}", saved.command);
    }
}

/// Run a saved build command on behalf of whoever started it.
pub fn replay_as(bot: &Client, state: &State, who: &str, command: &str) {
    let swarm = bot.resource::<SwarmState>();
    let role = swarm.auth.lock().role(who).unwrap_or(Role::User);
    let reply = ReplyTo { name: who.to_string(), whisper: true, machine: false };
    replay(bot, state, SavedOrder { command: command.to_string(), reply, role });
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

const HELP: &str = "Commands: status stop pause unpause come [x y z] | follow [player] | goto x y z / x z / y / player <name> / <block> | \
    axis | surface | runaway [n] | thisway <n> | explore [x z] | elytra x z [y] | home, sethome [x y z] | wp save|goto|list|delete <name> | \
    find <block> | memory | mine <blocks|alias> [count] | mine here [branch|strip] [dir] | mine stairs y=<level> | tunnel [h w d] | chop | \
    farm [radius] | guard [radius] [x y z] | give [player] | deposit [all [except gear,food]] [item] [count] [in <chest>] | \
    withdraw <item|all> [count] [from <chest>] | sort | craft <item> [count] | smelt [item] [count] | \
    build <file> [x y z] [rot=90] [mirror=lr|fb] | build preview <file> | sel ... (help sel) | clear x1 y1 z1 x2 y2 z2 | resume | buildinfo | \
    supply add [name] x y z, remove, list, clear | creative auto|on|off | set [key] [value] | materials <file> | schematics | bots | \
    auth/unauth <player> | authlist";

impl Order<'_> {
    fn is_leader(&self) -> bool {
        self.bot.username() == *self.swarm.leader
    }

    /// Acknowledge a job: every bot when whispered, only the leader for a group order.
    fn ack(&self, text: &str) {
        if self.once() {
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

    /// Who hears about a job's progress: the sender, through one bot only for group orders.
    fn job_reply(&self) -> Option<ReplyTo> {
        self.once().then(|| self.reply.clone())
    }

    fn sender_pos(&self) -> Option<Vec3> {
        find_player(self.bot, &self.sender).and_then(|p| p.position().ok())
    }

    /// Cancel the current job and start a new one, remembered so a reconnect can resume it.
    fn new_job(&self, command: &str, mode: Mode) -> u64 {
        let job = stop(self.bot, self.state);
        *self.state.mode.lock() = mode;
        *self.state.order.lock() = Some(SavedOrder { command: command.to_string(), reply: self.reply.clone(), role: self.role });
        job
    }

    fn run(&self, command: &str) -> eyre::Result<()> {
        let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
        let rest = rest.trim();
        let args: Vec<&str> = rest.split_whitespace().collect();
        let (bot, state) = (self.bot, self.state);
        match word.to_ascii_lowercase().as_str() {
            "help" if self.once() && args.first().is_some_and(|a| a.eq_ignore_ascii_case("sel")) => self.reply.send(state, selection::HELP),
            "help" if self.once() => self.reply.send(state, HELP),
            "bots" | "hello" if self.once() => {
                say(state, format!("/msg {} {}", self.sender, bots_line(self.swarm, self.role)));
            }
            "status" => {
                let (human, machine) = outbox::status(bot, state)?;
                self.reply.send_either(state, &machine, &human);
            }
            "stop" => {
                let job = stop(bot, state);
                // Come down gently: dropping from height would hurt a survival bot allowed to fly.
                let (bot, state) = (bot.clone(), state.clone());
                tokio::spawn(async move { crate::fly::land_safely(&bot, &|| state.job.load(SeqCst) == job).await });
                self.ack("Stopped.");
            }
            "come" => {
                let target = match parse_coords(&args)? {
                    Some(Coords::Xyz(x, y, z)) => Vec3::new(x as f64 + 0.5, y as f64, z as f64 + 0.5),
                    Some(_) => eyre::bail!("come takes x y z, or nothing to come to you"),
                    // Bots only see players within view distance; far away, send coordinates.
                    None => self.sender_pos().ok_or_else(|| eyre::eyre!("I can't see you. Send your coordinates: come x y z"))?,
                };
                // Remember the coordinates, not "to me", so a reconnect goes to the same place.
                let command = format!("come {} {} {}", target.x.floor(), target.y.floor(), target.z.floor());
                let job = self.new_job(&command, Mode::Goto);
                self.ack("On my way.");
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Near(target, 2.), Opts::walk(0), self.job_reply()));
            }
            "goto" if args.first().is_some_and(|a| a.eq_ignore_ascii_case("player")) => {
                let Some(&name) = args.get(1) else { eyre::bail!("goto player <name>") };
                if !valid_player_name(name) {
                    eyre::bail!("that isn't a player name");
                }
                let Some(at) = find_player(bot, name).and_then(|p| p.position().ok()) else {
                    eyre::bail!("I can't see {name}; send their coordinates: goto x y z")
                };
                let job = self.new_job(&format!("goto player {name}"), Mode::Goto);
                self.ack(&format!("Going to {name}."));
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Near(at, 2.), Opts::job(0), self.job_reply()));
            }
            // `goto <block>`: one word that isn't a number.
            "goto" if args.len() == 1 && args[0].parse::<f64>().is_err() => {
                let name = args[0].to_ascii_lowercase();
                let job = self.new_job(&format!("goto {name}"), Mode::Goto);
                self.ack(&format!("Looking for {name}."));
                tokio::spawn(memory::goto_block(bot.clone(), state.clone(), job, name, self.job_reply()));
            }
            "find" if self.once() => {
                let Some(name) = args.first() else { eyre::bail!("find <block>") };
                self.reply.send(state, &memory::find_line(bot, name)?);
            }
            "memory" if self.once() => self.reply.send(state, &memory::memory_line()),
            "explore" => {
                let origin = match parse_coords(&args)? {
                    Some(Coords::Xz(x, z)) => (x, z),
                    None => {
                        let here = BlockPos::from(bot.position()?);
                        (here.x, here.z)
                    }
                    Some(_) => eyre::bail!("explore [x z]"),
                };
                // Remembered with its centre, so a reconnect keeps the same spiral.
                let job = self.new_job(&format!("explore {} {}", origin.0, origin.1), Mode::Goto);
                self.ack("Exploring.");
                tokio::spawn(memory::explore(bot.clone(), state.clone(), job, Some(origin), self.job_reply()));
            }
            "tunnel" => {
                let size = mine::parse_tunnel_size(&args).map_err(|e| eyre::eyre!(e))?;
                let job = self.new_job(command, Mode::Mine);
                self.ack("Tunnelling.");
                tokio::spawn(mine::tunnel(bot.clone(), state.clone(), job, size, self.job_reply()));
            }
            "elytra" => {
                let n: Vec<i32> = args.iter().map(|a| a.parse::<f64>().map(|v| v.floor() as i32)).collect::<Result<_, _>>().map_err(|_| eyre::eyre!("elytra x z [y]"))?;
                let (x, z, y) = match n[..] {
                    [x, z] => (x, z, None),
                    [x, z, y] => (x, z, Some(y)),
                    _ => eyre::bail!("elytra x z [y]"),
                };
                if !elytra::can_elytra(bot) {
                    eyre::bail!("I can't fly: I need an elytra and firework rockets, and not to be in creative");
                }
                let job = self.new_job(command, Mode::Goto);
                self.ack("Taking off.");
                let (bot, state, reply) = (bot.clone(), state.clone(), self.job_reply());
                tokio::spawn(async move {
                    let keep_going = || state.current(job);
                    let pos = BlockPos::new(x, y.unwrap_or(64), z);
                    elytra::elytra_to(&bot, &state, pos, &keep_going).await;
                    // Walk the last stretch (or the whole way, if the flight never started).
                    let target = match y {
                        Some(_) => Target::Block(pos),
                        None => Target::XZ(x, z),
                    };
                    nav::trip(bot, state, job, target, Opts::job(0), reply).await;
                });
            }
            "goto" => {
                let target = match parse_coords(&args)? {
                    Some(Coords::Xyz(x, y, z)) => Target::Block(BlockPos::new(x, y, z)),
                    Some(Coords::Xz(x, z)) => Target::XZ(x, z),
                    Some(Coords::Y(y)) => Target::Y(y),
                    None => eyre::bail!("goto x y z, goto x z, or goto y"),
                };
                let job = self.new_job(command, Mode::Goto);
                self.ack("Going there.");
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, target, Opts::job(0), self.job_reply()));
            }
            "axis" => {
                let job = self.new_job("axis", Mode::Goto);
                self.ack("Going to the nearest axis.");
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Axis, Opts::walk(0), self.job_reply()));
            }
            "runaway" | "invert" => {
                let dist = match args.first() {
                    Some(d) => d.parse::<f64>().ok().filter(|d| (1.0..=10_000.0).contains(d)).ok_or_else(|| eyre::eyre!("runaway [blocks]"))?,
                    None => 50.,
                };
                let from = bot.position()?;
                let job = self.new_job(&format!("runaway {dist:.0}"), Mode::Goto);
                self.ack(&format!("Getting {dist:.0} blocks away."));
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::RunAway(from, dist), Opts::job(0), self.job_reply()));
            }
            "surface" | "top" => {
                let job = self.new_job("surface", Mode::Goto);
                self.ack("Heading for open sky.");
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Surface, Opts::job(0), self.job_reply()));
            }
            "thisway" | "forward" => {
                let n = args.first().and_then(|n| n.parse::<i32>().ok()).filter(|n| (1..=100_000).contains(n)).ok_or_else(|| eyre::eyre!("thisway <blocks>"))?;
                let job = self.new_job(&format!("thisway {n}"), Mode::Goto);
                self.ack(&format!("Going {n} blocks this way."));
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Forward(n), Opts::job(0), self.job_reply()));
            }
            "pause" => {
                nav::pause(bot, state);
                self.ack("Paused. Send unpause to carry on.");
            }
            "follow" => {
                let target = args.first().map_or(self.sender.as_str(), |s| s);
                if !valid_player_name(target) {
                    eyre::bail!("that isn't a player name");
                }
                if find_player(bot, target).is_none() {
                    eyre::bail!("I can't see {target}");
                }
                let job = self.new_job(&format!("follow {target}"), Mode::Follow);
                *state.follow_target.lock() = Some(target.to_string());
                self.ack(&format!("Following {target}."));
                tokio::spawn(nav::follow(bot.clone(), state.clone(), job));
            }
            "mine" if args.first().is_some_and(|a| a.eq_ignore_ascii_case("here")) => {
                let mut pattern = mine::Pattern::Branch;
                let mut dir = None;
                let mut coords = Vec::new();
                for arg in &args[1..] {
                    if let Some(p) = mine::Pattern::parse(&arg.to_ascii_lowercase()) {
                        pattern = p;
                    } else if let Some(d) = mine::parse_dir(arg) {
                        dir = Some(d);
                    } else {
                        coords.push(*arg);
                    }
                }
                let origin = match parse_coords(&coords)? {
                    Some(Coords::Xyz(x, y, z)) => BlockPos::new(x, y, z),
                    Some(_) => eyre::bail!("mine here [branch|strip] [x y z] [north|south|east|west]"),
                    None => BlockPos::from(bot.position()?),
                };
                let dir = dir.unwrap_or_else(|| mine::facing(bot));
                // Canonical form, so a reconnect resumes the same tunnels.
                let command = format!("mine here {} {} {} {} {}", pattern.name(), origin.x, origin.y, origin.z, mine::dir_name(dir));
                let job = self.new_job(&command, Mode::Mine);
                self.ack(&format!("Starting a {} mine heading {}.", pattern.name(), mine::dir_name(dir)));
                tokio::spawn(mine::branch(bot.clone(), state.clone(), job, origin, dir, pattern, self.job_reply()));
            }
            "mine" if args.first().is_some_and(|a| a.eq_ignore_ascii_case("stairs")) => {
                let y = args
                    .get(1)
                    .and_then(|a| a.strip_prefix("y=").unwrap_or(a).parse::<i32>().ok())
                    .ok_or_else(|| eyre::eyre!("mine stairs y=<level>"))?;
                if !(-64..=320).contains(&y) {
                    eyre::bail!("y must be between -64 and 320");
                }
                let job = self.new_job(&format!("mine stairs y={y}"), Mode::Mine);
                self.ack(&format!("Digging stairs to y={y}."));
                tokio::spawn(mine::stairs(bot.clone(), state.clone(), job, y, self.job_reply()));
            }
            "chop" => self.mine("chop", "logs", None)?,
            "mine" => {
                let Some(targets) = args.first() else { eyre::bail!("mine <blocks or alias> [count], e.g. mine diamonds 10") };
                let count = args.get(1).map(|c| c.parse::<u32>()).transpose().map_err(|_| eyre::eyre!("count must be a number"))?;
                self.mine(command, targets, count)?;
            }
            "farm" => {
                let radius = args.first().map(|r| r.parse::<i32>()).transpose().map_err(|_| eyre::eyre!("farm [radius]"))?.unwrap_or(16);
                if !(1..=48).contains(&radius) {
                    eyre::bail!("the radius must be 1 to 48");
                }
                // "farm r x y z" is how a resumed farm job remembers its spot.
                let center = match parse_coords(args.get(1..).unwrap_or(&[]))? {
                    Some(Coords::Xyz(x, y, z)) => Vec3::new(x as f64, y as f64, z as f64),
                    _ => self.sender_pos().or_else(|| bot.position().ok()).ok_or_else(|| eyre::eyre!("I don't know where I am"))?,
                };
                let command = format!("farm {radius} {:.0} {:.0} {:.0}", center.x, center.y, center.z);
                let job = self.new_job(&command, Mode::Farm);
                self.ack(&format!("Farming within {radius} blocks."));
                tokio::spawn(farm::run(bot.clone(), state.clone(), job, center, radius, self.job_reply()));
            }
            "guard" => {
                let usage = || eyre::eyre!("guard [radius] [x y z]");
                let n: Vec<f64> = args.iter().map(|a| a.parse::<f64>()).collect::<Result<_, _>>().map_err(|_| usage())?;
                let (radius, at) = match n[..] {
                    [] => (crate::config::get().combat.guard_radius, None),
                    [r] => (r, None),
                    [x, y, z] => (crate::config::get().combat.guard_radius, Some((x, y, z))),
                    [r, x, y, z] => (r, Some((x, y, z))),
                    _ => return Err(usage()),
                };
                if !(2.0..=32.0).contains(&radius) {
                    eyre::bail!("the radius must be 2 to 32");
                }
                let center = match at {
                    Some((x, y, z)) => Vec3::new(x.floor() + 0.5, y.floor(), z.floor() + 0.5),
                    None => self.sender_pos().or_else(|| bot.position().ok()).ok_or_else(|| eyre::eyre!("I don't know where I am"))?,
                };
                // Remembered with the spot, so a reconnect guards the same place.
                let command = format!("guard {radius} {:.0} {:.0} {:.0}", center.x.floor(), center.y.floor(), center.z.floor());
                let job = self.new_job(&command, Mode::Guard);
                self.ack(&format!("Guarding {radius:.0} blocks around {:.0} {:.0} {:.0}.", center.x.floor(), center.y.floor(), center.z.floor()));
                tokio::spawn(guard::guard(bot.clone(), state.clone(), job, center, radius, self.job_reply()));
            }
            "give" => {
                let to = args.first().map_or(self.sender.clone(), |s| s.to_string());
                let job = self.new_job(&format!("give {to}"), Mode::Give);
                self.ack(&format!("Bringing {to} what I've got."));
                tokio::spawn(survival::give_items(bot.clone(), state.clone(), job, to, self.reply.clone()));
            }
            "set" if self.once() => {
                let text = match args.first().map(|a| a.to_ascii_lowercase()).as_deref() {
                    None | Some("modified" | "mod" | "m") => {
                        let changed = settings::modified();
                        if changed.is_empty() {
                            "All settings are at their defaults.".to_string()
                        } else {
                            format!("Changed: {}", changed.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join(", "))
                        }
                    }
                    Some("save") => {
                        crate::config::save()?;
                        "Saved botswarm.toml.".to_string()
                    }
                    Some("load") => {
                        crate::config::reload().map_err(|e| eyre::eyre!(e))?;
                        "Reloaded botswarm.toml.".to_string()
                    }
                    Some("toggle") => {
                        let Some(key) = args.get(1) else { eyre::bail!("set toggle <key>") };
                        settings::toggle(key).map_err(|e| eyre::eyre!(e))?
                    }
                    Some("reset") => {
                        let Some(key) = args.get(1) else { eyre::bail!("set reset <key|all>") };
                        settings::reset(key).map_err(|e| eyre::eyre!(e))?
                    }
                    Some(_) if args.len() == 1 => settings::describe(args[0]).ok_or_else(|| eyre::eyre!("there's no setting called {}", args[0]))?,
                    Some(_) => settings::set(args[0], &args[1..].join(" ")).map_err(|e| eyre::eyre!(e))?,
                };
                self.reply.send(state, &text);
            }
            "wp" | "waypoint" | "waypoints" => {
                let sub = args.first().map(|a| a.to_ascii_lowercase());
                match sub.as_deref() {
                    Some("goto") => {
                        let Some(name) = args.get(1) else { eyre::bail!("wp goto <name|tag>") };
                        let wp = waypoints::resolve(name, &waypoints::dimension(bot)).map_err(|e| eyre::eyre!(e))?;
                        let job = self.new_job(&format!("wp goto {name}"), Mode::Goto);
                        self.ack(&format!("Going to {}.", wp.name));
                        tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Block(wp.pos), Opts::job(0), self.job_reply()));
                    }
                    _ if !self.once() => {}
                    Some("save") => {
                        let Some(name) = args.get(1) else { eyre::bail!("wp save <name> [x y z] [tag]") };
                        let mut rest: Vec<&str> = args[2..].to_vec();
                        let tag = match rest.last().and_then(|t| waypoints::Tag::parse(t)) {
                            Some(t) => {
                                rest.pop();
                                t
                            }
                            None => waypoints::Tag::User,
                        };
                        let pos = match parse_coords(&rest)? {
                            Some(Coords::Xyz(x, y, z)) => BlockPos::new(x, y, z),
                            None => BlockPos::from(bot.position()?),
                            Some(_) => eyre::bail!("wp save <name> [x y z] [tag]"),
                        };
                        waypoints::save(name, pos, &waypoints::dimension(bot), tag)?;
                        self.reply.send(state, &format!("Saved {name} at {} {} {}.", pos.x, pos.y, pos.z));
                    }
                    Some("delete" | "remove" | "del") => {
                        let Some(name) = args.get(1) else { eyre::bail!("wp delete <name>") };
                        let n = waypoints::delete(name)?;
                        self.reply.send(state, &if n == 0 { format!("No waypoint named {name}.") } else { format!("Deleted {name}.") });
                    }
                    Some("clear") => {
                        let tag = args.get(1).and_then(|t| waypoints::Tag::parse(t)).ok_or_else(|| eyre::eyre!("wp clear <home|death|bed|user>"))?;
                        let n = waypoints::clear(tag)?;
                        self.reply.send(state, &format!("Deleted {n} {tag} waypoints."));
                    }
                    Some("list") | None => {
                        let tag = args.get(1).and_then(|t| waypoints::Tag::parse(t));
                        let list = waypoints::list(tag);
                        self.reply.send(
                            state,
                            &if list.is_empty() {
                                "No waypoints yet. Save one: wp save <name>".into()
                            } else {
                                format!("Waypoints: {}", list.iter().map(|w| w.to_string()).collect::<Vec<_>>().join("; "))
                            },
                        );
                    }
                    _ => eyre::bail!("wp save|goto|list|delete|clear"),
                }
            }
            "sethome" => {
                let pos = match parse_coords(&args)? {
                    Some(Coords::Xyz(x, y, z)) => BlockPos::new(x, y, z),
                    Some(_) => eyre::bail!("sethome x y z, or nothing for where I stand"),
                    None => BlockPos::from(bot.position()?),
                };
                if self.once() {
                    waypoints::save("home", pos, &waypoints::dimension(bot), waypoints::Tag::Home)?;
                    self.reply.send(state, &format!("Home set to {} {} {}.", pos.x, pos.y, pos.z));
                }
            }
            "home" => {
                let Some(pos) = waypoints::home() else { eyre::bail!("no home yet; set one with sethome [x y z]") };
                let job = self.new_job("home", Mode::Goto);
                self.ack("Going home.");
                tokio::spawn(nav::trip(bot.clone(), state.clone(), job, Target::Block(pos), Opts::job(0), self.job_reply()));
            }
            "deposit" => {
                let request = supply::parse_request(&args, false)?;
                let job = self.new_job(command, Mode::Items);
                tokio::spawn(supply::deposit_job(bot.clone(), state.clone(), job, request, self.reply.clone()));
            }
            "withdraw" => {
                let request = supply::parse_request(&args, true)?;
                let job = self.new_job(command, Mode::Items);
                tokio::spawn(supply::withdraw_job(bot.clone(), state.clone(), job, request, self.reply.clone()));
            }
            "sort" => {
                let job = self.new_job(command, Mode::Items);
                tokio::spawn(inventory::sort_job(bot.clone(), state.clone(), job, self.reply.clone()));
            }
            "craft" => {
                let Some(item) = args.first() else { eyre::bail!("craft <item> [count]") };
                let item = inventory::parse_item(item)?;
                let count = match args.get(1) {
                    Some(c) => c.parse::<u32>().ok().filter(|c| (1..=2304).contains(c)).ok_or_else(|| eyre::eyre!("count must be 1 to 2304"))?,
                    None => 1,
                };
                let job = self.new_job(command, Mode::Items);
                self.ack(&format!("Crafting {count} {}.", craft::item_name(item)));
                tokio::spawn(craft::craft_job(bot.clone(), state.clone(), job, item, count, self.reply.clone()));
            }
            "smelt" => {
                let item = args.first().map(|a| inventory::parse_item(a)).transpose()?;
                let count = match args.get(1) {
                    Some(c) => Some(c.parse::<u32>().ok().filter(|c| (1..=2304).contains(c)).ok_or_else(|| eyre::eyre!("count must be 1 to 2304"))?),
                    None => None,
                };
                if item.is_some_and(|i| craft::smelt_result(i).is_none()) {
                    eyre::bail!("that doesn't smelt into anything");
                }
                let job = self.new_job(command, Mode::Items);
                self.ack("Smelting.");
                tokio::spawn(craft::smelt_job(bot.clone(), state.clone(), job, item, count, self.reply.clone()));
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
                let key = format!("clear {x1} {y1} {z1} {x2} {y2} {z2}");
                let job = self.shared_build(&key, || Ok(build::Build::clear_box(key.clone(), a, b)))?;
                self.start_build(&key, job, &format!("Clearing {volume} blocks."));
            }
            // A paused bot picks its order back up; otherwise `resume` restarts saved builds.
            "resume" | "unpause" if state.paused.load(SeqCst) => {
                nav::unpause(state);
                self.ack("Carrying on.");
            }
            "unpause" => self.ack("I'm not paused."),
            "resume" if args.first() == Some(&"clear") => {
                if self.once() {
                    for (_, command) in jobs::saved() {
                        jobs::forget(&command);
                    }
                    self.reply.send(state, "Forgot all saved builds.");
                }
            }
            "resume" => {
                let saved = jobs::saved();
                if saved.is_empty() {
                    if self.once() {
                        self.reply.send(state, "No saved builds to resume.");
                    }
                } else {
                    stop(bot, state);
                    jobs::resume_saved(bot, state);
                    self.ack(&format!("Resuming {} saved build{}.", saved.len(), if saved.len() == 1 { "" } else { "s" }));
                }
            }
            "buildinfo" if self.once() => {
                let builds: Vec<Arc<build::Build>> = self.swarm.shared.lock().builds().cloned().collect();
                if builds.is_empty() {
                    self.reply.send(state, "No build running.");
                }
                for b in builds {
                    for line in b.report() {
                        self.reply.send(state, &line);
                    }
                }
            }
            "creative" => {
                let value = match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("auto") => CreativeOverride::Auto,
                    Some("on") => CreativeOverride::On,
                    Some("off") => CreativeOverride::Off,
                    None => self.swarm.creative_override(),
                    _ => eyre::bail!("creative auto|on|off"),
                };
                self.swarm.creative.store(value as u8, SeqCst);
                if self.once() {
                    let now = if gamemode::creative(bot) { "creative" } else { "survival" };
                    self.reply.send(state, &format!("Creative mode: {value:?} (I'm using {now} behaviour; the server says {}).", gamemode::name(bot)));
                }
            }
            "supply" => self.supply(&args)?,
            "materials" if self.once() => {
                let summary = show_materials(rest)?;
                self.reply.send(state, &summary);
            }
            "sel" if selection::builds(&args) => {
                let order = selection::order(&self.swarm.selections, &args, self.sender_pos().map(BlockPos::from))?;
                let (key, ack) = (order.key.clone(), order.ack.clone());
                let job = self.shared_build(&key, || order.make())?;
                self.start_build(&key, job, &ack);
            }
            "sel" if self.once() => {
                let sender = self.sender_pos().map(BlockPos::from);
                let world = bot.world().ok();
                let text = {
                    let guard = world.as_ref().map(|w| w.read());
                    selection::edit(&self.swarm.selections, &args, sender, guard.as_deref())?
                };
                self.reply.send(state, &text);
            }
            "schematics" if self.once() => {
                let names = schematic::list();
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

    fn mine(&self, command: &str, targets: &str, count: Option<u32>) -> eyre::Result<()> {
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
        let job = self.new_job(command, Mode::Mine);
        let what = match count {
            Some(n) => format!("Mining {n} {}.", targets.label),
            None => format!("Mining {}.", targets.label),
        };
        self.ack(&what);
        tokio::spawn(mine::run(self.bot.clone(), self.state.clone(), job, targets, quota, self.job_reply()));
        Ok(())
    }

    fn build(&self, args: &[&str]) -> eyre::Result<()> {
        // `build preview <file>`; a schematic called "preview" still builds with `build preview [x y z]`.
        let preview = args.len() >= 2
            && args[0].eq_ignore_ascii_case("preview")
            && !args[1].contains('=')
            && args[1].parse::<f64>().is_err();
        let args = if preview { &args[1..] } else { args };
        let Some(file) = args.first() else { eyre::bail!("build <file> [x y z] [rot=0|90|180|270] [mirror=none|lr|fb]") };
        let name = schematic::base_name(file);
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
        if preview {
            if self.once() {
                for line in build::preview(name, transform)? {
                    self.reply.send(self.state, &line);
                }
            }
            return Ok(());
        }
        let origin = match parse_coords(&coords)? {
            Some(Coords::Xyz(x, y, z)) => BlockPos::new(x, y, z),
            Some(_) => eyre::bail!("the build origin needs x y z"),
            None => BlockPos::from(self.sender_pos().ok_or_else(|| eyre::eyre!("I can't see you; add the origin: build {name} x y z"))?),
        };
        let path = schematic::find(name)
            .ok_or_else(|| eyre::eyre!("there's no schematic called {name}; upload it with the mod or copy it into the schematics folder"))?;
        // The same canonical command from every bot (and from `resume`) means one shared build.
        let mirror = match transform.mirror {
            Mirror::None => "none",
            Mirror::LeftRight => "lr",
            Mirror::FrontBack => "fb",
        };
        let key = format!(
            "build {name} {} {} {} rot={} mirror={mirror}",
            origin.x,
            origin.y,
            origin.z,
            transform.quarter_turns as u32 * 90
        );
        let job = self.shared_build(&key, || {
            let (plan, unknown) = schematic::load_plan(&path, origin, transform)?;
            if !unknown.is_empty() {
                self.reply.send(self.state, &format!("Skipping blocks this version doesn't know: {}", unknown.join(", ")));
            }
            Ok(build::Build::from_schematic(name.to_string(), key.clone(), plan))
        })?;
        let total = job.total();
        self.start_build(&key, job, &format!("Building {name} at {} {} {} ({total} blocks to check).", origin.x, origin.y, origin.z));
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

    fn start_build(&self, key: &str, job_data: Arc<build::Build>, ack: &str) {
        let job = self.new_job(key, Mode::Build);
        jobs::save(&self.sender, key);
        self.ack(ack);
        tokio::spawn(build::run(self.bot.clone(), self.state.clone(), job, job_data, self.job_reply()));
    }

    fn supply(&self, args: &[&str]) -> eyre::Result<()> {
        if !self.once() {
            return Ok(());
        }
        // `supply add [name] x y z`, `supply remove x y z|name`.
        let (name, coords) = match args.get(1) {
            Some(n) if supply::valid_name(n) => (Some(*n), args.get(2..).unwrap_or(&[])),
            _ => (None, args.get(1..).unwrap_or(&[])),
        };
        let pos = || -> eyre::Result<BlockPos> {
            match parse_coords(coords)? {
                Some(Coords::Xyz(x, y, z)) => Ok(BlockPos::new(x, y, z)),
                _ => eyre::bail!("supply add [name] x y z, supply remove x y z|name"),
            }
        };
        let mut chests = self.swarm.supply.lock();
        let text = match args.first().copied() {
            Some("add") => {
                let p = pos()?;
                chests.add(p, name)?;
                let label = name.map_or(String::new(), |n| format!(" '{n}'"));
                format!("Supply chest{label} added at {} {} {} ({} total).", p.x, p.y, p.z, chests.list().len())
            }
            Some("remove") => {
                let p = match name {
                    Some(n) if coords.is_empty() => chests.find(n).ok_or_else(|| eyre::eyre!("there's no supply chest called {n}"))?,
                    _ => pos()?,
                };
                if chests.remove(p)? { "Supply chest removed.".into() } else { "That wasn't a supply chest.".into() }
            }
            Some("clear") => {
                chests.clear()?;
                "Supply chests cleared.".into()
            }
            Some("list") | None => {
                let list: Vec<String> = chests
                    .list()
                    .iter()
                    .map(|c| match &c.name {
                        Some(n) => format!("{n} at {} {} {}", c.pos.x, c.pos.y, c.pos.z),
                        None => format!("{} {} {}", c.pos.x, c.pos.y, c.pos.z),
                    })
                    .collect();
                if list.is_empty() { "No supply chests. Add one: supply add [name] x y z".into() } else { format!("Supply chests: {}", list.join("; ")) }
            }
            _ => eyre::bail!("supply add [name] x y z, supply remove x y z|name, supply list, supply clear"),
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

/// Read a schematic (any format), print and save its full material list, and return a
/// one-line summary for chat.
fn show_materials(name: &str) -> eyre::Result<String> {
    let name = schematic::base_name(name.trim());
    if !upload::valid_name(name) {
        eyre::bail!("send a file name from the schematics folder, like: materials house");
    }
    let path = schematic::find(name).ok_or_else(|| eyre::eyre!("there's no schematic called {name}"))?;
    let materials = schematic::load_materials(&path)?;
    let list: String = materials.iter().map(|(item, n)| format!("{n:>6}  {}\n", item.trim_start_matches("minecraft:"))).collect();
    tracing::info!("material list for {name}:\n{list}");
    let list_file = format!("{SCHEMATICS}/{name}.materials.txt");
    std::fs::write(&list_file, &list)?;
    let total: u32 = materials.iter().map(|(_, n)| n).sum();
    let top: Vec<String> = materials.iter().take(6).map(|(item, n)| format!("{n} {}", item.trim_start_matches("minecraft:"))).collect();
    Ok(format!("{name}: {total} items, {} kinds. Most: {}. Full list in {list_file}", materials.len(), top.join(", ")))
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
