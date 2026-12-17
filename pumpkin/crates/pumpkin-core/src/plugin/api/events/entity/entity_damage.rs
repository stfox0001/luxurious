use std::cell::Cell;

use pumpkin_data::damage::DamageType;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

use super::{
    entity_damage_by_block::EntityDamageByBlockEvent,
    entity_damage_by_entity::EntityDamageByEntityEvent,
};
pub use crate::entity::combat::{BlockedDamage, DamageModifiers, DamageReductions};
use crate::entity::{Entity, EntityBase};

/// A cause of damage that the damage type does not tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DamageCause {
    SweepAttack,
    Poison,
    DryOut,
    Melting,
    Contact,
}

#[derive(Clone, Copy, Default)]
struct DamageDetails {
    known_cause: Option<DamageCause>,
    critical: bool,
}

thread_local! {
    /// What is known about the damage that is being dealt, until the event takes it.
    static DETAILS: Cell<DamageDetails> = Cell::default();
}

/// An event that occurs when an entity takes damage.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityDamageEvent {
    /// The ID of the entity taking damage.
    pub entity_id: i32,

    /// The amount of damage taken, before [`Self::modifiers`].
    pub damage: f32,

    /// What becomes of the damage until it takes health. Use [`Self::set_damage`] to change the
    /// damage and adjust these to it.
    pub modifiers: DamageModifiers,

    /// What the modifiers were computed from, `None` if the entity is not a living one.
    pub reductions: Option<DamageReductions>,

    /// The damage type.
    pub damage_type: DamageType,

    /// The cause, if the damage type does not tell it.
    pub known_cause: Option<DamageCause>,

    /// Whether it is a critical hit.
    pub critical: bool,

    /// The ID of the entity that dealt the damage itself, e.g. an arrow.
    pub damager_id: Option<i32>,

    /// The ID of the entity responsible for the damage, e.g. the shooter of the arrow.
    pub causing_entity_id: Option<i32>,

    /// The block that dealt the damage, if no entity did and its position is known.
    pub damager_pos: Option<BlockPos>,
}

impl EntityDamageEvent {
    #[must_use]
    pub fn new(entity_id: i32, damage_type: DamageType, damage_amount: f32) -> Self {
        Self {
            entity_id,
            damage: damage_amount,
            modifiers: DamageModifiers::default(),
            reductions: None,
            damage_type,
            known_cause: None,
            critical: false,
            damager_id: None,
            causing_entity_id: None,
            damager_pos: None,
            cancelled: false,
        }
    }

    /// Changes the damage, and the modifiers to what they are for this damage.
    pub fn set_damage(&mut self, damage: f32) {
        self.damage = damage;
        if let Some(reductions) = &self.reductions {
            self.modifiers = reductions.modifiers(damage);
        }
    }

    /// Tells plugins the `cause` of the hit that `deal` deals.
    pub fn with_cause<R>(cause: DamageCause, deal: impl FnOnce() -> R) -> R {
        Self::with_details(
            DamageDetails {
                known_cause: Some(cause),
                critical: false,
            },
            deal,
        )
    }

    /// Tells plugins whether the hit that `deal` deals is critical.
    pub fn with_critical<R>(critical: bool, deal: impl FnOnce() -> R) -> R {
        Self::with_details(
            DamageDetails {
                known_cause: None,
                critical,
            },
            deal,
        )
    }

    fn with_details<R>(details: DamageDetails, deal: impl FnOnce() -> R) -> R {
        let outer = DETAILS.replace(details);
        let result = deal();
        DETAILS.set(outer);
        result
    }

    /// Asks plugins about damage to an entity that nothing protects, see [`Self::ask_living`].
    ///
    /// Returns the damage to deal, or `None` if a plugin cancelled it.
    #[must_use]
    pub fn ask(
        entity: &Entity,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> Option<f32> {
        Self::ask_with(entity, amount, None, damage_type, position, source, cause)
            .map(|(damage, _)| damage)
    }

    /// Asks plugins about damage to a living `entity`, also with the more specific events for
    /// damage by an entity or a block.
    ///
    /// Returns the damage to deal and its modifiers, or `None` if a plugin cancelled it.
    #[must_use]
    pub fn ask_living(
        entity: &Entity,
        amount: f32,
        reductions: DamageReductions,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> Option<(f32, DamageModifiers)> {
        Self::ask_with(
            entity,
            amount,
            Some(reductions),
            damage_type,
            position,
            source,
            cause,
        )
    }

    fn ask_with(
        entity: &Entity,
        amount: f32,
        reductions: Option<DamageReductions>,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> Option<(f32, DamageModifiers)> {
        let details = DETAILS.take();
        let world = entity.world.load();
        let entity_id = entity.entity_id;
        let id = |entity: &dyn EntityBase| entity.get_entity().entity_id;
        let damager = source.or(cause).map(id);
        let damager_pos = position
            .filter(|_| damager.is_none())
            .map(BlockPos::containing_vec);
        let mut outcome = Self {
            modifiers: reductions
                .as_ref()
                .map(|reductions| reductions.modifiers(amount))
                .unwrap_or_default(),
            reductions,
            known_cause: details.known_cause,
            critical: details.critical,
            damager_id: source.map(id),
            causing_entity_id: cause.map(id),
            damager_pos,
            ..Self::new(entity_id, damage_type, amount)
        };

        // Cramming here has just the base damage event. The manager can consume
        // it directly instead of checking listeners and cloning before dispatch.
        if pumpkin_util::lith::CRAMMING_OWNED_EVENT.on()
            && matches!(damage_type, DamageType::CRAMMING)
            && position.is_none()
            && source.is_none()
            && cause.is_none()
        {
            if let Some(server) = world.server.upgrade() {
                outcome = server.plugin_manager.fire_blocking_owned(&server, outcome);
            }
        } else if let Some(event) = world.plugin_event(|| outcome.clone()) {
            outcome = event;
        }

        let answer = if outcome.cancelled {
            None
        } else if let Some(damager_id) = damager {
            world
                .plugin_event(|| EntityDamageByEntityEvent {
                    entity_id,
                    damager_id,
                    damage: outcome.damage,
                    cause: format!("{damage_type:?}"),
                    cancelled: false,
                })
                .map(|event| (event.damage, event.cancelled))
        } else if damager_pos.is_some()
            || matches!(
                damage_type,
                DamageType::CACTUS
                    | DamageType::SWEET_BERRY_BUSH
                    | DamageType::CAMPFIRE
                    | DamageType::HOT_FLOOR
                    | DamageType::STALAGMITE
            )
        {
            world
                .plugin_event(|| EntityDamageByBlockEvent {
                    entity_id,
                    damager_pos,
                    damage: outcome.damage,
                    cause: format!("{damage_type:?}"),
                    cancelled: false,
                })
                .map(|event| (event.damage, event.cancelled))
        } else {
            None
        };
        if let Some((damage, cancelled)) = answer {
            outcome.cancelled = cancelled;
            if damage.to_bits() != outcome.damage.to_bits() {
                outcome.set_damage(damage);
            }
        }

        if outcome.cancelled {
            entity
                .last_damage_cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
            return None;
        }
        Some((outcome.damage, outcome.modifiers))
    }
}
