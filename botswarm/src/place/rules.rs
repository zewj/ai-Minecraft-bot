//! How a block's orientation follows from the way it's placed, per kind of block, and the
//! learned corrections (placement_rules.txt).

use std::{collections::HashMap, fs};

use azalea::block::BlockState;

const RULES_FILE: &str = "placement_rules.txt";

/// How a block's `facing` comes out, relative to the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FacingRule {
    /// Faces away from where the player looks from (furnaces, chests, pistons).
    Opposite,
    /// Faces the way the player looks (stairs, doors, observers).
    Look,
    /// Faces out of the clicked face (torches, ladders, wall signs, end rods).
    Clicked,
    /// Faces into the clicked face (hoppers).
    IntoClicked,
    /// The look direction turned clockwise (anvils).
    Clockwise,
    CounterClockwise,
}

pub const FACING_RULES: [FacingRule; 6] = [
    FacingRule::Opposite,
    FacingRule::Look,
    FacingRule::Clicked,
    FacingRule::IntoClicked,
    FacingRule::Clockwise,
    FacingRule::CounterClockwise,
];

/// Yaw added to rotation × 22.5° for 16-way blocks: signs and banners face the player, heads
/// face away.
pub const ROTATION_OFFSETS: [f32; 2] = [180., 0.];

/// Learned rule index per block id.
#[derive(Default)]
pub struct Rules {
    learned: HashMap<String, usize>,
}

impl Rules {
    pub fn load() -> Self {
        let learned = fs::read_to_string(RULES_FILE)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (id, n) = l.split_once(' ')?;
                Some((id.to_string(), n.trim().parse().ok()?))
            })
            .collect();
        Rules { learned }
    }

    pub fn get(&self, state: BlockState) -> usize {
        let id = block_id(state);
        self.learned.get(id).copied().unwrap_or_else(|| prior_rule(id, state))
    }

    /// The last rule gave the wrong result: try the next one from now on.
    pub fn advance(&mut self, state: BlockState) {
        let count = rule_count(state).max(1);
        let next = (self.get(state) + 1) % count;
        tracing::info!(block = block_id(state), rule = next, "placement came out wrong; trying the next rule");
        self.learned.insert(block_id(state).to_string(), next);
        let text: String = self.learned.iter().map(|(id, n)| format!("{id} {n}\n")).collect();
        if let Err(e) = fs::write(RULES_FILE, text) {
            tracing::warn!("couldn't save {RULES_FILE}: {e}");
        }
    }
}

/// The block's id without the namespace, like "oak_stairs".
pub fn block_id(state: BlockState) -> &'static str {
    let id = state.as_block_kind().to_str();
    id.strip_prefix("minecraft:").unwrap_or(id)
}

fn rule_count(state: BlockState) -> usize {
    if state.get_property("rotation").is_some() {
        ROTATION_OFFSETS.len()
    } else if state.get_property("facing").is_some() {
        FACING_RULES.len()
    } else {
        1
    }
}

/// The best first guess, from what vanilla does for common blocks.
pub fn prior_rule(id: &str, state: BlockState) -> usize {
    if state.get_property("rotation").is_some() {
        return if id.ends_with("_head") || id.ends_with("_skull") { 1 } else { 0 };
    }
    let rule = if id.ends_with("_stairs") || id.ends_with("_door") || id.ends_with("_fence_gate") || id.ends_with("_bed")
        || id == "observer"
    {
        FacingRule::Look
    } else if id.contains("wall_") || id.ends_with("_trapdoor") || id == "ladder" || id.ends_with("end_rod")
        || id.ends_with("lightning_rod") || id.contains("amethyst_bud") || id == "amethyst_cluster" || id == "tripwire_hook"
        || id.ends_with("_button") || id == "lever"
    {
        FacingRule::Clicked
    } else if id == "hopper" {
        FacingRule::IntoClicked
    } else if id.ends_with("anvil") {
        FacingRule::Clockwise
    } else {
        FacingRule::Opposite
    };
    FACING_RULES.iter().position(|r| *r == rule).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::tests::state;

    #[test]
    fn prior_rules_match_vanilla_for_common_blocks() {
        let rule = |name: &str| FACING_RULES[prior_rule(name, state(name, &[("facing", "north")]))];
        assert_eq!(rule("oak_stairs"), FacingRule::Look);
        assert_eq!(rule("furnace"), FacingRule::Opposite);
        assert_eq!(rule("wall_torch"), FacingRule::Clicked);
        assert_eq!(rule("hopper"), FacingRule::IntoClicked);
        assert_eq!(rule("anvil"), FacingRule::Clockwise);
        // Redstone parts: repeaters, comparators, pistons and droppers face away from the
        // player; observers look the way the player looks.
        for name in ["repeater", "comparator", "piston", "sticky_piston", "dropper", "dispenser"] {
            assert_eq!(rule(name), FacingRule::Opposite, "{name}");
        }
        assert_eq!(rule("observer"), FacingRule::Look);
        assert_eq!(rule("white_bed"), FacingRule::Look);
    }
}
