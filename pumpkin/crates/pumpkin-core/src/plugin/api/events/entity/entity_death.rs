use crate::entity::player::Player;
use pumpkin_data::damage::DamageType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::text::TextComponent;
use std::sync::Arc;

/// An event that occurs when an entity other than a player dies.
///
/// If it is cancelled, the entity lives on with [`Self::revive_health`].
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityDeathEvent {
    /// The ID of the entity that died.
    pub entity_id: i32,

    /// The type of the killing damage.
    pub damage_type: DamageType,

    /// The ID of the entity that dealt the killing damage itself, e.g. an arrow.
    pub damager_id: Option<i32>,

    /// The ID of the entity responsible for the killing damage, e.g. the shooter of the arrow.
    pub causing_entity_id: Option<i32>,

    /// The ID of the player who gets the credit for the kill.
    pub killer_id: Option<i32>,

    /// The items dropped by the entity.
    pub drops: Vec<ItemStack>,

    /// The amount of experience dropped by the entity.
    pub dropped_exp: i32,

    /// Whether the death sound is played.
    pub play_death_sound: bool,

    /// The health of the entity if the event is cancelled.
    pub revive_health: f32,
}

/// An event that occurs when a player dies.
///
/// If it is cancelled, the player lives on with [`Self::revive_health`].
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerDeathEvent {
    /// The player that died.
    pub player: Arc<Player>,

    /// The death message to be broadcasted, nothing is broadcasted if it is empty.
    pub death_message: TextComponent,

    /// The message on the death screen, if it is not the death message.
    pub death_screen_message: Option<TextComponent>,

    /// Whether the death message is shown at all.
    pub show_death_messages: bool,

    /// The type of the killing damage.
    pub damage_type: DamageType,

    /// The ID of the entity that dealt the killing damage itself, e.g. an arrow.
    pub damager_id: Option<i32>,

    /// The ID of the entity responsible for the killing damage, e.g. the shooter of the arrow.
    pub causing_entity_id: Option<i32>,

    /// The ID of the player who gets the credit for the kill.
    pub killer_id: Option<i32>,

    /// The items dropped by the player, also if the inventory is kept.
    pub drops: Vec<ItemStack>,

    /// The items that stay in an inventory that is not kept.
    pub items_to_keep: Vec<ItemStack>,

    /// The amount of experience dropped by the player.
    pub dropped_exp: i32,

    /// Whether the player keeps their inventory upon death.
    pub keep_inventory: bool,

    /// Whether the player keeps their experience upon death.
    pub keep_level: bool,

    /// The level the player respawns with, if it is not kept.
    pub new_level: i32,

    /// The experience points the player gets on top of [`Self::new_level`].
    pub new_exp: i32,

    /// Whether the death sound is played.
    pub play_death_sound: bool,

    /// The health of the player if the event is cancelled.
    pub revive_health: f32,
}
