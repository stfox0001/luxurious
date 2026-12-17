//! Paper's `captureDrops`: the items a player's block break leaves are held back until it is over.

use std::{cell::RefCell, marker::PhantomData, sync::Arc};

use crate::entity::EntityBase;

thread_local! {
    /// One list for each break that runs on this thread, the innermost last.
    static CAPTURES: RefCell<Vec<Vec<Arc<dyn EntityBase>>>> = const { RefCell::new(Vec::new()) };
}

/// Holds back the item entities that this thread spawns while it lives.
#[must_use]
pub struct DropCapture(PhantomData<*const ()>);

impl DropCapture {
    pub fn start() -> Self {
        CAPTURES.with_borrow_mut(|captures| captures.push(Vec::new()));
        Self(PhantomData)
    }

    pub fn finish(self) -> Vec<Arc<dyn EntityBase>> {
        let items = CAPTURES.with_borrow_mut(|captures| {
            captures.last_mut().map(std::mem::take).unwrap_or_default()
        });
        drop(self);
        items
    }
}

impl Drop for DropCapture {
    fn drop(&mut self) {
        CAPTURES.with_borrow_mut(Vec::pop);
    }
}

/// Whether `item` was held back.
pub fn capture(item: &Arc<dyn EntityBase>) -> bool {
    CAPTURES.with_borrow_mut(|captures| {
        captures
            .last_mut()
            .map(|items| items.push(item.clone()))
            .is_some()
    })
}
