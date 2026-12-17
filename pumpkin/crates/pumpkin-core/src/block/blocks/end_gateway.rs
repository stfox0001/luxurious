use std::sync::Arc;

use pumpkin_macros::pumpkin_block;

use crate::block::entities::end_gateway::EndGatewayBlockEntity;
use crate::block::{BlockBehaviour, OnEntityCollisionArgs, OnSyncedBlockEventArgs, PlacedArgs};
use crate::entity::portal_exit::set_as_inside_end_gateway;
use crate::plugin::api::events::entity::entity_portal_enter::EntityPortalEnterEvent;

#[pumpkin_block("minecraft:end_gateway")]
pub struct EndGatewayBlock;

impl BlockBehaviour for EndGatewayBlock {
    /// Vanilla `EndGatewayBlock.entityInside` (EndGatewayBlock.java:87-102): the entity only
    /// enters the gateway here; `Entity::tick_portal` takes it through
    /// (`entity::portal_exit::travel_through_end_gateway`).
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        let entity = args.entity.get_entity();
        // `Entity.canUsePortal(false)`, as for the other portals (`Entity::try_use_portal`).
        if entity.has_vehicle() || !entity.is_alive() {
            return;
        }

        let Some(block_entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(end_gateway) = block_entity
            .as_any()
            .downcast_ref::<EndGatewayBlockEntity>()
        else {
            return;
        };

        if end_gateway.is_cooling_down() {
            return;
        }
        if args.world.cancelled_by_plugin(|| EntityPortalEnterEvent {
            entity_id: entity.entity_id,
            location: *args.position,
            portal_type: "END_GATEWAY",
            cancelled: false,
        }) {
            return;
        }
        // An entity on portal cooldown only has it reset, but the gateway still cools down.
        set_as_inside_end_gateway(entity, *args.position, args.world);
        end_gateway.trigger_cooldown(args.world, *args.position);
    }

    fn on_synced_block_event(&self, args: OnSyncedBlockEventArgs<'_>) -> bool {
        if let Some(block_entity) = args.world.get_block_entity(args.position)
            && let Some(end_gateway) = block_entity
                .as_any()
                .downcast_ref::<EndGatewayBlockEntity>()
        {
            end_gateway.trigger_event(args.r#type, args.data)
        } else {
            args.r#type == EndGatewayBlockEntity::EVENT_COOLDOWN
        }
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let block_entity = EndGatewayBlockEntity::new(*args.position);
        args.world.add_block_entity(Arc::new(block_entity));
    }
}
