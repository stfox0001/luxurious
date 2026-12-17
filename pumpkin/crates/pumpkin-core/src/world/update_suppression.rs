//! Vanilla update suppression: what an exception thrown inside a block update does.
//!
//! Vanilla 26.3 wraps any `Throwable` of a neighbour or shape update in a `ReportedException`
//! (`NeighborUpdater.executeUpdate` / `executeShapeUpdate`), and
//! `CollectingNeighborUpdater.runUpdates` drops the rest of the chain in its `finally`: the
//! stack and the staged layer are cleared and the count is 0 again, so the next chain starts
//! from 0. What already ran stays. The exception then unwinds the code that wrote the block:
//! - A player's packet (`PacketProcessor.ListenerAndPacket.handle`): caught. The game listener
//!   logs `Failed to handle packet {}, suppressing error` (`ServerPacketListener.onPacketError`)
//!   and the player stays connected. The world keeps the half-done state: the write that
//!   started the chain is in the chunk, the rest of what the packet would have done (drops,
//!   the item use, later writes) did not happen. Only an `OutOfMemoryError` cause crashes the
//!   server (Rust aborts on an allocation failure anyway).
//! - The world tick (`MinecraftServer.tickChildren`): `Exception ticking world`, the server
//!   crashes. In Pumpkin the server's panic hook (`pumpkin` `main.rs`) writes a crash report and
//!   stops the server for any other panic, which is the same.
//!
//! Here a panic plays the exception: the chain guard of `neighbor_updater` is the `finally`,
//! and [`handle_packet_suppressing`] is the packet catch. The server's panic hook asks
//! [`on_panic`] first, so a suppressed panic is no crash; the hook stays silent for it and the
//! catch logs the one vanilla error line. Never suppressed (a bug report, not a suppressor): a
//! panic of a broken region protocol rule (debug ownership checks), and any panic raised in the
//! region machinery itself (`server/regions/`, `world/region_*`), whose state a caught panic
//! could leave half done.
//! A Rust stack overflow aborts the process and cannot be caught; Pumpkin's chains do not
//! recurse, as vanilla's do not since 1.19.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::panic::{AssertUnwindSafe, PanicHookInfo, catch_unwind, resume_unwind};

use crate::server::regions::gate::PROTOCOL_VIOLATION_PANIC;

thread_local! {
    /// How many packet handlers that suppress panics run on this thread.
    static SUPPRESSING: Cell<u32> = const { Cell::new(0) };
    /// What the panic hook saw of the last panic inside a suppressing handler on this thread.
    static LAST_PANIC: RefCell<Option<PanicNote>> = const { RefCell::new(None) };
}

/// The panic hook's view of a panic inside a suppressing handler.
struct PanicNote {
    /// `file:line:column` of the panic.
    location: Option<String>,
    /// Whether the panic may be suppressed (not raised by the region machinery).
    suppressible: bool,
}

struct Suppressing;

impl Suppressing {
    fn enter() -> Self {
        SUPPRESSING.set(SUPPRESSING.get() + 1);
        LAST_PANIC.set(None);
        Self
    }
}

impl Drop for Suppressing {
    fn drop(&mut self) {
        let _ = SUPPRESSING.try_with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// What the server's panic hook does with a panic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PanicAction {
    /// A packet handler on this thread suppresses it (vanilla update suppression): no crash
    /// report, no stop, no log here (the handler logs it once).
    Suppress,
    /// Anything else: crash report and stop, as before.
    Crash,
}

/// For the server's panic hook, before anything else: whether the panic described by `info`
/// is suppressed by a [`handle_packet_suppressing`] running on this thread.
#[must_use]
pub fn on_panic(info: &PanicHookInfo<'_>) -> PanicAction {
    if SUPPRESSING.try_with(Cell::get).unwrap_or(0) == 0 {
        return PanicAction::Crash;
    }
    let location = info.location();
    let suppressible = !location.is_some_and(|location| in_region_machinery(location.file()));
    let _ = LAST_PANIC.try_with(|last| {
        last.replace(Some(PanicNote {
            location: location.map(ToString::to_string),
            suppressible,
        }))
    });
    if suppressible && suppresses_panic(info.payload()) {
        PanicAction::Suppress
    } else {
        PanicAction::Crash
    }
}

/// Whether a panic raised in `file` comes from the region machinery (its bookkeeping must not
/// be left half done by a caught panic).
fn in_region_machinery(file: &str) -> bool {
    let file = file.replace('\\', "/");
    file.contains("/server/regions/") || file.contains("/world/region_")
}

/// Whether a panic with `payload` happens inside [`handle_packet_suppressing`] on this thread
/// and is of a kind it suppresses (not a broken region protocol rule).
#[must_use]
pub fn suppresses_panic(payload: &(dyn Any + Send)) -> bool {
    SUPPRESSING.try_with(Cell::get).unwrap_or(0) > 0
        && !panic_message(payload).starts_with(PROTOCOL_VIOLATION_PANIC)
}

/// Vanilla `PacketProcessor.ListenerAndPacket.handle` for a game packet: runs `handle`, and a
/// panic in it is logged and suppressed (`None`) instead of ending the tick.
pub(crate) fn handle_packet_suppressing<R>(
    packet: impl Display,
    handle: impl FnOnce() -> R,
) -> Option<R> {
    let suppressing = Suppressing::enter();
    let outcome = catch_unwind(AssertUnwindSafe(handle));
    drop(suppressing);
    let note = LAST_PANIC.take();
    match outcome {
        Ok(result) => Some(result),
        Err(payload) => {
            let message = panic_message(&*payload);
            if message.starts_with(PROTOCOL_VIOLATION_PANIC)
                || note.as_ref().is_some_and(|note| !note.suppressible)
            {
                resume_unwind(payload);
            }
            let at = note
                .and_then(|note| note.location)
                .map(|location| format!(" (at {location})"))
                .unwrap_or_default();
            tracing::error!("Failed to handle packet {packet}, suppressing error: {message}{at}");
            #[cfg(test)]
            tests::note_suppressed(&format!("{packet}"));
            None
        }
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("panic")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use super::{PanicAction, PanicHookInfo, on_panic};

    thread_local! {
        static SUPPRESSED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn note_suppressed(packet: &str) {
        SUPPRESSED.with_borrow_mut(|suppressed| suppressed.push(packet.to_owned()));
    }

    /// The packets whose panic this thread suppressed since the last call.
    pub fn take_suppressed() -> Vec<String> {
        SUPPRESSED.take()
    }

    /// Serialises the tests that install a process-wide panic hook.
    static HOOK: Mutex<()> = Mutex::new(());

    /// Runs `f` with a panic hook that does what the server's does: asks [`on_panic`] and
    /// counts the crashes (crash report + stop) it would cause on this test's threads. Other
    /// threads' panics go to the previous hook.
    fn with_server_hook<R>(f: impl FnOnce() -> R) -> (R, u32) {
        let _serial = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let crashes = Arc::new(AtomicU32::new(0));
        let me = std::thread::current().id();
        let previous = Arc::new(std::panic::take_hook());
        let hook_crashes = crashes.clone();
        let hook_previous = previous.clone();
        std::panic::set_hook(Box::new(move |info: &PanicHookInfo<'_>| {
            if std::thread::current().id() != me {
                (hook_previous.as_ref())(info);
                return;
            }
            if on_panic(info) == PanicAction::Crash {
                hook_crashes.fetch_add(1, Ordering::SeqCst);
            }
        }));
        let out = f();
        // The previous hook goes back.
        drop(std::panic::take_hook());
        std::panic::set_hook(Box::new(move |info: &PanicHookInfo<'_>| {
            (previous.as_ref())(info);
        }));
        (out, crashes.load(Ordering::SeqCst))
    }

    #[test]
    #[expect(clippy::panic, reason = "a suppressor")]
    fn a_panic_is_suppressed_and_logged() {
        let ran = super::handle_packet_suppressing("use_item_on", || -> u8 {
            // What the server's panic hook asks before it would stop the server.
            assert!(super::suppresses_panic(&"suppressor"));
            panic!("suppressor");
        });
        assert_eq!(ran, None);
        assert_eq!(take_suppressed(), vec!["use_item_on".to_owned()]);
        assert!(!super::suppresses_panic(&"outside"), "no handler runs");
        assert_eq!(super::handle_packet_suppressing("swing", || 7), Some(7));
        assert!(take_suppressed().is_empty());
    }

    #[test]
    #[expect(clippy::panic, reason = "a broken protocol rule")]
    fn a_protocol_violation_is_not_suppressed() {
        let unwound = std::panic::catch_unwind(|| {
            super::handle_packet_suppressing("use_item_on", || {
                panic!(
                    "{}assert_owned broken: test",
                    super::PROTOCOL_VIOLATION_PANIC
                );
            })
        });
        assert!(unwound.is_err());
        assert!(take_suppressed().is_empty());
    }

    /// Through a real panic hook like the server's: a packet handler's panic is suppressed
    /// without a crash (no report, no stop), a panic outside a handler crashes, and a panic of
    /// the region machinery inside a handler crashes and is not caught.
    #[test]
    #[expect(clippy::panic, reason = "suppressors")]
    fn the_panic_hook_suppresses_only_packet_handler_panics() {
        let (ran, crashes) = with_server_hook(|| {
            super::handle_packet_suppressing("use_item_on", || -> u8 { panic!("suppressor") })
        });
        assert_eq!(ran, None);
        assert_eq!(crashes, 0, "a suppressed panic neither reports nor stops");
        assert_eq!(take_suppressed(), vec!["use_item_on".to_owned()]);

        let (outside, crashes) =
            with_server_hook(|| std::panic::catch_unwind(|| panic!("tick panic")).is_err());
        assert!(outside);
        assert_eq!(crashes, 1, "a panic outside a packet handler crashes");

        let (unwound, crashes) = with_server_hook(|| {
            std::panic::catch_unwind(|| {
                super::handle_packet_suppressing("use_item_on", || {
                    crate::server::regions::gate::tests_support::panic_in_regions();
                })
            })
            .is_err()
        });
        assert!(unwound, "a region-machinery panic is not caught");
        assert_eq!(crashes, 1, "and it crashes the server");
        assert!(take_suppressed().is_empty());
    }

    #[test]
    fn region_machinery_files_are_recognised() {
        assert!(super::in_region_machinery(
            "crates/pumpkin-core/src/server/regions/borrow.rs"
        ));
        assert!(super::in_region_machinery(
            "crates\\pumpkin-core\\src\\world\\region_access.rs"
        ));
        assert!(!super::in_region_machinery(
            "crates/pumpkin-core/src/block/blocks/redstone/redstone_wire.rs"
        ));
        assert!(!super::in_region_machinery(
            "crates/pumpkin-core/src/world/neighbor_updater.rs"
        ));
    }
}
