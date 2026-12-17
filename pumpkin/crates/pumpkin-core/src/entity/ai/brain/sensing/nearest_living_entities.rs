use std::sync::Arc;

use pumpkin_data::attributes::Attributes;
use pumpkin_data::entity::EntityType;
use pumpkin_util::math::vector3::Vector3;

use super::super::BrainTick;
use super::super::memory::{MemoryModuleId, NearestVisibleLivingEntities, types};
use super::{Sensor, is_living_alive, shared_queries};
use crate::entity::EntityBase;

const REQUIRES: [MemoryModuleId; 2] = [
    types::NEAREST_LIVING_ENTITIES.id(),
    types::NEAREST_VISIBLE_LIVING_ENTITIES.id(),
];

/// How many of its own kind a mob in a crowd knows.
pub(super) const KNOWN_OF_KIND: usize = 32;

/// Drops all but the nearest [`KNOWN_OF_KIND`] entities of type `kind`, in no particular order.
#[expect(clippy::float_cmp)]
fn keep_nearest_of_kind(
    nearby: &mut Vec<Arc<dyn EntityBase>>,
    kind: &'static EntityType,
    position: Vector3<f64>,
) {
    if nearby.len() <= KNOWN_OF_KIND {
        return;
    }
    let mut distances: Vec<f64> = nearby
        .iter()
        .filter(|entity| entity.get_entity().entity_type == kind)
        .map(|entity| position.squared_distance_to_vec(&entity.get_entity().pos.load()))
        .collect();
    if distances.len() <= KNOWN_OF_KIND {
        return;
    }
    let (_, farthest, _) = distances.select_nth_unstable_by(KNOWN_OF_KIND - 1, f64::total_cmp);
    let farthest = *farthest;
    let closer = distances.iter().filter(|&&distance| distance < farthest).count();
    let mut tied_left = KNOWN_OF_KIND - closer;
    nearby.retain(|entity| {
        let entity = entity.get_entity();
        if entity.entity_type != kind {
            return true;
        }
        let distance = position.squared_distance_to_vec(&entity.pos.load());
        let tied = distance == farthest && tied_left > 0;
        tied_left -= usize::from(tied);
        distance < farthest || tied
    });
}

pub struct NearestLivingEntitySensor;

impl Sensor for NearestLivingEntitySensor {
    fn requires(&self) -> &'static [MemoryModuleId] {
        &REQUIRES
    }

    fn do_tick(&mut self, tick: &mut BrainTick<'_>) {
        let living = &tick.mob.get_mob_entity().living_entity;
        let body = &living.entity;
        let follow_range = living.get_attribute_value(&Attributes::FOLLOW_RANGE);
        let search = body
            .bounding_box
            .load()
            .expand(follow_range, follow_range, follow_range);
        let position = body.pos.load();
        let cached = if shared_queries::villagers_enabled() {
            shared_queries::villagers(tick, &search, position, KNOWN_OF_KIND)
        } else {
            None
        };
        let nearby = cached.unwrap_or_else(|| {
            let mut nearby: Vec<Arc<dyn EntityBase>> = tick
                .world
                .get_all_at_box(&search)
                .into_iter()
                .filter(|entity| {
                    entity.get_entity().entity_id != body.entity_id && is_living_alive(entity.as_ref())
                })
                .collect();
            if pumpkin_util::lith::CROWD_AI.on() {
                keep_nearest_of_kind(&mut nearby, body.entity_type, position);
            }
            super::sort_by_distance(&mut nearby, position);
            nearby
        });
        tick.state
            .set(types::NEAREST_LIVING_ENTITIES, nearby.clone());
        tick.state.set(
            types::NEAREST_VISIBLE_LIVING_ENTITIES,
            NearestVisibleLivingEntities::new(nearby),
        );
    }
}
