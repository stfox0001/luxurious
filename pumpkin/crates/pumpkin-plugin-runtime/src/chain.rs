use std::{
    cell::Cell,
    collections::VecDeque,
    future::Future,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

pub const MAX_SYNC_REENTRY_DEPTH: usize = 64;

static NEXT_ROOT_ADMISSION_ID: AtomicU64 = AtomicU64::new(1);

/// How roots are admitted.
///
/// `Semaphore` is today's gate (`global` mode) and calls no hook; `Fair` is the region-mode gate
/// (FINAL §3.9.2): one FIFO per admission domain, round robin between the domains that have
/// waiters, with the [`RootAdmissionHook`] called around waits and before the release.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AdmissionKind {
    #[default]
    Semaphore,
    Fair,
}

/// Region-mode callbacks around root admission, installed once by the core
/// ([`install_root_admission_hook`]). Only the [`AdmissionKind::Fair`] gate calls them, so
/// `global` mode runs exactly today's code.
pub trait RootAdmissionHook: Send + Sync + 'static {
    /// The admission domain of the current caller (a region, the G loop, the console...), or
    /// `None` for the thread's own domain ([`set_thread_admission_domain`]).
    fn domain(&self) -> Option<u64> {
        None
    }

    /// Called on the acquiring thread before it may wait for admission for the root `waiting`.
    /// The region gate makes the thread leave its element here, so a waiter never blocks a
    /// borrower.
    fn before_wait(&self, _waiting: ReentryContext) {}

    /// Called after the wait for `waiting`: `admitted` is false when the wait was cancelled.
    fn after_wait(&self, _waiting: ReentryContext, _admitted: bool) {}

    /// Called when the chain ends, before the admission is handed on. Reopens every region the
    /// chain borrowed.
    fn on_release(&self, _released: ReentryContext) {}
}

static ROOT_ADMISSION_HOOK: OnceLock<Box<dyn RootAdmissionHook>> = OnceLock::new();

/// Installs the region-mode admission hook. Fails (returning the hook) when one is installed.
pub fn install_root_admission_hook(
    hook: Box<dyn RootAdmissionHook>,
) -> Result<(), Box<dyn RootAdmissionHook>> {
    ROOT_ADMISSION_HOOK.set(hook)
}

fn root_admission_hook() -> Option<&'static dyn RootAdmissionHook> {
    ROOT_ADMISSION_HOOK.get().map(|hook| &**hook)
}

thread_local! {
    static ADMISSION_DOMAIN: Cell<u64> = const { Cell::new(0) };
}

/// Sets the admission domain of the current thread for the [`AdmissionKind::Fair`] gate and
/// returns the previous one. Threads start in domain 0.
#[must_use]
pub fn set_thread_admission_domain(domain: u64) -> u64 {
    ADMISSION_DOMAIN.with(|current| current.replace(domain))
}

fn current_admission_domain() -> u64 {
    root_admission_hook()
        .and_then(RootAdmissionHook::domain)
        .unwrap_or_else(|| ADMISSION_DOMAIN.with(Cell::get))
}

#[derive(Clone, Debug)]
pub struct RootAdmission {
    state: Arc<RootAdmissionState>,
}

#[derive(Debug)]
struct RootAdmissionState {
    id: u64,
    next_chain_id: AtomicU64,
    /// Chain id of the current holder, 0 when nobody holds the admission.
    holder: AtomicU64,
    gate: AdmissionGate,
}

#[derive(Debug)]
enum AdmissionGate {
    Semaphore(Arc<Semaphore>),
    Fair(Arc<FairGate>),
}

/// Held until the guard drops.
enum AdmissionPermit {
    Semaphore { _permit: OwnedSemaphorePermit },
    Fair { _permit: FairPermit },
}

pub struct RootAdmissionGuard {
    context: ReentryContext,
    acquired_at: Instant,
    state: Arc<RootAdmissionState>,
    permit: Option<AdmissionPermit>,
}

impl RootAdmission {
    pub fn new() -> Self {
        Self::with_kind(AdmissionKind::Semaphore)
    }

    pub fn with_kind(kind: AdmissionKind) -> Self {
        let gate = match kind {
            AdmissionKind::Semaphore => AdmissionGate::Semaphore(Arc::new(Semaphore::new(1))),
            AdmissionKind::Fair => AdmissionGate::Fair(Arc::new(FairGate::default())),
        };
        Self {
            state: Arc::new(RootAdmissionState {
                id: NEXT_ROOT_ADMISSION_ID.fetch_add(1, Ordering::Relaxed),
                next_chain_id: AtomicU64::new(1),
                holder: AtomicU64::new(0),
                gate,
            }),
        }
    }

    pub fn kind(&self) -> AdmissionKind {
        match self.state.gate {
            AdmissionGate::Semaphore(_) => AdmissionKind::Semaphore,
            AdmissionGate::Fair(_) => AdmissionKind::Fair,
        }
    }

    pub fn root_context(&self) -> ReentryContext {
        ReentryContext {
            admission_id: self.state.id,
            chain_id: self.state.next_chain_id.fetch_add(1, Ordering::Relaxed),
            depth: 0,
            unadmitted: false,
        }
    }

    /// A new chain of this authority that never holds the admission ([`unadmitted`]).
    pub fn unadmitted_context(&self) -> ReentryContext {
        ReentryContext {
            unadmitted: true,
            ..self.root_context()
        }
    }

    pub fn admits(&self, context: ReentryContext) -> bool {
        context.admission_id == self.state.id
    }

    /// Chain id of the root that holds the admission right now.
    pub fn holder(&self) -> Option<u64> {
        match self.state.holder.load(Ordering::SeqCst) {
            0 => None,
            chain => Some(chain),
        }
    }

    /// Whether `context` belongs to the chain that holds the admission.
    pub fn is_held_by(&self, context: ReentryContext) -> bool {
        self.admits(context) && self.holder() == Some(context.chain_id)
    }

    pub async fn acquire_root(&self) -> wasmtime::Result<RootAdmissionGuard> {
        let context = self.root_context();
        let waiting_since = Instant::now();
        tracing::trace!(
            wasm_plugin_admission_id = context.admission_id,
            wasm_plugin_chain_id = context.chain_id,
            "Waiting for legacy Wasm plugin root admission"
        );

        let permit = match &self.state.gate {
            AdmissionGate::Semaphore(gate) => AdmissionPermit::Semaphore {
                _permit: Arc::clone(gate)
                    .acquire_owned()
                    .await
                    .map_err(|_| wasmtime::Error::msg("Wasm plugin root admission is closed"))?,
            },
            AdmissionGate::Fair(gate) => {
                let hook = root_admission_hook();
                let domain = current_admission_domain();
                let mut wait = HookWait(hook, context);
                if let Some(hook) = hook {
                    hook.before_wait(context);
                }
                let permit = gate.acquire(domain).await;
                self.state.holder.store(context.chain_id, Ordering::SeqCst);
                if let Some(hook) = wait.0.take() {
                    hook.after_wait(context, true);
                }
                AdmissionPermit::Fair { _permit: permit }
            }
        };
        if matches!(permit, AdmissionPermit::Semaphore { .. }) {
            self.state.holder.store(context.chain_id, Ordering::SeqCst);
        }
        let acquired_at = Instant::now();
        tracing::trace!(
            wasm_plugin_admission_id = context.admission_id,
            wasm_plugin_chain_id = context.chain_id,
            wasm_plugin_admission_wait_micros =
                acquired_at.duration_since(waiting_since).as_micros(),
            "Acquired legacy Wasm plugin root admission"
        );

        Ok(RootAdmissionGuard {
            context,
            acquired_at,
            state: Arc::clone(&self.state),
            permit: Some(permit),
        })
    }
}

/// Reports a cancelled fair wait to the hook.
struct HookWait(Option<&'static dyn RootAdmissionHook>, ReentryContext);

impl Drop for HookWait {
    fn drop(&mut self) {
        if let Some(hook) = self.0.take() {
            hook.after_wait(self.1, false);
        }
    }
}

impl RootAdmissionGuard {
    #[must_use]
    pub const fn context(&self) -> ReentryContext {
        self.context
    }

    /// How many other roots the fair gate admitted while this root waited.
    #[cfg(test)]
    pub(crate) const fn admitted_while_waiting(&self) -> u64 {
        match &self.permit {
            Some(AdmissionPermit::Fair { _permit: permit }) => permit.passed,
            _ => 0,
        }
    }
}

impl Drop for RootAdmissionGuard {
    fn drop(&mut self) {
        tracing::trace!(
            wasm_plugin_admission_id = self.context.admission_id,
            wasm_plugin_chain_id = self.context.chain_id,
            wasm_plugin_admission_held_micros = self.acquired_at.elapsed().as_micros(),
            "Releasing legacy Wasm plugin root admission"
        );
        if matches!(self.permit, Some(AdmissionPermit::Fair { .. }))
            && let Some(hook) = root_admission_hook()
        {
            // Borrowed regions reopen before the next root can be admitted.
            hook.on_release(self.context);
        }
        self.state.holder.store(0, Ordering::SeqCst);
        drop(self.permit.take());
    }
}

/// The region-mode admission gate: FIFO inside a domain, round robin between domains.
#[derive(Debug, Default)]
struct FairGate {
    state: Mutex<FairState>,
}

#[derive(Debug, Default)]
struct FairState {
    held: bool,
    /// Domain of the current holder while `held`.
    served: u64,
    /// Admissions so far, for [`FairPermit::passed`].
    grants: u64,
    /// Domains with waiters, in serving order. The front domain is served next.
    ring: VecDeque<DomainQueue>,
}

#[derive(Debug)]
struct DomainQueue {
    domain: u64,
    waiters: VecDeque<Arc<FairWaiter>>,
}

#[derive(Debug, Default)]
struct FairWaiter {
    /// Set under the gate lock when the admission is handed to this waiter.
    granted: AtomicBool,
    /// `FairState::grants` when the waiter was queued, then (once granted) the number of other
    /// admissions in between.
    passed: AtomicU64,
    notify: Notify,
}

struct FairPermit {
    gate: Arc<FairGate>,
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the fairness test"))]
    passed: u64,
}

impl FairGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, FairState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn acquire(self: &Arc<Self>, domain: u64) -> FairPermit {
        let waiter = {
            let mut state = self.lock();
            if !state.held && state.ring.is_empty() {
                state.held = true;
                state.served = domain;
                state.grants += 1;
                return FairPermit {
                    gate: Arc::clone(self),
                    passed: 0,
                };
            }
            let waiter = Arc::new(FairWaiter {
                passed: AtomicU64::new(state.grants),
                ..FairWaiter::default()
            });
            if let Some(queue) = state.ring.iter_mut().find(|queue| queue.domain == domain) {
                queue.waiters.push_back(Arc::clone(&waiter));
            } else {
                let queue = DomainQueue {
                    domain,
                    waiters: VecDeque::from([Arc::clone(&waiter)]),
                };
                // The holder's domain was just served and waits at the back of the ring; a
                // domain that joins now comes before it.
                let served = state.served;
                if state.ring.back().is_some_and(|last| last.domain == served) {
                    let at = state.ring.len() - 1;
                    state.ring.insert(at, queue);
                } else {
                    state.ring.push_back(queue);
                }
            }
            waiter
        };
        let mut pending = PendingFair {
            gate: self,
            waiter: &waiter,
            done: false,
        };
        // `notify_one` stores a permit when nobody waits yet, so no wakeup is lost.
        while !waiter.granted.load(Ordering::Acquire) {
            waiter.notify.notified().await;
        }
        pending.done = true;
        FairPermit {
            gate: Arc::clone(self),
            passed: waiter.passed.load(Ordering::Acquire),
        }
    }

    /// Hands the admission to the next waiter, or frees it. Called with the lock held.
    fn release_locked(state: &mut FairState) {
        let Some(mut queue) = state.ring.pop_front() else {
            state.held = false;
            return;
        };
        state.served = queue.domain;
        let next = queue.waiters.pop_front();
        if !queue.waiters.is_empty() {
            // Round robin: this domain goes behind every other domain with waiters.
            state.ring.push_back(queue);
        }
        match next {
            Some(waiter) => {
                let queued_at = waiter.passed.load(Ordering::Relaxed);
                waiter
                    .passed
                    .store(state.grants - queued_at, Ordering::Relaxed);
                state.grants += 1;
                waiter.granted.store(true, Ordering::Release);
                waiter.notify.notify_one();
            }
            None => Self::release_locked(state),
        }
    }
}

/// Removes a cancelled waiter, or passes on an admission it was granted but never took.
struct PendingFair<'a> {
    gate: &'a Arc<FairGate>,
    waiter: &'a Arc<FairWaiter>,
    done: bool,
}

impl Drop for PendingFair<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut state = self.gate.lock();
        if self.waiter.granted.load(Ordering::Acquire) {
            FairGate::release_locked(&mut state);
            return;
        }
        if let Some(index) = state
            .ring
            .iter()
            .position(|queue| queue.waiters.iter().any(|w| Arc::ptr_eq(w, self.waiter)))
        {
            let queue = &mut state.ring[index];
            queue.waiters.retain(|w| !Arc::ptr_eq(w, self.waiter));
            if queue.waiters.is_empty() {
                state.ring.remove(index);
            }
        }
    }
}

impl Drop for FairPermit {
    fn drop(&mut self) {
        FairGate::release_locked(&mut self.gate.lock());
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ReentryContext {
    pub admission_id: u64,
    pub chain_id: u64,
    pub depth: usize,
    /// A chain started by [`unadmitted`] code: it never holds the admission, so it must never
    /// wait for it, nor for a Store it is not running in (bug lock-2, see [`unadmitted`]).
    pub unadmitted: bool,
}

impl ReentryContext {
    #[must_use]
    pub fn current() -> Option<Self> {
        REENTRY_CONTEXT.try_with(|context| *context).ok().flatten()
    }

    pub fn child(self) -> wasmtime::Result<Self> {
        if self.depth >= MAX_SYNC_REENTRY_DEPTH {
            return Err(wasmtime::Error::msg(format!(
                "Wasm plugin synchronous reentry exceeded the maximum depth of {MAX_SYNC_REENTRY_DEPTH}"
            )));
        }

        Ok(Self {
            admission_id: self.admission_id,
            chain_id: self.chain_id,
            depth: self.depth + 1,
            unadmitted: self.unadmitted,
        })
    }
}

tokio::task_local! {
    static REENTRY_CONTEXT: Option<ReentryContext>;
}

pub async fn scope<T>(context: ReentryContext, future: impl Future<Output = T>) -> T {
    REENTRY_CONTEXT.scope(Some(context), future).await
}

pub fn sync_scope<T>(context: ReentryContext, operation: impl FnOnce() -> T) -> T {
    REENTRY_CONTEXT.sync_scope(Some(context), operation)
}

tokio::task_local! {
    static UNADMITTED: ();
}

/// Runs `future` as code that takes no root admission (bug lock-2).
///
/// A guest or native call from it that
/// has no chain to inherit starts a chain of its own that never holds the admission (Bukkit's
/// asynchronous events, `AsyncPlayerPreLoginEvent`: their handlers run beside the server tick
/// and beside other roots, bug lock-2). Calls inside an admitted chain still inherit it.
///
/// Such a chain runs inside a Store while the admission holder may be waiting for that Store.
/// So once it runs in a Store it never waits for the admission or for another Store: a guest
/// call from it into a Store it does not run in fails (Paper's `AsyncCatcher`: synchronous
/// work from an asynchronous event), and core roots do not wait for the main token from it
/// ([`unadmitted_chain_here`]).
pub async fn unadmitted<T>(future: impl Future<Output = T>) -> T {
    UNADMITTED.scope((), future).await
}

/// Whether the current task runs in [`unadmitted`].
pub fn unadmitted_here() -> bool {
    UNADMITTED.try_with(|()| ()).is_ok()
}

/// Whether the current code belongs to an [`unadmitted`] chain.
///
/// True inside `unadmitted`, or inside a guest or native call of such a chain (host ops of an
/// asynchronous event handler). Code there must not wait for the admission (the main token).
#[must_use]
pub fn unadmitted_chain_here() -> bool {
    unadmitted_here() || ReentryContext::current().is_some_and(|context| context.unadmitted)
}

tokio::task_local! {
    static NATIVE_HOST_CALL: ();
}

/// The caller of a host call that a native plugin makes from one of its own threads.
///
/// The operation may run on another thread (the Store's driver), so it carries the chain of the
/// calling thread with it: a write it makes belongs to that chain, not to whatever guest call
/// happens to be active in the Store.
#[derive(Clone, Copy, Debug)]
pub struct NativeCaller {
    context: Option<ReentryContext>,
}

impl NativeCaller {
    pub fn here() -> Self {
        Self {
            context: ReentryContext::current(),
        }
    }

    pub fn sync_scope<T>(self, operation: impl FnOnce() -> T) -> T {
        NATIVE_HOST_CALL.sync_scope((), || REENTRY_CONTEXT.sync_scope(self.context, operation))
    }

    pub async fn scope<T>(self, future: impl Future<Output = T>) -> T {
        NATIVE_HOST_CALL
            .scope((), REENTRY_CONTEXT.scope(self.context, future))
            .await
    }
}

/// Whether the current code is a host operation that a native plugin called.
///
/// It may hold the Store's driver, so it must not wait for a region. [`ReentryContext::current`]
/// is the chain of the calling thread there, or `None` if that thread belongs to no chain.
#[must_use]
pub fn native_host_call_here() -> bool {
    NATIVE_HOST_CALL.try_with(|()| ()).is_ok()
}

/// Runs `operation` as if no chain had led to it.
pub fn without_context<T>(operation: impl FnOnce() -> T) -> T {
    REENTRY_CONTEXT.sync_scope(None, operation)
}
