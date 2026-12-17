use std::sync::Arc;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;

use crate::entity::{Entity, EntityBase};

/// An event that occurs when an entity shoots a bow or crossbow.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityShootBowEvent {
    /// The ID of the shooting entity.
    pub entity_id: i32,

    /// The registry name of the weapon item.
    pub weapon_name: String,

    /// The shot force/velocity factor.
    pub force: f32,

    /// The bow or crossbow.
    pub weapon: ItemStack,

    /// The item the projectile was made from.
    pub consumable: ItemStack,

    /// The ID of the projectile, which is not in the world yet.
    pub projectile_id: i32,

    /// The hand that holds the weapon.
    pub hand: Hand,

    /// Whether the projectile is put into the world, `false` if a plugin shot something else.
    pub spawn_projectile: bool,
}

impl EntityShootBowEvent {
    /// Asks plugins whether `shooter` may shoot `projectile` and puts it into the world.
    ///
    /// Returns `None` if the shot was cancelled, `Some(false)` if the projectile could not be spawned.
    pub fn shoot(
        shooter: &Entity,
        weapon: &ItemStack,
        consumable: &ItemStack,
        projectile: Arc<dyn EntityBase>,
        hand: Hand,
        force: f32,
    ) -> Option<bool> {
        let world = shooter.world.load_full();
        let event = world.with_unplaced_entity(&projectile, || {
            world.plugin_event(|| Self {
                entity_id: shooter.entity_id,
                weapon_name: format!("minecraft:{}", weapon.item.registry_key),
                force,
                weapon: weapon.clone(),
                consumable: consumable.clone(),
                projectile_id: projectile.get_entity().entity_id,
                hand,
                spawn_projectile: true,
                cancelled: false,
            })
        });
        match event {
            Some(event) if event.cancelled => None,
            Some(event) if !event.spawn_projectile => Some(true),
            _ => Some(world.spawn_entity(projectile)),
        }
    }
}
