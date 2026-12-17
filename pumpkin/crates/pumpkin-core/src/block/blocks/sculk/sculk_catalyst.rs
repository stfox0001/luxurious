use crate::block::{BlockBehaviour, BlockMetadata, OnPlaceArgs, OnScheduledTickArgs};
use crate::world::World;
use pumpkin_data::{
    BlockId, BlockStateId,
    block_properties::SculkCatalystLikeProperties,
    particle::Particle,
    sound::{Sound, SoundCategory},
};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;
use std::sync::Arc;

const BLOOM_TICKS: u8 = 8;

pub struct SculkCatalystBlock;

impl BlockMetadata for SculkCatalystBlock {
    fn ids() -> Box<[BlockId]> {
        [BlockId::SCULK_CATALYST].into()
    }
}

impl SculkCatalystBlock {
    /// Vanilla `SculkCatalystBlockEntity.CatalystListener.bloom`.
    pub fn bloom(world: &Arc<World>, pos: &BlockPos) {
        let (block, state_id) = world.get_block_and_state_id(pos);
        if block.id != BlockId::SCULK_CATALYST {
            return;
        }
        let mut props = SculkCatalystLikeProperties::from_state_id(state_id);
        props.bloom = true;
        world.set_block_state(pos, props.to_state_id(block), BlockFlags::NOTIFY_ALL);
        world.schedule_block_tick(block, *pos, BLOOM_TICKS, TickPriority::Normal);
        world.spawn_particle(
            pos.to_f64().add_raw(0.5, 1.15, 0.5),
            Vector3::new(0.2, 0.0, 0.2),
            0.0,
            2,
            Particle::SculkSoul,
        );
        world.play_sound_fine(
            Sound::BlockSculkCatalystBloom,
            SoundCategory::Blocks,
            &pos.to_centered_f64(),
            2.0,
            rand::random::<f32>().mul_add(0.4, 0.6),
        );
    }
}

impl BlockBehaviour for SculkCatalystBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut props = SculkCatalystLikeProperties::default(args.block);
        props.bloom = false;
        props.to_state_id(args.block)
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state_id = args.world.get_block_state_id(args.position);
        let mut props = SculkCatalystLikeProperties::from_state_id(state_id);
        if props.bloom {
            props.bloom = false;
            args.world.set_block_state(
                args.position,
                props.to_state_id(args.block),
                BlockFlags::NOTIFY_ALL,
            );
        }
    }
}
