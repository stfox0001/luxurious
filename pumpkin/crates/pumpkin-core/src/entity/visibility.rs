//! Which entities plugins hid from which players (Bukkit `hideEntity`, `hidePlayer` and
//! `setVisibleByDefault`). The entity tracker and the tab list ask [`EntityVisibility::can_see`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError, RwLock};

use uuid::Uuid;

/// Whether anything was ever hidden. Until then no lock is taken.
static USED: AtomicBool = AtomicBool::new(false);

/// Entities that players do not see unless a plugin shows them.
static HIDDEN_BY_DEFAULT: LazyLock<RwLock<HashSet<Uuid>>> = LazyLock::new(RwLock::default);

/// Whether any plugin hid anything since the server started.
#[must_use]
pub fn in_use() -> bool {
    USED.load(Ordering::Acquire)
}

fn visible_by_default(entity: &Uuid) -> bool {
    !HIDDEN_BY_DEFAULT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(entity)
}

/// Sets whether players see the entity when no plugin said so for the player.
pub fn set_visible_by_default(entity: Uuid, visible: bool) {
    if visible && !in_use() {
        return;
    }
    USED.store(true, Ordering::Release);
    let mut hidden = HIDDEN_BY_DEFAULT
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if visible {
        hidden.remove(&entity);
    } else {
        hidden.insert(entity);
    }
}

/// What plugins decided for one player.
#[derive(Default)]
pub struct EntityVisibility {
    explicit: Mutex<HashMap<Uuid, bool>>,
}

impl EntityVisibility {
    /// Shows or hides the entity. Returns whether that changes what the player can see.
    pub fn set(&self, entity: Uuid, visible: bool) -> bool {
        // Kept also while nothing is hidden: the choice wins over a later default.
        USED.store(true, Ordering::Release);
        let before = self
            .explicit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(entity, visible);
        before.unwrap_or_else(|| visible_by_default(&entity)) != visible
    }

    #[must_use]
    pub fn can_see(&self, entity: &Uuid) -> bool {
        if !in_use() {
            return true;
        }
        let explicit = self
            .explicit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(entity)
            .copied();
        explicit.unwrap_or_else(|| visible_by_default(entity))
    }

    /// Forgets an entity that is gone for good.
    pub fn forget(&self, entity: &Uuid) {
        self.explicit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(entity);
    }
}

/// Forgets the default of an entity that is gone for good.
pub fn forget_default(entity: &Uuid) {
    HIDDEN_BY_DEFAULT
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(entity);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_players_own_choice_wins_over_the_default() {
        let player = EntityVisibility::default();
        let entity = Uuid::new_v4();
        assert!(player.can_see(&entity));

        assert!(player.set(entity, false));
        assert!(!player.set(entity, false));
        assert!(!player.can_see(&entity));
        assert!(player.set(entity, true));
        assert!(player.can_see(&entity));

        set_visible_by_default(entity, false);
        assert!(player.can_see(&entity));
        let other = EntityVisibility::default();
        assert!(!other.can_see(&entity));
        assert!(other.set(entity, true));
        assert!(other.can_see(&entity));

        let shown_first = Uuid::new_v4();
        assert!(!player.set(shown_first, true));
        set_visible_by_default(shown_first, false);
        assert!(player.can_see(&shown_first));
        assert!(!other.can_see(&shown_first));
        forget_default(&shown_first);

        player.forget(&entity);
        assert!(!player.can_see(&entity));
        forget_default(&entity);
        assert!(player.can_see(&entity));
    }
}
