use crate::block::registry::BlockActionResult;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::entity::projectile::firework_rocket::FireworkRocketEntity;
use crate::entity::{Entity, EntityBase};
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::plugin::api::events::player::player_elytra_boost::PlayerElytraBoostEvent;
use crate::server::Server;
use pumpkin_data::Block;
use pumpkin_data::BlockDirection;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

pub struct FireworkRocketItem;

impl ItemMetadata for FireworkRocketItem {
    fn ids() -> Box<[u16]> {
        [Item::FIREWORK_ROCKET.id].into()
    }
}

const ROCKET_PLACEMENT_OFFSET: f64 = 0.15;

impl ItemBehaviour for FireworkRocketItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &Server,
    ) -> BlockActionResult {
        if player.get_entity().is_fall_flying() {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        let step = face.to_offset();
        let entity = Entity::new(
            world.clone(),
            Vector3::new(
                f64::from(location.0.x)
                    + f64::from(cursor_pos.x)
                    + f64::from(step.x) * ROCKET_PLACEMENT_OFFSET,
                f64::from(location.0.y)
                    + f64::from(cursor_pos.y)
                    + f64::from(step.y) * ROCKET_PLACEMENT_OFFSET,
                f64::from(location.0.z)
                    + f64::from(cursor_pos.z)
                    + f64::from(step.z) * ROCKET_PLACEMENT_OFFSET,
            ),
            &EntityType::FIREWORK_ROCKET,
        );
        let entity = FireworkRocketEntity::new_with_stack(entity, item.copy_with_count(1));
        entity.set_spawning_entity(player.get_entity());
        if !world.spawn_entity(Arc::new(entity)) {
            player.resend_inventory();
            return BlockActionResult::Pass;
        }
        item.decrement_unless_creative(player.gamemode.load(), 1);
        BlockActionResult::Success
    }

    fn normal_use(&self, item: &Item, player: &Player) {
        let (yaw, pitch) = player.rotation();
        self.normal_use_with_hand(item, player, yaw, pitch, pumpkin_util::Hand::Right);
    }

    fn normal_use_with_hand(
        &self,
        _item: &Item,
        player: &Player,
        _yaw: f32,
        _pitch: f32,
        hand: pumpkin_util::Hand,
    ) {
        if player.get_entity().is_fall_flying() {
            let slot = player.inventory.hand_slot(hand);
            let held = player.inventory.get_slot(slot);
            if held.is_empty() || held.item.id != Item::FIREWORK_ROCKET.id {
                return;
            }

            let world = player.world();
            let entity = Entity::new(
                world.clone(),
                player.get_entity().pos.load(),
                &EntityType::FIREWORK_ROCKET,
            );
            let entity = FireworkRocketEntity::new_shot_with_stack(
                entity,
                player.get_entity(),
                held.copy_with_count(1),
            );
            entity.set_spawning_entity(player.get_entity());
            let entity: Arc<dyn EntityBase> = Arc::new(entity);
            let Some(player) = world.get_player_by_uuid(player.gameprofile.id) else {
                return;
            };
            let event = world.with_unplaced_entity(&entity, || {
                world.plugin_event(|| PlayerElytraBoostEvent {
                    player: player.clone(),
                    firework_id: entity.get_entity().entity_id,
                    item: held.clone(),
                    hand,
                    should_consume: true,
                    cancelled: false,
                })
            });
            if event.as_ref().is_some_and(|event| event.cancelled) || !world.spawn_entity(entity) {
                player.resend_inventory();
                return;
            }

            player.increment_stat(StatisticCategory::Used, i32::from(held.item.id), 1);
            if player
                .get_entity()
                .drop_all_leash_connections(&player, hand)
            {
                world.play_sound_fine(
                    Sound::ItemLeadBreak,
                    SoundCategory::Neutral,
                    &player.position(),
                    1.0,
                    1.0,
                );
            }
            if event.is_none_or(|event| event.should_consume) {
                player.consume_used_stack(slot, &held);
            } else {
                player.resend_inventory();
            }
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
