//! The geometry behind tunnels, staircases and ore veins, kept apart from the bot so it can be
//! tested: which blocks to dig in which order, where a vein goes, how long is left.

use std::{
    collections::{HashSet, VecDeque},
    time::Duration,
};

use azalea::{BlockPos, registry::builtin::BlockKind};

/// A horizontal unit step toward one of the four compass directions, as (dx, dz).
pub type Dir = (i32, i32);

pub const NORTH: Dir = (0, -1);
pub const SOUTH: Dir = (0, 1);
pub const EAST: Dir = (1, 0);
pub const WEST: Dir = (-1, 0);

/// The compass direction nearest a yaw in degrees (Minecraft: 0 is south, 90 west).
pub fn snap_yaw(yaw: f32) -> Dir {
    match ((yaw.rem_euclid(360.) + 45.) / 90.) as i32 % 4 {
        0 => SOUTH,
        1 => WEST,
        2 => NORTH,
        _ => EAST,
    }
}

pub fn dir_name(dir: Dir) -> &'static str {
    match dir {
        (0, z) if z < 0 => "north",
        (0, _) => "south",
        (x, _) if x > 0 => "east",
        _ => "west",
    }
}

/// `north`, `s`, `+x`... (any case) as a direction.
pub fn parse_dir(s: &str) -> Option<Dir> {
    Some(match s.to_ascii_lowercase().as_str() {
        "north" | "n" | "-z" => NORTH,
        "south" | "s" | "+z" | "z" => SOUTH,
        "east" | "e" | "+x" | "x" => EAST,
        "west" | "w" | "-x" => WEST,
        _ => return None,
    })
}

/// The direction on your right when facing `dir`.
pub fn right(dir: Dir) -> Dir {
    (-dir.1, dir.0)
}

pub fn left(dir: Dir) -> Dir {
    (dir.1, -dir.0)
}

pub fn offset(pos: BlockPos, dir: Dir, n: i32) -> BlockPos {
    BlockPos::new(pos.x + dir.0 * n, pos.y, pos.z + dir.1 * n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// A main tunnel with side branches to the left and right every few blocks.
    Branch,
    /// Parallel tunnels side by side (to the right of the first), joined at alternate ends.
    Strip,
}

impl Pattern {
    pub fn name(self) -> &'static str {
        match self {
            Pattern::Branch => "branch",
            Pattern::Strip => "strip",
        }
    }

    pub fn parse(s: &str) -> Option<Pattern> {
        match s.to_ascii_lowercase().as_str() {
            "branch" => Some(Pattern::Branch),
            "strip" => Some(Pattern::Strip),
            _ => None,
        }
    }
}

/// Tunnel sizes, from the `[mining]` config.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub length: i32,
    pub spacing: i32,
    pub side: i32,
    pub strips: i32,
}

impl Layout {
    pub fn from_config() -> Self {
        let m = &crate::config::get().mining;
        Layout { length: m.branch_length, spacing: m.branch_spacing, side: m.side_branch_length, strips: m.strip_count }
    }
}

/// One block of tunnel (feet level; the head block above goes with it), dug while standing
/// in `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub cell: BlockPos,
    pub from: BlockPos,
}

/// Every tunnel block of a pattern in digging order, starting next to `origin` (where the bot
/// stands) and heading `dir`, all at `origin`'s height.
pub fn plan(pattern: Pattern, origin: BlockPos, dir: Dir, layout: Layout) -> Vec<Step> {
    let spacing = layout.spacing.max(1);
    let mut steps = Vec::new();
    match pattern {
        Pattern::Branch => {
            let mut prev = origin;
            for i in 1..=layout.length {
                let main = offset(origin, dir, i);
                steps.push(Step { cell: main, from: prev });
                prev = main;
                if i % spacing != 0 {
                    continue;
                }
                for side in [right(dir), left(dir)] {
                    let mut from = main;
                    for j in 1..=layout.side {
                        let cell = offset(main, side, j);
                        steps.push(Step { cell, from });
                        from = cell;
                    }
                }
            }
        }
        Pattern::Strip => {
            // Back and forth like a lawnmower, so no tunnel is walked twice.
            let mut prev = origin;
            let across = right(dir);
            let mut push = |cell: BlockPos| {
                steps.push(Step { cell, from: prev });
                prev = cell;
            };
            for k in 0..layout.strips.max(1) {
                let base = offset(origin, across, k * spacing);
                let forward = k % 2 == 0;
                for n in 1..=layout.length {
                    let i = if forward { n } else { layout.length + 1 - n };
                    push(offset(base, dir, i));
                }
                if k + 1 < layout.strips && layout.length > 0 {
                    let end = offset(base, dir, if forward { layout.length } else { 1 });
                    for j in 1..spacing {
                        push(offset(end, across, j));
                    }
                }
            }
        }
    }
    steps
}

/// One column of a `tunnel` slice: the blocks to clear (top down), dug while standing in
/// `stand`, and the floor block under the column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelStep {
    pub stand: BlockPos,
    pub cells: Vec<BlockPos>,
    pub floor: BlockPos,
}

/// Sideways offsets of a tunnel `width` wide, centre first then outward. Like Baritone's
/// `tunnel h w d`, an even width puts its extra column on the +x or +z side.
pub fn tunnel_laterals(width: i32) -> Vec<i32> {
    let half = (width.max(1) - 1) / 2;
    let extra = (width.max(1) - 1) % 2;
    let mut out: Vec<i32> = (-half..=half + extra).collect();
    out.sort_by_key(|l| (l.abs(), *l));
    out
}

/// The sideways unit step for a tunnel heading `dir`: +x for north and south, +z otherwise.
fn tunnel_across(dir: Dir) -> Dir {
    if dir.0 == 0 { (1, 0) } else { (0, 1) }
}

/// Slice `n` of a tunnel dug from `origin` (the bot's feet, slice 0) toward `dir`: one step
/// per column, centre column first. Each column is dug from the column behind it, or for
/// slice 0 from the neighbouring column nearer the centre; slice 0's centre column is where
/// the bot stands, so only the blocks over its head are in it.
pub fn tunnel_slice(origin: BlockPos, dir: Dir, n: i32, width: i32, height: i32) -> Vec<TunnelStep> {
    let across = tunnel_across(dir);
    let at = |forward: i32, side: i32| offset(offset(origin, dir, forward), across, side);
    let mut steps = Vec::new();
    for l in tunnel_laterals(width) {
        let base = at(n, l);
        let (stand, low) = match (n, l) {
            (0, 0) => (origin, 2),
            (0, _) => (at(0, l - l.signum()), 0),
            _ => (at(n - 1, l), 0),
        };
        let cells: Vec<BlockPos> = (low..height.max(2)).rev().map(|y| base.up(y)).collect();
        if !cells.is_empty() {
            steps.push(TunnelStep { stand, cells, floor: base.down(1) });
        }
    }
    steps
}

/// One step of a staircase: where the feet go next, and the blocks to clear first (top down,
/// so falling gravel lands in blocks still to be dug).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StairStep {
    pub feet: BlockPos,
    pub clear: Vec<BlockPos>,
}

/// The step after standing in `from`: one forward and one down (or up), with three blocks of
/// headroom over the new feet. Going up also clears the block over the bot's head to jump.
/// The block under the new feet is never in the list.
pub fn stair_step(from: BlockPos, dir: Dir, down: bool) -> StairStep {
    let ahead = offset(from, dir, 1);
    if down {
        let feet = ahead.down(1);
        StairStep { feet, clear: vec![ahead.up(1), ahead, feet] }
    } else {
        let feet = ahead.up(1);
        StairStep { feet, clear: vec![feet.up(2), from.up(2), feet.up(1), feet] }
    }
}

/// A straight staircase from `start` to `target_y` (the stairs job takes one step at a time
/// with [`stair_step`]; this checks a whole run of them).
#[cfg(test)]
pub fn stair_plan(start: BlockPos, dir: Dir, target_y: i32) -> Vec<StairStep> {
    let mut steps = Vec::new();
    let mut feet = start;
    while feet.y != target_y {
        let step = stair_step(feet, dir, target_y < feet.y);
        feet = step.feet;
        steps.push(step);
    }
    steps
}

/// The ore blocks connected to `start` through any of their 26 neighbours (`start` itself
/// excluded), at most `limit` of them and none further than `radius` blocks out on any axis,
/// nearest to `start` first.
pub fn vein(start: BlockPos, limit: usize, radius: i32, is_ore: impl Fn(BlockPos) -> bool) -> Vec<BlockPos> {
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    let mut found = Vec::new();
    'search: while let Some(p) = queue.pop_front() {
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let n = BlockPos::new(p.x + dx, p.y + dy, p.z + dz);
                    let far = (n.x - start.x).abs().max((n.y - start.y).abs()).max((n.z - start.z).abs()) > radius;
                    if far || !seen.insert(n) || !is_ore(n) {
                        continue;
                    }
                    found.push(n);
                    if found.len() >= limit {
                        break 'search;
                    }
                    queue.push_back(n);
                }
            }
        }
    }
    let dist = |b: &BlockPos| {
        let (x, y, z) = (b.x - start.x, b.y - start.y, b.z - start.z);
        x * x + y * y + z * z
    };
    found.sort_by_key(dist);
    found
}

/// Kinds that count as the same vein: an ore and its deepslate variant.
pub fn family(kind: BlockKind) -> &'static str {
    kind.to_str().trim_start_matches("minecraft:").trim_start_matches("deepslate_")
}

/// Blocks that fall when the block under them is dug out.
pub fn falls(kind: BlockKind) -> bool {
    let id = kind.to_str().trim_start_matches("minecraft:");
    matches!(id, "gravel" | "sand" | "red_sand" | "suspicious_sand" | "suspicious_gravel" | "anvil" | "chipped_anvil" | "damaged_anvil")
        || id.ends_with("concrete_powder")
}

/// "~3m left" from how fast the first `done` of `total` went; nothing until a few are done.
pub fn eta(done: u32, total: u32, elapsed: Duration) -> Option<String> {
    if done < 3 || done >= total {
        return None;
    }
    let secs = (elapsed.as_secs_f64() / done as f64 * (total - done) as f64).round() as u64;
    Some(format!("~{} left", short_duration(secs)))
}

fn short_duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", (secs + 30) / 60),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// Whether `is_light` holds anywhere within `radius` blocks across and 3 up or down.
pub fn light_within(pos: BlockPos, radius: i32, is_light: impl Fn(BlockPos) -> bool) -> bool {
    (-radius..=radius).any(|dx| {
        (-radius..=radius).any(|dz| (-3..=3).any(|dy| is_light(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz))))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: Layout = Layout { length: 6, spacing: 3, side: 2, strips: 3 };

    #[test]
    fn yaw_snaps_to_compass() {
        assert_eq!(snap_yaw(0.), SOUTH);
        assert_eq!(snap_yaw(30.), SOUTH);
        assert_eq!(snap_yaw(80.), WEST);
        assert_eq!(snap_yaw(180.), NORTH);
        assert_eq!(snap_yaw(-170.), NORTH);
        assert_eq!(snap_yaw(-90.), EAST);
        assert_eq!(snap_yaw(270.), EAST);
        assert_eq!(snap_yaw(-30.), SOUTH);
        assert_eq!(snap_yaw(359.), SOUTH);
    }

    #[test]
    fn directions_parse_and_name() {
        for d in [NORTH, SOUTH, EAST, WEST] {
            assert_eq!(parse_dir(dir_name(d)), Some(d));
        }
        assert_eq!(parse_dir("N"), Some(NORTH));
        assert_eq!(parse_dir("-x"), Some(WEST));
        assert_eq!(parse_dir("up"), None);
        // Facing south, east is on the left.
        assert_eq!(right(SOUTH), WEST);
        assert_eq!(left(SOUTH), EAST);
        assert_eq!(right(NORTH), EAST);
    }

    #[test]
    fn branch_digs_main_tunnel_with_side_branches() {
        let o = BlockPos::new(0, 10, 0);
        let steps = plan(Pattern::Branch, o, EAST, LAYOUT);
        let cells: Vec<(i32, i32)> = steps.iter().map(|s| (s.cell.x, s.cell.z)).collect();
        assert_eq!(
            cells,
            vec![
                (1, 0), (2, 0), (3, 0),
                // right of east is south (+z), then left
                (3, 1), (3, 2), (3, -1), (3, -2),
                (4, 0), (5, 0), (6, 0),
                (6, 1), (6, 2), (6, -1), (6, -2),
            ]
        );
        assert!(steps.iter().all(|s| s.cell.y == 10 && s.from.y == 10));
        // Each block is dug from a neighbour that is already open.
        assert_eq!(steps[0].from, o);
        assert_eq!(steps[3].from, BlockPos::new(3, 10, 0));
        assert_eq!(steps[5].from, BlockPos::new(3, 10, 0));
        assert_eq!(steps[7].from, BlockPos::new(3, 10, 0));
        let open: HashSet<BlockPos> = steps.iter().map(|s| s.cell).chain([o]).collect();
        for (i, s) in steps.iter().enumerate() {
            assert!(s.from == o || steps[..i].iter().any(|p| p.cell == s.from), "step {i}");
            let d = (s.cell.x - s.from.x).abs() + (s.cell.z - s.from.z).abs();
            assert_eq!(d, 1);
            assert!(open.contains(&s.from));
        }
    }

    #[test]
    fn strip_snakes_between_parallel_tunnels() {
        let o = BlockPos::new(0, -40, 0);
        let steps = plan(Pattern::Strip, o, NORTH, Layout { length: 3, ..LAYOUT });
        let cells: Vec<(i32, i32)> = steps.iter().map(|s| (s.cell.x, s.cell.z)).collect();
        assert_eq!(
            cells,
            vec![
                (0, -1), (0, -2), (0, -3),
                (1, -3), (2, -3),
                (3, -3), (3, -2), (3, -1),
                (4, -1), (5, -1),
                (6, -1), (6, -2), (6, -3),
            ]
        );
        for (i, s) in steps.iter().enumerate() {
            let prev = if i == 0 { o } else { steps[i - 1].cell };
            assert_eq!(s.from, prev);
        }
    }

    #[test]
    fn stairs_step_down_with_headroom() {
        let start = BlockPos::new(0, 64, 0);
        let steps = stair_plan(start, SOUTH, 61);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].feet, BlockPos::new(0, 63, 1));
        assert_eq!(steps[0].clear, vec![BlockPos::new(0, 65, 1), BlockPos::new(0, 64, 1), BlockPos::new(0, 63, 1)]);
        assert_eq!(steps[2].feet, BlockPos::new(0, 61, 3));
        for s in &steps {
            // Never the block under the new feet.
            assert!(!s.clear.contains(&s.feet.down(1)));
        }
    }

    #[test]
    fn stairs_step_up_clears_jump_room() {
        let start = BlockPos::new(5, 10, 5);
        let steps = stair_plan(start, WEST, 12);
        assert_eq!(steps.len(), 2);
        let s = &steps[0];
        assert_eq!(s.feet, BlockPos::new(4, 11, 5));
        assert!(s.clear.contains(&BlockPos::new(5, 12, 5)));
        for h in 0..3 {
            assert!(s.clear.contains(&s.feet.up(h)));
        }
        assert!(!s.clear.contains(&s.feet.down(1)));
        assert!(stair_plan(start, WEST, 10).is_empty());
    }

    #[test]
    fn vein_follows_diagonals_nearest_first() {
        let ore: HashSet<BlockPos> =
            [(1, 0, 0), (2, 1, 0), (3, 2, 1), (0, 0, 5), (-1, -1, -1)].into_iter().map(|(x, y, z)| BlockPos::new(x, y, z)).collect();
        let found = vein(BlockPos::new(0, 0, 0), 10, 8, |p| ore.contains(&p));
        assert_eq!(found, vec![BlockPos::new(1, 0, 0), BlockPos::new(-1, -1, -1), BlockPos::new(2, 1, 0), BlockPos::new(3, 2, 1)]);
        // Bounded by count and by distance.
        assert_eq!(vein(BlockPos::new(0, 0, 0), 2, 8, |p| ore.contains(&p)).len(), 2);
        assert_eq!(vein(BlockPos::new(0, 0, 0), 10, 2, |p| ore.contains(&p)).len(), 3);
        // A solid wall of ore stops at the limit instead of eating the world.
        assert_eq!(vein(BlockPos::new(0, 0, 0), 32, 100, |_| true).len(), 32);
    }

    #[test]
    fn ore_families_and_falling_blocks() {
        assert_eq!(family(BlockKind::DeepslateIronOre), family(BlockKind::IronOre));
        assert_ne!(family(BlockKind::GoldOre), family(BlockKind::NetherGoldOre));
        assert!(falls(BlockKind::Gravel));
        assert!(falls(BlockKind::RedConcretePowder));
        assert!(!falls(BlockKind::Stone));
    }

    #[test]
    fn eta_from_rate() {
        assert_eq!(eta(2, 100, Duration::from_secs(10)), None);
        assert_eq!(eta(10, 10, Duration::from_secs(10)), None);
        assert_eq!(eta(10, 40, Duration::from_secs(20)).as_deref(), Some("~1m left"));
        assert_eq!(eta(10, 15, Duration::from_secs(20)).as_deref(), Some("~10s left"));
        assert_eq!(eta(5, 1000, Duration::from_secs(60)).as_deref(), Some("~3h19m left"));
    }

    #[test]
    fn light_search_box() {
        let torch = BlockPos::new(7, 2, 0);
        assert!(light_within(BlockPos::new(0, 0, 0), 7, |p| p == torch));
        assert!(!light_within(BlockPos::new(0, 0, 0), 6, |p| p == torch));
        assert!(!light_within(BlockPos::new(0, -2, 0), 7, |p| p == torch));
    }

    #[test]
    fn tunnel_columns_centre_out() {
        assert_eq!(tunnel_laterals(1), vec![0]);
        assert_eq!(tunnel_laterals(2), vec![0, 1]);
        assert_eq!(tunnel_laterals(3), vec![0, -1, 1]);
        assert_eq!(tunnel_laterals(4), vec![0, -1, 1, 2]);
    }

    #[test]
    fn tunnel_block_order() {
        let o = BlockPos::new(0, 64, 0);
        // The default 1x2 tunnel heading east: dig x+1 from the bot's own block, top first.
        let s = tunnel_slice(o, EAST, 1, 1, 2);
        assert_eq!(s, vec![TunnelStep { stand: o, cells: vec![BlockPos::new(1, 65, 0), BlockPos::new(1, 64, 0)], floor: BlockPos::new(1, 63, 0) }]);
        // Slice 0 of a 3 high, 3 wide tunnel heading south (sideways is x): over the bot's
        // head first, then the side columns dug from the centre.
        let s = tunnel_slice(o, SOUTH, 0, 3, 3);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].cells, vec![BlockPos::new(0, 66, 0)]);
        assert_eq!(s[1].stand, o);
        assert_eq!(s[1].cells, vec![BlockPos::new(-1, 66, 0), BlockPos::new(-1, 65, 0), BlockPos::new(-1, 64, 0)]);
        assert_eq!(s[2].cells[2], BlockPos::new(1, 64, 0));
        // A 2 high slice 0 has nothing over the bot's head; 5 wide reaches the outer columns
        // from the inner ones.
        let s = tunnel_slice(o, NORTH, 0, 5, 2);
        assert_eq!(s.len(), 4);
        assert_eq!(s[2].stand, BlockPos::new(-1, 64, 0));
        assert_eq!(s[2].cells[1], BlockPos::new(-2, 64, 0));
        // Further slices stand in the slice behind, same column.
        let s = tunnel_slice(o, NORTH, 3, 3, 2);
        assert_eq!(s[1].stand, BlockPos::new(-1, 64, -2));
        assert_eq!(s[1].cells, vec![BlockPos::new(-1, 65, -3), BlockPos::new(-1, 64, -3)]);
    }
}
