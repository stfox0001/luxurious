use pumpkin_data::BlockDirection;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::Sound;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rand::{RngExt, rng};
use std::sync::Arc;

use crate::block::blocks::fire::fire::place_fire_for;
use crate::block::registry::BlockActionResult;
use crate::entity::player::Player;
use crate::item::items::ignite::ignition::{Ignition, IgnitionResult};
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::plugin::api::events::block::block_ignite::{BlockIgniteEvent, IgniteCause};
use crate::server::Server;
use crate::world::World;

pub struct FireChargeItem;

impl ItemMetadata for FireChargeItem {
    fn ids() -> Box<[u16]> {
        [Item::FIRE_CHARGE.id].into()
    }
}

impl ItemBehaviour for FireChargeItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        block: &Block,
        _server: &Server,
    ) -> BlockActionResult {
        let world = player.world();
        let ignited = Ignition::ignite_block(
            |world: Arc<World>, pos: BlockPos, new_state_id: BlockStateId| {
                let lighter = world.get_entity_by_id(player.entity_id());
                place_fire_for(&world, &pos, new_state_id, lighter);

                let pitch = (rng().random::<f32>() - rng().random::<f32>()).mul_add(0.2, 1.0);
                world.play_sound_fine(
                    Sound::ItemFirechargeUse,
                    SoundCategory::Blocks,
                    &pos.to_centered_f64(),
                    1.0,
                    pitch,
                );
                let event = if pos == location {
                    GameEvent::BlockChange
                } else {
                    GameEvent::BlockPlace
                };
                world.emit_game_event(event.name(), pos.to_f64());
            },
            |world, pos| BlockIgniteEvent::by_player(world, pos, player, IgniteCause::Fireball),
            Some(player),
            &world,
            location,
            location.offset(face.to_offset()),
            block,
        );

        // Paper uses up the charge for a cancelled ignition too.
        if matches!(ignited, IgnitionResult::Ignited | IgnitionResult::Cancelled)
            && player.gamemode.load() != pumpkin_util::GameMode::Creative
        {
            item.decrement(1);
        }

        match ignited {
            IgnitionResult::Ignited => BlockActionResult::Success,
            IgnitionResult::Cancelled => BlockActionResult::Pass,
            IgnitionResult::NotPlaced | IgnitionResult::Impossible => BlockActionResult::Fail,
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
