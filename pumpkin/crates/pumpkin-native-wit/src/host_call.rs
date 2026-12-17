//! What happens when a host call of a concurrent native plugin fails.
//!
//! Native code cannot be unwound like a Wasm guest, and one refused call says nothing about the
//! rest of the plugin, so the store goes on. The import returns an empty value and the error is
//! kept for the scope the call was made in: one native export, or one callback of the plugin that
//! opened a scope of its own ([`EXTENSION_MODULE`]). Further host calls of the same scope return
//! empty values too, so no code works with the empty value of the failed one.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use crate::{has_host_trap, record_host_trap, take_host_trap};

/// Import module of the host functions that are not part of the WIT world.
///
/// A plugin that asks the import resolver for them must accept that an older or other host does
/// not have them.
///
/// - `host-scope-begin: extern "C" fn()` opens a scope on this thread;
/// - `host-scope-end: extern "C" fn(buf: *mut u8, cap: usize) -> usize` closes it and returns the
///   length of the first error's message (0: no error), of which up to `cap` bytes are in `buf`;
/// - `set-primary-thread: extern "C" fn(u32)` says whether this thread runs the plugin's
///   synchronous code without an export (starting or stopping it), so its world writes get a
///   turn of their own;
/// - `lend-chain: extern "C" fn(u32)` lets such a thread use the turn of the calling export, which
///   waits for it.
pub const EXTENSION_MODULE: &str = "$luxurious";

/// How the host treats failed calls; the host crate knows the regions, this crate does not.
#[derive(Clone, Copy)]
pub struct HostCallHooks {
    /// Gets the error of a call and a closure that makes the call again. Returns the error that
    /// remains.
    pub retry:
        fn(wasmtime::Error, &mut dyn FnMut() -> wasmtime::Result<()>) -> wasmtime::Result<()>,
    pub set_primary_thread: fn(bool),
    pub lend_chain: fn(bool),
}

static HOOKS: OnceLock<HostCallHooks> = OnceLock::new();

/// Installs the hooks. Later calls change nothing.
pub fn install_host_call_hooks(hooks: HostCallHooks) {
    let _ = HOOKS.set(hooks);
}

thread_local! {
    /// Open scopes on this thread: exports and the plugin's own.
    static OPEN_SCOPES: Cell<usize> = const { Cell::new(0) };
    /// The errors of the scopes around the plugin's innermost one.
    static OUTER_ERRORS: RefCell<Vec<Option<wasmtime::Error>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn enter_scope() {
    OPEN_SCOPES.set(OPEN_SCOPES.get() + 1);
}

pub(crate) fn leave_scope() {
    OPEN_SCOPES.set(OPEN_SCOPES.get().saturating_sub(1));
}

/// Makes a host call, again if the host needs the thread to wait for something first.
#[doc(hidden)]
pub fn run_host_call<R>(mut call: impl FnMut() -> wasmtime::Result<R>) -> wasmtime::Result<R> {
    let error = match call() {
        Err(error) => error,
        done => return done,
    };
    let Some(hooks) = HOOKS.get() else {
        return Err(error);
    };
    let mut output = None;
    (hooks.retry)(error, &mut || {
        output = Some(call()?);
        Ok(())
    })?;
    output.ok_or_else(|| wasmtime::Error::msg("the host call was not repeated"))
}

/// Keeps the error of the import `import` for the scope it was called in.
#[doc(hidden)]
pub fn record_host_error(import: &str, error: wasmtime::Error) {
    if OPEN_SCOPES.get() == 0 {
        log_host_error(import, &error);
    } else {
        record_host_trap(error);
    }
}

/// Whether a host call of the current scope has failed.
#[doc(hidden)]
#[must_use]
pub fn host_call_failed_before() -> bool {
    OPEN_SCOPES.get() > 0 && has_host_trap()
}

/// Reports an error that the plugin did not ask for, at the end of the export `export`.
#[doc(hidden)]
pub fn finish_native_export(export: &str) {
    if let Some(error) = take_host_trap() {
        log_host_error(export, &error);
    }
}

fn log_host_error(place: &str, error: &wasmtime::Error) {
    let message = format!("{error:#}");
    if let Some(left_out) = pumpkin_plugin_runtime::admit_log(&format!("{place}: {message}")) {
        tracing::error!(
            left_out,
            "A server call of a native plugin failed in {place}: {message}"
        );
    }
}

extern "C" fn host_scope_begin() {
    let outer = take_host_trap();
    OUTER_ERRORS.with_borrow_mut(|errors| errors.push(outer));
    enter_scope();
}

/// # Safety
///
/// `buf` must be valid for writes of `cap` bytes.
unsafe extern "C" fn host_scope_end(buf: *mut u8, cap: usize) -> usize {
    let error = take_host_trap();
    leave_scope();
    if let Some(outer) = OUTER_ERRORS.with_borrow_mut(Vec::pop).flatten() {
        record_host_trap(outer);
    }
    let Some(error) = error else {
        return 0;
    };
    let message = format!("{error:#}");
    if !buf.is_null() {
        // SAFETY: the caller owns `cap` writable bytes at `buf`.
        unsafe {
            std::ptr::copy_nonoverlapping(message.as_ptr(), buf, message.len().min(cap));
        }
    }
    message.len().max(1)
}

extern "C" fn set_primary_thread(primary: u32) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.set_primary_thread)(primary != 0);
    }
}

extern "C" fn lend_chain(lend: u32) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.lend_chain)(lend != 0);
    }
}

/// The address of a host function of [`EXTENSION_MODULE`], null if there is none of this name.
#[doc(hidden)]
#[must_use]
pub fn resolve_extension(module: &[u8], name: &[u8]) -> *mut () {
    if module != EXTENSION_MODULE.as_bytes() {
        return std::ptr::null_mut();
    }
    match name {
        b"host-scope-begin" => host_scope_begin as *mut (),
        b"host-scope-end" => host_scope_end as *mut (),
        b"set-primary-thread" => set_primary_thread as *mut (),
        b"lend-chain" => lend_chain as *mut (),
        _ => std::ptr::null_mut(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        host_call_failed_before, host_scope_begin, host_scope_end, record_host_error,
        resolve_extension, run_host_call,
    };
    use crate::{begin_native_export, has_host_trap};

    fn end() -> Option<String> {
        let mut buf = vec![0u8; 256];
        // SAFETY: the buffer is as long as said.
        let len = unsafe { host_scope_end(buf.as_mut_ptr(), buf.len()) };
        (len > 0).then(|| String::from_utf8_lossy(&buf[..len.min(256)]).into_owned())
    }

    #[test]
    fn a_failed_call_ends_with_its_own_scope() {
        let export = begin_native_export();
        host_scope_begin();
        record_host_error("test#write", wasmtime::Error::msg("refused"));
        assert!(host_call_failed_before());
        // A callback inside the callback starts clean and leaves the outer error alone.
        host_scope_begin();
        assert!(!host_call_failed_before());
        record_host_error("test#write", wasmtime::Error::msg("inner"));
        assert_eq!(end().as_deref(), Some("inner"));
        assert!(host_call_failed_before());
        record_host_error("test#write", wasmtime::Error::msg("later"));
        assert_eq!(end().as_deref(), Some("refused"));
        assert!(!host_call_failed_before());
        host_scope_begin();
        assert_eq!(end(), None);
        drop(export);
    }

    /// An error on a thread of the plugin's own must not silence the thread for ever.
    #[test]
    fn a_thread_without_a_scope_keeps_no_error() {
        record_host_error("test#write", wasmtime::Error::msg("refused"));
        assert!(!has_host_trap());
        assert!(!host_call_failed_before());
    }

    #[test]
    fn a_call_without_hooks_is_made_once() {
        let mut calls = 0;
        let result = run_host_call::<()>(|| {
            calls += 1;
            Err(wasmtime::Error::msg("refused"))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn only_known_extensions_resolve() {
        assert!(!resolve_extension(b"$luxurious", b"host-scope-end").is_null());
        assert!(resolve_extension(b"$luxurious", b"other").is_null());
        assert!(resolve_extension(b"$root", b"host-scope-end").is_null());
    }
}
