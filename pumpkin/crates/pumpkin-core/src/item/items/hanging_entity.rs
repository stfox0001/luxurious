use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::block::registry::BlockActionResult;
use crate::entity::decoration::hanging;
use crate::entity::decoration::item_frame::ItemFrameEntity;
use crate::entity::decoration::painting::PaintingEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::plugin::api::events::hanging::hanging_place::HangingPlaceEvent;
use crate::server::Server;
use crate::world::World;
use pumpkin_data::data_component_impl::PaintingVariantImpl;
use pumpkin_data::entity::EntityType;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::painting_variant::PaintingVariant;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection};
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

pub struct HangingEntityItem;

impl ItemMetadata for HangingEntityItem {
    fn ids() -> Box<[u16]> {
        [
            Item::PAINTING.id,
            Item::ITEM_FRAME.id,
            Item::GLOW_ITEM_FRAME.id,
        ]
        .into()
    }
}

impl HangingEntityItem {
    /// The painting to hang on `face` of the block at `location`, or the result if there is no
    /// room.
    fn painting(
        world: &Arc<World>,
        item: &ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
    ) -> Result<(Arc<dyn EntityBase>, Sound), BlockActionResult> {
        if face == BlockDirection::Up || face == BlockDirection::Down {
            return Err(BlockActionResult::Fail);
        }
        let variant = item
            .get_data_component::<PaintingVariantImpl>()
            .map_or_else(
                || PaintingEntity::choose_variant(world, location, face),
                |component| {
                    PaintingVariant::from_name(&component.value).filter(|variant| {
                        PaintingEntity::painting_fits(world, location, face, *variant)
                    })
                },
            );
        let variant = variant.ok_or(BlockActionResult::Consume)?;

        let pos =
            PaintingEntity::calculate_center_pos(location, face, variant.width(), variant.height());
        let entity = Entity::new(world.clone(), pos, &EntityType::PAINTING);
        entity
            .data
            .store(i32::from(face.to_index()), Ordering::Relaxed);
        let painting = PaintingEntity::new_with_variant(entity, variant);
        crate::item::items::spawn_egg::apply_entity_variant(item, &painting, Some(player));
        painting.attach_to(location.offset(face.to_offset()));
        Ok((Arc::new(painting), Sound::EntityPaintingPlace))
    }

    /// The item frame to hang on `face` of the block at `location`, or the result if there is no
    /// room.
    fn item_frame(
        world: &Arc<World>,
        item: &ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
    ) -> Result<(Arc<dyn EntityBase>, Sound), BlockActionResult> {
        let target_pos = location.offset(face.to_offset());
        if !world.is_in_build_limit(target_pos) {
            return Err(BlockActionResult::Fail);
        }
        let pos = target_pos.to_centered_f64();
        let entity_type = if item.item.id == Item::GLOW_ITEM_FRAME.id {
            &EntityType::GLOW_ITEM_FRAME
        } else {
            &EntityType::ITEM_FRAME
        };
        if !hanging::fits(world, pos, face, &ItemFrameEntity::SHAPE, entity_type, None) {
            return Err(BlockActionResult::Consume);
        }

        let pos = pos.sub(
            &face
                .to_offset()
                .to_f64()
                .multiply(0.46875, 0.46875, 0.46875),
        );
        let frame = ItemFrameEntity::new(Entity::new(world.clone(), pos, entity_type));
        crate::item::items::spawn_egg::apply_entity_variant(item, &frame, Some(player));
        frame.set_facing(face);
        let sound = frame.get_place_sound();
        Ok((Arc::new(frame), sound))
    }
}

impl ItemBehaviour for HangingEntityItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &Server,
    ) -> BlockActionResult {
        let world = player.world();
        let hand = if player.inventory().held_item().are_equal(item) {
            Hand::Right
        } else {
            Hand::Left
        };
        let hanging = if item.item.id == Item::PAINTING.id {
            Self::painting(&world, item, player, location, face)
        } else {
            Self::item_frame(&world, item, player, location, face)
        };
        let (entity, sound) = match hanging {
            Ok(hanging) => hanging,
            Err(result) => return result,
        };

        let cancelled = world.cancelled_by_plugin(|| {
            HangingPlaceEvent::new(
                entity.clone(),
                world.get_player_by_id(player.entity_id()),
                location,
                face,
                hand,
            )
        });
        if cancelled {
            player.resend_inventory();
            return BlockActionResult::Fail;
        }
        let pos = entity.get_entity().pos.load();
        world.play_sound(sound, SoundCategory::Blocks, &pos);
        world.emit_game_event(GameEvent::EntityPlace.name(), pos);
        world.spawn_entity(entity);
        item.decrement_unless_creative(player.gamemode.load(), 1);
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
