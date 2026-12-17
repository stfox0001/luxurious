use pumpkin_data::game_event::GameEvent;
use pumpkin_util::math::{
    boundingbox::BoundingBox,
    position::{BlockPos, chunk_section_from_pos},
    vector2::Vector2,
    vector3::Vector3,
};
use pumpkin_world::generation::section_coords::section_to_block;

use super::{World, entity_islands};
use crate::entity::EntityBase;
use std::sync::atomic::Ordering;

pub struct GameEventContext<'a> {
    pub source_entity: Option<&'a dyn EntityBase>,
}

pub trait GameEventListener {
    fn listener_position(&self) -> Vector3<f64>;

    fn listener_radius(&self) -> i32;

    /// Vanilla `DeliveryMode.BY_DISTANCE`: the nearest of these listeners is asked first.
    fn delivered_by_distance(&self) -> bool {
        false
    }

    fn handle_game_event(
        &self,
        world: &World,
        event: GameEvent,
        context: &GameEventContext<'_>,
        source_position: Vector3<f64>,
    ) -> bool;
}

fn notified_sections(center: BlockPos, radius: i32) -> (Vector3<i32>, Vector3<i32>) {
    (
        chunk_section_from_pos(&center.offset(Vector3::new(-radius, -radius, -radius))),
        chunk_section_from_pos(&center.offset(Vector3::new(radius, radius, radius))),
    )
}

/// The chunk sections whose listeners an event at `position` can notify.
#[must_use]
pub fn notified_area(position: Vector3<f64>, radius: i32) -> BoundingBox {
    let (section_min, section_max) = notified_sections(BlockPos::floored_v(position), radius);
    let block_min = |section: i32| f64::from(section_to_block(section));
    BoundingBox::new(
        Vector3::new(
            block_min(section_min.x),
            block_min(section_min.y),
            block_min(section_min.z),
        ),
        Vector3::new(
            block_min(section_max.x + 1),
            block_min(section_max.y + 1),
            block_min(section_max.z + 1),
        ),
    )
}

/// Where a listener sits in vanilla's walk: chunk x, chunk z, section y, then the section's one
/// registry list (block entities and entities together) in registration order, and an entity's
/// own listeners in their order.
type WalkKey = (i32, i32, i32, u64, usize);

/// One listener an event reaches, before it is told.
pub(super) enum Recipient {
    Block(std::sync::Arc<dyn crate::block::entities::BlockEntity>),
    /// The entity and which of its listeners (`for_each_game_event_listener` order).
    Entity(std::sync::Arc<dyn EntityBase>, usize),
}

impl World {
    fn tell(
        &self,
        recipient: &Recipient,
        event: GameEvent,
        context: &GameEventContext<'_>,
        position: Vector3<f64>,
    ) {
        match recipient {
            Recipient::Block(block_entity) => {
                if let Some(listener) = block_entity.game_event_listener() {
                    listener.handle_game_event(self, event, context, position);
                }
            }
            Recipient::Entity(entity, index) => {
                let Some(mob) = entity.get_mob() else {
                    return;
                };
                let mut i = 0;
                mob.for_each_game_event_listener(&mut |listener| {
                    if i == *index {
                        listener.handle_game_event(self, event, context, position);
                    }
                    i += 1;
                });
            }
        }
    }

    /// Vanilla `GameEventDispatcher.post`: the chunks x, then z, then the sections y in range, each
    /// section's listeners in its registry's order (the order they registered there, block
    /// entities and entities mixed); the `BY_DISTANCE` ones are told last, nearest first (a
    /// stable sort).
    pub(super) fn post_game_event(
        &self,
        event: GameEvent,
        position: Vector3<f64>,
        context: &GameEventContext<'_>,
    ) {
        let mut by_distance = Vec::new();
        for (recipient, deferred, distance) in self.game_event_walk(event, position) {
            if deferred {
                by_distance.push((distance, recipient));
            } else {
                self.tell(&recipient, event, context, position);
            }
        }
        by_distance.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        for (_, recipient) in &by_distance {
            self.tell(recipient, event, context, position);
        }
    }

    /// The listeners an event at `position` reaches, in vanilla's walk order, with whether each
    /// is told by distance and its squared distance.
    pub(super) fn game_event_walk(
        &self,
        event: GameEvent,
        position: Vector3<f64>,
    ) -> Vec<(Recipient, bool, f64)> {
        let radius = event.notification_radius();
        let center = BlockPos::floored_v(position);
        let (section_min, section_max) = notified_sections(center, radius);
        let area = notified_area(position, radius);
        // (walk key, recipient, by distance, distance²).
        let mut reached: Vec<(WalkKey, Recipient, bool, f64)> = Vec::new();
        for x in section_min.x..=section_max.x {
            for z in section_min.z..=section_max.z {
                let Some(chunk) = self.block_entities.get(&Vector2::new(x, z)) else {
                    continue;
                };
                for (block_entity, registered) in chunk.game_event_listeners() {
                    let Some(listener) = block_entity.game_event_listener() else {
                        continue;
                    };
                    let pos = block_entity.get_position();
                    let section = chunk_section_from_pos(&pos);
                    let listener_radius = listener.listener_radius();
                    if section.y < section_min.y
                        || section.y > section_max.y
                        || pos.squared_distance(&center)
                            > listener_radius.wrapping_mul(listener_radius)
                    {
                        continue;
                    }
                    let by_distance = listener.delivered_by_distance();
                    let distance = pos.to_centered_f64().squared_distance_to_vec(&position);
                    reached.push((
                        (x, z, section.y, registered, 0),
                        Recipient::Block(block_entity.clone()),
                        by_distance,
                        distance,
                    ));
                }
            }
        }
        for entity in self.entity_index.listeners(self.entities.load_full(), area) {
            let Some(mob) = entity.get_mob() else {
                continue;
            };
            if !self
                .level
                .is_chunk_loaded(&entity.get_entity().chunk_pos.load())
            {
                continue;
            }
            // The registry the listeners are in (`lastSection`, moved only when the entity changes
            // section), else where they are now.
            let registered = *entity
                .get_entity()
                .game_listener
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut index = 0;
            mob.for_each_game_event_listener(&mut |listener| {
                let this = index;
                index += 1;
                let listener_position = listener.listener_position();
                let listener_block = BlockPos::floored_v(listener_position);
                let (section, registered) = registered.unwrap_or_else(|| {
                    (
                        chunk_section_from_pos(&listener_block),
                        entity.get_entity().level_entry.load(Ordering::Relaxed),
                    )
                });
                let listener_radius = listener.listener_radius();
                if section.x < section_min.x
                    || section.y < section_min.y
                    || section.z < section_min.z
                    || section.x > section_max.x
                    || section.y > section_max.y
                    || section.z > section_max.z
                    || listener_block.squared_distance(&center) > listener_radius * listener_radius
                {
                    return;
                }
                entity_islands::check_reached(entity.get_entity().entity_id);
                reached.push((
                    (section.x, section.z, section.y, registered, this),
                    Recipient::Entity(entity.clone(), this),
                    listener.delivered_by_distance(),
                    listener_position.squared_distance_to_vec(&position),
                ));
            });
        }
        // Stable: equal keys (none in practice) stay as collected.
        reached.sort_by_key(|(key, ..)| *key);
        reached
            .into_iter()
            .map(|(_, recipient, deferred, distance)| (recipient, deferred, distance))
            .collect()
    }
}

#[cfg(test)]
impl Recipient {
    /// `Some(entity id)` for an entity's listener, `None` for a block entity's.
    pub(super) fn entity_id(&self) -> Option<i32> {
        match self {
            Self::Block(_) => None,
            Self::Entity(entity, _) => Some(entity.get_entity().entity_id),
        }
    }
}
