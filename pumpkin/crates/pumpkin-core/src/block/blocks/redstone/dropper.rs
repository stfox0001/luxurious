use std::sync::Arc;

use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::blocks::redstone::dispenser::{eject_position, eject_velocity};
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, GetComparatorOutputArgs, GetScreenHandlerFactoryArgs, NormalUseArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::item::ItemEntity;
use crate::entity::{Entity, EntityBase};

use crate::block::entities::dropper::DropperBlockEntity;
use crate::block::entities::hopper::{ContainerAt, HopperBlockEntity};
use crate::block::entities::output_signal;
use crate::plugin::api::events::block::block_dispense::BlockDispenseEvent;
use crate::world::World;
use pumpkin_data::block_properties::Facing;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::world::WorldEvent;
use pumpkin_data::{BlockDirection, BlockStateId};
use pumpkin_data::{FacingExt, translation};
use pumpkin_inventory::Inventory;
use pumpkin_inventory::generic_container_screen_handler::create_generic_3x3;
use pumpkin_inventory::packet_lock::PacketMutex;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandlerFactory, SharedScreenHandler,
};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::text::TextComponent;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

struct DropperScreenFactory(Arc<dyn Inventory>);

impl ScreenHandlerFactory for DropperScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let handler = create_generic_3x3(sync_id, player_inventory, self.0.clone(), player);
        let screen_handler_arc = Arc::new(PacketMutex::new(handler));

        Some(screen_handler_arc as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        pumpkin_macros::translate_cross!(
            translation::java::CONTAINER_DROPPER,
            translation::bedrock::CONTAINER_DROPPER
        )
    }
}

#[pumpkin_block("minecraft:dropper")]
pub struct DropperBlock;

type DispenserLikeProperties = pumpkin_data::block_properties::DispenserLikeProperties;

const fn to_data3d(facing: Facing) -> i32 {
    match facing {
        Facing::North => 2,
        Facing::East => 5,
        Facing::South => 3,
        Facing::West => 4,
        Facing::Up => 1,
        Facing::Down => 0,
    }
}

impl BlockBehaviour for DropperBlock {
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(factory) = self.get_screen_handler_factory(GetScreenHandlerFactoryArgs {
            server: args.server,
            world: args.world,
            block: args.block,
            position: args.position,
            player: args.player,
        }) {
            args.player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Custom,
                pumpkin_data::statistic::CustomStatistic::InspectDropper as i32,
                1,
            );
            args.player
                .open_handled_screen(factory.as_ref(), Some(*args.position));
        }
        BlockActionResult::Success
    }

    fn get_screen_handler_factory(
        &self,
        args: GetScreenHandlerFactoryArgs<'_>,
    ) -> Option<Box<dyn ScreenHandlerFactory>> {
        let block_entity = args.world.get_block_entity(args.position)?;
        let inventory = block_entity.get_inventory()?;
        Some(Box::new(DropperScreenFactory(inventory)))
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut props = DispenserLikeProperties::default(args.block);
        props.facing = args.player.get_entity().get_facing().opposite();
        props.to_state_id(args.block)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let dropper_block_entity = DropperBlockEntity::new(*args.position);
        args.world.add_block_entity(Arc::new(dropper_block_entity));
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let powered = block_receives_redstone_power(args.world, args.position)
            || block_receives_redstone_power(args.world, &args.position.up());

        let mut props =
            DispenserLikeProperties::from_state_id(args.world.get_block_state(args.position).id);

        if powered && !props.triggered {
            args.world
                .schedule_block_tick(args.block, *args.position, 4, TickPriority::Normal);
            props.triggered = true;
            args.world.set_block_state(
                args.position,
                props.to_state_id(args.block),
                BlockFlags::NOTIFY_LISTENERS,
            );
        } else if !powered && props.triggered {
            props.triggered = false;
            args.world.set_block_state(
                args.position,
                props.to_state_id(args.block),
                BlockFlags::NOTIFY_LISTENERS,
            );
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let (_block, state) = args.world.get_block_and_state(args.position);
        if let Some(block_entity) = args.world.get_block_entity(args.position) {
            crate::block::blocks::chests::unpack_loot_table(args.world, &block_entity, None);
            let Some(dropper) = block_entity.as_any().downcast_ref::<DropperBlockEntity>() else {
                return;
            };

            if let Some((slot_index, item)) = dropper.get_random_slot() {
                let props = DispenserLikeProperties::from_state_id(state.id);
                let direction = props.facing.to_block_direction();
                let target_pos = args.position.offset(direction.to_offset());

                if let Some(container) =
                    HopperBlockEntity::find_container_at(args.world, &target_pos)
                {
                    Self::move_into_container(
                        args.world,
                        ContainerAt::block(dropper, *args.position),
                        slot_index,
                        &item,
                        container.as_container(),
                        direction.opposite(),
                    );
                    return;
                }

                // No container found, dispense item into the world
                let dropped = item.copy_with_count(1);
                let velocity = eject_velocity(props.facing);
                let event = args.world.plugin_event(|| {
                    BlockDispenseEvent::new(
                        args.world.clone(),
                        *args.position,
                        dropped.clone(),
                        velocity,
                    )
                });
                let (dropped, velocity, cancelled) = event
                    .map_or((dropped, velocity, false), |event| {
                        (event.item, event.velocity, event.cancelled)
                    });
                // The effects play even if a plugin keeps the item back, like on Paper.
                if !cancelled
                    && HopperBlockEntity::take_one(dropper, slot_index, &item).is_some()
                    && !dropped.is_empty()
                {
                    let entity = Entity::new(
                        args.world.clone(),
                        eject_position(args.position, props.facing),
                        &EntityType::ITEM,
                    );
                    let item_entity = ItemEntity::new_with_velocity(entity, dropped, velocity, 40);
                    args.world.spawn_entity(Arc::new(item_entity));
                }

                args.world
                    .sync_world_event(WorldEvent::SoundDispenserDispense, *args.position, 0);

                args.world.sync_world_event(
                    WorldEvent::ParticlesShootSmoke,
                    *args.position,
                    to_data3d(props.facing),
                );
            } else {
                args.world
                    .sync_world_event(WorldEvent::SoundDispenserFail, *args.position, 0);
            }
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        crate::block::container_comparator_output(&args)
    }
}

impl DropperBlock {
    fn move_into_container(
        world: &Arc<World>,
        dropper: ContainerAt<'_>,
        slot: usize,
        item: &ItemStack,
        target: ContainerAt<'_>,
        face: BlockDirection,
    ) {
        let one_item = item.copy_with_count(1);
        if let Some(event) = HopperBlockEntity::move_event(world, dropper, target, true, &one_item)
        {
            if event.cancelled {
                return;
            }
            // On Paper the dropper keeps its item if a plugin sets another one.
            if !event.item.are_equal(&one_item) {
                HopperBlockEntity::add_item(
                    Some(dropper.inventory),
                    target.inventory,
                    event.item,
                    Some(face),
                );
                return;
            }
        }
        // Taken and restored under the slot lock, a hopper filling the dropper meanwhile keeps its items.
        let marks_before_take = output_signal::pending_len();
        let Some(one_item) = HopperBlockEntity::take_one(dropper.inventory, slot, item) else {
            return;
        };
        let marks_after_take = output_signal::pending_len();
        let rest = HopperBlockEntity::add_item(
            Some(dropper.inventory),
            target.inventory,
            one_item.clone(),
            Some(face),
        );
        // Paper: the target's `setChanged` in `addItem`, then the dropper's in `setItem`.
        output_signal::move_marks_to_back(marks_before_take, marks_after_take);
        if !rest.is_empty()
            && let Some(leftover) = HopperBlockEntity::put_back(dropper.inventory, slot, one_item)
        {
            world.drop_stack(&dropper.pos, leftover);
        }
    }
}
