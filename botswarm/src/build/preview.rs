//! `build preview`: what a schematic takes, before building it. Nothing is started.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    str::FromStr,
    time::Duration,
};

use azalea::{
    BlockPos,
    block::BlockState,
    physics::collision::BlockWithShape,
    registry::{builtin::ItemKind, item::MaxStackSizeExt},
};

use super::{
    classify::{is_air, item_for},
    order::{bucket_for, falls, is_fluid},
    progress::short_duration,
};
use crate::{
    config, place,
    schematic::{self, Transform, items_for_block},
};

/// Chat lines about the schematic `name` (any known format) turned by `transform`: size,
/// blocks, materials, what survival needs scaffolding for, and rough build times for one bot.
pub fn preview(name: &str, transform: Transform) -> eyre::Result<Vec<String>> {
    let Some(path) = schematic::find(name) else {
        eyre::bail!("there's no schematic called {name}; upload it with the mod or copy it into the schematics folder");
    };
    let (plan, unknown) = schematic::load_plan(&path, BlockPos::new(0, 0, 0), transform)?;
    let build = &config::get().build;
    let plan = if build.map_art_mode { super::options::map_art(plan) } else { plan };
    let creative_per_min = build.preview_creative_per_min * build.max_places_per_tick.max(1) as f64;
    Ok(summarize(name, &plan, &unknown, creative_per_min, build.preview_survival_per_min))
}

/// The preview lines for a loaded plan (see [`preview`]).
fn summarize(name: &str, plan: &[(BlockPos, BlockState)], unknown: &[String], creative_per_min: f64, survival_per_min: f64) -> Vec<String> {
    let mut lines = Vec::new();
    let (Some(min), Some(max)) = (corner(plan, i32::min), corner(plan, i32::max)) else {
        return vec![format!("{name} is empty.")];
    };
    let placeable: Vec<(BlockPos, BlockState)> =
        plan.iter().copied().filter(|(_, s)| !is_air(*s) && !is_fluid(*s) && item_for(*s).is_some()).collect();
    lines.push(format!(
        "{name}: {}x{}x{} (x*y*z), {} blocks to place.",
        max.x - min.x + 1,
        max.y - min.y + 1,
        max.z - min.z + 1,
        placeable.len()
    ));

    // Materials, as Litematica's material list counts them (double slabs take two...).
    let mut items: HashMap<String, u32> = HashMap::new();
    for (_, s) in &placeable {
        let id = format!("minecraft:{}", place::block_id(*s));
        for (item, n) in items_for_block(&id, |k| s.get_property(k).map(String::from)) {
            *items.entry(item).or_default() += n;
        }
    }
    let mut items: Vec<(String, u32)> = items.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let stacks = |item: &str, n: u32| n.div_ceil(ItemKind::from_str(item).map_or(64, |k| k.max_stack_size().max(1) as u32));
    let total_stacks: u32 = items.iter().map(|(item, n)| stacks(item, *n)).sum();
    if !items.is_empty() {
        lines.push(format!(
            "Materials: {} kind{}, ~{total_stacks} stacks (~{} shulker box{}).",
            items.len(),
            plural(items.len()),
            total_stacks.div_ceil(27),
            if total_stacks.div_ceil(27) == 1 { "" } else { "es" }
        ));
        let top: Vec<String> = items
            .iter()
            .take(5)
            .map(|(item, n)| {
                let short = item.trim_start_matches("minecraft:");
                match stacks(item, *n) {
                    s if s > 1 => format!("{n} {short} ({s} st)"),
                    _ => format!("{n} {short}"),
                }
            })
            .collect();
        lines.push(format!("Most used: {}.", top.join(", ")));
    }
    if !unknown.is_empty() {
        let names: Vec<&str> = unknown.iter().take(4).map(|n| n.trim_start_matches("minecraft:")).collect();
        let more = if unknown.len() > 4 { format!(" and {} more", unknown.len() - 4) } else { String::new() };
        lines.push(format!("Unknown to this version (left out): {}{more}.", names.join(", ")));
    }

    let survival = survival_needs(plan, &placeable, min.y);
    let mut notes = Vec::new();
    if survival.floating > 0 {
        notes.push(format!(
            "{} floating block{} need scaffolding ({} spot{})",
            survival.floating,
            plural(survival.floating),
            survival.groups,
            plural(survival.groups)
        ));
    }
    if survival.would_fall > 0 {
        notes.push(format!("{} sand/gravel-like would fall (skipped)", survival.would_fall));
    }
    if survival.liquids > 0 {
        notes.push(format!("{} water/lava source{} (buckets needed)", survival.liquids, plural(survival.liquids)));
    }
    lines.push(if notes.is_empty() { "Survival: no scaffolding needed.".to_string() } else { format!("Survival: {}.", notes.join("; ")) });

    // "<1m" or "~12m".
    let time = |per_min: f64| {
        let d = Duration::try_from_secs_f64(placeable.len() as f64 / per_min.max(0.1) * 60.).unwrap_or(Duration::MAX);
        if d < Duration::from_secs(60) { "<1m".to_string() } else { format!("~{}", short_duration(d)) }
    };
    lines.push(format!(
        "One bot: creative {}, survival {} (placing only; digging and restocking add more).",
        time(creative_per_min),
        time(survival_per_min)
    ));
    lines
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The lowest (or highest, with `pick` = max) corner of the plan's box.
fn corner(plan: &[(BlockPos, BlockState)], pick: fn(i32, i32) -> i32) -> Option<BlockPos> {
    plan.iter().map(|(p, _)| *p).reduce(|a, b| BlockPos::new(pick(a.x, b.x), pick(a.y, b.y), pick(a.z, b.z)))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SurvivalNeeds {
    /// Blocks with no chain of solid planned blocks down to the bottom layer.
    floating: usize,
    /// Separate clumps of those: roughly one scaffold column each.
    groups: usize,
    /// Gravity blocks with nothing planned under them.
    would_fall: usize,
    /// Water and lava sources.
    liquids: usize,
}

/// What survival building takes beyond the materials. The bottom layer is assumed to stand on
/// the ground; every other block needs a solid planned neighbour that's connected to it.
fn survival_needs(plan: &[(BlockPos, BlockState)], placeable: &[(BlockPos, BlockState)], ground_y: i32) -> SurvivalNeeds {
    let mut needs = SurvivalNeeds { liquids: plan.iter().filter(|(_, s)| bucket_for(*s).is_some()).count(), ..Default::default() };
    let solid: HashSet<BlockPos> = placeable.iter().filter(|(_, s)| !s.is_collision_shape_empty()).map(|(p, _)| *p).collect();
    let all: HashSet<BlockPos> = placeable.iter().map(|(p, _)| *p).collect();
    let neighbours = |p: BlockPos| [p.up(1), p.down(1), p.north(1), p.south(1), p.east(1), p.west(1)];
    // Spread from the bottom layer through solid blocks; anything touching a reached solid
    // block can be placed against it.
    let mut reached: HashSet<BlockPos> = all.iter().copied().filter(|p| p.y == ground_y).collect();
    let mut queue: VecDeque<BlockPos> = reached.iter().copied().filter(|p| solid.contains(p)).collect();
    while let Some(p) = queue.pop_front() {
        for n in neighbours(p) {
            if all.contains(&n) && reached.insert(n) && solid.contains(&n) {
                queue.push_back(n);
            }
        }
    }
    let floating: HashSet<BlockPos> = all.difference(&reached).copied().collect();
    needs.floating = floating.len();
    let mut seen = HashSet::new();
    for &start in &floating {
        if !seen.insert(start) {
            continue;
        }
        needs.groups += 1;
        let mut queue = VecDeque::from([start]);
        while let Some(p) = queue.pop_front() {
            for n in neighbours(p) {
                if floating.contains(&n) && seen.insert(n) {
                    queue.push_back(n);
                }
            }
        }
    }
    let planned_below = |p: BlockPos| all.contains(&p.down(1));
    needs.would_fall = placeable.iter().filter(|(p, s)| falls(*s) && p.y > ground_y && !planned_below(*p)).count();
    needs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;

    /// A 3x1x2 stone floor, a torch on it, sand on a stone pillar, a floating pair of planks,
    /// a floating gravel and a water source.
    fn sample() -> Vec<(BlockPos, BlockState)> {
        let p = BlockPos::new;
        let mut plan: Vec<(BlockPos, BlockState)> = (0..3).flat_map(|x| (0..2).map(move |z| (p(x, 0, z), state("stone", &[])))).collect();
        plan.extend([
            (p(0, 1, 0), state("torch", &[])),
            (p(1, 1, 0), state("stone", &[])),
            (p(1, 2, 0), state("sand", &[])),
            (p(0, 5, 0), state("oak_planks", &[])),
            (p(1, 5, 0), state("oak_planks", &[])),
            (p(2, 6, 1), state("gravel", &[])),
            (p(2, 1, 1), state("water", &[("level", "0")])),
            (p(2, 3, 1), BlockState::AIR),
        ]);
        plan
    }

    #[test]
    fn survival_needs_scaffolding_for_floating_clumps() {
        let plan = sample();
        let placeable: Vec<(BlockPos, BlockState)> =
            plan.iter().copied().filter(|(_, s)| !is_air(*s) && !is_fluid(*s) && item_for(*s).is_some()).collect();
        let needs = survival_needs(&plan, &placeable, 0);
        assert_eq!(needs, SurvivalNeeds { floating: 3, groups: 2, would_fall: 1, liquids: 1 });
    }

    #[test]
    fn preview_lines_are_short_and_complete() {
        let lines = summarize("tower", &sample(), &["minecraft:future_block".into()], 400., 25.);
        assert_eq!(lines[0], "tower: 3x7x2 (x*y*z), 12 blocks to place.");
        assert_eq!(lines[1], "Materials: 5 kinds, ~5 stacks (~1 shulker box).");
        assert_eq!(lines[2], "Most used: 7 stone, 2 oak_planks, 1 gravel, 1 sand, 1 torch.");
        assert_eq!(lines[3], "Unknown to this version (left out): future_block.");
        assert_eq!(lines[4], "Survival: 3 floating blocks need scaffolding (2 spots); 1 sand/gravel-like would fall (skipped); 1 water/lava source (buckets needed).");
        assert_eq!(lines[5], "One bot: creative <1m, survival <1m (placing only; digging and restocking add more).");
        assert!(lines.iter().all(|l| l.len() <= 160), "{lines:?}");
    }

    #[test]
    fn big_counts_show_stacks() {
        let p = BlockPos::new;
        let plan: Vec<(BlockPos, BlockState)> = (0..200).map(|x| (p(x, 0, 0), state("glass", &[]))).collect();
        let lines = summarize("wall", &plan, &[], 400., 25.);
        assert_eq!(lines[1], "Materials: 1 kind, ~4 stacks (~1 shulker box).");
        assert_eq!(lines[2], "Most used: 200 glass (4 st).");
        assert_eq!(lines[3], "Survival: no scaffolding needed.");
        assert_eq!(lines[4], "One bot: creative <1m, survival ~8m (placing only; digging and restocking add more).");
        assert_eq!(summarize("void", &[], &[], 1., 1.), vec!["void is empty.".to_string()]);
    }
}
