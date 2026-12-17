use crate::entity::Entity;
use crate::world::World;
use pumpkin_macros::{Event, cancellable};

/// An event that occurs when an entity is about to explode.
#[cancellable]
#[derive(Event, Clone)]
pub struct ExplosionPrimeEvent {
    /// The ID of the entity.
    pub entity_id: i32,
    /// The explosion radius.
    pub radius: f32,
    /// Whether it creates fire.
    pub fire: bool,
}

impl ExplosionPrimeEvent {
    #[must_use]
    pub const fn new(entity_id: i32, radius: f32, fire: bool) -> Self {
        Self {
            entity_id,
            radius,
            fire,
            cancelled: false,
        }
    }

    /// The radius `entity` explodes with and whether it creates fire, or `None` if a plugin
    /// forbids it.
    #[must_use]
    pub fn ask(world: &World, entity: &Entity, radius: f32, fire: bool) -> Option<(f32, bool)> {
        match world.plugin_event(|| Self::new(entity.entity_id, radius, fire)) {
            Some(event) if event.cancelled => None,
            Some(event) => Some((event.radius, event.fire)),
            None => Some((radius, fire)),
        }
    }
}
