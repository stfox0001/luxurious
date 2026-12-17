use pumpkin_macros::{Event, cancellable};
use pumpkin_util::text::TextComponent;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// An event that occurs when a player names an entity using a name tag.
///
/// Paper `NameTagItem.interactLivingEntity`: cancelling it is `PASS` (the tag is kept). Afterwards
/// Paper names `getEntity()` (a listener may choose another living entity) with `getName()` (`None`
/// clears the name) and makes it persistent when `isPersistent()` and it is a mob.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerNameEntityEvent {
    /// The player naming the entity.
    pub player: Arc<Player>,

    /// The ID of the named entity.
    pub entity_id: i32,

    /// The custom name applied, `None` to clear it.
    pub name: Option<TextComponent>,

    /// Whether a named mob is made persistent (Paper: always `true` at first).
    pub persistent: bool,
}

impl PlayerNameEntityEvent {
    #[must_use]
    pub const fn new(player: Arc<Player>, entity_id: i32, name: TextComponent) -> Self {
        Self {
            player,
            entity_id,
            name: Some(name),
            persistent: true,
            cancelled: false,
        }
    }
}

impl PlayerEvent for PlayerNameEntityEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
