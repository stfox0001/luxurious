use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::vector3::Vector3;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::block::{BlockBehaviour, OnNeighborUpdateArgs, PlacedArgs};
use crate::plugin::api::events::block::sponge_absorb::SpongeAbsorbEvent;
use crate::world::loot::LootContextParameters;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::particle::Particle;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::{BlockAccessor, BlockFlags};

use crate::world::World;

#[pumpkin_block("minecraft:sponge")]
pub struct SpongeBlock;

/// What the search does to one block (Paper's `BlockStateListPopulator` snapshot).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    /// Water or a bubble column becomes air.
    Water,
    /// Kelp or seagrass becomes air and drops its loot.
    Plant,
    /// A waterlogged block loses its water and stays.
    Drained(BlockStateId),
    /// A waterlogged block loses its water and cannot stay without it
    /// (`SimpleWaterloggedBlock.pickupBlock` -> `destroyBlock(pos, true)`): it becomes air.
    Destroyed(BlockStateId),
}

impl Change {
    /// The state the snapshot places.
    const fn new_state(self) -> BlockStateId {
        match self {
            Self::Drained(state) => state,
            Self::Water | Self::Plant | Self::Destroyed(_) => BlockStateId::AIR,
        }
    }
}

/// The world as the search changed it so far (Paper's `BlockStateListPopulator`): later steps
/// of the search read the changed blocks, and nothing is placed yet.
struct Populator<'a> {
    world: &'a World,
    changed: HashMap<BlockPos, BlockStateId>,
}

impl BlockAccessor for Populator<'_> {
    fn get_block(&self, position: &BlockPos) -> &'static Block {
        self.get_block_state_id(position).to_block()
    }

    fn get_block_state(&self, position: &BlockPos) -> &'static pumpkin_data::BlockState {
        pumpkin_data::BlockState::from_id(self.get_block_state_id(position))
    }

    fn get_block_state_id(&self, position: &BlockPos) -> BlockStateId {
        self.changed
            .get(position)
            .copied()
            .unwrap_or_else(|| self.world.get_block_state_id(position))
    }

    fn get_block_and_state(
        &self,
        position: &BlockPos,
    ) -> (&'static Block, &'static pumpkin_data::BlockState) {
        let id = self.get_block_state_id(position);
        (id.to_block(), pumpkin_data::BlockState::from_id(id))
    }
}

/// Whether the block of `state` can stay at `pos` in `blocks` (vanilla `canSurvive`).
fn can_survive(
    world: &World,
    blocks: &dyn BlockAccessor,
    pos: &BlockPos,
    state: BlockStateId,
) -> bool {
    let Some(server) = world.server.upgrade() else {
        return true;
    };
    server.block_registry.can_place_at(
        Some(server.as_ref()),
        Some(world),
        blocks,
        None,
        state.to_block(),
        pumpkin_data::BlockState::from_id(state),
        pos,
        None,
        None,
    )
}

impl SpongeBlock {
    /// Vanilla `SpongeBlock.tryAbsorbWater`.
    ///
    /// Paper's `SpongeAbsorbEvent` gets the blocks a populator search would change. If no
    /// plugin cancels or trims that list, the blocks are changed as vanilla 26.3 does it: during
    /// the search, on the real world. The first change wakes the sponge (`neighborChanged`), a
    /// nested absorb drains what it reaches, and the outer search goes on over what is left (a
    /// snapshot placed afterwards would drain past vanilla's 65 blocks, or put back a dry
    /// dripleaf half that the nested absorb removed). A trimmed list is placed as Paper does.
    pub fn absorb_water(world: &Arc<World>, position: &BlockPos) -> bool {
        let changes = Self::find_water(world, position);
        if changes.is_empty() {
            return false;
        }

        let all: Vec<BlockPos> = changes.iter().map(|(pos, _, _)| *pos).collect();
        let mut kept = None;
        if let Some(event) =
            world.plugin_event(|| SpongeAbsorbEvent::new(world.clone(), *position, all.clone()))
        {
            if event.cancelled {
                return false;
            }
            if event.blocks != all {
                kept = Some(event.blocks);
            }
        }

        if let Some(kept) = kept {
            // Paper: the snapshots that are left are placed in order.
            for (pos, before, change) in &changes {
                if kept.contains(pos) {
                    let now = world.get_block_state_id(pos);
                    apply(world, pos, now, *change, now == *before);
                }
            }
        } else if !Self::absorb_live(world, position) {
            return false;
        }
        // Vanilla flags 2: the sponge itself sends no neighbour update.
        world.set_block_state(
            position,
            Block::WET_SPONGE.default_state.id,
            BlockFlags::NOTIFY_LISTENERS,
        );
        world.play_block_sound(Sound::BlockSpongeAbsorb, SoundCategory::Blocks, *position);
        true
    }

    /// Vanilla `removeWaterBreadthFirstSearch`: the same search as [`Self::find_water`], but
    /// every block is changed on the real world when the search reaches it. Returns whether it
    /// accepted more than the sponge (`breadthFirstTraversal(..) > 1`).
    fn absorb_live(world: &Arc<World>, start: &BlockPos) -> bool {
        let mut count = 0;
        Self::search(
            start,
            |pos| {
                let now = world.get_block_state_id(pos);
                let blocks = Populator {
                    world,
                    changed: HashMap::new(),
                };
                let change = absorbed(world, &blocks, pos, now)?;
                apply(world, pos, now, change, true);
                Some(())
            },
            &mut count,
        );
        count > 1
    }

    /// Vanilla `BlockPos.breadthFirstTraversal(start, 6, 65, ...)` as `removeWaterBreadthFirstSearch`
    /// uses it: a block is visited the first time it leaves the queue, the depth counts the
    /// path length, the sponge counts as the first of 65 accepted blocks. The search reads and
    /// changes its own copy of the blocks, as Paper's populator.
    fn find_water(world: &World, start: &BlockPos) -> Vec<(BlockPos, BlockStateId, Change)> {
        let mut populator = Populator {
            world,
            changed: HashMap::new(),
        };
        let mut changes = Vec::new();
        Self::search(
            start,
            |pos| {
                let state_id = populator.get_block_state_id(pos);
                let change = absorbed(world, &populator, pos, state_id)?;
                populator.changed.insert(*pos, change.new_state());
                changes.push((*pos, state_id, change));
                Some(())
            },
            &mut 0,
        );
        changes
    }

    /// The traversal itself: `accept` changes a block and returns `None` to skip it.
    fn search(start: &BlockPos, mut accept: impl FnMut(&BlockPos) -> Option<()>, count: &mut u32) {
        const MAX_DEPTH: u32 = 6;
        const MAX_COUNT: u32 = 65;
        // Vanilla `Direction.values()`.
        const DIRECTIONS: [BlockDirection; 6] = [
            BlockDirection::Down,
            BlockDirection::Up,
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ];

        let mut visited = HashSet::new();
        let mut queue = VecDeque::from([(*start, 0u32)]);
        while let Some((pos, depth)) = queue.pop_front() {
            if !visited.insert(pos) {
                continue;
            }
            if pos != *start && accept(&pos).is_none() {
                continue;
            }
            *count += 1;
            if *count >= MAX_COUNT {
                break;
            }
            if depth < MAX_DEPTH {
                for direction in DIRECTIONS {
                    queue.push_back((pos.offset(direction.to_offset()), depth + 1));
                }
            }
        }
    }
}

/// Changes one block as the sponge does (`now` is its state right before). `unchanged`: Paper
/// runs `pickupBlock` for a still-waterlogged block that cannot stay, which destroys it.
fn apply(world: &Arc<World>, pos: &BlockPos, now: BlockStateId, change: Change, unchanged: bool) {
    match change {
        // The plant drops its loot if it is still there.
        Change::Plant => {
            let block = now.to_block();
            if is_water(now) && is_water_plant(block) {
                let params = LootContextParameters {
                    world: Some(world),
                    block_state: Some(pumpkin_data::BlockState::from_id(now)),
                    position: Some(pos.to_f64()),
                    ..Default::default()
                };
                crate::block::drop_loot(world, block, pos, true, &params);
            }
        }
        // `SimpleWaterloggedBlock.pickupBlock`: the block loses the water and, as it cannot
        // stay, is destroyed with its drops.
        Change::Destroyed(drained) if unchanged => {
            world.set_block_state(pos, drained, BlockFlags::NOTIFY_ALL);
            if !can_survive(world, world.as_ref(), pos, drained) {
                world.break_block_naturally(pos, None, true, BlockFlags::NOTIFY_ALL);
            }
        }
        Change::Water | Change::Drained(_) | Change::Destroyed(_) => {}
    }
    // The new state is placed (no change if the block already is so).
    if world.get_block_state_id(pos) != change.new_state() {
        world.set_block_state(pos, change.new_state(), BlockFlags::NOTIFY_ALL);
    }
}

fn is_water(state_id: BlockStateId) -> bool {
    let fluid = Fluid::of_block_state(state_id);
    fluid == &Fluid::WATER || fluid == &Fluid::FLOWING_WATER
}

fn is_water_plant(block: &Block) -> bool {
    block == &Block::KELP
        || block == &Block::KELP_PLANT
        || block == &Block::SEAGRASS
        || block == &Block::TALL_SEAGRASS
}

/// What the sponge does to a block holding water, `None` if it skips the block: water
/// (source or flowing) and bubble columns become air, kelp and seagrass become air, waterlogged
/// blocks lose the water (and are destroyed if they cannot stay without it); other blocks with
/// water (a waterlogged barrier too) stay and stop the search.
fn absorbed(
    world: &World,
    populator: &Populator<'_>,
    pos: &BlockPos,
    state_id: BlockStateId,
) -> Option<Change> {
    if !is_water(state_id) {
        return None;
    }
    let block = state_id.to_block();
    if block == &Block::WATER || block == &Block::BUBBLE_COLUMN {
        return Some(Change::Water);
    }
    if is_water_plant(block) {
        return Some(Change::Plant);
    }
    // BarrierBlock.pickupBlock gives nothing but to a creative player, and the sponge has none.
    if block.is_waterlogged(state_id) && block != &Block::BARRIER {
        let drained = block.set_waterlogged(state_id, false)?;
        // pickupBlock asks `canSurvive` with the block already drained in the populator.
        let mut after = Populator {
            world,
            changed: populator.changed.clone(),
        };
        after.changed.insert(*pos, drained);
        return Some(if can_survive(world, &after, pos, drained) {
            Change::Drained(drained)
        } else {
            Change::Destroyed(drained)
        });
    }
    None
}

impl BlockBehaviour for SpongeBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        // Attempt to absorb water on placement
        Self::absorb_water(args.world, args.position);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        Self::absorb_water(args.world, args.position);
    }
}

#[pumpkin_block("minecraft:wet_sponge")]
pub struct WetSpongeBlock;

impl BlockBehaviour for WetSpongeBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        {
            // Check if placed where water evaporates (EnvironmentAttributes.WATER_EVAPORATES), if so, dry out
            if args.world.water_evaporates(args.position) {
                args.world.set_block_state(
                    args.position,
                    Block::SPONGE.default_state.id,
                    BlockFlags::NOTIFY_ALL,
                );

                // Play dry sound and spawn smoke particles
                args.world.play_block_sound(
                    Sound::BlockWetSpongeDries,
                    SoundCategory::Blocks,
                    *args.position,
                );

                args.world.spawn_particle(
                    Vector3::new(
                        args.position.0.x as f64 + 0.5,
                        args.position.0.y as f64 + 1.0,
                        args.position.0.z as f64 + 0.5,
                    ),
                    Vector3::new(0.25, 0.0, 0.25),
                    0.01,
                    16,
                    Particle::Cloud,
                );
            }
        }
    }
}
