use super::flowing_trait::FlowingFluid;
use crate::{
    block::{
        FluidMetadata,
        blocks::fire::{fire::FireBlock, soul_fire::SoulFireBlock},
        fluid::FluidBehaviour,
    },
    entity::EntityBase,
    plugin::api::events::block::block_ignite::{BlockIgniteEvent, IgniteCause},
    world::World,
};
use pumpkin_data::fluid::FlowingFluidProperties;
use pumpkin_data::{
    Block, BlockDirection, BlockState, BlockStateId,
    damage::DamageType,
    fluid::{Falling, Fluid, Level},
    tag::{self, Taggable},
    world::WorldEvent,
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::{vector2::Vector2, vector3::Vector3};
use pumpkin_world::{tick::TickPriority, world::BlockFlags};
use std::sync::Arc;

pub struct FlowingLava;

/// `level.getRandom().nextInt(4)` in `LavaFluid.getSpreadDelay`. Pumpkin has
/// no per-level `RandomSource`; vanilla seeds it randomly, so a thread RNG has
/// the same distribution. Tests can force the roll.
fn lava_spread_delay_roll() -> u32 {
    #[cfg(test)]
    {
        let forced = FLOWING_LAVA_TEST_HOOKS.with(|h| {
            h.rolls.set(h.rolls.get() + 1);
            h.forced.get()
        });
        if let Some(v) = forced {
            return v;
        }
    }
    rand::random_range(0..4)
}

#[cfg(test)]
pub(crate) struct LavaTestHooks {
    /// Result of `lava_spread_delay_roll` on this thread, when set.
    pub forced: std::cell::Cell<Option<u32>>,
    /// How often `lava_spread_delay_roll` ran on this thread.
    pub rolls: std::cell::Cell<u32>,
}

#[cfg(test)]
thread_local! {
    pub(crate) static FLOWING_LAVA_TEST_HOOKS: LavaTestHooks = const {
        LavaTestHooks {
            forced: std::cell::Cell::new(None),
            rolls: std::cell::Cell::new(0),
        }
    };
}

impl FluidMetadata for FlowingLava {
    fn ids() -> Box<[u16]> {
        [Fluid::FLOWING_LAVA.id].into()
    }
}

impl FlowingLava {
    fn can_spread_fire_around(world: &Arc<World>, pos: &BlockPos) -> bool {
        let spread_radius = world
            .level_info
            .load()
            .game_rules
            .fire_spread_radius_around_player;

        if spread_radius == -1 {
            return true;
        }
        if spread_radius <= 0 {
            return false;
        }

        let target = Vector3::new(f64::from(pos.0.x), f64::from(pos.0.y), f64::from(pos.0.z));
        let max_distance_sq = (spread_radius as f64).powi(2);
        world.players.load().iter().any(|player| {
            !player.is_spectator()
                && player
                    .get_entity()
                    .pos
                    .load()
                    .squared_distance_to_vec(&target)
                    < max_distance_sq
        })
    }

    fn is_flammable(world: &Arc<World>, pos: &BlockPos) -> bool {
        world
            .get_block_state_if_loaded(pos)
            .is_some_and(BlockState::burnable)
    }

    fn has_flammable_neighbours(world: &Arc<World>, pos: &BlockPos) -> bool {
        BlockDirection::all()
            .iter()
            .any(|dir| Self::is_flammable(world, &pos.offset(dir.to_offset())))
    }

    fn can_resolve_fire_state_without_loading(world: &Arc<World>, pos: &BlockPos) -> bool {
        let (x, z) = (pos.0.x, pos.0.z);
        let loaded = |x: i32, z: i32| world.level.is_chunk_loaded(&Vector2::new(x >> 4, z >> 4));

        loaded(x, z)
            && (x & 15 != 0 || loaded(x - 1, z))
            && (x & 15 != 15 || loaded(x + 1, z))
            && (z & 15 != 0 || loaded(x, z - 1))
            && (z & 15 != 15 || loaded(x, z + 1))
    }

    fn ignite_fire_if_possible(
        world: &Arc<World>,
        lava_pos: &BlockPos,
        fire_pos: &BlockPos,
        state_pos: &BlockPos,
    ) {
        if !Self::can_resolve_fire_state_without_loading(world, state_pos) {
            return;
        }
        if world.cancelled_by_plugin(|| {
            BlockIgniteEvent::by_block(world.clone(), *fire_pos, *lava_pos, IgniteCause::Lava)
        }) {
            return;
        }

        let fire_state_id = if SoulFireBlock::is_soul_base(world.get_block(&state_pos.down())) {
            Block::SOUL_FIRE.default_state.id
        } else {
            FireBlock.get_state_for_position(world.as_ref(), &Block::FIRE, state_pos)
        };
        world.set_block_state(fire_pos, fire_state_id, BlockFlags::NOTIFY_ALL);
    }

    fn receive_neighbor_fluids(world: &Arc<World>, block_pos: &BlockPos) -> bool {
        // Logic to determine if we should replace the fluid with any of (cobble, obsidian, stone, etc.)
        let below_is_soul_soil = world
            .get_block(&block_pos.offset(BlockDirection::Down.to_offset()))
            == &Block::SOUL_SOIL;
        let is_still = world.get_block_state_id(block_pos) == Block::LAVA.default_state.id;

        for dir in BlockDirection::all() {
            // Vanilla tests every direction but Down here. Lava landing in water
            // below is turned to stone by `spread_to`, not by this scan, so Down
            // is skipped rather than ending it - a lava block with water beneath
            // *and* water beside it still forms cobblestone.
            if dir == BlockDirection::Down {
                continue;
            }

            let neighbor_pos = block_pos.offset(dir.to_offset());
            if world
                .get_fluid(&neighbor_pos)
                .has_tag(&pumpkin_data::tag::Fluid::MINECRAFT_WATER)
            {
                let block = if is_still {
                    &Block::OBSIDIAN
                } else {
                    &Block::COBBLESTONE
                };
                if world.form_block(block_pos, block.default_state.id, BlockFlags::NOTIFY_ALL) {
                    world.sync_world_event(WorldEvent::LavaFizz, *block_pos, 0);
                }
                return false;
            }
            if below_is_soul_soil && world.get_block(&neighbor_pos) == &Block::BLUE_ICE {
                if world.form_block(
                    block_pos,
                    Block::BASALT.default_state.id,
                    BlockFlags::NOTIFY_ALL,
                ) {
                    world.sync_world_event(WorldEvent::LavaFizz, *block_pos, 0);
                }
                return false;
            }
        }
        true
    }
}

impl FluidBehaviour for FlowingLava {
    fn placed(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        state_id: BlockStateId,
        block_pos: &BlockPos,
        old_state_id: BlockStateId,
        _notify: bool,
    ) {
        if old_state_id != state_id && Self::receive_neighbor_fluids(world, block_pos) {
            let flow_speed = self.get_flow_speed(world);
            world.schedule_fluid_tick(fluid, *block_pos, flow_speed, TickPriority::Normal);
        }
    }

    fn on_scheduled_tick(&self, world: &Arc<World>, _fluid: &'static Fluid, block_pos: &BlockPos) {
        self.on_scheduled_tick_internal(world, self.fluid(), block_pos);
    }

    fn on_neighbor_update(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
        _notify: bool,
    ) {
        if Self::receive_neighbor_fluids(world, block_pos) {
            let flow_speed = self.get_flow_speed(world);
            world.schedule_fluid_tick(fluid, *block_pos, flow_speed, TickPriority::Normal);
        }
    }

    fn on_entity_collision(&self, position: &BlockPos, entity: &dyn EntityBase) {
        let base_entity = entity.get_entity();
        if !base_entity.is_fire_immune() {
            entity.lava_ignite(*position);

            // Also apply lava damage
            base_entity.damage(entity, 4.0, DamageType::LAVA);
        }
    }

    fn random_tick(&self, _fluid: &'static Fluid, world: &Arc<World>, block_pos: &BlockPos) {
        if !Self::can_spread_fire_around(world, block_pos) {
            return;
        }

        let passes = rand::random_range(0..3);
        if passes > 0 {
            let mut test_pos = *block_pos;

            for _ in 0..passes {
                test_pos = test_pos.offset(Vector3::new(
                    rand::random_range(-1..=1),
                    1,
                    rand::random_range(-1..=1),
                ));

                let Some(state_id) = world.get_block_state_id_if_loaded(&test_pos) else {
                    return;
                };

                let (block, state) = BlockState::from_id_with_block(state_id);
                if state.is_air() {
                    if Self::has_flammable_neighbours(world, &test_pos) {
                        Self::ignite_fire_if_possible(world, block_pos, &test_pos, &test_pos);
                        return;
                    }
                } else if block.has_tag(&tag::Block::MINECRAFT_BLOCKS_LAVA_FIRE_SPREAD) {
                    return;
                }
            }
        } else {
            for _ in 0..3 {
                let test_pos = block_pos.offset(Vector3::new(
                    rand::random_range(-1..=1),
                    0,
                    rand::random_range(-1..=1),
                ));

                let Some(test_state) = world.get_block_state_if_loaded(&test_pos) else {
                    return;
                };

                let above_pos = test_pos.up();
                if test_state.burnable()
                    && world
                        .get_block_state_if_loaded(&above_pos)
                        .is_some_and(BlockState::is_air)
                {
                    Self::ignite_fire_if_possible(world, block_pos, &above_pos, &test_pos);
                }
            }
        }
    }
}

impl FlowingFluid for FlowingLava {
    fn fluid(&self) -> &'static Fluid {
        &Fluid::FLOWING_LAVA
    }

    /// Determines if lava can convert to source blocks based on game rules.
    fn can_convert_to_source(&self, world: &Arc<World>) -> bool {
        world.level_info.load().game_rules.lava_source_conversion
    }

    /// Vanilla `LavaFluid.getSpreadDelay`: when neither state is empty or
    /// falling and the new height is above the old one, the delay is
    /// quadrupled unless the level random rolls `nextInt(4) == 0`.
    fn get_spread_delay(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
        old: &FlowingFluidProperties,
        new: Option<&FlowingFluidProperties>,
    ) -> u8 {
        let result = self.get_flow_speed(world);
        let Some(new) = new else {
            return result;
        };
        if old.falling == Falling::True || new.falling == Falling::True {
            return result;
        }
        // `getHeight`: 1.0 for both states when lava is above (same position),
        // otherwise `amount / 9`, so only the amounts decide.
        let same_above = self.has_fluid_at(fluid, world.get_block_state_id(&pos.up()));
        if same_above || new.level.to_index() <= old.level.to_index() {
            return result;
        }
        if lava_spread_delay_roll() != 0 {
            result * 4
        } else {
            result
        }
    }

    fn spread_to(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        from: &BlockPos,
        pos: &BlockPos,
        new_props: FlowingFluidProperties,
    ) {
        let current_state_id = world.get_block_state_id(pos);
        let block = Block::from_state_id(current_state_id);

        if new_props.level == Level::L8 && new_props.falling == Falling::True {
            // Stone creation when lava meets water
            if block == &Block::WATER {
                if self.flow_allowed(world, from, pos)
                    && world.form_block(pos, Block::STONE.default_state.id, BlockFlags::NOTIFY_ALL)
                {
                    world.sync_world_event(WorldEvent::LavaFizz, *pos, 0);
                }
                return;
            }
        }

        // Don't flow into waterlogged blocks
        if block.is_waterlogged(current_state_id) {
            return;
        }

        // Delegate quiescence, replacement and scheduling to the shared helper
        self.apply_spread(world, fluid, from, pos, new_props);
    }
}
