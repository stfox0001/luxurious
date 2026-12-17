//! Sequential ordering for work recorded while entities tick in parallel.

use std::cell::Cell;

/// Orders one entity can take per tick, small enough for the counter to last years.
pub const ORDERS_PER_ENTITY: u64 = 1 << 20;

thread_local! {
    static NEXT_ORDER: Cell<Option<u64>> = const { Cell::new(None) };
    static NEXT_SECTION_ORDER: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Makes scheduled ticks and spawns on this thread take orders from `first`; `None` resets.
pub fn set_entity_order(first: Option<u64>) {
    NEXT_ORDER.set(first);
}

/// Next order of the entity ticking on this thread, if any.
#[must_use]
pub fn next_entity_order() -> Option<u64> {
    NEXT_ORDER.with(|next| {
        let order = next.get()?;
        next.set(Some(order + 1));
        Some(order)
    })
}

/// Runs `run` with entity section entries on this thread taking orders from `first`.
///
/// This is a player's turn of a phase whose players run in parallel (vanilla handles one
/// connection after another). Only section entries use these orders: scheduled ticks and spawn
/// ordering keep [`next_entity_order`]. The previous value comes back afterwards, also when a
/// nested parallel job ran on this thread.
pub fn with_section_order<R>(first: u64, run: impl FnOnce() -> R) -> R {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) {
            NEXT_SECTION_ORDER.set(self.0);
        }
    }
    let _restore = Restore(NEXT_SECTION_ORDER.replace(Some(first)));
    run()
}

/// Next order for an entity entering a section on this thread: the ticking entity's order, else
/// the order of the player whose turn runs here ([`with_section_order`]), if any.
#[must_use]
pub fn next_section_order() -> Option<u64> {
    next_entity_order().or_else(|| {
        NEXT_SECTION_ORDER.with(|next| {
            let order = next.get()?;
            next.set(Some(order + 1));
            Some(order)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_follow_the_ticking_entity() {
        assert_eq!(next_entity_order(), None);
        set_entity_order(Some(2 * ORDERS_PER_ENTITY));
        assert_eq!(next_entity_order(), Some(2 * ORDERS_PER_ENTITY));
        assert_eq!(next_entity_order(), Some(2 * ORDERS_PER_ENTITY + 1));
        set_entity_order(None);
        assert_eq!(next_entity_order(), None);
    }

    #[test]
    fn section_orders_follow_the_player_turn_and_restore() {
        assert_eq!(next_section_order(), None);
        with_section_order(5 * ORDERS_PER_ENTITY, || {
            assert_eq!(next_section_order(), Some(5 * ORDERS_PER_ENTITY));
            // A nested turn (a stolen parallel job) does not lose the outer one.
            with_section_order(9, || assert_eq!(next_section_order(), Some(9)));
            assert_eq!(next_section_order(), Some(5 * ORDERS_PER_ENTITY + 1));
            // Not used for scheduled ticks and spawns.
            assert_eq!(next_entity_order(), None);
            // A ticking entity's order comes first.
            set_entity_order(Some(3));
            assert_eq!(next_section_order(), Some(3));
            set_entity_order(None);
        });
        assert_eq!(next_section_order(), None);
    }
}
