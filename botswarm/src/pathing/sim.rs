//! A headless world for testing moves end to end: blocks, a bot with some items, a goal, and
//! Azalea's own pathfinder and executor running `bot_moves`. No server: blocks the bot changes
//! appear through the client's own predictions.

use std::{
    collections::{HashMap, HashSet},
    ops::RangeInclusive,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use azalea::{
    BlockPos, Vec3,
    block::BlockState,
    core::{position::ChunkPos, tick::GameTick},
    entity::{Position, inventory::Inventory},
    pathfinder::{
        ExecutingPath, GotoEvent, PathfinderOpts,
        astar::PathfinderTimeout,
        goals::Goal,
        simulation::{SimulatedPlayerBundle, Simulation},
    },
    registry::{builtin::ItemKind, item::ItemStack},
    world::{Chunk, ChunkStorage, PartialChunkStorage},
};

use super::search::SearchSettings;

/// Blocks to build a test world from.
pub struct World {
    blocks: HashMap<BlockPos, BlockState>,
}

impl World {
    /// Stone at height `y` over the given area.
    pub fn floor(xs: RangeInclusive<i32>, y: i32, zs: RangeInclusive<i32>) -> Self {
        let mut world = World { blocks: HashMap::new() };
        for x in xs {
            for z in zs.clone() {
                world.set(BlockPos::new(x, y, z), azalea::registry::builtin::BlockKind::Stone.into());
            }
        }
        world
    }

    pub fn set(&mut self, pos: BlockPos, state: BlockState) {
        self.blocks.insert(pos, state);
    }

    /// A bot at `start` holding `items` (in the main inventory, so moves have to fetch them),
    /// sent toward `goal` with the default search settings.
    pub fn simulate(&self, start: BlockPos, items: &[(ItemKind, i32)], allow_mining: bool, goal: impl Goal + 'static) -> Sim {
        self.simulate_with(start, items, allow_mining, goal, None)
    }

    /// The same with these search settings.
    pub fn simulate_with(
        &self,
        start: BlockPos,
        items: &[(ItemKind, i32)],
        allow_mining: bool,
        goal: impl Goal + 'static,
        settings: Option<SearchSettings>,
    ) -> Sim {
        let mut partial = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        let positions: HashSet<ChunkPos> = self.blocks.keys().chain([&start]).map(ChunkPos::from).collect();
        for pos in positions {
            partial.set(&pos, Some(Chunk::default()), &mut chunks);
        }
        for (pos, state) in &self.blocks {
            chunks.set_block_state(*pos, *state);
        }
        let mut player = SimulatedPlayerBundle::new(start.center_bottom());
        for (i, (item, count)) in items.iter().enumerate() {
            *player.inventory.inventory_menu.slot_mut(9 + i).unwrap() = ItemStack::new(*item, *count);
        }
        let mut simulation = Simulation::new(chunks, player);
        simulation.app.add_systems(GameTick, (super::place_moves::update_scaffolding_state, super::fall::pick_up_fall_water));
        if let Some(settings) = settings {
            let state = super::search::state_with(None, Arc::new(settings));
            simulation.app.world_mut().entity_mut(simulation.entity).insert(state);
        }
        // Let the inventory facts reach the pathfinder state before the first search.
        simulation.tick();
        simulation.app.world_mut().write_message(GotoEvent::new(
            simulation.entity,
            goal,
            PathfinderOpts::new()
                .successors_fn(crate::pathing::bot_moves)
                .allow_mining(allow_mining)
                .retry_on_no_path(false)
                .min_timeout(PathfinderTimeout::Nodes(100_000))
                .max_timeout(PathfinderTimeout::Nodes(1_000_000)),
        ));
        Sim { simulation, _partial: partial }
    }
}

pub struct Sim {
    pub simulation: Simulation,
    /// Keeps the chunks alive.
    _partial: PartialChunkStorage,
}

impl Sim {
    /// Whether the bot ends up standing at `goal`, done with its path, within `ticks` ticks of
    /// starting to move.
    pub fn reaches(&mut self, goal: BlockPos, ticks: usize) -> bool {
        self.reaches_with(goal, ticks, |_| {})
    }

    /// [`Self::reaches`], calling `each_tick` after every tick.
    pub fn reaches_with(&mut self, goal: BlockPos, ticks: usize, mut each_tick: impl FnMut(&Sim)) -> bool {
        // The path is searched on another thread.
        let started = Instant::now();
        while self.simulation.get_component::<ExecutingPath>().is_none() && started.elapsed() < Duration::from_secs(10) {
            self.simulation.tick();
            thread::yield_now();
        }
        for _ in 0..ticks {
            self.simulation.tick();
            each_tick(self);
            if BlockPos::from(self.position()) == goal
                && (self.simulation.physics().on_ground() || self.simulation.physics().is_in_water())
                && self.simulation.get_component::<ExecutingPath>().is_none()
            {
                return true;
            }
        }
        false
    }

    pub fn position(&self) -> Vec3 {
        *self.simulation.component::<Position>()
    }

    pub fn block(&self, pos: BlockPos) -> BlockState {
        self.simulation.world.read().get_block_state(pos).unwrap_or_default()
    }

    /// How many of `item` the bot carries.
    pub fn count(&self, item: ItemKind) -> i32 {
        let inventory = self.simulation.component::<Inventory>();
        inventory.inventory_menu.slots().iter().filter(|s| s.kind() == item).map(|s| s.count()).sum()
    }
}
