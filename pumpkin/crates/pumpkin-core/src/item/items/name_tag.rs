use std::sync::Arc;

use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::plugin::api::events::player::player_name_entity::PlayerNameEntityEvent;
use crate::world::World;
use pumpkin_data::data_component_impl::CustomNameImpl;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;

pub struct NameTagItem;

impl ItemMetadata for NameTagItem {
    fn ids() -> Box<[u16]> {
        [Item::NAME_TAG.id].into()
    }
}

/// The living entity a `PlayerNameEntityEvent` listener chose, in any world.
fn living_entity_by_id(world: &Arc<World>, id: i32) -> Option<Arc<dyn EntityBase>> {
    let found = world.get_entity_by_id(id).or_else(|| {
        world.server.upgrade().and_then(|server| {
            server
                .worlds
                .load()
                .iter()
                .find_map(|world| world.get_entity_by_id(id))
        })
    });
    found.filter(|entity| entity.get_living_entity().is_some())
}

impl ItemBehaviour for NameTagItem {
    /// Vanilla/Paper `NameTagItem.interactLivingEntity`. Returns whether the action was consumed;
    /// a cancelled `PlayerNameEntityEvent` is `PASS`, so the next interaction is tried (for a mob,
    /// `Player.interactOn` then uses the tag once more, firing the event again, like Paper).
    fn use_on_entity(
        &self,
        item: &mut ItemStack,
        player: &Player,
        entity: Arc<dyn EntityBase>,
    ) -> bool {
        let raw_entity = entity.get_entity();
        let Some(living) = entity.get_living_entity() else {
            return false;
        };
        let Some(name) = item
            .get_data_component::<CustomNameImpl>()
            .map(|name| name.name.clone())
        else {
            return false;
        };
        if !raw_entity.entity_type.saveable {
            return false;
        }
        // Paper: `SUCCESS` without naming anything for a dead target.
        if !living.entity.is_alive() {
            return true;
        }

        let world = raw_entity.world.load_full();
        // No entity, world or inventory lock is held here (the stack is the caller's copy).
        let event = player
            .world()
            .get_player_by_id(player.entity_id())
            .and_then(|player| {
                world.plugin_event(|| {
                    PlayerNameEntityEvent::new(player, raw_entity.entity_id, name.clone())
                })
            });
        let (target, new_name, persistent) = match event {
            Some(event) if event.cancelled => return false,
            Some(event) if event.entity_id != raw_entity.entity_id => (
                living_entity_by_id(&world, event.entity_id),
                event.name,
                event.persistent,
            ),
            Some(event) => (Some(entity.clone()), event.name, event.persistent),
            None => (Some(entity.clone()), Some(name), true),
        };

        if let Some(target) = target {
            let target_entity = target.get_entity();
            match new_name {
                Some(name) => target_entity.set_custom_name(name),
                None => target_entity.clear_custom_name(),
            }
            if persistent && let Some(mob) = target.get_mob() {
                mob.get_mob_entity().set_persistence_required();
            }
        }
        item.decrement_unless_creative(player.gamemode.load(), 1);
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
