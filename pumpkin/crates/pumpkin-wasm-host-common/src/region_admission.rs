//! The plugin root admission hook of `regions` mode (FINAL §3.9.2).
//!
//! The plugin runtime owns MT (its root admission, a fair gate in `regions` mode) but does not
//! know the core; the core owns the region gates. This hook connects both: it reports admissions
//! to the core's [`MainToken`](pumpkin_core::server::regions::borrow::MainToken), reopens a
//! chain's borrowed regions before MT is handed on, and keeps a waiting thread out of its
//! elements. It is installed only in `regions` mode, together with
//! `LegacySyncReentry::with_admission(AdmissionKind::Fair)`; `global` mode never calls it.

use std::{
    cell::Cell,
    future::Future,
    pin::Pin,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

use pumpkin_core::{
    plugin::PluginManager,
    server::regions::{
        access,
        borrow::{main_token, set_chain_probe},
        gate,
        roots::{CoreRoot, CoreRoots},
    },
};
use pumpkin_plugin_runtime::{
    AdmissionKind, LegacySyncReentry, ReentryContext, RootAdmissionGuard, RootAdmissionHook,
    context_scope, install_root_admission_hook, sync_context_scope,
};
use tokio::sync::Notify;

/// Bug lock-2: the plugin handlers of Bukkit's asynchronous events run without root admission.
pub use pumpkin_plugin_runtime::unadmitted;

/// The core's id for a runtime chain: chain ids count per admission authority, so the
/// authority's id goes into the high bits. The top bit is reserved for takers
/// ([`gate::TAKER_BIT`]).
#[must_use]
pub const fn chain_key(context: ReentryContext) -> u64 {
    ((context.admission_id << 40) ^ context.chain_id) & !gate::TAKER_BIT
}

/// The chain of the current task, for the core's `no_mt_in_element` check.
fn current_chain() -> Option<u64> {
    ReentryContext::current().map(chain_key)
}

/// Admission domains of regions (`region | REGION_DOMAIN`); threads outside regions keep their
/// own domain (G, network, console...).
pub const REGION_DOMAIN: u64 = 1 << 63;

pub struct RegionAdmissionHook;

impl RootAdmissionHook for RegionAdmissionHook {
    fn domain(&self) -> Option<u64> {
        gate::current_gate().map(|gate| gate.region() | REGION_DOMAIN)
    }

    fn before_wait(&self, waiting: ReentryContext) {
        gate::admission_before_wait(chain_key(waiting));
    }

    fn after_wait(&self, waiting: ReentryContext, admitted: bool) {
        let chain = chain_key(waiting);
        gate::admission_after_wait(chain, admitted);
        if admitted {
            main_token().acquired(chain);
        }
    }

    fn on_release(&self, released: ReentryContext) {
        let chain = chain_key(released);
        // Elements handed to the chain by the safety net are counted again while the chain's
        // borrows are still held, then the borrows reopen; MT is handed on after this returns.
        gate::admission_release(chain);
        main_token().release(chain);
    }
}

/// Installs the hook. False if a hook was installed before.
#[must_use]
pub fn install() -> bool {
    let installed = install_root_admission_hook(Box::new(RegionAdmissionHook)).is_ok();
    if installed {
        let _ = set_chain_probe(current_chain);
    }
    installed
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The core's main token (FINAL §3.9.2) as the plugin root admission.
///
/// Core roots (one per event dispatch, commands, cross-region mechanics) take the admission like guest roots and run in
/// its chain context, so every plugin call inside them inherits the chain.
pub struct RegionCoreRoots {
    policy: LegacySyncReentry,
}

impl RegionCoreRoots {
    #[must_use]
    pub const fn new(policy: LegacySyncReentry) -> Self {
        Self { policy }
    }
}

/// The context a core root's body runs in: the guard's.
fn context_of(root: &CoreRoot) -> Option<ReentryContext> {
    root.guard()
        .downcast_ref::<RootAdmissionGuard>()
        .map(RootAdmissionGuard::context)
}

impl CoreRoots for RegionCoreRoots {
    fn holds_main_token(&self) -> bool {
        self.policy.current_task_holds_admission()
    }

    fn in_unadmitted_chain(&self) -> bool {
        pumpkin_plugin_runtime::unadmitted_chain_here()
    }

    fn acquire(&self) -> BoxFuture<'static, Option<CoreRoot>> {
        let policy = self.policy.clone();
        Box::pin(async move {
            let guard = policy.acquire_root().await.ok()?;
            let chain = chain_key(guard.context());
            Some(CoreRoot::new(chain, Box::new(guard)))
        })
    }

    fn scope<'a>(&self, root: &CoreRoot, body: BoxFuture<'a, ()>) -> BoxFuture<'a, ()> {
        match context_of(root) {
            Some(context) => Box::pin(context_scope(context, body)),
            None => body,
        }
    }

    fn sync_scope(&self, root: &CoreRoot, body: &mut dyn FnMut()) {
        match context_of(root) {
            Some(context) => sync_context_scope(context, body),
            None => body(),
        }
    }
}

thread_local! {
    /// This thread runs a plugin's synchronous code outside of any export ([`set_primary_thread`]).
    static PRIMARY_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// The admission that [`as_primary_thread`] takes: the one of the server in `regions` mode.
static PRIMARY_POLICY: Mutex<Option<LegacySyncReentry>> = Mutex::new(None);

/// A chain whose thread waits for a primary thread and lets it work in its place.
struct LentChain {
    lent: Mutex<Lent>,
    changed: Notify,
    /// A primary thread ended its work in the chain.
    returned: Condvar,
}

struct Lent {
    chain: Option<ReentryContext>,
    /// Primary threads that work in the chain now.
    users: usize,
}

/// How long the end of a loan waits for the host calls that still run in the chain.
const LENT_CALL_WAIT: Duration = Duration::from_secs(10);

/// A primary thread's use of a lent chain, until it is dropped.
struct LentUse(ReentryContext);

impl Drop for LentUse {
    fn drop(&mut self) {
        LENT_CHAIN
            .lent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .users -= 1;
        LENT_CHAIN.returned.notify_all();
    }
}

static LENT_CHAIN: LentChain = LentChain {
    lent: Mutex::new(Lent {
        chain: None,
        users: 0,
    }),
    changed: Notify::const_new(),
    returned: Condvar::new(),
};

/// Says whether the current thread runs a plugin's synchronous code although no export runs on it.
///
/// `PatchBukkit` does so on its JVM thread while it enables or disables the Java plugins. On Paper that is the primary thread, so its world writes are no asynchronous writes.
pub fn set_primary_thread(primary: bool) {
    PRIMARY_THREAD.set(primary);
}

/// Lets primary threads write in the current chain from now on (`false`: no longer). For an
/// export that waits for such a thread: it keeps the main token, so the thread could never get
/// one itself. The end of the loan waits for the calls that still run in the chain, because its
/// owner gives the regions back next.
pub fn lend_chain(lend: bool) {
    let chain = lend.then(ReentryContext::current).flatten();
    let mut lent = LENT_CHAIN
        .lent
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    lent.chain = chain;
    LENT_CHAIN.changed.notify_waiters();
    if !lend {
        let (lent, _) = LENT_CHAIN
            .returned
            .wait_timeout_while(lent, LENT_CALL_WAIT, |lent| lent.users != 0)
            .unwrap_or_else(PoisonError::into_inner);
        if lent.users != 0 {
            tracing::warn!("A plugin's host call still runs in a turn that ends now");
        }
    }
}

enum PrimaryTurn {
    Lent(LentUse),
    Own(RootAdmissionGuard),
}

async fn primary_turn(policy: LegacySyncReentry) -> Option<PrimaryTurn> {
    let own = policy.acquire_root();
    tokio::pin!(own);
    loop {
        let changed = LENT_CHAIN.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        {
            let mut lent = LENT_CHAIN
                .lent
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(chain) = lent.chain {
                lent.users += 1;
                return Some(PrimaryTurn::Lent(LentUse(chain)));
            }
        }
        tokio::select! {
            guard = &mut own => return guard.ok().map(PrimaryTurn::Own),
            () = &mut changed => {}
        }
    }
}

/// Runs `body` with the main token if this is a primary thread without a chain: a turn of its own,
/// or the chain an export lent. Returns whether it ran.
pub fn as_primary_thread(body: &mut dyn FnMut()) -> bool {
    if !PRIMARY_THREAD.get() || ReentryContext::current().is_some() {
        return false;
    }
    let policy = PRIMARY_POLICY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let Some(turn) = policy.and_then(|policy| futures::executor::block_on(primary_turn(policy)))
    else {
        return false;
    };
    match turn {
        PrimaryTurn::Lent(lent) => sync_context_scope(lent.0, body),
        PrimaryTurn::Own(root) => {
            sync_context_scope(root.context(), body);
            drop(root);
        }
    }
    true
}

/// Switches a server to the `regions` access protocol (FINAL §3.9).
///
/// It installs the admission hook, the core roots on `plugins` and the core's access rules. `policy` must be the fair admission the
/// plugin loaders share ([`LegacySyncReentry::with_admission`] with [`AdmissionKind::Fair`]).
/// False (and nothing changed on `plugins`) if the policy is not fair. The `[world.regions]`
/// config that calls this at startup comes with S9.
#[must_use]
pub fn install_regions(plugins: &PluginManager, policy: &LegacySyncReentry) -> bool {
    if policy.admission_kind() != AdmissionKind::Fair {
        return false;
    }
    *PRIMARY_POLICY
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(policy.clone());
    let _ = install();
    let installed =
        plugins.install_core_roots(Arc::new(RegionCoreRoots::new(policy.clone())) as Arc<_>);
    access::activate();
    installed
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };

    use pumpkin_core::server::regions::{
        borrow::main_token,
        gate::{
            GateState, OwnershipChecks, RegionGate, element, in_element, suspended,
            with_ownership_checks,
        },
    };
    use pumpkin_plugin_runtime::{AdmissionKind, LegacySyncReentry};

    use pumpkin_plugin_runtime::RootAdmissionHook;

    use super::{REGION_DOMAIN, RegionAdmissionHook, chain_key, install};

    /// The tests share the server's main token: one chain at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A plugin's `onEnable` writes with a turn of its own; during `onDisable` the export that
    /// waits for it holds the main token and lends its chain.
    #[test]
    fn a_primary_thread_writes_with_its_own_turn_or_the_lent_chain() {
        use super::{PRIMARY_POLICY, as_primary_thread, lend_chain, set_primary_thread};
        use pumpkin_core::server::regions::borrow::current_chain;

        let _serial = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = install();
        let policy = LegacySyncReentry::with_admission(AdmissionKind::Fair);
        *PRIMARY_POLICY.lock().unwrap() = Some(policy.clone());

        let write = || {
            let mut seen = None;
            let ran = as_primary_thread(&mut || seen = current_chain());
            (ran, seen)
        };
        assert_eq!(
            write(),
            (false, None),
            "an asynchronous thread gets no turn"
        );

        let (ran, chain) = thread::spawn(move || {
            set_primary_thread(true);
            write()
        })
        .join()
        .unwrap();
        assert!(ran && chain.is_some());
        assert_eq!(main_token().holder(), None);

        let root = futures::executor::block_on(policy.acquire_root()).unwrap();
        let worker = thread::spawn(move || {
            set_primary_thread(true);
            write()
        });
        thread::sleep(Duration::from_millis(50));
        assert!(
            !worker.is_finished(),
            "the export still holds the main token"
        );
        pumpkin_plugin_runtime::sync_context_scope(root.context(), || lend_chain(true));
        let (ran, chain) = worker.join().unwrap();
        lend_chain(false);
        assert!(ran);
        assert_eq!(chain, Some(chain_key(root.context())));
        drop(root);
    }

    /// X3 end to end with the real fair admission: an event fired from an element of region R
    /// takes MT, borrows R (waiting for R's other element), and R reopens when the root guard
    /// drops, before MT is handed on.
    #[test]
    fn a_fair_root_borrows_its_origin_region_and_reopens_it_on_release() {
        let _serial = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = install();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        let policy = LegacySyncReentry::with_admission(AdmissionKind::Fair);
        let gate = Arc::new(RegionGate::new(77));
        let other_inside = Arc::new(AtomicBool::new(false));
        let other_leave = Arc::new(AtomicBool::new(false));
        let other_done = Arc::new(AtomicBool::new(false));

        // Another parallel group of R, in flight when the event fires.
        let other = {
            let (gate, inside, leave, done) = (
                Arc::clone(&gate),
                Arc::clone(&other_inside),
                Arc::clone(&other_leave),
                Arc::clone(&other_done),
            );
            thread::spawn(move || {
                element(&gate, || {
                    inside.store(true, Ordering::SeqCst);
                    while !leave.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(1));
                    }
                    done.store(true, Ordering::SeqCst);
                });
            })
        };
        while !other_inside.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        let leave = Arc::clone(&other_leave);
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            leave.store(true, Ordering::SeqCst);
        });

        element(&gate, || {
            assert_eq!(
                RegionAdmissionHook.domain(),
                Some(REGION_DOMAIN + 77),
                "an element's roots queue in its region's domain"
            );
            // `block_on_dispatch` in region mode.
            suspended(|| {
                runtime.block_on(async {
                    assert!(!in_element());
                    let root = policy.acquire_root().await.expect("root admission");
                    let chain = chain_key(root.context());
                    assert_eq!(main_token().holder(), Some(chain));
                    main_token().borrow(chain, &gate).expect("borrow origin");
                    assert!(other_done.load(Ordering::SeqCst), "borrowed mid-element");
                    assert!(gate.is_lent_to(chain));
                    drop(root);
                    assert_eq!(gate.state(), GateState::Open);
                    assert_eq!(main_token().holder(), None);
                });
            });
            assert!(in_element());
        });
        other.join().unwrap();
        releaser.join().unwrap();
        assert_eq!(gate.in_flight(), 0);
    }

    /// Review S4 #5: `no_mt_in_element` follows the chain's context (the probe the hook
    /// installs), also on a thread that was not the one admitted.
    #[test]
    fn an_element_in_the_holding_chains_context_is_reported() {
        let _serial = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = install();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let policy = LegacySyncReentry::with_admission(AdmissionKind::Fair);
        let root = runtime
            .block_on(policy.acquire_root())
            .expect("root admission");
        let context = root.context();
        let gate = Arc::new(RegionGate::new(78));
        let (reported, unrelated) = {
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                let reported = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    with_ownership_checks(OwnershipChecks::Panic, || {
                        pumpkin_plugin_runtime::sync_context_scope(context, || {
                            element(&gate, || ());
                        });
                    });
                }))
                .is_err();
                // Code of no chain on the same thread is fine.
                with_ownership_checks(OwnershipChecks::Panic, || element(&gate, || ()));
                (reported, true)
            })
            .join()
            .unwrap()
        };
        drop(root);
        assert!(
            reported,
            "no_mt_in_element must fire in the chain's context"
        );
        assert!(unrelated);
        assert_eq!(gate.in_flight(), 0);
        assert_eq!(main_token().holder(), None);
    }
}
