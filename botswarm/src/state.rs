//! What each bot and the swarm as a whole keep track of.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::SeqCst},
    },
    time::Instant,
};

use azalea::{BlockPos, Vec3, ecs::prelude::*, prelude::*};
use parking_lot::Mutex;

use crate::{auth, commands, place, supply, upload};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Mode {
    #[default]
    Idle,
    Follow,
    Goto,
    Mine,
    Build,
    Give,
    Farm,
    /// Supply chest trips, crafting, smelting and inventory sorting.
    Items,
    Guard,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Idle => "idle",
            Mode::Follow => "follow",
            Mode::Goto => "goto",
            Mode::Mine => "mine",
            Mode::Build => "build",
            Mode::Give => "give",
            Mode::Farm => "farm",
            Mode::Items => "items",
            Mode::Guard => "guard",
        }
    }
}

/// How navigation is going, for status reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum NavStatus {
    Ok = 0,
    Stuck = 1,
    Flying = 2,
}

impl NavStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            NavStatus::Ok => "ok",
            NavStatus::Stuck => "stuck",
            NavStatus::Flying => "flying",
        }
    }
}

/// The order a bot is carrying out, kept so it can be picked up again after a reconnect.
#[derive(Clone, Debug)]
pub struct SavedOrder {
    pub command: String,
    pub reply: commands::ReplyTo,
    pub role: auth::Role,
}

/// A job's measured speed, for status lines and the mod's overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    /// Blocks (placed, mined or dug) per minute.
    pub per_min: f64,
    /// Rough time left, if the job has a known end.
    pub eta: Option<std::time::Duration>,
}

/// One bot's state. The swarm clones it into the bot again after a reconnect; every field is
/// shared, so nothing is lost.
#[derive(Clone, Component, Default)]
pub struct State {
    pub mode: Arc<Mutex<Mode>>,
    /// Bumped by every new order, so a running job knows it has been replaced.
    pub job: Arc<AtomicU64>,
    pub eating: Arc<AtomicBool>,
    pub fleeing: Arc<AtomicBool>,
    /// `pause`: the order is kept but the bot stands still until `unpause` (or `resume`).
    pub paused: Arc<AtomicBool>,
    pub blocking: Arc<AtomicBool>,
    /// Ticks spent trying to jump for a critical hit.
    pub crit_jumps: Arc<AtomicU8>,
    /// Who `follow` follows.
    pub follow_target: Arc<Mutex<Option<String>>>,
    /// How stuck navigation is (see nav.rs); reset by progress or a new order.
    pub stuck_stage: Arc<AtomicU8>,
    pub nav_status: Arc<AtomicU8>,
    /// What the current job is up to, for `status` ("12/40 diamonds", "build 35%").
    pub activity: Arc<Mutex<String>>,
    /// The current job's speed and time left, when it can tell (status `bpm=`/`eta=`).
    pub rate: Arc<Mutex<Option<Rate>>>,
    /// Where and when the bot last made real progress while navigating.
    pub last_moved: Arc<Mutex<Option<(Vec3, Instant)>>>,
    /// When the last navigation call ended, to tell a continuing trip from a fresh one.
    pub nav_ended: Arc<Mutex<Option<Instant>>>,
    /// The block being mined at the last progress check.
    pub last_mined: Arc<Mutex<Option<BlockPos>>>,
    /// The order in progress, re-run after a reconnect.
    pub order: Arc<Mutex<Option<SavedOrder>>>,
    /// Chat waiting to go out, sent at a pace that never trips the server's spam kick.
    pub outbox: Arc<Mutex<VecDeque<String>>>,
    pub last_sent_tick: Arc<AtomicU64>,
    pub warned_low_health: Arc<AtomicBool>,
    pub warned_no_food: Arc<AtomicBool>,
    pub warned_no_gear: Arc<AtomicBool>,
    pub last_flee_msg_tick: Arc<AtomicU64>,
    /// Players using the mod (they sent this bot an `@bc` command), who get status pushed to them.
    pub watchers: Arc<Mutex<Vec<(String, Instant)>>>,
    /// The mode last pushed to watchers, to notice changes.
    pub pushed_mode: Arc<Mutex<Option<&'static str>>>,
    /// Set once the bot has spawned for the first time this run (auto-resume happens then).
    pub spawned_once: Arc<AtomicBool>,
}

impl State {
    pub fn mode(&self) -> Mode {
        *self.mode.lock()
    }

    pub fn set_nav(&self, status: NavStatus) {
        self.nav_status.store(status as u8, SeqCst);
    }

    pub fn nav(&self) -> NavStatus {
        match self.nav_status.load(SeqCst) {
            1 => NavStatus::Stuck,
            2 => NavStatus::Flying,
            _ => NavStatus::Ok,
        }
    }

    /// Whether `job` is still the bot's current job and it isn't busy running from a mob.
    pub fn current(&self, job: u64) -> bool {
        self.job.load(SeqCst) == job && !self.fleeing.load(SeqCst)
    }

    /// The job finished (or failed) by itself: go idle and forget the order. If the bot is
    /// offline the job died with the connection, so the order is kept for the reconnect.
    pub fn end_job(&self, job: u64, online: bool) {
        if self.job.load(SeqCst) != job {
            return;
        }
        *self.mode.lock() = Mode::Idle;
        self.activity.lock().clear();
        *self.rate.lock() = None;
        self.set_nav(NavStatus::Ok);
        if online {
            *self.order.lock() = None;
        }
    }
}

/// Creative behaviour override, set by `creative auto|on|off` (starts from the config).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum CreativeOverride {
    #[default]
    Auto = 0,
    On = 1,
    Off = 2,
}

#[derive(Clone, Resource, Default)]
pub struct SwarmState {
    pub auth: Arc<Mutex<auth::Auth>>,
    /// Answers commands meant for the whole group, so they get one reply instead of one per bot.
    pub leader: Arc<String>,
    /// Every bot's username.
    pub bots: Arc<Vec<String>>,
    /// Where every bot was last seen, for keeping them out of each other's way.
    pub positions: Arc<Mutex<HashMap<String, Vec3>>>,
    /// Blocks a bot is mining, so two bots don't go for the same one.
    pub claimed: Arc<Mutex<HashSet<BlockPos>>>,
    pub uploads: Arc<Mutex<upload::Uploads>>,
    pub supply: Arc<Mutex<supply::Chests>>,
    /// Jobs several bots share (a build, a mining quota).
    pub shared: Arc<Mutex<commands::SharedJobs>>,
    /// How each kind of block ends up facing when placed, learned as the bots build.
    pub placement: Arc<Mutex<place::Rules>>,
    pub creative: Arc<AtomicU8>,
    /// Bots being hit by mobs (bot name → where, when), so others nearby can come and help.
    pub under_attack: Arc<Mutex<HashMap<String, (Vec3, Instant)>>>,
    /// `sel` boxes, shared by every bot.
    pub selections: Arc<crate::selection::Selections>,
}

impl Default for auth::Auth {
    fn default() -> Self {
        auth::Auth::load("")
    }
}

impl SwarmState {
    /// Only one bot: the fast path. Claims, leases, spacing and shared positions are skipped,
    /// since nobody else can take a task or stand in the way.
    pub fn solo(&self) -> bool {
        self.bots.len() <= 1
    }

    pub fn is_bot(&self, name: &str) -> bool {
        self.bots.iter().any(|b| b.eq_ignore_ascii_case(name))
    }

    /// This bot's place in the swarm (0 for the leader), for spreading bots out.
    pub fn index_of(&self, name: &str) -> usize {
        self.bots.iter().position(|b| b.eq_ignore_ascii_case(name)).unwrap_or(0)
    }

    pub fn creative_override(&self) -> CreativeOverride {
        match self.creative.load(SeqCst) {
            1 => CreativeOverride::On,
            2 => CreativeOverride::Off,
            _ => CreativeOverride::Auto,
        }
    }

    /// Other bots' positions (not `me`). Empty, without locking, for a lone bot.
    pub fn others(&self, me: &str) -> Vec<Vec3> {
        if self.solo() {
            return Vec::new();
        }
        self.positions.lock().iter().filter(|(n, _)| !n.eq_ignore_ascii_case(me)).map(|(_, p)| *p).collect()
    }
}
