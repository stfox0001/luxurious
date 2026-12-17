use pumpkin_macros::{Event, cancellable};

/// An event that occurs when a spellcasting entity casts a spell.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntitySpellCastEvent {
    /// The ID of the spellcaster entity.
    pub entity_id: i32,

    /// The spell name being cast.
    pub spell: String,
}

impl EntitySpellCastEvent {
    #[must_use]
    pub const fn new(entity_id: i32, spell: String) -> Self {
        Self {
            entity_id,
            spell,
            cancelled: false,
        }
    }
}
