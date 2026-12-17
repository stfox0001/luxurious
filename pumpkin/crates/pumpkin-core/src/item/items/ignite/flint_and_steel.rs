use crate::block::blocks::fire::fire::place_fire_for;
use crate::block::registry::BlockActionResult;
use crate::entity::player::Player;
use crate::item::ItemBehaviour;
use crate::item::ItemMetadata;
use crate::server::Server;
use crate::world::World;
use pumpkin_data::BlockDirection;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use crate::item::items::ignite::ignition::{Ignition, IgnitionResult};

use crate::plugin::api::events::block::block_ignite::{BlockIgniteEvent, IgniteCause};

pub struct FlintAndSteelItem;

impl ItemMetadata for FlintAndSteelItem {
    fn ids() -> Box<[u16]> {
        [Item::FLINT_AND_STEEL.id].into()
    }
}

impl ItemBehaviour for FlintAndSteelItem {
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
                let pitch = rand::RngExt::random::<f32>(&mut rand::rng()).mul_add(0.4, 0.8);
                world.play_sound_raw_expect(
                    player,
                    pumpkin_data::sound::Sound::ItemFlintandsteelUse as u16,
                    pumpkin_data::sound::SoundCategory::Blocks,
                    &pos.to_centered_f64(),
                    1.0,
                    pitch,
                );
                let lighter = world.get_entity_by_id(player.entity_id());
                place_fire_for(&world, &pos, new_state_id, lighter);
                let event = if pos == location {
                    GameEvent::BlockChange
                } else {
                    GameEvent::BlockPlace
                };
                world.emit_game_event(event.name(), pos.to_f64());
            },
            |world, pos| {
                BlockIgniteEvent::by_player(world, pos, player, IgniteCause::FlintAndSteel)
            },
            Some(player),
            &world,
            location,
            location.offset(face.to_offset()),
            block,
        );

        // Paper wears the tool down for a cancelled ignition too.
        if matches!(ignited, IgnitionResult::Ignited | IgnitionResult::Cancelled)
            && player.gamemode.load() != pumpkin_util::GameMode::Creative
        {
            let _ = player.damage_item_stack(item, 1);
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
