use crate::block::registry::BlockActionResult;
use crate::entity::player::Player;
use crate::item::ItemBehaviour;
use crate::item::ItemMetadata;
use crate::server::Server;
use crate::world::map::{self, MapData};
use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::DataComponentImpl;
use pumpkin_data::data_component_impl::MapIdImpl;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use pumpkin_util::{GameMode, Hand};
use std::any::Any;
use std::sync::PoisonError;

/// Vanilla `MapItem`.
pub struct FilledMapItem;

impl ItemMetadata for FilledMapItem {
    fn ids() -> Box<[u16]> {
        tag::Item::MINECRAFT_CLONABLE_MAPS.1.into()
    }
}

impl ItemBehaviour for FilledMapItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        block: &Block,
        server: &Server,
    ) -> BlockActionResult {
        if !block.has_tag(&tag::Block::MINECRAFT_BANNERS) {
            return BlockActionResult::Pass;
        }
        let map = map::map_id(item).and_then(|id| server.map_manager.get_map(id));
        let failed = map.is_some_and(|map| {
            !map.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .toggle_banner(&player.world(), &location)
        });
        if failed {
            BlockActionResult::Fail
        } else {
            BlockActionResult::Success
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct MapItem;

impl ItemMetadata for MapItem {
    fn ids() -> Box<[u16]> {
        [Item::MAP.id].into()
    }
}

impl ItemBehaviour for MapItem {
    fn normal_use(&self, item: &Item, player: &Player) {
        self.normal_use_with_hand(item, player, 0.0, 0.0, Hand::Right);
    }

    fn normal_use_with_hand(
        &self,
        item: &Item,
        player: &Player,
        _yaw: f32,
        _pitch: f32,
        hand: Hand,
    ) {
        let Some(server) = player.world().server.upgrade() else {
            return;
        };

        let inventory = player.inventory();
        let slot = inventory.hand_slot(hand);
        let hand_stack = inventory.get_slot(slot);
        if hand_stack.is_empty() || hand_stack.item.id != item.id {
            return;
        }

        let pos = player.position();
        player.world().play_sound(
            Sound::UiCartographyTableTakeResult,
            SoundCategory::Players,
            &pos,
        );

        // Vanilla `EmptyMapItem.use`
        let map_id = server.create_map(MapData::create_fresh(
            player.world().dimension.minecraft_name,
            pos.x.floor(),
            pos.z.floor(),
            0,
            true,
            false,
        ));

        let mut filled_map = ItemStack::new(1, &Item::FILLED_MAP);
        filled_map.patch.push((
            DataComponent::MapId,
            Some(MapIdImpl { id: map_id }.to_dyn()),
        ));

        let gamemode = player.gamemode.load();
        if hand_stack.item_count == 1 && gamemode != GameMode::Creative {
            player.store_used_stack(slot, &hand_stack, &filled_map);
        } else {
            player.consume_used_stack(slot, &hand_stack);
            let mut stack_to_give = filled_map;
            let was_added = inventory.insert_stack_anywhere(&mut stack_to_give);
            if !was_added && !stack_to_give.is_empty() {
                player
                    .world()
                    .drop_stack(&pos.to_block_pos(), stack_to_give);
            }
        }
        player.increment_stat(StatisticCategory::Used, i32::from(item.id), 1);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
