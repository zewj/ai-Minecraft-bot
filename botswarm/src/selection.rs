//! Selections, like Baritone's `#sel` (itself WorldEdit-like): boxes marked with `sel pos1` /
//! `sel pos2`, reshaped with expand/contract/shift, then filled, hollowed into walls or a
//! shell, cleared, or searched and replaced, all as ordinary builds. `sel copy` saves the
//! selected blocks as a `.schem` in the schematics folder and `sel paste` builds them
//! elsewhere.
//!
//! The selection list is shared by the whole swarm ([`Selections`]). Build orders carry their
//! boxes in their key (`sel fill minecraft:stone @ 0 64 0 9 70 9`), so a saved build resumes
//! without the selections it was made from.

use std::collections::HashSet;

use azalea::{BlockPos, block::BlockState, world::World};
use parking_lot::Mutex;

use crate::{
    build::Build,
    schematic::{self, Transform},
};

/// Most blocks one order may cover, the same cap as `clear`.
const MAX_VOLUME: i64 = 2_000_000;

pub const HELP: &str = "sel pos1|pos2 [x y z], sel list, sel clear, sel undo, sel expand|contract|shift [all|newest|oldest] <up|down|north|south|east|west|all> <n>, \
sel fill|walls|shell|sphere|hsphere <block>, sel cylinder|hcylinder <block> [x|y|z], sel cleararea, sel replace <from...> <to>, sel copy [x y z], sel paste [x y z]";

/// The swarm's selections: a corner waiting for its partner, the boxes, and what was copied.
#[derive(Default)]
pub struct Selections {
    inner: Mutex<State>,
}

#[derive(Default)]
struct State {
    pos1: Option<BlockPos>,
    boxes: Vec<Sel>,
    clipboard: Option<Clipboard>,
}

/// A copied selection: the `.schem` it went into, and where its lowest corner was relative to
/// the position it was copied from.
#[derive(Clone, Debug)]
struct Clipboard {
    name: String,
    offset: BlockPos,
}

/// One box, both corners included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sel {
    pub min: BlockPos,
    pub max: BlockPos,
}

impl Sel {
    pub fn new(a: BlockPos, b: BlockPos) -> Self {
        Sel { min: BlockPos::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z)), max: BlockPos::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z)) }
    }

    pub fn size(self) -> [i32; 3] {
        [self.max.x - self.min.x + 1, self.max.y - self.min.y + 1, self.max.z - self.min.z + 1]
    }

    pub fn volume(self) -> i64 {
        self.size().iter().map(|&s| s as i64).product()
    }

    pub fn contains(self, p: BlockPos) -> bool {
        (self.min.x..=self.max.x).contains(&p.x) && (self.min.y..=self.max.y).contains(&p.y) && (self.min.z..=self.max.z).contains(&p.z)
    }

    /// Every position, x fastest, then z, then y.
    fn positions(self) -> impl Iterator<Item = BlockPos> {
        (self.min.y..=self.max.y)
            .flat_map(move |y| (self.min.z..=self.max.z).flat_map(move |z| (self.min.x..=self.max.x).map(move |x| BlockPos::new(x, y, z))))
    }

    fn label(self) -> String {
        let [x, y, z] = self.size();
        format!("{} {} {} to {} {} {} ({x}x{y}x{z})", self.min.x, self.min.y, self.min.z, self.max.x, self.max.y, self.max.z)
    }

    /// Push the face on the `dir` side out by `n` (every face, for `All`).
    pub fn expand(self, dir: Dir, n: i32) -> Sel {
        let (mut min, mut max) = (self.min, self.max);
        match dir {
            Dir::All => {
                min = min - BlockPos::new(n, n, n);
                max = max + BlockPos::new(n, n, n);
            }
            Dir::Up => max.y += n,
            Dir::Down => min.y -= n,
            Dir::North => min.z -= n,
            Dir::South => max.z += n,
            Dir::East => max.x += n,
            Dir::West => min.x -= n,
        }
        Sel::clamped(min, max, self)
    }

    /// Like Baritone: move the face opposite `dir` toward `dir` by `n` (`contract up 2` raises
    /// the floor); `All` pulls every face in. A box never shrinks below one block thick.
    pub fn contract(self, dir: Dir, n: i32) -> Sel {
        let (mut min, mut max) = (self.min, self.max);
        match dir {
            Dir::All => {
                min = min + BlockPos::new(n, n, n);
                max = max - BlockPos::new(n, n, n);
            }
            Dir::Up => min.y += n,
            Dir::Down => max.y -= n,
            Dir::North => max.z -= n,
            Dir::South => min.z += n,
            Dir::East => min.x += n,
            Dir::West => max.x -= n,
        }
        Sel::clamped(min, max, self)
    }

    pub fn shift(self, dir: Dir, n: i32) -> Option<Sel> {
        let step = dir.step()? * n;
        Some(Sel { min: self.min + step, max: self.max + step })
    }

    /// The box from moved faces; a face pushed past its opposite stops at it, so the box keeps
    /// at least one block on that axis.
    fn clamped(min: BlockPos, max: BlockPos, before: Sel) -> Sel {
        let fix = |lo: i32, hi: i32, old_lo: i32| -> (i32, i32) {
            match (lo <= hi, lo != old_lo) {
                (true, _) => (lo, hi),
                // The low face moved up past the high one.
                (false, true) => (hi, hi),
                (false, false) => (lo, lo),
            }
        };
        let (x0, x1) = fix(min.x, max.x, before.min.x);
        let (y0, y1) = fix(min.y, max.y, before.min.y);
        let (z0, z1) = fix(min.z, max.z, before.min.z);
        Sel { min: BlockPos::new(x0, y0, z0), max: BlockPos::new(x1, y1, z1) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    North,
    South,
    East,
    West,
    All,
}

impl Dir {
    pub fn parse(s: &str) -> Option<Dir> {
        Some(match s.to_ascii_lowercase().as_str() {
            "up" | "u" => Dir::Up,
            "down" | "d" => Dir::Down,
            "north" | "n" => Dir::North,
            "south" | "s" => Dir::South,
            "east" | "e" => Dir::East,
            "west" | "w" => Dir::West,
            "all" | "a" => Dir::All,
            _ => return None,
        })
    }

    fn step(self) -> Option<BlockPos> {
        Some(match self {
            Dir::Up => BlockPos::new(0, 1, 0),
            Dir::Down => BlockPos::new(0, -1, 0),
            Dir::North => BlockPos::new(0, 0, -1),
            Dir::South => BlockPos::new(0, 0, 1),
            Dir::East => BlockPos::new(1, 0, 0),
            Dir::West => BlockPos::new(-1, 0, 0),
            Dir::All => return None,
        })
    }
}

/// What a fill-like order puts in each box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Fill,
    /// The four sides, every layer.
    Walls,
    /// The sides, floor and ceiling.
    Shell,
    /// The ellipsoid touching the box's sides (just its surface unless `filled`).
    Sphere { filled: bool },
    /// The elliptic cylinder along `axis` fitting the box (just its side unless `filled`).
    Cylinder { filled: bool, axis: Axis },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Shape {
    fn keeps(self, sel: Sel, p: BlockPos) -> bool {
        let side = p.x == sel.min.x || p.x == sel.max.x || p.z == sel.min.z || p.z == sel.max.z;
        let [w, h, l] = sel.size().map(f64::from);
        let (x, y, z) = ((p.x - sel.min.x) as f64, (p.y - sel.min.y) as f64, (p.z - sel.min.z) as f64);
        match self {
            Shape::Fill => true,
            Shape::Walls => side,
            Shape::Shell => side || p.y == sel.min.y || p.y == sel.max.y,
            // Baritone's SphereMask and CylinderMask, block for block.
            Shape::Sphere { filled } => {
                let (cx, cy, cz) = (w / 2., h / 2., l / 2.);
                let outside = |dx: f64, dy: f64, dz: f64| dx * dx / (cx * cx) + dy * dy / (cy * cy) + dz * dz / (cz * cz) > 1.;
                let (dx, dy, dz) = ((x + 0.5 - cx).abs(), (y + 0.5 - cy).abs(), (z + 0.5 - cz).abs());
                !outside(dx, dy, dz) && (filled || outside(dx + 1., dy, dz) || outside(dx, dy + 1., dz) || outside(dx, dy, dz + 1.))
            }
            Shape::Cylinder { filled, axis } => {
                let a = |x: f64, y: f64| if axis == Axis::X { y } else { x };
                let b = |y: f64, z: f64| if axis == Axis::Z { y } else { z };
                let (ca, cb) = (a(w, h) / 2., b(h, l) / 2.);
                let (ra, rb) = ((ca - 1.) * (ca - 1.), (cb - 1.) * (cb - 1.));
                let outside = |da: f64, db: f64| da * da / ra + db * db / rb > 1.;
                let (da, db) = ((a(x, y) + 0.5 - ca).abs(), (b(y, z) + 0.5 - cb).abs());
                !outside(da, db) && (filled || outside(da + 1., db) || outside(da, db + 1.))
            }
        }
    }

    /// The command word for the shape, as in keys.
    fn word(self) -> &'static str {
        match self {
            Shape::Fill => "fill",
            Shape::Walls => "walls",
            Shape::Shell => "shell",
            Shape::Sphere { filled: true } => "sphere",
            Shape::Sphere { filled: false } => "hsphere",
            Shape::Cylinder { filled: true, .. } => "cylinder",
            Shape::Cylinder { filled: false, .. } => "hcylinder",
        }
    }
}

/// `block` in the shape of each box; where boxes overlap, the later one wins.
pub fn shape_plan(boxes: &[Sel], shape: Shape, block: BlockState) -> Vec<(BlockPos, BlockState)> {
    let mut seen: HashSet<BlockPos> = HashSet::new();
    let mut plan = Vec::new();
    for &sel in boxes {
        for p in sel.positions().filter(|p| shape.keeps(sel, *p)) {
            if seen.insert(p) {
                plan.push((p, block));
            }
        }
    }
    plan
}

/// Whether a `sel` command starts a build (every bot runs these; the others change the shared
/// selections and should run once).
pub fn builds(args: &[&str]) -> bool {
    args.first().is_some_and(|a| {
        matches!(
            a.to_ascii_lowercase().as_str(),
            "fill" | "set" | "f" | "s" | "walls" | "w" | "shell" | "shl" | "sphere" | "sph" | "hsphere" | "hsph" | "cylinder" | "cyl" | "hcylinder"
                | "hcyl" | "cleararea" | "ca" | "replace" | "r" | "paste" | "p"
        )
    })
}

/// A build a `sel` command asks for: its canonical key (also how it resumes), the
/// acknowledgement, and what to build.
#[derive(Debug)]
pub struct BuildOrder {
    pub key: String,
    pub ack: String,
    what: Order,
}

#[derive(Debug)]
enum Order {
    Shape { name: String, plan: Vec<(BlockPos, BlockState)> },
    Replace { plan: Vec<(BlockPos, BlockState)>, from: HashSet<azalea::registry::builtin::BlockKind> },
    Paste { name: String, origin: BlockPos },
}

impl BuildOrder {
    pub fn make(self) -> eyre::Result<Build> {
        Ok(match self.what {
            Order::Shape { name, plan } => Build::new(name, self.key, plan),
            Order::Replace { plan, from } => Build::replacing("replace".into(), self.key, plan, from),
            Order::Paste { name, origin } => {
                let path = schematic::find(&name).ok_or_else(|| eyre::eyre!("the copied blocks ({name}.schem) are gone from the schematics folder"))?;
                let (plan, _) = schematic::load_plan(&path, origin, Transform::default())?;
                Build::new("paste".into(), self.key, plan)
            }
        })
    }
}

/// `sel fill|walls|shell <block>`, `sel cleararea`, `sel replace <from...> <to>`, `sel paste
/// [x y z]`: the build to start (with the shared build path). `sender` is where the sender
/// stands, if a bot can see them. Explicit boxes after `@` (as in keys) stand in for the
/// selections.
pub fn order(sels: &Selections, args: &[&str], sender: Option<BlockPos>) -> eyre::Result<BuildOrder> {
    let (head, explicit) = match args.iter().position(|a| *a == "@") {
        Some(i) => (&args[..i], Some(numbers(&args[i + 1..])?)),
        None => (args, None),
    };
    let Some((action, params)) = head.split_first() else { eyre::bail!("{HELP}") };
    let action = action.to_ascii_lowercase();
    if matches!(action.as_str(), "paste" | "p") {
        return paste(sels, params, explicit, sender);
    }
    let boxes = match explicit {
        Some(n) => {
            if n.is_empty() || n.len() % 6 != 0 {
                eyre::bail!("after @ come boxes of six numbers: x1 y1 z1 x2 y2 z2");
            }
            n.chunks(6).map(|c| Sel::new(BlockPos::new(c[0], c[1], c[2]), BlockPos::new(c[3], c[4], c[5]))).collect()
        }
        None => sels.inner.lock().boxes.clone(),
    };
    if boxes.is_empty() {
        eyre::bail!("there are no selections; mark one with sel pos1 and sel pos2");
    }
    let volume: i64 = boxes.iter().map(|s| s.volume()).sum();
    if volume > MAX_VOLUME {
        eyre::bail!("the selections hold {volume} blocks; keep it under 2 million");
    }
    let boxes_text: Vec<String> = boxes.iter().map(|s| format!("{} {} {} {} {} {}", s.min.x, s.min.y, s.min.z, s.max.x, s.max.y, s.max.z)).collect();
    let boxes_text = boxes_text.join(" ");
    let count = boxes.len();
    let what = if count == 1 { "the selection".to_string() } else { format!("{count} selections") };
    let block = |text: &str| -> eyre::Result<BlockState> { schematic::parse_block(text).ok_or_else(|| eyre::eyre!("there's no block called {text}")) };
    let short = |s: BlockState| crate::place::block_id(s).to_string();
    let (shape, verb) = match action.as_str() {
        "fill" | "set" | "f" | "s" => (Shape::Fill, "Filling"),
        "walls" | "w" => (Shape::Walls, "Building walls around"),
        "shell" | "shl" => (Shape::Shell, "Building a shell around"),
        "sphere" | "sph" => (Shape::Sphere { filled: true }, "Building a sphere in"),
        "hsphere" | "hsph" => (Shape::Sphere { filled: false }, "Building a hollow sphere in"),
        op @ ("cylinder" | "cyl" | "hcylinder" | "hcyl") => {
            let axis = match params.get(1).map(|a| a.to_ascii_lowercase()).as_deref() {
                None | Some("y") => Axis::Y,
                Some("x") => Axis::X,
                Some("z") => Axis::Z,
                _ => eyre::bail!("the cylinder's axis must be x, y or z"),
            };
            let filled = !op.starts_with('h');
            (Shape::Cylinder { filled, axis }, if filled { "Building a cylinder in" } else { "Building a hollow cylinder in" })
        }
        "cleararea" | "ca" => {
            if !params.is_empty() {
                eyre::bail!("sel cleararea takes no block");
            }
            let plan = shape_plan(&boxes, Shape::Fill, BlockState::AIR);
            return Ok(BuildOrder {
                key: format!("sel cleararea @ {boxes_text}"),
                ack: format!("Clearing {what} ({} blocks).", plan.len()),
                what: Order::Shape { name: "cleararea".into(), plan },
            });
        }
        "replace" | "r" => {
            let [from @ .., to] = params else { eyre::bail!("sel replace <from...> <to>") };
            if from.is_empty() {
                eyre::bail!("sel replace <from...> <to>");
            }
            let to = block(to)?;
            let from: Vec<BlockState> = from.iter().map(|f| block(f)).collect::<eyre::Result<_>>()?;
            let from_text: Vec<String> = from.iter().map(|s| schematic::block_string(*s)).collect();
            let from_names: Vec<String> = from.iter().map(|s| short(*s)).collect();
            let plan = shape_plan(&boxes, Shape::Fill, to);
            return Ok(BuildOrder {
                key: format!("sel replace {} {} @ {boxes_text}", from_text.join(" "), schematic::block_string(to)),
                ack: format!("Replacing {} with {} in {what}.", from_names.join(", "), short(to)),
                what: Order::Replace { plan, from: from.iter().map(|s| s.as_block_kind()).collect() },
            });
        }
        _ => eyre::bail!("{HELP}"),
    };
    let (text, axis_text) = match (shape, params) {
        (Shape::Cylinder { axis, .. }, [text] | [text, _]) => (*text, format!(" {}", format!("{axis:?}").to_lowercase())),
        (_, [text]) => (*text, String::new()),
        _ => eyre::bail!("sel {action} <block>"),
    };
    let state = block(text)?;
    let plan = shape_plan(&boxes, shape, state);
    let word = shape.word();
    Ok(BuildOrder {
        key: format!("sel {word} {}{axis_text} @ {boxes_text}", schematic::block_string(state)),
        ack: format!("{verb} {what} with {} ({} blocks).", short(state), plan.len()),
        what: Order::Shape { name: format!("{word} {}", short(state)), plan },
    })
}

fn paste(sels: &Selections, params: &[&str], explicit: Option<Vec<i32>>, sender: Option<BlockPos>) -> eyre::Result<BuildOrder> {
    let (name, origin) = match explicit {
        // From a key: `sel paste <name> @ x y z`, the lowest corner.
        Some(n) => {
            let ([name], &[x, y, z]) = (params, &n[..]) else { eyre::bail!("sel paste <copy> @ x y z") };
            (name.to_string(), BlockPos::new(x, y, z))
        }
        None => {
            let clip = sels.inner.lock().clipboard.clone().ok_or_else(|| eyre::eyre!("nothing copied yet; use sel copy first"))?;
            let at = position(params, sender, "sel paste")?;
            (clip.name, at + clip.offset)
        }
    };
    if !crate::upload::valid_name(&name) {
        eyre::bail!("that's not a copy's name");
    }
    Ok(BuildOrder {
        key: format!("sel paste {name} @ {} {} {}", origin.x, origin.y, origin.z),
        ack: format!("Pasting at {} {} {}.", origin.x, origin.y, origin.z),
        what: Order::Paste { name, origin },
    })
}

/// The commands that change the shared selections (`pos1`, `pos2`, `list`, `clear`, `undo`,
/// `expand`, `contract`, `shift`, `copy`): the reply line. Run them once for the swarm.
/// `world` is only read by `copy`.
pub fn edit(sels: &Selections, args: &[&str], sender: Option<BlockPos>, world: Option<&World>) -> eyre::Result<String> {
    let Some((action, params)) = args.split_first() else { return Ok(list(&sels.inner.lock())) };
    let mut state = sels.inner.lock();
    match action.to_ascii_lowercase().as_str() {
        "pos1" | "p1" | "1" => {
            let p = position(params, sender, "sel pos1")?;
            state.pos1 = Some(p);
            Ok(format!("Position 1 set at {} {} {}.", p.x, p.y, p.z))
        }
        "pos2" | "p2" | "2" => {
            let Some(first) = state.pos1 else { eyre::bail!("set pos1 first") };
            let sel = Sel::new(first, position(params, sender, "sel pos2")?);
            if sel.volume() > MAX_VOLUME {
                eyre::bail!("that box holds {} blocks; keep it under 2 million", sel.volume());
            }
            state.boxes.push(sel);
            state.pos1 = None;
            Ok(format!("Selection {} added: {}.", state.boxes.len(), sel.label()))
        }
        "list" | "l" => Ok(list(&state)),
        "clear" | "c" => {
            let n = state.boxes.len();
            state.boxes.clear();
            state.pos1 = None;
            Ok(format!("Removed {n} selection{}.", if n == 1 { "" } else { "s" }))
        }
        "undo" | "u" => {
            if state.pos1.take().is_some() {
                Ok("Undid pos1.".into())
            } else if let Some(sel) = state.boxes.pop() {
                Ok(format!("Removed the last selection ({}).", sel.label()))
            } else {
                eyre::bail!("nothing to undo")
            }
        }
        op @ ("expand" | "ex" | "contract" | "ct" | "shift" | "sh") => {
            let (which, dir, n) = match params {
                [which, dir, n] => (*which, *dir, *n),
                [dir, n] => ("all", *dir, *n),
                _ => eyre::bail!("sel {op} [all|newest|oldest] <up|down|north|south|east|west|all> <n>"),
            };
            let dir = Dir::parse(dir).ok_or_else(|| eyre::eyre!("the direction must be up, down, north, south, east, west or all"))?;
            let n: i32 = n.parse().map_err(|_| eyre::eyre!("the number of blocks must be a whole number"))?;
            let len = state.boxes.len();
            if len == 0 {
                eyre::bail!("there are no selections");
            }
            let targets = match which.to_ascii_lowercase().as_str() {
                "all" | "a" => 0..len,
                "newest" | "n" => len - 1..len,
                "oldest" | "o" => 0..1,
                _ => eyre::bail!("pick all, newest or oldest selections"),
            };
            let count = targets.len();
            for i in targets {
                let sel = state.boxes[i];
                state.boxes[i] = match op {
                    "expand" | "ex" => sel.expand(dir, n),
                    "contract" | "ct" => sel.contract(dir, n),
                    _ => sel.shift(dir, n).ok_or_else(|| eyre::eyre!("shift needs one direction, not all"))?,
                };
            }
            Ok(format!("Changed {count} selection{}. {}", if count == 1 { "" } else { "s" }, list(&state)))
        }
        "copy" | "cp" => {
            let at = position(params, sender, "sel copy")?;
            let world = world.ok_or_else(|| eyre::eyre!("I can't see the world right now"))?;
            let (name, origin) = copy(&state.boxes, world)?;
            state.clipboard = Some(Clipboard { name: name.clone(), offset: origin - at });
            Ok(format!("Copied {} (saved as {name}.schem). Paste it with sel paste [x y z].", list_boxes(&state.boxes)))
        }
        _ if builds(args) => eyre::bail!("that one builds; it isn't a selection edit"),
        _ => eyre::bail!("{HELP}"),
    }
}

/// Save the selected blocks (structure voids between boxes, so they're left alone when
/// pasted) as `schematics/sel-<hash>.schem`. Returns the name and the lowest corner.
fn copy(boxes: &[Sel], world: &World) -> eyre::Result<(String, BlockPos)> {
    let (blocks, size, origin) = gather(boxes, |p| world.get_block_state(p))?;
    let name = format!("sel-{:08x}", fnv(&blocks, size) as u32);
    std::fs::create_dir_all(crate::SCHEMATICS)?;
    schematic::write_schem(std::path::Path::new(&format!("{}/{name}.schem", crate::SCHEMATICS)), size, &blocks)?;
    Ok((name, origin))
}

/// The blocks of the boxes' bounding box (x fastest, then z, then y), structure voids outside
/// every box; its size; and its lowest corner. Fails if part of it isn't loaded.
fn gather(boxes: &[Sel], get: impl Fn(BlockPos) -> Option<BlockState>) -> eyre::Result<(Vec<BlockState>, [u16; 3], BlockPos)> {
    let Some(first) = boxes.first() else { eyre::bail!("there are no selections; mark one with sel pos1 and sel pos2") };
    let bounds = boxes.iter().fold(*first, |a, b| Sel::new(BlockPos::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y), a.min.z.min(b.min.z)), BlockPos::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y), a.max.z.max(b.max.z))));
    let [sx, sy, sz] = bounds.size();
    if bounds.volume() > MAX_VOLUME || [sx, sy, sz].iter().any(|&s| s > u16::MAX as i32) {
        eyre::bail!("the selections span {} blocks; keep it under 2 million", bounds.volume());
    }
    let void = schematic::parse_block("structure_void").expect("structure_void exists");
    let mut blocks = Vec::with_capacity(bounds.volume() as usize);
    for p in bounds.positions() {
        if !boxes.iter().any(|s| s.contains(p)) {
            blocks.push(void);
            continue;
        }
        blocks.push(get(p).ok_or_else(|| eyre::eyre!("part of the selection ({} {} {}) isn't loaded", p.x, p.y, p.z))?);
    }
    Ok((blocks, [sx as u16, sy as u16, sz as u16], bounds.min))
}

/// FNV-1a over the block ids and size: names copies by content, so copying the same thing
/// twice reuses one file.
fn fnv(blocks: &[BlockState], size: [u16; 3]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let ids = blocks.iter().map(|b| b.id() as u64).chain(size.iter().map(|&s| s as u64));
    for id in ids {
        for byte in id.to_le_bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn list(state: &State) -> String {
    let mut text = if state.boxes.is_empty() { "No selections.".to_string() } else { format!("Selections: {}.", list_boxes(&state.boxes)) };
    if let Some(p) = state.pos1 {
        text.push_str(&format!(" Position 1 at {} {} {}, waiting for pos2.", p.x, p.y, p.z));
    }
    text
}

fn list_boxes(boxes: &[Sel]) -> String {
    let parts: Vec<String> = boxes.iter().enumerate().map(|(i, s)| format!("{}) {}", i + 1, s.label())).collect();
    parts.join("; ")
}

/// Whole-block coordinates from the arguments, or the sender's position without them.
fn position(params: &[&str], sender: Option<BlockPos>, usage: &str) -> eyre::Result<BlockPos> {
    match numbers(params)?[..] {
        [] => sender.ok_or_else(|| eyre::eyre!("I can't see you; add coordinates: {usage} x y z")),
        [x, y, z] => Ok(BlockPos::new(x, y, z)),
        _ => eyre::bail!("{usage} [x y z]"),
    }
}

/// Numbers as whole blocks; decimals (from F3) are floored.
fn numbers(args: &[&str]) -> eyre::Result<Vec<i32>> {
    args.iter().map(|a| a.parse::<f64>().map(|v| v.floor() as i32).map_err(|_| eyre::eyre!("coordinates must be numbers"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts per block in a plan.
    fn census(plan: &[(BlockPos, BlockState)]) -> std::collections::HashMap<BlockState, usize> {
        let mut counts = std::collections::HashMap::new();
        for (_, s) in plan {
            *counts.entry(*s).or_default() += 1;
        }
        counts
    }

    fn p(x: i32, y: i32, z: i32) -> BlockPos {
        BlockPos::new(x, y, z)
    }

    fn stone() -> BlockState {
        schematic::parse_block("stone").unwrap()
    }

    #[test]
    fn spheres_and_cylinders_match_baritone() {
        let cube = Sel::new(p(0, 0, 0), p(2, 2, 2));
        assert_eq!(shape_plan(&[cube], Shape::Sphere { filled: true }, stone()).len(), 19, "all but the corners");
        let hollow = shape_plan(&[cube], Shape::Sphere { filled: false }, stone());
        assert_eq!(hollow.len(), 18);
        assert!(!hollow.iter().any(|(q, _)| *q == p(1, 1, 1)));
        let disc = Sel::new(p(0, 0, 0), p(4, 0, 4));
        assert_eq!(shape_plan(&[disc], Shape::Cylinder { filled: true, axis: Axis::Y }, stone()).len(), 9);
        let ring = shape_plan(&[disc], Shape::Cylinder { filled: false, axis: Axis::Y }, stone());
        assert_eq!(ring.len(), 8);
        assert!(!ring.iter().any(|(q, _)| *q == p(2, 0, 2)));
        let sels = Selections::default();
        sels.inner.lock().boxes.push(disc);
        assert_eq!(order(&sels, &["hcyl", "stone", "Y"], None).unwrap().key, "sel hcylinder minecraft:stone y @ 0 0 0 4 0 4");
        assert!(order(&sels, &["cyl", "stone", "w"], None).is_err());
    }

    #[test]
    fn fill_walls_and_shell_shapes() {
        let sel = Sel::new(p(2, 5, 2), p(0, 3, 0)); // 3x3x3
        assert_eq!(sel.volume(), 27);
        assert_eq!(shape_plan(&[sel], Shape::Fill, stone()).len(), 27);
        let walls = shape_plan(&[sel], Shape::Walls, stone());
        assert_eq!(walls.len(), 24, "everything but the middle column");
        assert!(!walls.iter().any(|(q, _)| q.x == 1 && q.z == 1));
        let shell = shape_plan(&[sel], Shape::Shell, stone());
        assert_eq!(shell.len(), 26, "everything but the very middle");
        assert!(!shell.iter().any(|(q, _)| *q == p(1, 4, 1)));
        // Overlapping boxes don't plan a spot twice.
        let other = Sel::new(p(2, 3, 2), p(3, 3, 3));
        assert_eq!(shape_plan(&[sel, other], Shape::Fill, stone()).len(), 27 + 4 - 1);
    }

    #[test]
    fn expand_contract_and_shift() {
        let sel = Sel::new(p(0, 64, 0), p(4, 66, 4));
        assert_eq!(sel.expand(Dir::Up, 2), Sel::new(p(0, 64, 0), p(4, 68, 4)));
        assert_eq!(sel.expand(Dir::North, 1), Sel::new(p(0, 64, -1), p(4, 66, 4)));
        assert_eq!(sel.expand(Dir::All, 1), Sel::new(p(-1, 63, -1), p(5, 67, 5)));
        assert_eq!(sel.contract(Dir::Up, 1), Sel::new(p(0, 65, 0), p(4, 66, 4)), "contract up raises the floor");
        assert_eq!(sel.contract(Dir::East, 2), Sel::new(p(2, 64, 0), p(4, 66, 4)));
        assert_eq!(sel.contract(Dir::Up, 10), Sel::new(p(0, 66, 0), p(4, 66, 4)), "never thinner than a block");
        assert_eq!(sel.contract(Dir::All, 1), Sel::new(p(1, 65, 1), p(3, 65, 3)));
        assert_eq!(sel.shift(Dir::West, 3), Some(Sel::new(p(-3, 64, 0), p(1, 66, 4))));
        assert_eq!(sel.shift(Dir::All, 3), None);
    }

    #[test]
    fn selection_commands_edit_the_shared_list() {
        let sels = Selections::default();
        assert!(edit(&sels, &["pos2"], Some(p(0, 0, 0)), None).is_err(), "pos1 first");
        edit(&sels, &["pos1"], Some(p(0, 64, 0)), None).unwrap();
        let added = edit(&sels, &["pos2", "3", "65", "-2.5"], None, None).unwrap();
        assert!(added.contains("0 64 -3 to 3 65 0 (4x2x4)"), "{added}");
        edit(&sels, &["expand", "newest", "up", "1"], None, None).unwrap();
        assert_eq!(sels.inner.lock().boxes, vec![Sel::new(p(0, 64, -3), p(3, 66, 0))]);
        assert!(edit(&sels, &["shift", "all", "2"], None, None).is_err());
        edit(&sels, &["shift", "east", "2"], None, None).unwrap();
        assert_eq!(sels.inner.lock().boxes[0].min, p(2, 64, -3));
        assert_eq!(edit(&sels, &["undo"], None, None).unwrap(), "Removed the last selection (2 64 -3 to 5 66 0 (4x3x4)).");
        assert_eq!(edit(&sels, &["list"], None, None).unwrap(), "No selections.");
        assert!(edit(&sels, &["pos1"], None, None).is_err(), "no coordinates and no sender");
    }

    #[test]
    fn orders_carry_their_boxes_in_the_key() {
        let sels = Selections::default();
        assert!(order(&sels, &["fill", "stone"], None).is_err(), "no selections");
        edit(&sels, &["pos1", "0", "64", "0"], None, None).unwrap();
        edit(&sels, &["pos2", "2", "65", "2"], None, None).unwrap();
        let o = order(&sels, &["walls", "stone"], None).unwrap();
        assert_eq!(o.key, "sel walls minecraft:stone @ 0 64 0 2 65 2");
        // The key alone makes the same order, without the selections.
        let args: Vec<&str> = o.key.split(' ').skip(1).collect();
        let again = order(&Selections::default(), &args, None).unwrap();
        assert_eq!(again.key, o.key);
        let Order::Shape { plan, .. } = again.what else { panic!() };
        assert_eq!(plan.len(), 16);

        let r = order(&sels, &["replace", "dirt", "grass_block", "glass"], None).unwrap();
        assert_eq!(r.key, "sel replace minecraft:dirt minecraft:grass_block[snowy=false] minecraft:glass @ 0 64 0 2 65 2");
        let Order::Replace { plan, from } = r.what else { panic!() };
        assert_eq!((plan.len(), from.len()), (18, 2));
        let clear = order(&sels, &["ca"], None).unwrap();
        assert_eq!(clear.key, "sel cleararea @ 0 64 0 2 65 2");
        let Order::Shape { plan, .. } = clear.what else { panic!() };
        assert_eq!(census(&plan).get(&BlockState::AIR), Some(&18));
        assert!(order(&sels, &["fill", "not_a_block"], None).is_err());
        assert!(builds(&["fill"]) && builds(&["paste"]) && !builds(&["pos1"]) && !builds(&["copy"]));
    }

    #[test]
    fn copies_keep_gaps_between_boxes_and_paste_relative_to_the_sender() {
        let boxes = [Sel::new(p(0, 0, 0), p(0, 0, 0)), Sel::new(p(2, 0, 0), p(2, 0, 0))];
        let (blocks, size, origin) = gather(&boxes, |q| Some(if q.x == 0 { stone() } else { BlockState::AIR })).unwrap();
        assert_eq!((size, origin), ([3, 1, 1], p(0, 0, 0)));
        assert_eq!(crate::place::block_id(blocks[1]), "structure_void");
        assert_eq!((blocks[0], blocks[2]), (stone(), BlockState::AIR));
        assert!(gather(&boxes, |_| None).is_err(), "unloaded");
        assert_ne!(fnv(&blocks, size), fnv(&blocks, [1, 1, 3]));

        let sels = Selections::default();
        sels.inner.lock().clipboard = Some(Clipboard { name: "sel-0000abcd".into(), offset: p(-2, 0, 1) });
        let o = order(&sels, &["paste"], Some(p(10, 64, 10))).unwrap();
        assert_eq!(o.key, "sel paste sel-0000abcd @ 8 64 11");
        let args: Vec<&str> = o.key.split(' ').skip(1).collect();
        assert_eq!(order(&Selections::default(), &args, None).unwrap().key, o.key);
        assert!(order(&Selections::default(), &["paste"], Some(p(0, 0, 0))).is_err(), "nothing copied");
    }
}
