use std::sync::Arc;

use pumpkin_data::{
    Block, BlockId, BlockStateId,
    effect::StatusEffect,
    entity::EntityType,
    game_event::GameEvent,
    particle::Particle,
    sound::{Sound, SoundCategory},
    tag::{self, Taggable},
};
use pumpkin_util::{
    Difficulty,
    math::{position::BlockPos, vector3::Vector3},
};
use pumpkin_world::{tick::TickPriority, world::BlockFlags};
use rand::RngExt;

use crate::{
    block::{
        BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs,
        OnEntityCollisionArgs, OnScheduledTickArgs, RandomTickArgs, blocks::plant::PlantBlockBase,
    },
    world::World,
};

const EYEBLOSSOM_XZ_RANGE: i32 = 3;
const EYEBLOSSOM_Y_RANGE: i32 = 2;

pub struct EyeblossomBlock;

impl EyeblossomBlock {
    #[must_use]
    pub const fn bee_interaction_effect() -> pumpkin_data::potion::Effect {
        pumpkin_data::potion::Effect {
            effect_type: &StatusEffect::POISON,
            duration: 25,
            amplifier: 0,
            ambient: false,
            show_particles: true,
            show_icon: true,
            blend: true,
        }
    }
}

impl BlockMetadata for EyeblossomBlock {
    fn ids() -> Box<[BlockId]> {
        Box::new([BlockId::OPEN_EYEBLOSSOM, BlockId::CLOSED_EYEBLOSSOM])
    }
}

impl BlockBehaviour for EyeblossomBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        <Self as PlantBlockBase>::can_place_at(self, args.block_accessor, args.position)
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        <Self as PlantBlockBase>::get_state_for_neighbor_update(
            self,
            args.world,
            args.position,
            args.state_id,
        )
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let was_open = args.block == &Block::OPEN_EYEBLOSSOM;
        if try_changing_state(args.world, args.block, args.position) {
            let sound = if was_open {
                Sound::BlockEyeblossomClose
            } else {
                Sound::BlockEyeblossomOpen
            };
            args.world.play_sound(
                sound,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
            );
        }
    }

    fn random_tick(&self, args: RandomTickArgs<'_>) {
        let was_open = args.block == &Block::OPEN_EYEBLOSSOM;
        if try_changing_state(args.world, args.block, args.position) {
            let sound = if was_open {
                Sound::BlockEyeblossomCloseLong
            } else {
                Sound::BlockEyeblossomOpenLong
            };
            args.world.play_sound(
                sound,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
            );
        }
    }

    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        if args.world.level_info.load().difficulty == Difficulty::Peaceful {
            return;
        }

        if args.entity.get_entity().entity_type == &EntityType::BEE
            && args.block.has_tag(&tag::Block::MINECRAFT_BEE_ATTRACTIVE)
            && let Some(living_entity) = args.entity.get_living_entity()
            && !living_entity.has_effect(&StatusEffect::POISON)
        {
            living_entity.add_effect(Self::bee_interaction_effect());
        }
    }
}

impl PlantBlockBase for EyeblossomBlock {}

/// Vanilla `EyeblossomBlock.Type.spawnTransformParticle`: the options of the trail that leaves
/// the flower, in the colour of what it turned into.
fn transform_trail(centre: Vector3<f64>, opened: bool, rng: &mut impl RngExt) -> Vec<u8> {
    const OPEN_COLOR: i32 = 16_545_810;
    const CLOSED_COLOR: i32 = 6_250_335;

    let lifetime = 0.5 + rng.random::<f64>();
    let velocity = Vector3::new(
        rng.random::<f64>() - 0.5,
        rng.random::<f64>() + 1.0,
        rng.random::<f64>() - 0.5,
    );
    let target = centre + velocity * lifetime;
    let mut data = Vec::with_capacity(29);
    for coordinate in [target.x, target.y, target.z] {
        data.extend_from_slice(&coordinate.to_be_bytes());
    }
    let color = if opened { OPEN_COLOR } else { CLOSED_COLOR };
    data.extend_from_slice(&color.to_be_bytes());
    // A `VarInt`; 10 to 30 fits in its one byte.
    data.push((20.0 * lifetime) as u8);
    data
}

pub fn try_changing_state(world: &Arc<World>, current_block: &Block, pos: &BlockPos) -> bool {
    let is_open = current_block == &Block::OPEN_EYEBLOSSOM;
    let should_be_open = world.eyeblossom_open(pos).unwrap_or(is_open);

    if should_be_open == is_open {
        return false;
    }

    let new_block = if is_open {
        &Block::CLOSED_EYEBLOSSOM
    } else {
        &Block::OPEN_EYEBLOSSOM
    };

    world.set_block_state(pos, new_block.default_state.id, BlockFlags::NOTIFY_ALL);

    world.emit_game_event(GameEvent::BlockChange.name(), pos.to_centered_f64());

    let mut rng = rand::rng();
    world.spawn_particle_with_data(
        pos.to_centered_f64(),
        Vector3::new(0.0, 0.0, 0.0),
        0.0,
        1,
        Particle::Trail,
        &transform_trail(pos.to_centered_f64(), !is_open, &mut rng),
    );

    for dx in -EYEBLOSSOM_XZ_RANGE..=EYEBLOSSOM_XZ_RANGE {
        for dy in -EYEBLOSSOM_Y_RANGE..=EYEBLOSSOM_Y_RANGE {
            for dz in -EYEBLOSSOM_XZ_RANGE..=EYEBLOSSOM_XZ_RANGE {
                if dx == 0 && dy == 0 && dz == 0 {
                    continue;
                }
                let nearby_pos = pos.offset(Vector3::new(dx, dy, dz));
                let nearby_block = world.get_block(&nearby_pos);
                if nearby_block == current_block {
                    let dist_sqr = (dx * dx + dy * dy + dz * dz) as f64;
                    let distance = dist_sqr.sqrt();
                    let min_delay = (distance * 5.0) as u8;
                    let max_delay = (distance * 10.0) as u8;
                    let delay = if min_delay >= max_delay {
                        min_delay
                    } else {
                        rng.random_range(min_delay..=max_delay)
                    };
                    world.schedule_block_tick(
                        current_block,
                        nearby_pos,
                        delay.max(1),
                        TickPriority::Normal,
                    );
                }
            }
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 3065: the client cannot read a trail without its options and disconnects.
    #[test]
    fn the_trail_has_its_options() {
        let mut rng = rand::rng();
        for (opened, color) in [(true, 16_545_810), (false, 6_250_335)] {
            let data = transform_trail(Vector3::new(1.5, 2.5, 3.5), opened, &mut rng);
            assert_eq!(data.len(), 3 * 8 + 4 + 1);
            let y = f64::from_be_bytes(data[8..16].try_into().unwrap());
            assert!((3.0..=5.5).contains(&y));
            assert_eq!(i32::from_be_bytes(data[24..28].try_into().unwrap()), color);
            assert!((10..=30).contains(&data[28]));
        }
    }
}
