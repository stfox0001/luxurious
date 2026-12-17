//! Packets that wait until a lock is released.
//!
//! A packet fires an event for plugins. The plugin that gets it, or the one that is running
//! at the moment, may need a lock the sender holds. What is sent while it is locked (screens,
//! scoreboards, the chunk sender, ..) therefore uses [`PacketMutex`], or a [`PacketHold`].

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::{
    LockResult, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError, TryLockResult,
};

type Waiting = Box<dyn FnOnce()>;

thread_local! {
    /// How many holds this thread has, and what it sends once the last one ends.
    static HELD: RefCell<(usize, Vec<Waiting>)> = const { RefCell::new((0, Vec::new())) };
}

thread_local! {
    /// How many leaf locks this thread holds (debug builds).
    static LEAF_LOCKS: Cell<usize> = const { Cell::new(0) };
}

/// How many leaf locks ([`LeafMutex`], [`PacketMutex`], [`PacketRwLock`]) this thread holds.
/// Always 0 in release builds, which do not count.
#[must_use]
pub fn leaf_locks_held() -> usize {
    if cfg!(debug_assertions) {
        LEAF_LOCKS.get()
    } else {
        0
    }
}

/// Debug builds: panics if this thread holds a leaf lock. Call it before a parallel loop:
/// while the thread waits for the loop, it runs other jobs, which may fire events.
#[track_caller]
pub fn debug_assert_no_leaf_locks() {
    debug_assert_eq!(
        leaf_locks_held(),
        0,
        "a parallel loop started while this thread holds a leaf lock"
    );
}

/// Counts one held leaf lock while it lives (debug builds only).
struct LeafToken(PhantomData<*const ()>);

impl LeafToken {
    fn new() -> Self {
        if cfg!(debug_assertions) {
            LEAF_LOCKS.set(LEAF_LOCKS.get() + 1);
        }
        Self(PhantomData)
    }
}

impl Drop for LeafToken {
    fn drop(&mut self) {
        if cfg!(debug_assertions) {
            LEAF_LOCKS.set(LEAF_LOCKS.get() - 1);
        }
    }
}

/// A mutex that must not be held while plugin code runs.
///
/// Debug builds count its guards, so that event dispatch can check that none is held. Like
/// [`PacketMutex`], packets its owner sends wait until it is released, since a sent packet
/// fires an event.
#[derive(Default)]
pub struct LeafMutex<T: ?Sized>(Mutex<T>);

/// A guard of a [`LeafMutex`].
pub struct LeafGuard<'a, T: ?Sized> {
    // Dropped in this order: the packets go out after the lock is released and no longer
    // counted.
    guard: MutexGuard<'a, T>,
    _leaf: LeafToken,
    _hold: PacketHold,
}

fn leaf<T: ?Sized>(guard: MutexGuard<'_, T>) -> LeafGuard<'_, T> {
    LeafGuard {
        guard,
        _leaf: LeafToken::new(),
        _hold: PacketHold::new(),
    }
}

impl<T> LeafMutex<T> {
    pub const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }
}

impl<T: ?Sized> LeafMutex<T> {
    pub fn lock(&self) -> LockResult<LeafGuard<'_, T>> {
        match self.0.lock() {
            Ok(guard) => Ok(leaf(guard)),
            Err(error) => Err(PoisonError::new(leaf(error.into_inner()))),
        }
    }

    pub fn try_lock(&self) -> TryLockResult<LeafGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(guard) => Ok(leaf(guard)),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(error)) => Err(TryLockError::Poisoned(PoisonError::new(
                leaf(error.into_inner()),
            ))),
        }
    }
}

impl<T: ?Sized> Deref for LeafGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T: ?Sized> DerefMut for LeafGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

/// Packets this thread sends wait until this is dropped. Create it before taking the lock.
#[must_use]
pub struct PacketHold(PhantomData<*const ()>);

impl PacketHold {
    pub fn new() -> Self {
        HELD.with_borrow_mut(|held| held.0 += 1);
        Self(PhantomData)
    }
}

impl Default for PacketHold {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PacketHold {
    fn drop(&mut self) {
        let waiting = HELD.with_borrow_mut(|held| {
            held.0 -= 1;
            if held.0 == 0 {
                std::mem::take(&mut held.1)
            } else {
                Vec::new()
            }
        });
        for send in waiting {
            send();
        }
    }
}

/// Whether packets of this thread have to wait.
#[must_use]
pub fn packets_held() -> bool {
    HELD.with_borrow(|held| held.0 > 0)
}

/// Whether packets of this thread are waiting, so that later ones must not overtake them.
#[must_use]
pub fn packets_waiting() -> bool {
    HELD.with_borrow(|held| !held.1.is_empty())
}

/// Runs `send` when the last hold of this thread ends. Only call it while there is one.
pub fn send_after_hold(send: impl FnOnce() + 'static) {
    debug_assert!(packets_held());
    HELD.with_borrow_mut(|held| held.1.push(Box::new(send)));
}

/// A mutex whose owner's packets wait until it is released.
pub struct PacketMutex<T: ?Sized>(Mutex<T>);

/// A guard of a lock; the packets of its thread wait until it is dropped.
pub struct Held<G> {
    // Dropped in this order: the packets go out after the lock is released and no longer
    // counted.
    guard: G,
    _leaf: LeafToken,
    _hold: PacketHold,
}

pub type PacketGuard<'a, T> = Held<MutexGuard<'a, T>>;

fn held<G>(guard: G) -> Held<G> {
    Held {
        guard,
        _leaf: LeafToken::new(),
        _hold: PacketHold::new(),
    }
}

fn held_result<G>(result: LockResult<G>) -> LockResult<Held<G>> {
    match result {
        Ok(guard) => Ok(held(guard)),
        Err(error) => Err(PoisonError::new(held(error.into_inner()))),
    }
}

/// A read-write lock whose owner's packets wait until it is released.
#[derive(Default)]
pub struct PacketRwLock<T: ?Sized>(RwLock<T>);

impl<T> PacketRwLock<T> {
    pub const fn new(value: T) -> Self {
        Self(RwLock::new(value))
    }
}

impl<T: ?Sized> PacketRwLock<T> {
    pub fn read(&self) -> LockResult<Held<RwLockReadGuard<'_, T>>> {
        held_result(self.0.read())
    }

    pub fn write(&self) -> LockResult<Held<RwLockWriteGuard<'_, T>>> {
        held_result(self.0.write())
    }
}

impl<T> PacketMutex<T> {
    pub const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }
}

impl<T: Default> Default for PacketMutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized> PacketMutex<T> {
    pub fn lock(&self) -> LockResult<PacketGuard<'_, T>> {
        held_result(self.0.lock())
    }

    pub fn lock_ignore_poison(&self) -> PacketGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn try_lock(&self) -> TryLockResult<PacketGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(guard) => Ok(held(guard)),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(error)) => Err(TryLockError::Poisoned(PoisonError::new(
                held(error.into_inner()),
            ))),
        }
    }
}

impl<G: Deref> Deref for Held<G> {
    type Target = G::Target;

    fn deref(&self) -> &G::Target {
        &self.guard
    }
}

impl<G: DerefMut> DerefMut for Held<G> {
    fn deref_mut(&mut self) -> &mut G::Target {
        &mut self.guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn packets_wait_for_the_last_lock_and_keep_their_order() {
        let screen = Arc::new(PacketMutex::new(0));
        let other = PacketMutex::new(0);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let send = |n: i32| {
            let (screen, sent) = (screen.clone(), sent.clone());
            send_after_hold(move || {
                // A plugin may use the screen now.
                *screen.try_lock().unwrap() += 1;
                sent.lock().unwrap().push(n);
            });
        };

        assert!(!packets_held());
        let first = screen.lock().unwrap();
        send(1);
        let second = other.lock().unwrap();
        send(2);
        drop(second);
        assert!(packets_waiting());
        assert!(sent.lock().unwrap().is_empty());
        send(3);
        drop(first);

        assert_eq!(*sent.lock().unwrap(), [1, 2, 3]);
        assert_eq!(*screen.lock().unwrap(), 3);
        assert!(!packets_held() && !packets_waiting());
    }

    #[test]
    fn read_and_write_guards_hold_packets() {
        let lock = PacketRwLock::new(0);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let send = |value: i32| {
            let sent = sent.clone();
            send_after_hold(move || sent.lock().unwrap().push(value));
        };
        let reader = lock.read().unwrap();
        send(*reader);
        assert!(sent.lock().unwrap().is_empty());
        drop(reader);
        let mut writer = lock.write().unwrap();
        *writer = 1;
        send(*writer);
        assert_eq!(*sent.lock().unwrap(), [0]);
        drop(writer);
        assert_eq!(*sent.lock().unwrap(), [0, 1]);
    }

    #[test]
    fn leaf_guards_hold_packets() {
        let leaf = Arc::new(LeafMutex::new(0));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let guard = leaf.lock().unwrap();
        let (listener_leaf, listener_sent) = (leaf.clone(), sent.clone());
        send_after_hold(move || {
            // The listener of the packet may use the lock.
            *listener_leaf.try_lock().unwrap() += 1;
            listener_sent.lock().unwrap().push(leaf_locks_held());
        });
        assert!(sent.lock().unwrap().is_empty());
        drop(guard);
        assert_eq!(*sent.lock().unwrap(), [0]);
        assert_eq!(*leaf.lock().unwrap(), 1);
    }

    #[test]
    fn leaf_locks_are_counted_in_debug_builds() {
        let leaf = LeafMutex::new(0);
        let packet = PacketMutex::new(0);
        assert_eq!(leaf_locks_held(), 0);
        let a = leaf.lock().unwrap();
        let b = packet.lock().unwrap();
        assert_eq!(
            leaf_locks_held(),
            if cfg!(debug_assertions) { 2 } else { 0 }
        );
        assert!(leaf.try_lock().is_err());
        drop((b, a));
        assert_eq!(leaf_locks_held(), 0);
        // The count is per thread.
        let _held = leaf.lock().unwrap();
        std::thread::scope(|s| {
            s.spawn(|| assert_eq!(leaf_locks_held(), 0));
        });
    }

    #[test]
    fn a_lock_taken_by_a_listener_does_not_send_the_rest_early() {
        let screen = Arc::new(PacketMutex::new(()));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let guard = screen.lock().unwrap();
        let (screen2, sent1) = (screen.clone(), sent.clone());
        send_after_hold(move || {
            drop(screen2.lock().unwrap());
            sent1.lock().unwrap().push(1);
        });
        let sent2 = sent.clone();
        send_after_hold(move || sent2.lock().unwrap().push(2));
        drop(guard);
        assert_eq!(*sent.lock().unwrap(), [1, 2]);
    }
}
