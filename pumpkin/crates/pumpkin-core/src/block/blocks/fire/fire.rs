use pumpkin_data::BlockStateId;
use pumpkin_data::block_properties::HorizontalAxis;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::environment_attribute::EnvironmentAttribute;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::{BlockAccessor, BlockFlags};
use rand::RngExt;
use std::cell::RefCell;
use std::sync::Arc;

use crate::block::blocks::tnt::TNTBlock;
use crate::block::{
    BlockBehaviour, BrokenArgs, CanPlaceAtArgs, GetStateForNeighborUpdateArgs,
    OnEntityCollisionArgs, OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::EntityBase;
use crate::plugin::api::events::block::block_ignite::{BlockIgniteEvent, IgniteCause};
use crate::plugin::api::events::block::tnt_prime::TNTPrimeCause;
use crate::plugin::api::events::world::portal_create::{
    PortalCreateEvent, PortalCreateReason, PortalType,
};
use crate::world::World;
use crate::world::portal::nether::NetherPortal;

type FireProperties = pumpkin_data::block_properties::FireLikeProperties;

use super::FireBlockBase;

#[pumpkin_block("minecraft:fire")]
pub struct FireBlock;

impl FireBlock {
    #[must_use]
    pub fn get_fire_tick_delay() -> i32 {
        30 + rand::rng().random_range(0..10)
    }

    fn is_flammable(id: BlockStateId) -> bool {
        let block = id.to_block();

        if block.is_waterlogged(id) {
            return false;
        }

        block.flammable.as_ref().is_some_and(|f| f.burn_chance > 0)
    }

    fn are_blocks_around_flammable(block_accessor: &dyn BlockAccessor, pos: &BlockPos) -> bool {
        for direction in BlockDirection::all() {
            let neighbor_pos = pos.offset(direction.to_offset());
            let state_id = block_accessor.get_block_state_id(&neighbor_pos);
            if Self::is_flammable(state_id) {
                return true;
            }
        }
        false
    }

    pub fn get_state_for_position(
        &self,
        world: &World,
        block: &Block,
        pos: &BlockPos,
    ) -> BlockStateId {
        let down_pos = pos.down();
        let down_state = world.get_block_state(&down_pos);
        if Self::is_flammable(down_state.id) || down_state.is_side_solid(BlockDirection::Up) {
            return block.default_state.id;
        }
        let mut fire_props = FireProperties::from_state_id(block.default_state.id);
        for direction in BlockDirection::all() {
            let neighbor_pos = pos.offset(direction.to_offset());
            let neighbor_state_id = world.get_block_state_id(&neighbor_pos);
            if Self::is_flammable(neighbor_state_id) {
                match direction {
                    BlockDirection::North => fire_props.north = true,
                    BlockDirection::South => fire_props.south = true,
                    BlockDirection::East => fire_props.east = true,
                    BlockDirection::West => fire_props.west = true,
                    BlockDirection::Up => fire_props.up = true,
                    BlockDirection::Down => {}
                }
            }
        }
        fire_props.to_state_id(block)
    }

    // Used for spreading fire
    pub fn get_burn_chance(&self, world: &Arc<World>, pos: &BlockPos) -> i32 {
        let block_state = world.get_block_state(pos);
        if !block_state.is_air() {
            return 0;
        }
        let mut total_burn_chance = 0;

        for dir in BlockDirection::all() {
            let neighbor_block = world.get_block(&pos.offset(dir.to_offset()));
            if *world.get_fluid(&pos.offset(dir.to_offset())) != Fluid::EMPTY {
                continue; // Skip if there is a fluid
            }
            if let Some(flammable) = &neighbor_block.flammable {
                total_burn_chance = total_burn_chance.max(i32::from(flammable.spread_chance));
            }
        }

        total_burn_chance
    }

    fn is_near_rain(world: &World, pos: &BlockPos) -> bool {
        world.is_raining_at(pos)
            || world.is_raining_at(&pos.west())
            || world.is_raining_at(&pos.east())
            || world.is_raining_at(&pos.north())
            || world.is_raining_at(&pos.south())
    }

    // Get burn odds for a block, used in try_spreading_fire
    fn get_burn_odds(block: &Block) -> i32 {
        block.flammable.as_ref().map_or(0, |f| f.burn_chance.into())
    }

    fn is_increased_burnout_biome(world: &World, pos: &BlockPos) -> bool {
        world
            .environment_attributes()
            .get_value_bool(EnvironmentAttribute::GameplayIncreasedFireBurnout, pos)
    }

    /// Puts the fire out. Returns `false` if a plugin keeps it burning.
    fn extinguish(world: &Arc<World>, pos: &BlockPos, flags: BlockFlags) -> bool {
        let goes_out = world.may_fade(pos, BlockStateId::AIR);
        if goes_out {
            world.set_block_state(pos, BlockStateId::AIR, flags);
        }
        goes_out
    }

    /// Vanilla `FireBlock.checkBurnOut` (Paper: `BlockBurnEvent`, then `TNTPrimeEvent`).
    fn try_spreading_fire(
        &self,
        world: &Arc<World>,
        pos: &BlockPos,
        chance: i32,
        age: u8,
        source_pos: &BlockPos,
    ) {
        let state_id = world.get_block_state_id(pos);
        let block = state_id.to_block();
        let odds = if block.is_waterlogged(state_id) {
            0
        } else {
            Self::get_burn_odds(block)
        };
        if rand::rng().random_range(0..chance) < odds {
            if let Some(server) = world.server.upgrade() {
                let mut event = crate::plugin::api::events::block::block_burn::BlockBurnEvent {
                    world: world.clone(),
                    igniting_block: &Block::FIRE,
                    igniting_pos: *source_pos,
                    block,
                    block_pos: *pos,
                    cancelled: false,
                };
                event = server.plugin_manager.fire_blocking(&server, event);
                if event.cancelled {
                    return;
                }
            }
            let is_tnt = block == &Block::TNT;
            // Paper `callTNTPrimeEvent(FIRE, causePosition = sourcePos)`.
            if is_tnt
                && TNTBlock::prime_cancelled(
                    world,
                    pos,
                    TNTPrimeCause::Fire,
                    None,
                    Some(*source_pos),
                )
            {
                return;
            }
            // Vanilla checks rain at this block only, not around it.
            if rand::rng().random_range(0..i32::from(age) + 10) < 5 && !world.is_raining_at(pos) {
                let new_age = (age + rand::rng().random_range(0..5u8) / 4).min(15);
                let new_state_id = self.get_state_with_age(world, pos, new_age);
                world.set_block_state(pos, new_state_id, BlockFlags::NOTIFY_ALL);
            } else if !is_tnt {
                world.set_block_state(pos, BlockStateId::AIR, BlockFlags::NOTIFY_ALL);
            }

            if is_tnt {
                // Paper fires a second, deprecated `com.destroystokyo` `TNTPrimeEvent(FIRE)` here,
                // after the fire may already have replaced the TNT. Its cancel returns before the
                // removal: the TNT (or the new fire) stays and nothing is primed.
                if TNTBlock::legacy_fire_prime_cancelled(world, pos) {
                    return;
                }
                // Vanilla removes the block again, so a burnt TNT never leaves its fire behind.
                world.set_block_state(pos, BlockStateId::AIR, BlockFlags::NOTIFY_ALL);
                TNTBlock::spawn_primed(world, pos, None);
            }
        }
    }

    /// Vanilla `FireBlock.getStateWithAge`: the fire `BaseFireBlock.getState` would place here
    /// (soul fire on soul fire bases, which has no age).
    fn get_state_with_age(&self, world: &World, pos: &BlockPos, age: u8) -> BlockStateId {
        if super::soul_fire::SoulFireBlock::is_soul_base(world.get_block(&pos.down())) {
            return Block::SOUL_FIRE.default_state.id;
        }
        let mut props =
            FireProperties::from_state_id(self.get_state_for_position(world, &Block::FIRE, pos));
        props.age = age;
        props.to_state_id(&Block::FIRE)
    }

    /// Vanilla `ServerLevel.canSpreadFireAround`: gamerule `fire_spread_radius_around_player`
    /// -1 = everywhere, otherwise a non-spectator player closer than the radius to the block's
    /// corner (`new Vec3(pos)`, strict `<`).
    fn can_spread_fire_around(world: &World, pos: &BlockPos) -> bool {
        let radius = world
            .level_info
            .load()
            .game_rules
            .fire_spread_radius_around_player;
        if radius == -1 {
            return true;
        }
        let corner = pos.0.to_f64();
        let radius_sq = (radius as f64) * (radius as f64);
        radius > 0
            && world.players.load().iter().any(|player| {
                !player.is_spectator()
                    && player
                        .get_entity()
                        .pos
                        .load()
                        .squared_distance_to_vec(&corner)
                        < radius_sq
            })
    }

    /// Vanilla `BaseFireBlock.fireExtinguished`: `BlockFadeEvent`, then `removeBlock` (flags 3).
    fn fire_extinguished(world: &Arc<World>, pos: &BlockPos) {
        Self::extinguish(world, pos, BlockFlags::NOTIFY_ALL);
    }
}

thread_local! {
    /// Who uses the item that places a fire right now.
    static LIGHTER: RefCell<Option<Arc<dyn EntityBase>>> = const { RefCell::new(None) };
}

/// Places a fire for an entity, which plugins see if the fire lights a portal.
pub fn place_fire_for(
    world: &Arc<World>,
    pos: &BlockPos,
    state_id: BlockStateId,
    lighter: Option<Arc<dyn EntityBase>>,
) {
    LIGHTER.set(lighter);
    world.set_block_state(pos, state_id, BlockFlags::NOTIFY_ALL);
    LIGHTER.set(None);
}

impl BlockBehaviour for FireBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.old_state_id == args.state_id {
            // Already a fire
            return;
        }

        let dimension = &args.world.dimension;
        // First lets check if we are in OverWorld or Nether, its not possible to place an Nether portal in other dimensions in Vanilla
        if (dimension == &Dimension::OVERWORLD || dimension == &Dimension::THE_NETHER)
            && let Some(portal) =
                NetherPortal::get_new_portal(args.world, args.position, HorizontalAxis::X)
        {
            if !args.world.cancelled_by_plugin(|| {
                PortalCreateEvent::new(
                    args.world.clone(),
                    *args.position,
                    PortalType::Nether,
                    PortalCreateReason::Fire,
                    LIGHTER.with_borrow(Clone::clone),
                    portal.blocks_with_frame(args.world),
                )
            }) {
                portal.create(args.world);
            }
            return;
        }

        // Vanilla `BaseFireBlock.onPlace`: a fire that cannot survive here goes out at once.
        // `FireBlock.onPlace` schedules its tick either way.
        if !self.can_place_at(CanPlaceAtArgs {
            server: None,
            world: Some(args.world),
            block_accessor: args.world.as_ref(),
            block: args.block,
            state: Block::FIRE.default_state,
            position: args.position,
            direction: None,
            player: None,
            use_item_on: None,
        }) {
            Self::fire_extinguished(args.world, args.position);
        }

        args.world.schedule_block_tick(
            args.block,
            *args.position,
            Self::get_fire_tick_delay() as u8,
            TickPriority::Normal,
        );
    }

    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        FireBlockBase::apply_fire_collision(&args, false);
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let stays = self.can_place_at(CanPlaceAtArgs {
            server: None,
            world: Some(args.world),
            block_accessor: args.world,
            block: &Block::FIRE,
            state: Block::FIRE.default_state,
            position: args.position,
            direction: None,
            player: None,
            use_item_on: None,
        }) || args
            .world
            .weak_self()
            .and_then(|world| world.upgrade())
            .is_some_and(|world| !world.may_fade(args.position, Block::AIR.default_state.id));
        if stays {
            let age = FireProperties::from_state_id(args.state_id).age;
            let state_id = self.get_state_for_position(args.world, args.block, args.position);
            let mut props = FireProperties::from_state_id(state_id);
            props.age = age;
            props.to_state_id(args.block)
        } else {
            Block::AIR.default_state.id
        }
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let state = args.block_accessor.get_block_state(&args.position.down());
        if state.is_side_solid(BlockDirection::Up) {
            return true;
        }
        Self::are_blocks_around_flammable(args.block_accessor, args.position)
    }

    /// Vanilla `FireBlock.tick`, quirks included: a fire that cannot survive is removed but
    /// the tick goes on with the old state (and may write it back when it ages), and everything
    /// after the age roll uses the age from before the roll.
    #[expect(clippy::too_many_lines)]
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let (world, block, pos) = (args.world, args.block, args.position);

        world.schedule_block_tick(
            block,
            *pos,
            Self::get_fire_tick_delay() as u8,
            TickPriority::Normal,
        );
        if !Self::can_spread_fire_around(world, pos) {
            return;
        }

        // The state the tick started with, as vanilla's `state` parameter.
        let state_id = world.get_block_state_id(pos);
        if !self.can_place_at(CanPlaceAtArgs {
            server: None,
            world: Some(world),
            block_accessor: world.as_ref(),
            block,
            state: block.default_state,
            position: pos,
            direction: None,
            player: None,
            use_item_on: None,
        }) {
            Self::fire_extinguished(world, pos);
        }

        let block_below = world.get_block(&pos.down());
        let infiniburn = match world.dimension.id {
            id if id == Dimension::OVERWORLD.id => {
                block_below.has_tag(&tag::Block::MINECRAFT_INFINIBURN_OVERWORLD)
            }
            id if id == Dimension::THE_NETHER.id => {
                block_below.has_tag(&tag::Block::MINECRAFT_INFINIBURN_NETHER)
            }
            id if id == Dimension::THE_END.id => {
                block_below.has_tag(&tag::Block::MINECRAFT_INFINIBURN_END)
            }
            _ => false,
        };

        let mut fire_props = FireProperties::from_state_id(state_id);
        let age = fire_props.age;

        // `is_near_rain` is false while it does not rain (vanilla checks `isRaining` first).
        if !infiniburn
            && Self::is_near_rain(world.as_ref(), pos)
            && rand::random::<f32>() < 0.2 + f32::from(age) * 0.03
        {
            Self::fire_extinguished(world, pos);
            return;
        }

        let new_age = (age + rand::rng().random_range(0..3u8) / 2).min(15);
        if new_age != age {
            fire_props.age = new_age;
            // Vanilla flags 260 (`UPDATE_NONE`): no neighbour or client update, shapes still.
            world.set_block_state(
                pos,
                fire_props.to_state_id(block),
                BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK,
            );
        }

        if !infiniburn {
            if !Self::are_blocks_around_flammable(world.as_ref(), pos) {
                let block_below_state = world.get_block_state(&pos.down());
                if !block_below_state.is_side_solid(BlockDirection::Up) || age > 3 {
                    Self::fire_extinguished(world, pos);
                }
                return;
            }

            if age == 15
                && rand::rng().random_range(0..4) == 0
                && !Self::is_flammable(world.get_block_state_id(&pos.down()))
            {
                Self::fire_extinguished(world, pos);
                return;
            }
        }

        let increased_burnout = Self::is_increased_burnout_biome(world, pos);
        let extra = if increased_burnout { -50 } else { 0 };
        for (direction, chance) in [
            (BlockDirection::East, 300),
            (BlockDirection::West, 300),
            (BlockDirection::Down, 250),
            (BlockDirection::Up, 250),
            (BlockDirection::North, 300),
            (BlockDirection::South, 300),
        ] {
            self.try_spreading_fire(
                world,
                &pos.offset(direction.to_offset()),
                chance + extra,
                age,
                pos,
            );
        }

        let difficulty = world.level_info.load().difficulty as i32;
        for xx in -1..=1 {
            for zz in -1..=1 {
                for yy in -1..=4 {
                    if xx == 0 && yy == 0 && zz == 0 {
                        continue;
                    }
                    let rate = if yy > 1 { 100 + (yy - 1) * 100 } else { 100 };
                    let offset_pos = pos.offset(Vector3::new(xx, yy, zz));
                    let ignite_odds = self.get_burn_chance(world, &offset_pos);
                    if ignite_odds <= 0 {
                        continue;
                    }
                    let mut odds = (ignite_odds + 40 + difficulty * 7) / (i32::from(age) + 30);
                    // Vanilla halves by the burnout attribute at the fire, not at the target.
                    if increased_burnout {
                        odds /= 2;
                    }
                    if odds > 0
                        && rand::rng().random_range(0..rate) <= odds
                        && !Self::is_near_rain(world.as_ref(), &offset_pos)
                    {
                        let spread_age = (age + rand::rng().random_range(0..5u8) / 4).min(15);
                        if world.get_block(&offset_pos) == &Block::FIRE
                            || world.cancelled_by_plugin(|| {
                                BlockIgniteEvent::by_block(
                                    world.clone(),
                                    offset_pos,
                                    *pos,
                                    IgniteCause::Spread,
                                )
                            })
                        {
                            continue;
                        }
                        let new_state_id = self.get_state_with_age(world, &offset_pos, spread_age);
                        world.spread_block(pos, &offset_pos, new_state_id, BlockFlags::NOTIFY_ALL);
                    }
                }
            }
        }
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        {
            FireBlockBase::broken(args.world, *args.position);
        }
    }
}
