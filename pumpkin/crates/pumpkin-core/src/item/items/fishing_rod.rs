use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::entity::player::Player;
use crate::entity::projectile::fishing_bobber::FishingBobberEntity;
use crate::entity::{Entity, EntityBase};
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::plugin::player::fish::PlayerFishState;
use crate::world::game_event::GameEventContext;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::entity::EntityType;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_util::Hand;
use pumpkin_util::math::vector3::Vector3;

pub struct FishingRodItem;

impl ItemMetadata for FishingRodItem {
    fn ids() -> Box<[u16]> {
        Box::new([Item::FISHING_ROD.id])
    }
}

impl ItemBehaviour for FishingRodItem {
    fn normal_use(&self, item: &Item, player: &Player) {
        let (yaw, pitch) = player.rotation();
        self.normal_use_with_hand(item, player, yaw, pitch, Hand::Right);
    }

    #[expect(clippy::too_many_lines)]
    fn normal_use_with_hand(&self, item: &Item, player: &Player, yaw: f32, pitch: f32, hand: Hand) {
        let world = player.world();
        let hook = world
            .get_entity_by_id(player.fishing_bobber.load(Ordering::Relaxed))
            .filter(|hook| hook.get_entity().is_alive());
        let rod = player.inventory().get_stack_in_hand(hand);

        let interaction = if hook.is_none() {
            let time_reduction =
                (crate::enchantment::helper::EnchantmentHelper::modify_fishing_time_reduction(
                    &rod, 0.0,
                ) * 20.0) as i32;
            let player_pos = player.position();
            let y_angle = -yaw.to_radians() - std::f32::consts::PI;
            let x_angle = -pitch.to_radians();
            let y_cos = y_angle.cos();
            let y_sin = y_angle.sin();
            let x_cos = -x_angle.cos();
            let x_sin = x_angle.sin();
            let spawn_pos = Vector3::new(
                player_pos.x - f64::from(y_sin) * 0.3,
                player.eye_position().y,
                player_pos.z - f64::from(y_cos) * 0.3,
            );
            let bobber_entity = Entity::new(world.clone(), spawn_pos, &EntityType::FISHING_BOBBER);
            let luck =
                crate::enchantment::helper::EnchantmentHelper::modify_fishing_luck_bonus(&rod, 0.0);
            let bobber =
                FishingBobberEntity::new(bobber_entity, player, luck.floor(), time_reduction);

            let dir = Vector3::new(
                f64::from(-y_sin),
                f64::from((-(x_sin / x_cos)).clamp(-5.0, 5.0)),
                f64::from(-y_cos),
            );
            let dist = dir.length();
            let triangle = || 0.5 + 0.010_336_5 * (rand::random::<f64>() - rand::random::<f64>());
            let velocity = dir.multiply(
                0.6 / dist + triangle(),
                0.6 / dist + triangle(),
                0.6 / dist + triangle(),
            );
            bobber.entity.velocity.store(velocity);
            bobber
                .entity
                .yaw
                .store(velocity.x.atan2(velocity.z).to_degrees() as f32);
            bobber
                .entity
                .pitch
                .store(velocity.y.atan2(velocity.x.hypot(velocity.z)).to_degrees() as f32);

            player
                .fishing_bobber
                .store(bobber.entity.entity_id, Ordering::Relaxed);

            let hook = Arc::new(bobber);
            let bobber: Arc<dyn EntityBase> = hook.clone();
            let cast = world.with_unplaced_entity(&bobber, || {
                hook.ask_plugins(player, None, PlayerFishState::Fishing, hand, 0)
            });
            if cast.is_none() {
                player.fishing_bobber.store(-1, Ordering::Relaxed);
                return;
            }
            world.play_sound_fine(
                Sound::EntityFishingBobberThrow,
                SoundCategory::Neutral,
                &player.position(),
                0.5,
                0.4 / (rand::random::<f32>() * 0.4 + 0.8),
            );
            if !world.spawn_entity(bobber) {
                player.fishing_bobber.store(-1, Ordering::Relaxed);
            }

            player.increment_stat(StatisticCategory::Used, i32::from(item.id), 1);
            GameEvent::ItemInteractStart
        } else {
            let dmg = hook
                .as_ref()
                .and_then(|hook| hook.cast_any().downcast_ref::<FishingBobberEntity>())
                .map_or(0, |hook| hook.retrieve(player, &rod, hand));
            if dmg > 0 {
                let slot = if hand == Hand::Left {
                    EquipmentSlot::OFF_HAND
                } else {
                    EquipmentSlot::MAIN_HAND
                };
                player.damage_item_in_slot(&slot, dmg);
            }

            world.play_sound_fine(
                Sound::EntityFishingBobberRetrieve,
                SoundCategory::Neutral,
                &player.position(),
                1.0,
                0.4 / (rand::random::<f32>() * 0.4 + 0.8),
            );
            GameEvent::ItemInteractFinish
        };
        world.emit_game_event_with_context(
            interaction.name(),
            player.position(),
            &GameEventContext {
                source_entity: Some(player),
            },
        );
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
