//! Core roots: the main token taken by core code (FINAL §3.9.2 "one root per event dispatch",
//! §3.11 cross-region mechanics, §3.13 commands).
//!
//! MT is the plugin root admission of `pumpkin-plugin-runtime`, which the core does not depend
//! on. The host side (`pumpkin-wasm-host-common::region_admission`) implements [`CoreRoots`] with
//! the plugin policy and installs it on the plugin manager in `regions` mode
//! ([`crate::plugin::PluginManager::install_core_roots`]). Without it (`global` mode) core code
//! takes no root, exactly as today.
//!
//! A core root runs its body in the root's chain context, so every plugin handler, host op and
//! nested event inside it inherits the chain (one chain, one admission) and every class-B access
//! borrows lazily ([`super::access::ensure`]). The release reopens the borrowed regions before
//! the main token is handed on (the admission hook's `on_release`).

use std::any::Any;
use std::future::Future;

use futures::FutureExt;
use futures::future::BoxFuture;

use super::gate::{self, ChainId};

/// An admitted core root. Dropping it ends the chain: its borrowed regions reopen and the main
/// token goes to the next root.
pub struct CoreRoot {
    chain: ChainId,
    guard: Box<dyn Any + Send + Sync>,
}

impl CoreRoot {
    /// A root of `chain` whose admission is held by `guard`.
    #[must_use]
    pub fn new(chain: ChainId, guard: Box<dyn Any + Send + Sync>) -> Self {
        Self { chain, guard }
    }

    /// The core's id of the chain ([`super::borrow::main_token`] holder while it runs).
    #[must_use]
    pub const fn chain(&self) -> ChainId {
        self.chain
    }

    /// The host's admission guard.
    #[must_use]
    pub fn guard(&self) -> &(dyn Any + Send + Sync) {
        &*self.guard
    }
}

/// The main token for core code, implemented by the plugin host.
pub trait CoreRoots: Send + Sync + 'static {
    /// Whether the current task already belongs to the chain that holds the main token (a
    /// nested event, a command run by a plugin): then no new root is taken.
    fn holds_main_token(&self) -> bool;

    /// Whether the current code belongs to a chain that never holds the main token and must not
    /// wait for it: the handlers of Bukkit's asynchronous events and their host ops (bug lock-2).
    /// Such a chain may run inside a plugin Store while the main-token holder waits for that
    /// Store, so a core root from it would deadlock the server.
    fn in_unadmitted_chain(&self) -> bool {
        false
    }

    /// Waits for the main token. `None` when the admission is closed (shutdown).
    fn acquire(&self) -> BoxFuture<'static, Option<CoreRoot>>;

    /// Runs `body` in the chain context of `root` (async code).
    fn scope<'a>(&self, root: &CoreRoot, body: BoxFuture<'a, ()>) -> BoxFuture<'a, ()>;

    /// Runs `body` in the chain context of `root` (synchronous code).
    fn sync_scope(&self, root: &CoreRoot, body: &mut dyn FnMut());
}

/// Runs `body` as a core root.
///
/// Inside the current chain if the task holds the main token, else in a new root that ends when `body` returns. The caller holds no element (async code never
/// does; synchronous callers use [`run_blocking`]).
#[expect(clippy::unreachable, reason = "the scope runs its body exactly once")]
pub async fn run_async<T: Send>(roots: &dyn CoreRoots, body: impl Future<Output = T> + Send) -> T {
    if roots.holds_main_token() {
        return body.await;
    }
    if roots.in_unadmitted_chain() {
        unadmitted_root();
        return body.await;
    }
    let Some(root) = roots.acquire().await else {
        return body.await;
    };
    let mut out = None;
    roots
        .scope(
            &root,
            async {
                out = Some(body.await);
            }
            .boxed(),
        )
        .await;
    drop(root);
    out.unwrap_or_else(|| unreachable!("a core root scope runs its body"))
}

/// [`run_async`] for synchronous code.
///
/// The thread leaves its elements (rule R2) while it waits
/// for the main token and while `body` runs (the chain may borrow the thread's own region), and
/// enters them again after the root ended. `block_on` waits for a future on this thread.
#[expect(clippy::unreachable, reason = "the scope runs its body exactly once")]
pub fn run_blocking<T>(
    roots: &dyn CoreRoots,
    block_on: impl FnOnce(BoxFuture<'static, Option<CoreRoot>>) -> Option<CoreRoot>,
    body: impl FnOnce() -> T,
) -> T {
    if roots.holds_main_token() {
        return body();
    }
    if roots.in_unadmitted_chain() {
        unadmitted_root();
        return body();
    }
    gate::suspended(|| {
        let waiting = super::trace::waiting(super::trace::Wait::MainToken, 0);
        let root = block_on(roots.acquire());
        drop(waiting);
        let Some(root) = root else {
            return body();
        };
        let mut body = Some(body);
        let mut out = None;
        roots.sync_scope(&root, &mut || {
            if let Some(body) = body.take() {
                out = Some(body());
            }
        });
        drop(root);
        out.unwrap_or_else(|| unreachable!("a core root scope runs its body"))
    })
}

/// A core root wanted by an asynchronous event handler (bug lock-2): it runs without the main
/// token, like `global` without roots. Its host-op writes are asynchronous writes (`reject` in
/// region mode, [`super::access::AsyncWrite`]); calls into other plugins fail in the runtime.
#[cold]
fn unadmitted_root() {
    tracing::warn!(
        "synchronous server work (an event, a command, a cross-region mechanic) requested from          an asynchronous event handler; it runs without the main token. Schedule it on a          synchronous task"
    );
}

/// A [`CoreRoots`] for the core's own tests: one admission (a fair-enough FIFO semaphore), the
/// chain in a task-local and in the chain probe, admissions reported to the server's main token.
#[cfg(test)]
pub(crate) mod test_roots {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock};

    use futures::future::BoxFuture;
    use tokio::sync::{OwnedSemaphorePermit, Semaphore};

    use super::{CoreRoot, CoreRoots};
    use crate::server::regions::borrow::{main_token, set_chain_probe};
    use crate::server::regions::gate::ChainId;

    tokio::task_local! {
        static CHAIN: ChainId;
    }

    /// The task's chain, also inside [`tokio::task::LocalKey::sync_scope`].
    fn probe() -> Option<ChainId> {
        CHAIN.try_with(|chain| *chain).ok()
    }

    struct Admitted {
        chain: ChainId,
        _permit: OwnedSemaphorePermit,
    }

    impl Drop for Admitted {
        fn drop(&mut self) {
            // The hook's `on_release`: borrowed regions reopen before the permit drops.
            main_token().release(self.chain);
        }
    }

    pub struct TestRoots {
        admission: Arc<Semaphore>,
        next: AtomicU64,
        /// Roots admitted so far.
        pub admitted: AtomicU64,
    }

    impl CoreRoots for TestRoots {
        fn holds_main_token(&self) -> bool {
            probe().is_some_and(|chain| main_token().holder() == Some(chain))
        }

        fn acquire(&self) -> BoxFuture<'static, Option<CoreRoot>> {
            let admission = Arc::clone(&self.admission);
            let chain = 0x5_0000_0000 + self.next.fetch_add(1, Ordering::Relaxed);
            self.admitted.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                let permit = admission.acquire_owned().await.ok()?;
                main_token().acquired(chain);
                Some(CoreRoot::new(
                    chain,
                    Box::new(Admitted {
                        chain,
                        _permit: permit,
                    }),
                ))
            })
        }

        fn scope<'a>(&self, root: &CoreRoot, body: BoxFuture<'a, ()>) -> BoxFuture<'a, ()> {
            Box::pin(CHAIN.scope(root.chain(), body))
        }

        fn sync_scope(&self, root: &CoreRoot, body: &mut dyn FnMut()) {
            CHAIN.sync_scope(root.chain(), body);
        }
    }

    /// The one instance of this test binary (the chain probe can be set once per process).
    pub fn roots() -> Arc<TestRoots> {
        static ROOTS: LazyLock<Arc<TestRoots>> = LazyLock::new(|| {
            let _ = set_chain_probe(probe);
            Arc::new(TestRoots {
                admission: Arc::new(Semaphore::new(1)),
                next: AtomicU64::new(1),
                admitted: AtomicU64::new(0),
            })
        });
        Arc::clone(&ROOTS)
    }

    /// Serializes the tests that use the server's main token (one holder at a time).
    pub static MAIN_TOKEN_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
}
