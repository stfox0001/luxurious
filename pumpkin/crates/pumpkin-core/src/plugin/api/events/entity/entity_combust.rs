use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

use super::entity_combust_by_block::EntityCombustByBlockEvent;
use super::entity_combust_by_entity::EntityCombustByEntityEvent;
use crate::entity::Entity;

/// What sets an entity on fire.
#[derive(Clone, Copy)]
pub enum Combuster {
    Nothing,
    Entity(i32),
    Block(BlockPos),
}

impl Combuster {
    /// Asks plugins and returns how many seconds `entity` burns, or `None` if one refused.
    #[must_use]
    pub fn ask(self, entity: &Entity, seconds: f32) -> Option<f32> {
        let world = entity.world.load();
        let id = entity.entity_id;
        let answer = match self {
            Self::Nothing => world
                .plugin_event(|| EntityCombustEvent::new(id, seconds))
                .map(|event| (event.cancelled, event.duration_secs)),
            Self::Entity(combuster) => world
                .plugin_event(|| EntityCombustByEntityEvent::new(id, combuster, seconds))
                .map(|event| (event.cancelled, event.duration)),
            Self::Block(combuster) => world
                .plugin_event(|| EntityCombustByBlockEvent::new(id, combuster, seconds))
                .map(|event| (event.cancelled, event.duration)),
        };
        let (cancelled, seconds) = answer.unwrap_or((false, seconds));
        (!cancelled).then_some(seconds)
    }
}

/// An event that occurs when an entity catches fire.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityCombustEvent {
    /// The ID of the entity that caught fire.
    pub entity_id: i32,

    /// The duration in seconds the entity will burn.
    pub duration_secs: f32,
}

impl EntityCombustEvent {
    #[must_use]
    pub const fn new(entity_id: i32, duration_secs: f32) -> Self {
        Self {
            entity_id,
            duration_secs,
            cancelled: false,
        }
    }
}
