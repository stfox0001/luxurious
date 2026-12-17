//! Host functions beyond the WIT world: what happened to the host calls of one callback, and
//! whose turn the JVM worker writes in.
//!
//! They come from the import resolver under the module `$luxurious`. A host without them keeps
//! working as before (every function here then does nothing).

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::OnceLock;

type Resolver = unsafe extern "C" fn(*mut (), *const u8, usize, *const u8, usize) -> *mut ();

struct HostFunctions {
    scope_begin: extern "C" fn(),
    scope_end: unsafe extern "C" fn(*mut u8, usize) -> usize,
    set_primary_thread: extern "C" fn(u32),
    lend_chain: extern "C" fn(u32),
}

static HOST: OnceLock<Option<HostFunctions>> = OnceLock::new();

fn host() -> Option<&'static HostFunctions> {
    HOST.get()?.as_ref()
}

/// Looks the functions up.
///
/// # Safety
///
/// `resolver` and `ctx` must be what the host gave to `set_import_resolver`.
pub unsafe fn install(resolver: Resolver, ctx: *mut ()) {
    const MODULE: &str = "$luxurious";
    let find = |name: &str| {
        // SAFETY: both strings live for the call; the caller vouches for the resolver.
        let address = unsafe {
            resolver(
                ctx,
                MODULE.as_ptr(),
                MODULE.len(),
                name.as_ptr(),
                name.len(),
            )
        };
        (!address.is_null()).then_some(address)
    };
    let functions = (|| {
        let scope_begin = find("host-scope-begin")?;
        let scope_end = find("host-scope-end")?;
        let set_primary_thread = find("set-primary-thread")?;
        let lend_chain = find("lend-chain")?;
        // SAFETY: the host documents these names with exactly these signatures.
        unsafe {
            Some(HostFunctions {
                scope_begin: std::mem::transmute::<*mut (), extern "C" fn()>(scope_begin),
                scope_end: std::mem::transmute::<
                    *mut (),
                    unsafe extern "C" fn(*mut u8, usize) -> usize,
                >(scope_end),
                set_primary_thread: std::mem::transmute::<*mut (), extern "C" fn(u32)>(
                    set_primary_thread,
                ),
                lend_chain: std::mem::transmute::<*mut (), extern "C" fn(u32)>(lend_chain),
            })
        }
    })();
    let _ = HOST.set(functions);
}

/// The host calls of one Java-to-Rust callback. The first of them that fails (an asynchronous
/// world write, for example) is the callback's error, and Java gets an exception for it.
pub struct HostScope {
    open: Cell<bool>,
    _thread: PhantomData<*const ()>,
}

impl HostScope {
    #[must_use]
    pub fn enter() -> Self {
        let open = host().is_some_and(|host| {
            (host.scope_begin)();
            true
        });
        Self {
            open: Cell::new(open),
            _thread: PhantomData,
        }
    }

    /// Ends the scope and returns the error of the first host call that failed in it.
    pub fn finish(&self) -> Option<String> {
        if !self.open.replace(false) {
            return None;
        }
        let host = host()?;
        let mut message = [0u8; 512];
        // SAFETY: the buffer has the given length.
        let len = unsafe { (host.scope_end)(message.as_mut_ptr(), message.len()) };
        (len > 0).then(|| String::from_utf8_lossy(&message[..len.min(message.len())]).into_owned())
    }
}

impl Drop for HostScope {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Marks this thread as the one that runs the plugins' synchronous code (Paper's main thread
/// while it enables or disables plugins), although no export of the host runs on it.
pub struct PrimaryThread(PhantomData<*const ()>);

impl PrimaryThread {
    #[must_use]
    pub fn enter() -> Self {
        if let Some(host) = host() {
            (host.set_primary_thread)(1);
        }
        Self(PhantomData)
    }
}

impl Drop for PrimaryThread {
    fn drop(&mut self) {
        if let Some(host) = host() {
            (host.set_primary_thread)(0);
        }
    }
}

/// Lets the primary thread write in the turn of the current export, which waits for it.
pub struct LentChain(PhantomData<*const ()>);

impl LentChain {
    #[must_use]
    pub fn enter() -> Self {
        if let Some(host) = host() {
            (host.lend_chain)(1);
        }
        Self(PhantomData)
    }
}

impl Drop for LentChain {
    fn drop(&mut self) {
        if let Some(host) = host() {
            (host.lend_chain)(0);
        }
    }
}
