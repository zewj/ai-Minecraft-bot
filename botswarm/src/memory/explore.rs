//! `explore [x z]` (Baritone's ExploreProcess): keep heading for the nearest chunk nobody has
//! seen yet, ring by ring outward from a centre, until told to stop. Mining and `goto <block>`
//! use the same spiral to look for blocks they can't find.

use std::{collections::HashSet, sync::atomic::Ordering::SeqCst};

use azalea::prelude::*;

use super::{ChunkKey, dimension, with_world};
use crate::{
    commands::ReplyTo,
    nav::{self, Opts, Outcome, Target},
    outbox::say,
    state::State,
};

/// Unseen chunks gathered before picking one (Baritone exploreChunkSetMinimumSize): the bot
/// takes the nearest to itself, so it doesn't zigzag across a ring.
pub const CHUNK_SET: usize = 10;

/// Rings beyond the last fully seen one that are searched before settling for fewer chunks.
const MAX_RINGS: i32 = 4096;

/// The outward search around a centre chunk. Rings are diamonds (equal |dx| + |dz|), like
/// Baritone's; rings already fully seen aren't looked at again.
#[derive(Debug, Clone)]
pub struct Spiral {
    origin: ChunkKey,
    /// Every ring nearer than this has been seen.
    done: i32,
    /// Chunks given up on (unreachable), treated as seen.
    pub skip: HashSet<ChunkKey>,
}

impl Spiral {
    pub fn new(origin: ChunkKey) -> Self {
        Spiral { origin, done: 0, skip: HashSet::new() }
    }

    /// Around the chunk holding block column `x`, `z`.
    pub fn around_block(x: i32, z: i32) -> Self {
        Spiral::new((x >> 4, z >> 4))
    }

    /// How many rings out the search has got.
    pub fn rings_done(&self) -> i32 {
        self.done
    }

    /// The unseen chunks nearest the centre: whole rings until there are at least `count`.
    pub fn candidates(&mut self, seen: impl Fn(ChunkKey) -> bool, count: usize) -> Vec<ChunkKey> {
        let mut out = Vec::new();
        let mut dist = self.done;
        while dist <= self.done + MAX_RINGS {
            let before = out.len();
            for dx in -dist..=dist {
                let dz = dist - dx.abs();
                for dz in if dz == 0 { vec![0] } else { vec![-dz, dz] } {
                    let c = (self.origin.0 + dx, self.origin.1 + dz);
                    if !seen(c) && !self.skip.contains(&c) {
                        out.push(c);
                    }
                }
            }
            if out.len() == before && before == 0 {
                self.done = dist + 1;
            }
            if out.len() >= count {
                break;
            }
            dist += 1;
        }
        out
    }

    /// The candidate chunk nearest the block column `from`.
    pub fn next(&mut self, seen: impl Fn(ChunkKey) -> bool, from: (i32, i32)) -> Option<ChunkKey> {
        let d = |c: &ChunkKey| {
            let (x, z) = ((c.0 * 16 + 8 - from.0) as i64, (c.1 * 16 + 8 - from.1) as i64);
            x * x + z * z
        };
        self.candidates(seen, CHUNK_SET).into_iter().min_by_key(d)
    }
}

/// One leg of exploring: walk toward the nearest unseen chunk of `spiral` until it has been
/// seen or the walk ends. Unreachable chunks join `spiral.skip`. `None` when the bot is
/// offline.
pub async fn explore_step(bot: &Client, state: &State, spiral: &mut Spiral, keep_going: &impl Fn() -> bool) -> Option<Outcome> {
    let dim = dimension(bot)?;
    let pos = bot.position().ok()?;
    let from = (pos.x.floor() as i32, pos.z.floor() as i32);
    let use_memory = super::enabled();
    let target = with_world(&dim, |w| spiral.next(|c| use_memory && w.scanned(c), from))?;
    let (x, z) = (target.0 * 16 + 8, target.1 * 16 + 8);
    let dist = |p: azalea::Vec3| ((p.x - x as f64).powi(2) + (p.z - z as f64).powi(2)).sqrt();
    let start = dist(pos);
    // The chunk usually arrives (and gets scanned) long before the bot is in it.
    let seen = || use_memory && with_world(&dim, |w| w.scanned(target));
    let outcome = nav::go(bot, state, Target::XZ(x, z), Opts::job(60), &|| keep_going() && !seen()).await;
    let closer = bot.position().is_ok_and(|p| dist(p) < start - 8.);
    match outcome {
        // Without memory nothing marks chunks seen, so mark the ones reached.
        Outcome::Arrived => {
            spiral.skip.insert(target);
        }
        Outcome::Stuck => {
            spiral.skip.insert(target);
        }
        Outcome::TimedOut if !closer => {
            spiral.skip.insert(target);
        }
        Outcome::TimedOut | Outcome::Interrupted => {}
    }
    Some(outcome)
}

/// Explore outward from block column `origin` (default: where the bot is) until the job is
/// replaced.
pub async fn explore(bot: Client, state: State, job: u64, origin: Option<(i32, i32)>, reply: Option<ReplyTo>) {
    let keep_going = || state.current(job);
    let Ok(pos) = bot.position() else {
        state.end_job(job, false);
        return;
    };
    let (ox, oz) = origin.unwrap_or((pos.x.floor() as i32, pos.z.floor() as i32));
    let mut spiral = Spiral::around_block(ox, oz);
    let mut stuck = 0;
    let (online, msg) = loop {
        while state.fleeing.load(SeqCst) {
            bot.wait_ticks(10).await;
        }
        if state.job.load(SeqCst) != job {
            break (true, None);
        }
        if bot.position().is_err() {
            break (false, None);
        }
        *state.activity.lock() = format!("exploring around {ox} {oz}, {} chunks out", spiral.rings_done());
        match explore_step(&bot, &state, &mut spiral, &keep_going).await {
            None => {
                bot.wait_ticks(20).await;
            }
            Some(Outcome::Stuck) => {
                stuck += 1;
                if stuck >= 8 {
                    let p = bot.position().unwrap_or_default();
                    break (true, Some(format!("I keep getting stuck exploring, so I stopped at {:.0} {:.0} {:.0}.", p.x, p.y, p.z)));
                }
            }
            Some(_) => stuck = 0,
        }
    };
    if state.job.load(SeqCst) == job
        && let Some(msg) = msg
    {
        match &reply {
            Some(r) => r.send(&state, &msg),
            None => say(&state, msg),
        }
    }
    state.end_job(job, online);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spiral_goes_ring_by_ring_skipping_seen_chunks() {
        let mut s = Spiral::new((0, 0));
        // Nothing seen: the centre, then the first ring (4 chunks), then the second (8).
        let first = s.candidates(|_| false, 1);
        assert_eq!(first, vec![(0, 0)]);
        let more = s.candidates(|_| false, 5);
        assert_eq!(more.len(), 5);
        assert!(more[1..].iter().all(|c| c.0.abs() + c.1.abs() == 1));

        // Everything within 2 seen, and one chunk of ring 3: ring 3 minus that one comes next.
        let seen = |c: ChunkKey| c.0.abs() + c.1.abs() <= 2 || c == (3, 0);
        let c = s.candidates(seen, 10);
        assert_eq!(s.rings_done(), 3);
        assert!(!c.contains(&(3, 0)));
        assert_eq!(c.iter().filter(|c| c.0.abs() + c.1.abs() == 3).count(), 11);
        assert!(c.iter().all(|c| c.0.abs() + c.1.abs() >= 3));
        // No chunk twice.
        let unique: HashSet<_> = c.iter().collect();
        assert_eq!(unique.len(), c.len());
    }

    #[test]
    fn spiral_picks_the_candidate_nearest_the_bot() {
        let mut s = Spiral::new((0, 0));
        let seen = |c: ChunkKey| c == (0, 0);
        // Standing far east: rings 1 and 2 are gathered, and the east chunk of ring 2 wins.
        assert_eq!(s.next(seen, (100, 8)), Some((2, 0)));
        s.skip.insert((2, 0));
        assert_eq!(s.next(seen, (100, 8)), Some((1, 0)));
    }
}
