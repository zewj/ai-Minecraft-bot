//! Headless Minecraft 26.3 bots on real Microsoft accounts: a Baritone-style swarm you
//! control from chat or from the botcontrol Fabric mod.
//!
//! Usage: botswarm <server-address> <your-player-name>
//! Bot accounts go in accounts.txt, one Microsoft email per line. Players the owner
//! authorizes (`!auth <name>`) are kept in authorized.txt. See PROTOCOL.md for every command.

use std::{
    collections::{HashSet, VecDeque},
    env, fs,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Vec3,
    ecs::prelude::*,
    entity::metadata::Player,
    pathfinder::{
        PathfinderOpts,
        goals::{BlockPosGoal, Goal, RadiusGoal, XZGoal, YGoal},
    },
    player::GameProfileComponent,
    prelude::*,
    protocol::packets::game::{ServerboundUseItem, s_interact::InteractionHand},
    registry::{
        builtin::ItemKind,
        item::components::{Equippable, Food},
        tags::items::{AXES, HOES, PICKAXES, SHOVELS, SWORDS},
    },
    swarm::prelude::*,
};
use parking_lot::Mutex;

mod auth;
mod build;
mod cheats;
mod combat;
mod commands;
mod mine;
mod pathing;
mod place;
mod schematic;
mod supply;
mod upload;

use commands::ReplyTo;

#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Mode {
    #[default]
    Idle,
    Follow,
    Goto,
    Mine,
    Build,
    Give,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Idle => "idle",
            Mode::Follow => "follow",
            Mode::Goto => "goto",
            Mode::Mine => "mine",
            Mode::Build => "build",
            Mode::Give => "give",
        }
    }
}

/// Where a trip (`come`, `goto`) is heading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TripGoal {
    Near(Vec3),
    Block(BlockPos),
    XZ(i32, i32),
    Y(i32),
}

impl TripGoal {
    fn reached(self, pos: Vec3) -> bool {
        let block = BlockPos::from(pos);
        match self {
            TripGoal::Near(t) => pos.distance_to(t) < 3.,
            TripGoal::Block(b) => block == b,
            TripGoal::XZ(x, z) => block.x == x && block.z == z,
            TripGoal::Y(y) => block.y == y,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Trip {
    goal: TripGoal,
    /// `goto` digs, pillars and bridges from the start. `come` only walks until it gets stuck.
    dig: bool,
    /// Told when the bot arrives or gives up.
    reply: Option<ReplyTo>,
}

#[derive(Clone, Component, Default)]
pub struct State {
    mode: Arc<Mutex<Mode>>,
    /// Bumped by every new order, so a running job knows it has been replaced.
    job: Arc<AtomicU64>,
    eating: Arc<AtomicBool>,
    fleeing: Arc<AtomicBool>,
    blocking: Arc<AtomicBool>,
    /// Ticks spent trying to jump for a critical hit.
    crit_jumps: Arc<AtomicU8>,
    /// The current `come`/`goto` trip, so an escape from a mob can pick it back up.
    trip: Arc<Mutex<Option<Trip>>>,
    /// Who `follow` follows.
    follow_target: Arc<Mutex<Option<String>>>,
    /// Where and when the bot last made progress on a trip, for noticing it's stuck.
    last_progress: Arc<Mutex<(Vec3, u64)>>,
    last_mined: Arc<Mutex<Option<BlockPos>>>,
    /// 0: walk, quick searches. 1: stuck, search longer. 2: still stuck, may dig. 3: asked for help.
    stuck_stage: Arc<AtomicU8>,
    /// What the current job is up to, for `status` ("12/40 diamonds", "build 35%").
    activity: Arc<Mutex<String>>,
    /// Chat waiting to go out, sent at a pace that never trips the server's spam kick.
    outbox: Arc<Mutex<VecDeque<String>>>,
    last_sent_tick: Arc<AtomicU64>,
    warned_low_health: Arc<AtomicBool>,
    warned_no_food: Arc<AtomicBool>,
    warned_no_gear: Arc<AtomicBool>,
    last_flee_msg_tick: Arc<AtomicU64>,
    /// Players using the mod (they sent this bot an `@bc` command), who get status pushed to them.
    watchers: Arc<Mutex<Vec<(String, Instant)>>>,
    /// The mode last pushed to watchers, to notice changes.
    pushed_mode: Arc<Mutex<Option<&'static str>>>,
}

#[derive(Clone, Resource, Default)]
pub struct SwarmState {
    auth: Arc<Mutex<auth::Auth>>,
    /// Answers commands meant for the whole group, so they get one reply instead of one per bot.
    leader: Arc<String>,
    /// Every bot's username.
    bots: Arc<Vec<String>>,
    /// Blocks a bot is mining, so two bots don't go for the same one.
    claimed: Arc<Mutex<HashSet<BlockPos>>>,
    uploads: Arc<Mutex<upload::Uploads>>,
    supply: Arc<Mutex<supply::Chests>>,
    /// Jobs several bots share (a build, a mining quota).
    shared: Arc<Mutex<commands::SharedJobs>>,
    /// How each kind of block ends up facing when placed, learned as the bots build.
    placement: Arc<Mutex<place::Rules>>,
}

impl Default for auth::Auth {
    fn default() -> Self {
        auth::Auth::load("")
    }
}

impl SwarmState {
    fn is_bot(&self, name: &str) -> bool {
        self.bots.iter().any(|b| b.eq_ignore_ascii_case(name))
    }
}

pub const SCHEMATICS: &str = "schematics";

#[tokio::main]
async fn main() -> AppExit {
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
        .add_plugins((cheats::CheatsPlugin, pathing::SwimPlugin, pathing::PlaceMovesPlugin));
    let mut names = Vec::new();
    for email in &emails {
        // First run prints a microsoft.com link per account; after that the login is cached.
        match Account::microsoft(email).await {
            Ok(account) => {
                println!("Signed in {email} as {}", account.username());
                names.push(account.username().to_string());
                builder = builder.add_account_with_state(account, State::default());
            }
            Err(e) => eprintln!("Couldn't sign in {email}: {e}"),
        }
    }
    let Some(leader) = names.first().cloned() else {
        eprintln!("No accounts signed in, so there are no bots to start.");
        return AppExit::from_code(1);
    };
    let _ = fs::create_dir_all(SCHEMATICS);

    builder
        // A few seconds between joins looks less like a bot attack to anti-cheat plugins.
        .join_delay(Duration::from_secs(5))
        .set_swarm_state(SwarmState {
            auth: Arc::new(Mutex::new(auth::Auth::load(owner))),
            leader: leader.into(),
            bots: names.into(),
            supply: Arc::new(Mutex::new(supply::Chests::load())),
            placement: Arc::new(Mutex::new(place::Rules::load())),
            ..Default::default()
        })
        .start(server.as_str())
        .await
}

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

fn split_message(text: &str, room: usize) -> Vec<String> {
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
/// One message every 22 ticks keeps it falling.
fn flush_outbox(bot: &Client, state: &State, tick: u64) {
    let last = state.last_sent_tick.load(SeqCst);
    if tick >= last && tick - last < 22 {
        return;
    }
    if let Some(line) = state.outbox.lock().pop_front() {
        bot.chat(line);
        state.last_sent_tick.store(tick, SeqCst);
    }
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
                say(&state, format!("/msg {name} {}", commands::bots_line(&swarm, role)));
            }
        }
        azalea::Event::Tick => {
            let tick = bot.ticks_connected();
            flush_outbox(&bot, &state, tick);
            let _ = combat::survive(&bot, &state, tick);
            // Eating takes 32 ticks, so checking every 40 never interrupts a bite.
            if tick.is_multiple_of(40) {
                warn_about_health(&bot, &state)?;
                if !matches!(*state.mode.lock(), Mode::Build | Mode::Mine) {
                    combat::manage_gear(&bot, &state);
                }
                check_arrival(&bot, &state)?;
                // Jobs eat between steps themselves; otherwise only eat while standing still,
                // because switching slots to mine would cancel the bite.
                let busy_job = matches!(*state.mode.lock(), Mode::Mine | Mode::Build | Mode::Give);
                if !busy_job && !bot.is_mining() && !bot.is_executing_path() {
                    tokio::spawn(eat_if_needed(bot.clone(), state.clone()));
                }
            }
            if tick.is_multiple_of(20) {
                push_status(&bot, &state, tick);
                check_stuck(&bot, &state, tick)?;
            }
            if tick.is_multiple_of(5) && *state.mode.lock() == Mode::Follow && !state.fleeing.load(SeqCst) {
                follow_target(&bot, &state)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_arrival(bot: &Client, state: &State) -> eyre::Result<()> {
    let pos = bot.position()?;
    let mut trip = state.trip.lock();
    let Some(t) = trip.as_ref() else { return Ok(()) };
    if !t.goal.reached(pos) {
        return Ok(());
    }
    if let Some(reply) = &t.reply {
        reply.send(state, &format!("Arrived at {:.0} {:.0} {:.0}.", pos.x, pos.y, pos.z));
    }
    *trip = None;
    if *state.mode.lock() == Mode::Goto {
        *state.mode.lock() = Mode::Idle;
        state.activity.lock().clear();
    }
    Ok(())
}

/// Seconds without moving a block and a half before a trip counts as stuck.
const STUCK_TICKS: u64 = 15 * 20;

/// Plain trips (`come`, follow) only walk, so bots never dig through anyone's base. Each time a
/// trip makes no progress for 15 seconds, it escalates one stage:
/// 1. search much longer for a walking route (finds the way around fences, walls, rivers);
/// 2. also allow digging and placing blocks;
/// 3. say where it is and ask for help.
///
/// `goto` trips dig from the start, so they go straight from 1 to 3.
fn check_stuck(bot: &Client, state: &State, tick: u64) -> eyre::Result<()> {
    let pos = bot.position()?;
    let trip = state.trip.lock().clone();
    // With the followed player in sight and close by, the bot is effectively where it's wanted.
    let target_distance = follow_entity(bot, state).and_then(|o| o.position().ok()).map(|o| o.distance_to(pos));
    let target_near = target_distance.is_some_and(|d| d <= 10.);
    let following = *state.mode.lock() == Mode::Follow && target_distance.is_some();
    let trying = !state.fleeing.load(SeqCst) && ((trip.is_some() && !target_near) || (following && !target_near));

    // Starting on a new block counts as progress (terracotta by hand takes seconds per block),
    // but hitting the same one forever doesn't: spawn protection puts broken blocks right back.
    let mining = bot.component::<azalea::mining::Mining>().ok().map(|m| m.pos);
    let dug_new_block = mining.is_some() && {
        let mut last_mined = state.last_mined.lock();
        let new = *last_mined != mining;
        *last_mined = mining;
        new
    };

    let mut last = state.last_progress.lock();
    if !trying {
        state.stuck_stage.store(0, SeqCst);
    }
    // `tick < last.1` means the tick counter restarted after a reconnect: start timing afresh.
    if !trying || dug_new_block || tick < last.1 || pos.distance_to(last.0) > 1.5 {
        *last = (pos, tick);
        return Ok(());
    }
    if tick - last.1 < STUCK_TICKS {
        return Ok(());
    }
    last.1 = tick;
    drop(last);

    let stage = state.stuck_stage.load(SeqCst);
    let digs_anyway = trip.as_ref().is_some_and(|t| t.dig);
    match stage {
        0 | 1 if !(digs_anyway && stage == 1) => {
            state.stuck_stage.store(stage + 1, SeqCst);
            // Following re-plans by itself within a few ticks and picks up the new options.
            if let Some(trip) = &trip {
                start_trip(bot, state, trip);
            }
        }
        0..=2 => {
            state.stuck_stage.store(3, SeqCst);
            let msg = format!("I'm stuck at {:.0} {:.0} {:.0}, can you help?", pos.x, pos.y, pos.z);
            match trip.as_ref().and_then(|t| t.reply.as_ref()) {
                Some(reply) => reply.send(state, &msg),
                None => say(state, msg),
            }
            // Give up on the trip so the bot doesn't keep straining at it.
            *state.trip.lock() = None;
            if *state.mode.lock() == Mode::Goto {
                *state.mode.lock() = Mode::Idle;
            }
            clear_path(bot);
        }
        _ => {}
    }
    Ok(())
}

/// Pathfinding options for trips, depending on how stuck the bot is (see check_stuck).
fn trip_opts(state: &State, dig: bool) -> PathfinderOpts {
    let stage = state.stuck_stage.load(SeqCst);
    let opts = PathfinderOpts::new()
        .retry_on_no_path(dig)
        .allow_mining(dig || stage >= 2)
        .successors_fn(pathing::bot_moves);
    if stage >= 1 || dig {
        // Room to find a long detour instead of settling for the closest spot.
        opts.min_timeout(Duration::from_secs(2)).max_timeout(Duration::from_secs(10))
    } else {
        opts
    }
}

/// Start (or restart) walking a trip.
pub fn start_trip(bot: &Client, state: &State, trip: &Trip) {
    let opts = trip_opts(state, trip.dig);
    pathing::allow_building(bot, trip.dig || state.stuck_stage.load(SeqCst) >= 2);
    match trip.goal {
        TripGoal::Near(p) => bot.start_goto_with_opts(RadiusGoal::new(p, 2.), opts),
        TripGoal::Block(b) => bot.start_goto_with_opts(BlockPosGoal(b), opts),
        TripGoal::XZ(x, z) => bot.start_goto_with_opts(XZGoal { x, z }, opts),
        TripGoal::Y(y) => bot.start_goto_with_opts(YGoal { y }, opts),
    }
}

fn follow_target(bot: &Client, state: &State) -> eyre::Result<()> {
    // Looked up fresh each time, so following survives the player dying or walking out of view.
    let Some(target) = follow_entity(bot, state) else { return Ok(()) };
    let goal = RadiusGoal::new(target.position()?, 3.);
    if bot.is_calculating_path() {
    } else if !goal.success(bot.position()?.into()) || bot.is_executing_path() {
        // Quick searches normally, to keep up with a moving player; longer ones once stuck.
        let opts = trip_opts(state, false);
        let opts = if state.stuck_stage.load(SeqCst) == 0 { opts.max_timeout(Duration::from_secs(1)) } else { opts };
        pathing::allow_building(bot, state.stuck_stage.load(SeqCst) >= 2);
        bot.start_goto_with_opts(goal, opts);
    } else if !state.eating.load(SeqCst) && !state.blocking.load(SeqCst) {
        // (While blocking, the bot faces the archer instead; a shield only stops arrows from the front.)
        target.look_at()?;
    }
    Ok(())
}

fn follow_entity(bot: &Client, state: &State) -> Option<azalea::EntityRef> {
    let name = state.follow_target.lock().clone()?;
    find_player(bot, &name)
}

pub fn find_player(bot: &Client, name: &str) -> Option<azalea::EntityRef> {
    bot.any_entity_by::<&GameProfileComponent, With<Player>>(|p: &GameProfileComponent| p.name.eq_ignore_ascii_case(name))
        .ok()
        .flatten()
}

/// Cancel whatever the bot is doing. Returns the new job number.
pub fn stop(bot: &Client, state: &State) -> u64 {
    *state.mode.lock() = Mode::Idle;
    *state.trip.lock() = None;
    *state.follow_target.lock() = None;
    state.activity.lock().clear();
    state.stuck_stage.store(0, SeqCst);
    clear_path(bot);
    let _ = bot.set_crouching(false);
    state.job.fetch_add(1, SeqCst) + 1
}

/// Azalea's stop leaves the pathfinder stuck if a path is still being calculated,
/// so also give it a goal it already meets, which resets it properly.
pub fn clear_path(bot: &Client) {
    bot.stop_pathfinding();
    if let Ok(pos) = bot.position() {
        bot.start_goto(RadiusGoal::new(pos, 2.));
    }
}

/// Walk to a goal for a job, digging and building as needed, giving up after `secs`
/// seconds. Returns false if it timed out.
pub async fn goto_within(bot: &Client, goal: impl Goal + 'static, secs: u64, current: &impl Fn() -> bool) -> bool {
    pathing::allow_building(bot, true);
    let opts = PathfinderOpts::new()
        .retry_on_no_path(false)
        .successors_fn(pathing::bot_moves)
        .max_timeout(Duration::from_secs(5));
    let arrived = tokio::time::timeout(Duration::from_secs(secs), bot.goto_with_opts(goal, opts)).await.is_ok();
    // If the job was interrupted (e.g. the bot is running from a mob), that walk isn't ours to cancel.
    if !arrived && current() {
        clear_path(bot);
    }
    arrived
}

fn warn_about_health(bot: &Client, state: &State) -> eyre::Result<()> {
    let health = bot.health()?;
    // At 0 the bot is already dead; the death message says enough.
    if health > 0. && health <= 6. && !state.warned_low_health.swap(true, SeqCst) {
        say(state, format!("I'm low on health ({health:.0}/20)!"));
    } else if health > 10. {
        state.warned_low_health.store(false, SeqCst);
    }
    Ok(())
}

/// Eat if hungry or hurt (food also heals). Waits until the bite is finished.
pub async fn eat_if_needed(bot: Client, state: State) {
    let (Ok(health), Ok(hunger), Some(menu)) = (bot.health(), bot.hunger(), combat::player_menu(&bot)) else { return };
    if hunger.food >= 20 || (hunger.food >= 15 && health >= 14.) {
        return;
    }
    let slots = menu.slots();
    let hotbar = menu.hotbar_slots_range();
    let is_food = |item: &azalea::registry::item::ItemStack| item.get_component::<Food>().is_some();
    let in_hotbar = slots[hotbar.clone()].iter().position(is_food);
    let slot = match in_hotbar {
        Some(slot) => slot,
        None => {
            // No food in the hotbar: move some up from the main inventory (slots 9-35) first,
            // into an empty hotbar slot, or else the last slot that doesn't hold a tool.
            let Some(food) = (9..=35).find(|&i| is_food(&slots[i])) else {
                if hunger.food <= 6 && !state.warned_no_food.swap(true, SeqCst) {
                    say(&state, "I'm hungry and have no food.");
                }
                return;
            };
            let hotbar_slots = &slots[hotbar.clone()];
            let target =
                hotbar_slots.iter().position(|i| i.is_empty()).or_else(|| hotbar_slots.iter().rposition(|i| !is_tool(i))).unwrap_or(8);
            if !combat::swap_slots(&bot, food, hotbar.start() + target) {
                return;
            }
            target
        }
    };
    state.warned_no_food.store(false, SeqCst);
    // Can't eat with the shield up; it gets lowered once the fight is over.
    if state.blocking.load(SeqCst) || state.eating.swap(true, SeqCst) {
        return;
    }

    bot.set_selected_hotbar_slot(slot as u8);
    // Let the slot change reach the server before eating, or it would use the old item.
    bot.wait_ticks(1).await;
    // Azalea's start_use_item right-clicks the block in view instead of eating when looking at one,
    // so send the plain "use item" packet directly.
    if let Ok(dir) = bot.direction() {
        bot.write_packet(ServerboundUseItem { hand: InteractionHand::MainHand, seq: 0, y_rot: dir.y_rot(), x_rot: dir.x_rot() });
    }
    bot.wait_ticks(35).await;
    state.eating.store(false, SeqCst);
}

pub fn is_tool(item: &azalea::registry::item::ItemStack) -> bool {
    let kind = item.kind();
    [&SWORDS, &AXES, &PICKAXES, &SHOVELS, &HOES].iter().any(|tag| tag.contains(&kind))
}

/// Gear and food the bot needs for itself; everything else is loot for the owner.
pub fn is_kept(item: &azalea::registry::item::ItemStack) -> bool {
    let kind = item.kind();
    is_tool(item)
        || item.get_component::<Food>().is_some()
        || item.get_component::<Equippable>().is_some()
        || matches!(kind, ItemKind::Shield | ItemKind::TotemOfUndying)
}

/// Walk to a player and throw them every item that isn't gear or food.
async fn give_items(bot: Client, state: State, job: u64, to: String, reply: ReplyTo) {
    let current = || state.job.load(SeqCst) == job && !state.fleeing.load(SeqCst);
    let Some(start) = find_player(&bot, &to).and_then(|o| o.position().ok()) else {
        reply.send(&state, &format!("I can't see {to}. Get closer or send come first."));
        return;
    };
    *state.mode.lock() = Mode::Give;
    goto_within(&bot, RadiusGoal::new(start, 2.5), 30, &current).await;
    if !current() {
        return;
    }
    // Looked up again: the player may have moved during the walk.
    let target = find_player(&bot, &to).filter(|o| o.position().is_ok_and(|p| bot.position().is_ok_and(|me| me.distance_to(p) < 5.)));
    let Some(target) = target else {
        reply.send(&state, "I couldn't reach you to hand things over.");
        *state.mode.lock() = Mode::Idle;
        return;
    };
    let _ = target.look_at();
    // Let the new facing reach the server, or the items fly the old way.
    bot.wait_ticks(2).await;
    let Some(menu) = combat::player_menu(&bot) else { return };
    let loot: Vec<usize> = (9..=44).filter(|&i| !menu.slots()[i].is_empty() && !is_kept(&menu.slots()[i])).collect();
    if loot.is_empty() {
        reply.send(&state, "I've got nothing to give you.");
    } else if let Ok(Some(inv)) = bot.open_inventory() {
        for slot in loot {
            inv.click(azalea_inventory::operations::ThrowClick::All { slot: slot as u16 });
        }
        reply.send(&state, "Here you go.");
    } else {
        reply.send(&state, "I can't open my inventory right now (another container is open).");
    }
    if state.job.load(SeqCst) == job {
        *state.mode.lock() = Mode::Idle;
    }
}

/// Remember a mod user, so status gets pushed to them.
pub fn add_watcher(state: &State, name: &str) {
    let mut watchers = state.watchers.lock();
    watchers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    watchers.push((name.to_string(), Instant::now()));
}

/// Push `@bc st` to mod users when the mode changes, and every 30 seconds while busy.
fn push_status(bot: &Client, state: &State, tick: u64) {
    state.watchers.lock().retain(|(_, since)| since.elapsed() < Duration::from_secs(30 * 60));
    if state.watchers.lock().is_empty() {
        return;
    }
    let mode = if state.fleeing.load(SeqCst) { "flee" } else { state.mode.lock().as_str() };
    let changed = state.pushed_mode.lock().replace(mode) != Some(mode);
    if !changed && (mode == "idle" || !tick.is_multiple_of(600)) {
        return;
    }
    let Ok((_, line)) = status(bot, state) else { return };
    let names: Vec<String> = state.watchers.lock().iter().map(|(n, _)| n.clone()).collect();
    for name in names {
        say(state, format!("/msg {name} {line}"));
    }
}

/// One line about what the bot is doing and how it's holding up.
fn status(bot: &Client, state: &State) -> eyre::Result<(String, String)> {
    let mode = if state.fleeing.load(SeqCst) { "flee" } else { state.mode.lock().as_str() };
    let mut doing = state.activity.lock().clone();
    if doing.is_empty() {
        doing = match mode {
            "flee" => "running from a mob".into(),
            "follow" => format!("following {}", state.follow_target.lock().clone().unwrap_or_default()),
            _ if state.trip.lock().is_some() => "on my way".into(),
            m => m.into(),
        };
    }
    let (pos, health, food) = (bot.position()?, bot.health()?, bot.hunger()?.food);
    let loot: i32 = combat::player_menu(bot)
        .map(|m| m.slots()[9..=44].iter().filter(|i| !i.is_empty() && !is_kept(i)).map(|i| i.count()).sum())
        .unwrap_or(0);
    let human = format!(
        "{doing}, {health:.0}/20 health, {food}/20 food, at {:.0} {:.0} {:.0}, carrying {loot} items",
        pos.x, pos.y, pos.z
    );
    let machine = format!(
        "@bc st {} mode={mode} hp={health:.0} food={food} pos={:.0},{:.0},{:.0} | {doing}, carrying {loot} items",
        bot.username(),
        pos.x,
        pos.y,
        pos.z
    );
    Ok((human, machine))
}

async fn swarm_handle(_swarm: Swarm, event: SwarmEvent, _state: SwarmState) -> eyre::Result<()> {
    match event {
        SwarmEvent::Disconnect(account, _) => println!("{} got disconnected; reconnecting.", account.username()),
        SwarmEvent::Chat(chat) => println!("{}", chat.message().to_ansi()),
        _ => {}
    }
    Ok(())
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
