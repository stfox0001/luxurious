use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use pumpkin_util::math::vector2::Vector2;
use uuid::Uuid;

/// Changes kept for a reader that falls behind. Beyond that it has to start over.
const MAX_CHANGES: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntityChange {
    Added(Uuid),
    Removed(Uuid),
    /// The entities saved in a chunk are in the world now. They were also [`Self::Added`].
    Loaded(Vector2<i32>, Vec<Uuid>),
    /// The entities went back into the saved data of the chunk, instead of being removed.
    Unloaded(Vector2<i32>, Vec<Uuid>),
}

/// The entities that came and went, in order, for plugins that keep a copy of the world.
/// Records nothing until the first reader asks.
#[derive(Default)]
pub struct EntityLog {
    is_read: AtomicBool,
    changes: Mutex<Changes>,
}

#[derive(Default)]
struct Changes {
    first: u64,
    entries: VecDeque<EntityChange>,
}

impl EntityLog {
    pub(super) fn record(&self, change: impl FnOnce() -> EntityChange) {
        if !self.is_read.load(Ordering::Acquire) {
            return;
        }
        let change = change();
        let mut changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        if changes.entries.len() == MAX_CHANGES {
            changes.entries.pop_front();
            changes.first += 1;
        }
        changes.entries.push_back(change);
    }

    /// Starts recording. Returns the position from which on to read.
    pub fn start(&self) -> u64 {
        self.is_read.store(true, Ordering::Release);
        let changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        changes.first + changes.entries.len() as u64
    }

    /// Whether reading from `position` needs reads of live entities: some changes are gone
    /// already (the reader starts over with every entity), or one is an [`EntityChange::Added`]
    /// whose NBT is read at read time.
    pub fn needs_entity_reads(&self, position: u64) -> bool {
        let changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(skipped) = position
            .checked_sub(changes.first)
            .and_then(|skipped| usize::try_from(skipped).ok())
        else {
            return true;
        };
        changes
            .entries
            .iter()
            .skip(skipped)
            .any(|change| matches!(change, EntityChange::Added(_)))
    }

    /// The changes from `position` on and the next position, or `None` if some are gone already.
    pub fn read(&self, position: u64) -> Option<(Vec<EntityChange>, u64)> {
        let changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        let skipped = usize::try_from(position.checked_sub(changes.first)?).ok()?;
        let next = changes.first + changes.entries.len() as u64;
        Some((
            changes.entries.iter().skip(skipped).cloned().collect(),
            next,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reader_that_fell_behind_starts_over() {
        let log = EntityLog::default();
        log.record(|| EntityChange::Added(Uuid::nil()));
        let start = log.start();
        assert_eq!(log.read(start), Some((Vec::new(), start)));

        log.record(|| EntityChange::Removed(Uuid::nil()));
        let (changes, next) = log.read(start).unwrap_or_default();
        assert_eq!(changes, [EntityChange::Removed(Uuid::nil())]);
        for _ in 0..MAX_CHANGES {
            log.record(|| EntityChange::Added(Uuid::nil()));
        }
        assert_eq!(log.read(start), None);
        assert_eq!(
            log.read(next).map(|(changes, _)| changes.len()),
            Some(MAX_CHANGES)
        );
    }
}
