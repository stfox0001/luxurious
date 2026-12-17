use super::{pathfinder, physics};
use crate::plugin::api::events::block::block_from_to::BlockFromToEvent;
use crate::world::World;
pub use pumpkin_data::fluid::FlowingFluidProperties;
use pumpkin_data::{
    Block, BlockDirection, BlockStateId,
    fluid::{Falling, Fluid, FluidFlow, Level},
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::{tick::TickPriority, world::BlockFlags};
use std::sync::Arc;

/// Fires `FluidLevelChangeEvent` and returns the state plugins leave in it, or `None` if one cancelled.
fn ask_level_change(
    world: &Arc<World>,
    block_pos: &BlockPos,
    new_state_id: BlockStateId,
) -> Option<BlockStateId> {
    world
        .plugin_event(
            || crate::plugin::block::fluid_level_change::FluidLevelChangeEvent {
                block_pos: *block_pos,
                world: world.clone(),
                new_state_id,
                cancelled: false,
            },
        )
        .map_or(Some(new_state_id), |event| {
            (!event.cancelled).then_some(event.new_state_id)
        })
}

/// Vanilla `setBlockAndUpdate` in `FlowingFluid.tick` runs `LiquidBlock.onPlace` even
/// when only the level changes: `shouldSpreadLiquid` (lava meeting water) and a tick at
/// the flow speed. That tick is queued before the one `tick` schedules with
/// `getSpreadDelay`, so the lava x4 delay never wins there. `set_block_state` only runs
/// the fluid `placed` hook for a new block, so it is run here for a same-block change.
fn run_liquid_on_place(
    world: &Arc<World>,
    pos: &BlockPos,
    old_state_id: BlockStateId,
    new_state_id: BlockStateId,
) {
    let block = Block::from_state_id(new_state_id);
    if world.get_block_state_id(pos) != new_state_id
        || Block::from_state_id(old_state_id) != block
        || world
            .block_registry
            .get_pumpkin_block(block.id)
            .is_some_and(|b| b.placed_on_state_change())
    {
        // Another block, or `set_block_state` already ran the placement callbacks.
        return;
    }
    world.block_registry.on_placed_fluid(
        world,
        Fluid::of_block_state(new_state_id),
        new_state_id,
        pos,
        old_state_id,
        false,
    );
}

#[allow(async_fn_in_trait)]
pub trait FlowingFluid: Send + Sync {
    /// Flowing fluid of this family.
    fn fluid(&self) -> &'static Fluid;

    fn flow(&self, world: &World) -> FluidFlow {
        self.fluid().flow_in(world.dimension.fast_lava)
    }

    fn get_level_decrease_per_block(&self, world: &World) -> i32 {
        self.flow(world).drop_off.into()
    }

    fn get_flow_speed(&self, world: &World) -> u8 {
        self.flow(world).tick_delay
    }

    /// Vanilla `FlowingFluid.getSpreadDelay`: the delay of the tick a fluid
    /// schedules for itself after its level changed in `tick`. `new` is
    /// `None` when the fluid drains away. Called before the new state is set.
    fn get_spread_delay(
        &self,
        world: &Arc<World>,
        _fluid: &'static Fluid,
        _pos: &BlockPos,
        _old: &FlowingFluidProperties,
        _new: Option<&FlowingFluidProperties>,
    ) -> u8 {
        self.get_flow_speed(world)
    }

    fn get_source(&self, falling: bool) -> FlowingFluidProperties {
        self.get_flowing(Level::L8, falling)
    }

    fn get_flowing(&self, level: Level, falling: bool) -> FlowingFluidProperties {
        FlowingFluidProperties {
            level,
            falling: if falling {
                Falling::True
            } else {
                Falling::False
            },
        }
    }

    /// Hole search reach: vanilla finds holes up to `getSlopeFindDistance` + 1 blocks away.
    fn get_max_flow_distance(&self, world: &World) -> i32 {
        i32::from(self.flow(world).slope_find_distance) + 1
    }

    fn can_convert_to_source(&self, world: &Arc<World>) -> bool;

    /// Returns true if `state_id` represents the given fluid — either as a direct fluid state
    /// or as a waterlogged block (when the fluid is water-type).
    fn has_fluid_at(&self, fluid: &'static Fluid, state_id: BlockStateId) -> bool {
        self.get_effective_props(fluid, state_id).is_some()
    }

    /// Returns correct fluid properties for a state, treating waterlogged blocks as water sources
    /// (level 8, non-falling). Returns `None` if the state doesn't contain this fluid.
    fn get_effective_props(
        &self,
        fluid: &'static Fluid,
        state_id: BlockStateId,
    ) -> Option<FlowingFluidProperties> {
        if let Some(props) = FlowingFluidProperties::from_state_id(state_id, fluid) {
            return Some(props);
        }
        if fluid.matches_type(&Fluid::WATER) {
            let block = Block::from_state_id(state_id);
            if block.is_waterlogged(state_id)
                || block == &Block::KELP
                || block == &Block::KELP_PLANT
                || block == &Block::SEAGRASS
                || block == &Block::TALL_SEAGRASS
                || block == &Block::BUBBLE_COLUMN
            {
                return Some(self.get_source(false));
            }
        }
        None
    }

    /// Core fluid tick handler that updates fluid state and triggers spreading.
    ///
    /// Processes scheduled fluid ticks by:
    /// 1. Validating the block contains fluid
    /// 2. Updating non-source fluid levels based on neighbors
    /// 3. Triggering fluid spread to adjacent positions
    ///
    /// Sources (level 8, non-falling) always spread without state changes.
    fn on_scheduled_tick_internal(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
    ) {
        let current_block_state_id = world.get_block_state_id(block_pos);
        let block = Block::from_state_id(current_block_state_id);

        if !self.has_fluid_at(fluid, current_block_state_id) {
            return;
        }

        let waterlogged = block.is_waterlogged(current_block_state_id);
        let Some(current_fluid_state) = self.get_effective_props(fluid, current_block_state_id)
        else {
            return;
        };
        let is_source =
            current_fluid_state.level == Level::L8 && current_fluid_state.falling != Falling::True;
        let state_for_spreading: FlowingFluidProperties;

        // Update state if non-source
        if !is_source && !waterlogged {
            let new_fluid_state = self.get_new_liquid(world, fluid, block_pos);
            // Vanilla asks for the delay before setting the block, even when
            // the fluid drains or does not change (the lava roll is skipped then).
            let tick_delay = self.get_spread_delay(
                world,
                fluid,
                block_pos,
                &current_fluid_state,
                new_fluid_state.as_ref(),
            );

            if let Some(new_state) = new_fluid_state {
                let new_state_id = new_state.to_state_id(fluid);

                if new_state_id != current_block_state_id {
                    let Some(new_state_id) = ask_level_change(world, block_pos, new_state_id)
                    else {
                        return;
                    };
                    world.set_block_state(block_pos, new_state_id, BlockFlags::NOTIFY_ALL);
                    run_liquid_on_place(world, block_pos, current_block_state_id, new_state_id);

                    // Schedule next tick for this position. Vanilla's `onPlace` above
                    // usually queued one already, which then wins (ticks are deduplicated).
                    // Vanilla keys it by `fluidState.getType()` of the computed new state
                    // (still water or lava for a new source, not the plugin event's state),
                    // the type `onPlace` used, so a new source does not get a second tick.
                    world.schedule_fluid_tick(
                        Fluid::of_block_state(new_state.to_state_id(fluid)),
                        *block_pos,
                        tick_delay,
                        TickPriority::Normal,
                    );
                }

                // Use the new state for spreading
                state_for_spreading = new_state;
            } else {
                if let Some(new_state_id) =
                    ask_level_change(world, block_pos, Block::AIR.default_state.id)
                {
                    world.set_block_state(block_pos, new_state_id, BlockFlags::NOTIFY_ALL);
                }
                return; // Don't spread if fluid is gone
            }
        } else {
            // Sources use their current state
            state_for_spreading = current_fluid_state;
        }

        // Then, spread using the appropriate state
        self.try_flow(world, fluid, block_pos, &state_for_spreading);
    }

    /// Attempts to flow fluid from a position, prioritizing downward flow.
    ///
    /// Flow priority:
    /// 1. Down - if space below, create falling fluid (level 8)
    /// 2. Sides - spread horizontally using pathfinding
    ///
    /// With 3+ adjacent sources it also spreads to the sides when flowing down.
    fn try_flow(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
        props: &FlowingFluidProperties,
    ) {
        let below_pos = block_pos.down();
        let below_state = world.get_block_state(&below_pos);
        let is_open_below = physics::can_pass_through_wall(
            BlockDirection::Down,
            world.get_block_state(block_pos),
            below_state,
        );
        let same_fluid_below = self.has_fluid_at(fluid, below_state.id);

        // Try to flow down first
        if is_open_below && !same_fluid_below && physics::can_hold_fluid(below_state) {
            let falling_props = self.get_flowing(Level::L8, true);
            self.spread_to(world, fluid, block_pos, &below_pos, falling_props);

            // Check if we should also spread to sides
            if self.count_source_neighbors(world, fluid, block_pos) >= 3 {
                self.flow_to_sides(world, fluid, block_pos, props);
            }
            return;
        }

        let is_source = props.level == Level::L8 && props.falling == Falling::False;
        if is_source || !(is_open_below && same_fluid_below) {
            self.flow_to_sides(world, fluid, block_pos, props);
        }
    }

    fn count_source_neighbors(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
    ) -> i32 {
        let mut count = 0;
        for direction in [
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ] {
            let neighbor_pos = block_pos.offset(direction.to_offset());
            let neighbor_id = world.get_block_state_id(&neighbor_pos);
            if self
                .get_effective_props(fluid, neighbor_id)
                .is_some_and(|p| p.level == Level::L8 && p.falling == Falling::False)
            {
                count += 1;
            }
        }
        count
    }

    /// Calculates the new fluid state for a position based on neighbors and environment.
    ///
    /// Priority order:
    /// 1. Sources remain unchanged
    /// 2. Infinite source formation (2+ adjacent sources + solid/source below)
    /// 3. Fluid above forces falling state (level 8, falling)
    /// 4. Standard flow calculation from highest neighbor minus dropoff
    ///
    /// # Returns
    /// New fluid properties, or None if fluid should drain
    fn get_new_liquid(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
    ) -> Option<FlowingFluidProperties> {
        let current_state = world.get_block_state(block_pos);
        let current_state_id = current_state.id;
        // Sources never change
        if let Some(current_props) = FlowingFluidProperties::from_state_id(current_state_id, fluid)
            && current_props.level == Level::L8
            && current_props.falling != Falling::True
        {
            return Some(current_props);
        }

        // First: check horizontal neighbors for infinite source formation
        let mut highest_neighbor = 0;
        let mut neighbor_source_count = 0;
        for direction in [
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ] {
            let neighbor_pos = block_pos.offset(direction.to_offset());
            let neighbor_state = world.get_block_state(&neighbor_pos);
            let Some(neighbor_props) = self.get_effective_props(fluid, neighbor_state.id) else {
                continue;
            };
            if !physics::can_pass_through_wall(direction, current_state, neighbor_state) {
                continue;
            }

            // Count horizontal non-falling sources for infinite source formation
            if neighbor_props.level == Level::L8 && neighbor_props.falling == Falling::False {
                neighbor_source_count += 1;
            }

            // Falling water from the side counts as level 8
            let neighbor_level = if neighbor_props.falling == Falling::True {
                8
            } else {
                i32::from(neighbor_props.level.to_index()) + 1
            };

            highest_neighbor = highest_neighbor.max(neighbor_level);
        }

        // Attempt infinite source formation first
        if self.can_convert_to_source(world) && neighbor_source_count >= 2 {
            let below_pos = block_pos.down();
            let below_state = world.get_block_state(&below_pos);
            let below_state_id = below_state.id;

            // Check if block below is a stable source of the same fluid
            let below_is_same_source = self
                .get_effective_props(fluid, below_state_id)
                .is_some_and(|p| p.level == Level::L8 && p.falling == Falling::False);

            // Vanilla uses the legacy `BlockState.isSolid()` here (glass, leaves,
            // slabs and stairs count), not the redstone-conductor solidity.
            if below_is_same_source || below_state.is_solid() {
                return Some(self.get_source(false));
            }
            // Otherwise continue to standard falling/flowing logic
        }

        // Then: if there's water above, this block is ALWAYS level 8, falling=true
        let above_pos = block_pos.up();
        let above_state = world.get_block_state(&above_pos);

        if self.has_fluid_at(fluid, above_state.id)
            && physics::can_pass_through_wall(BlockDirection::Up, current_state, above_state)
        {
            return Some(self.get_flowing(Level::L8, true));
        }

        // Standard flowing calculation
        let drop_off = self.get_level_decrease_per_block(world);
        Level::from_amount(highest_neighbor - drop_off).map(|level| self.get_flowing(level, false))
    }

    /// Core spread logic with quiescence checks and state updates.
    ///
    /// Implements:
    /// - Quiescence: prevents unnecessary updates (e.g., source blocks, lower levels)
    /// - Infinite source formation checks (before and after placement)
    /// - Block replacement for non-fluid blocks
    /// - Fluid tick scheduling for non-source blocks
    ///
    /// Called by `spread_to` implementations after fluid-specific pre-checks.
    fn apply_spread(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        from: &BlockPos,
        pos: &BlockPos,
        new_props: FlowingFluidProperties,
    ) {
        let state_id = new_props.to_state_id(fluid);
        let current_state_id = world.get_block_state_id(pos);
        let mut replaces_block = false;
        if let Some(current_props) = self.get_effective_props(fluid, current_state_id) {
            let current_level = i32::from(current_props.level.to_index()) + 1;
            let new_level = i32::from(new_props.level.to_index()) + 1;
            let current_is_source =
                current_props.level == Level::L8 && current_props.falling == Falling::False;
            let new_is_source = new_props.level == Level::L8 && new_props.falling == Falling::False;

            // Never overwrite a source with anything
            if current_is_source {
                return;
            }

            // Check for infinite source formation before quiescence checks
            if !current_is_source && self.can_convert_to_source(world) {
                let should_convert = self.check_infinite_source_formation(world, fluid, pos);

                if should_convert {
                    let source_props = self.get_source(false);
                    let source_state_id = source_props.to_state_id(fluid);
                    world.set_block_state(pos, source_state_id, BlockFlags::NOTIFY_ALL);

                    // Sources don't need ticks
                    return;
                }
            }

            // If new is a source, always accept it
            if new_is_source {
                // Continue to set state below
            } else if current_props.falling == new_props.falling {
                // Same falling state - check level
                if new_level <= current_level {
                    return;
                }
            }
        } else {
            replaces_block = world.get_block(pos).id != Block::AIR.id;
        }

        if !self.flow_allowed(world, from, pos) {
            return;
        }
        if replaces_block {
            world.break_block(pos, None, BlockFlags::NOTIFY_ALL);
        }

        world.set_block_state(pos, state_id, BlockFlags::NOTIFY_ALL);

        // Check for infinite source formation after placing new fluid
        if self.can_convert_to_source(world) {
            let should_convert = self.check_infinite_source_formation(world, fluid, pos);

            if should_convert {
                let source_props = self.get_source(false);
                let source_state_id = source_props.to_state_id(fluid);
                world.set_block_state(pos, source_state_id, BlockFlags::NOTIFY_ALL);

                // Sources don't need ticks
                return;
            }
        }

        // Only schedule tick if not a source
        let is_source = new_props.level == Level::L8 && new_props.falling == Falling::False;

        if !is_source {
            let tick_delay = self.get_flow_speed(world);
            world.schedule_fluid_tick(fluid, *pos, tick_delay, TickPriority::Normal);
        }
    }

    /// Whether plugins let the fluid flow from `from` to `to`.
    fn flow_allowed(&self, world: &Arc<World>, from: &BlockPos, to: &BlockPos) -> bool {
        !world.cancelled_by_plugin(|| {
            BlockFromToEvent::new(world.clone(), *from, *to, world.get_block(from))
        })
    }

    /// Checks if infinite source formation conditions are met.
    ///
    /// Requirements:
    /// - 2+ horizontally adjacent source blocks (level 8, non-falling)
    /// - Block below is either solid OR a source of the same fluid
    ///
    /// # Returns
    /// `true` if position should convert to a source block
    fn check_infinite_source_formation(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
    ) -> bool {
        // Count adjacent horizontal source blocks
        let mut source_count = 0;
        for direction in [
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ] {
            let neighbor_pos = pos.offset(direction.to_offset());
            let neighbor_state_id = world.get_block_state_id(&neighbor_pos);

            if self
                .get_effective_props(fluid, neighbor_state_id)
                .is_some_and(|p| p.level == Level::L8 && p.falling == Falling::False)
            {
                source_count += 1;
            }
        }

        // Need at least 2 source neighbors
        if source_count < 2 {
            return false;
        }

        // Check the block below
        let below_pos = pos.down();
        let below_state = world.get_block_state(&below_pos);
        let below_state_id = below_state.id;

        // Check if block below is a stable source of the same fluid
        let below_is_same_source = self
            .get_effective_props(fluid, below_state_id)
            .is_some_and(|p| p.level == Level::L8 && p.falling == Falling::False);

        // Convert to source if below is legacy-solid (`isSolid()`) or a source of same fluid
        below_is_same_source || below_state.is_solid()
    }

    /// Spreads fluid to a target position with the given state.
    ///
    /// Default implementation delegates to `apply_spread`. Implementations like
    /// lava can override to add fluid-specific logic (e.g., water -> stone conversion).
    fn spread_to(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        from: &BlockPos,
        pos: &BlockPos,
        props: FlowingFluidProperties,
    ) {
        self.apply_spread(world, fluid, from, pos, props);
    }

    /// Spreads fluid horizontally to adjacent positions using pathfinding.
    ///
    /// Uses `get_spread` to find optimal flow directions (shortest distance to holes)
    /// and the computed fluid state for each target position.
    fn flow_to_sides(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
        props: &FlowingFluidProperties,
    ) {
        let drop_off = self.get_level_decrease_per_block(world);
        let current_level = i32::from(props.level.to_index()) + 1;
        let effective_level = if props.falling == Falling::True {
            7
        } else {
            current_level - drop_off
        };

        if effective_level <= 0 {
            return;
        }

        for (direction, props) in pathfinder::get_spread(self, world, fluid, block_pos)
            .into_iter()
            .flatten()
        {
            let side_pos = block_pos.offset(direction.to_offset());

            self.spread_to(world, fluid, block_pos, &side_pos, props);
        }
    }
}
