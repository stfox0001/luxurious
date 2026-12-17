use std::{
    any::Any,
    collections::{HashMap, VecDeque},
    future::{Future, poll_fn},
    ops::Deref,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex as StdMutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures::{StreamExt, stream::FuturesUnordered};
use tokio::sync::{Mutex, mpsc, oneshot};
use wasmtime::{
    AsContext, AsContextMut, Store, StoreContextMut,
    component::{Accessor, ComponentNamedList, Func, Lift, Lower, TypedFunc},
};

use crate::{
    RuntimeSpawner,
    chain::{NativeCaller, ReentryContext, RootAdmissionGuard, scope, sync_scope},
    inline::{
        SharedDriver, allow_inline_host_calls, direct_export, inline_data_access_allowed,
        inline_host_calls_allowed,
    },
    lifecycle::{DriverError, DriverJoin, DriverState, Lifecycle},
    policy::{LegacySyncReentry, StorePolicy},
};

const STORE_QUEUE_CAPACITY: usize = 64;
const REENTRY_QUEUE_CAPACITY: usize = 64;
const NATIVE_EXPORT_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Nested exports share one stack, so it has to hold several plugin calls on top of each other.
const NATIVE_EXPORT_STACK_SIZE: usize = 16 * 1024 * 1024;

type NativeExportJob = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct NativeExportPoolState {
    queue: VecDeque<NativeExportJob>,
    idle: usize,
}

/// Dedicated on-demand thread pool for concurrent native WIT exports.
///
/// Keeping native exports off Tokio's bounded blocking pool prevents starvation deadlocks when
/// exports block waiting on host imports that themselves dispatch onto Tokio's blocking pool
/// (`spawn_blocking`). Idle workers stay alive briefly to avoid per-call thread creation overhead.
struct NativeExportPool {
    state: StdMutex<NativeExportPoolState>,
    available: Condvar,
}

impl NativeExportPool {
    fn global() -> &'static Self {
        static POOL: OnceLock<NativeExportPool> = OnceLock::new();
        POOL.get_or_init(|| Self {
            state: StdMutex::new(NativeExportPoolState::default()),
            available: Condvar::new(),
        })
    }

    fn submit(&'static self, job: NativeExportJob) -> std::io::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.idle > state.queue.len() {
            state.queue.push_back(job);
            self.available.notify_one();
            return Ok(());
        }
        drop(state);
        std::thread::Builder::new()
            .name("native-wit-export".to_owned())
            .stack_size(NATIVE_EXPORT_STACK_SIZE)
            .spawn(move || {
                allow_inline_host_calls();
                job();
                self.worker_loop();
            })?;
        Ok(())
    }

    fn worker_loop(&'static self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(job) = state.queue.pop_front() {
                drop(state);
                job();
                state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }
            let deadline = Instant::now() + NATIVE_EXPORT_IDLE_TIMEOUT;
            state.idle += 1;
            let timed_out = loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break true;
                }
                let (next_state, wait_result) = self
                    .available
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = next_state;
                if !state.queue.is_empty() {
                    break false;
                }
                if wait_result.timed_out() {
                    break true;
                }
            };
            state.idle -= 1;
            if let Some(job) = state.queue.pop_front() {
                drop(state);
                job();
                state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            } else if timed_out {
                return;
            }
        }
    }
}

enum ParkedWake {
    Export(NativeExportJob),
    Done,
}

type ChainKey = (u64, u64);
type ParkedThread = (u64, std::sync::mpsc::Sender<ParkedWake>);

/// Native export threads that are blocked in a host import, by causal chain.
///
/// An export caused by such an import runs on the blocked thread instead of another one. Plugins
/// can then hold reentrant locks and rely on thread identity across host calls, as they could if
/// the server called them directly.
struct ParkedExportThreads {
    chains: StdMutex<HashMap<ChainKey, Vec<ParkedThread>>>,
    next_id: AtomicU64,
}

impl ParkedExportThreads {
    fn global() -> &'static Self {
        static THREADS: OnceLock<ParkedExportThreads> = OnceLock::new();
        THREADS.get_or_init(|| Self {
            chains: StdMutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
        })
    }

    fn park(&'static self, context: ReentryContext) -> (ParkedExportThread, ParkedDoneSignal) {
        let chain = (context.admission_id, context.chain_id);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = std::sync::mpsc::channel();
        self.chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(chain)
            .or_default()
            .push((id, sender.clone()));
        (
            ParkedExportThread {
                threads: self,
                chain,
                id,
                receiver,
            },
            ParkedDoneSignal(sender),
        )
    }

    /// Hands `job` to the innermost blocked thread of the chain, or returns it if there is none.
    fn submit(&self, context: ReentryContext, job: NativeExportJob) -> Option<NativeExportJob> {
        let chains = self
            .chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((_, sender)) = chains
            .get(&(context.admission_id, context.chain_id))
            .and_then(|threads| threads.last())
        else {
            return Some(job);
        };
        match sender.send(ParkedWake::Export(job)) {
            Err(std::sync::mpsc::SendError(ParkedWake::Export(job))) => Some(job),
            Ok(()) | Err(std::sync::mpsc::SendError(ParkedWake::Done)) => None,
        }
    }

    fn unpark(&self, chain: ChainKey, id: u64) {
        let mut chains = self
            .chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(threads) = chains.get_mut(&chain) {
            threads.retain(|(thread_id, _)| *thread_id != id);
            if threads.is_empty() {
                chains.remove(&chain);
            }
        }
    }
}

struct ParkedExportThread {
    threads: &'static ParkedExportThreads,
    chain: ChainKey,
    id: u64,
    receiver: std::sync::mpsc::Receiver<ParkedWake>,
}

impl ParkedExportThread {
    /// Runs the exports handed to this thread until the host import is done.
    fn run_exports_until_done(self) {
        while let Ok(ParkedWake::Export(job)) = self.receiver.recv() {
            job();
        }
        self.threads.unpark(self.chain, self.id);
        // Jobs sent before this thread was removed have no other thread to run on.
        while let Ok(wake) = self.receiver.try_recv() {
            if let ParkedWake::Export(job) = wake {
                job();
            }
        }
    }
}

/// Releases the blocked thread when the host import completes or is dropped.
struct ParkedDoneSignal(std::sync::mpsc::Sender<ParkedWake>);

impl Drop for ParkedDoneSignal {
    fn drop(&mut self) {
        let _ = self.0.send(ParkedWake::Done);
    }
}

/// How a Store's guest calls are driven.
///
/// A Store takes its mode from the `Engine` it was created on, so both must agree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreMode {
    /// One call at a time through `call_async`, on an engine without Wasmtime concurrency
    /// support. A host import may re-enter the guest of the Store it is running on, which Wasmtime
    /// rejects once concurrency support is on.
    Sequential,
    /// Calls run as tasks in Wasmtime's concurrent event loop, on an engine with concurrency
    /// support. Host imports reach the guest through the event loop instead of nesting calls.
    Concurrent,
}

pub type StoreFuture<'a, R> = Pin<Box<dyn Future<Output = wasmtime::Result<R>> + Send + 'a>>;

trait StoreJob<T>: Send {
    fn run_concurrent(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()>;

    fn run_sequential(self: Box<Self>, store: StoreContextMut<'_, T>) -> StoreFuture<'_, ()>;
}

trait GuestStoreJob<T>: Send {
    fn run_concurrent(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()>;

    fn run_sequential(
        self: Box<Self>,
        store: StoreContextMut<'_, T>,
        reentrant: bool,
    ) -> StoreFuture<'_, ()>;
}

trait AccessorJob<T>: Send {
    fn run(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()>;
}

struct AccessorCall<F, R> {
    call: F,
    result: oneshot::Sender<wasmtime::Result<R>>,
}

/// Ends the driver with an error.
struct FailDriver(String);

impl<T: Send + 'static> AccessorJob<T> for FailDriver {
    fn run(self: Box<Self>, _accessor: &Accessor<T>) -> StoreFuture<'_, ()> {
        Box::pin(std::future::ready(Err(wasmtime::Error::msg(self.0))))
    }
}

impl<T, F, R> AccessorJob<T> for AccessorCall<F, R>
where
    T: Send + 'static,
    F: for<'a> FnOnce(&'a Accessor<T>) -> StoreFuture<'a, R> + Send + 'static,
    R: Send + 'static,
{
    fn run(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()> {
        let Self { call, result } = *self;
        Box::pin(async move {
            let output = call(accessor).await;
            let _ = result.send(output);
            Ok(())
        })
    }
}

struct BlockingAccessorCall<F, R> {
    caller: NativeCaller,
    call: F,
    result: std::sync::mpsc::SyncSender<wasmtime::Result<R>>,
    done: Option<ParkedDoneSignal>,
}

impl<T, F, R> AccessorJob<T> for BlockingAccessorCall<F, R>
where
    T: Send + 'static,
    F: for<'a> FnOnce(&'a Accessor<T>) -> StoreFuture<'a, R> + Send + 'static,
    R: Send + 'static,
{
    fn run(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()> {
        let Self {
            caller,
            call,
            result,
            done,
        } = *self;
        Box::pin(async move {
            let future = caller.sync_scope(|| call(accessor));
            let output = caller.scope(future).await;
            let _ = result.send(output);
            drop(done);
            Ok(())
        })
    }
}

struct StoreCall<F, R> {
    call: F,
    result: oneshot::Sender<wasmtime::Result<R>>,
}

impl<T, F, R> StoreJob<T> for StoreCall<F, R>
where
    T: Send + 'static,
    F: FnOnce(&mut T) -> R + Send + 'static,
    R: Send + 'static,
{
    fn run_concurrent(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()> {
        let Self { call, result } = *self;
        let output = accessor.with(|mut access| call(access.data_mut()));
        let _ = result.send(Ok(output));
        Box::pin(std::future::ready(Ok(())))
    }

    fn run_sequential(self: Box<Self>, mut store: StoreContextMut<'_, T>) -> StoreFuture<'_, ()> {
        let Self { call, result } = *self;
        let output = call(store.data_mut());
        let _ = result.send(Ok(output));
        Box::pin(std::future::ready(Ok(())))
    }
}

struct ShutdownStoreCall<F, R> {
    call: F,
    result: oneshot::Sender<wasmtime::Result<R>>,
    context: ReentryContext,
}

impl<F, R> ShutdownStoreCall<F, R>
where
    R: Send + 'static,
{
    async fn finish(
        context: ReentryContext,
        result: oneshot::Sender<wasmtime::Result<R>>,
        future: impl Future<Output = wasmtime::Result<R>>,
    ) -> wasmtime::Result<()> {
        match scope(context, future).await {
            Ok(value) => {
                let _ = result.send(Ok(value));
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                let _ = result.send(Err(error));
                Err(wasmtime::Error::msg(message))
            }
        }
    }
}

impl<T, F, R> StoreJob<T> for ShutdownStoreCall<F, R>
where
    T: Send + 'static,
    F: for<'a> FnOnce(LegacyGuestScope<'a, T>) -> StoreFuture<'a, R> + Send + 'static,
    R: Send + 'static,
{
    fn run_concurrent(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()> {
        let Self {
            call,
            result,
            context,
        } = *self;
        let future = call(LegacyGuestScope::concurrent(
            accessor,
            Arc::new(GuestCallFailure::default()),
        ));
        Box::pin(Self::finish(context, result, future))
    }

    fn run_sequential(self: Box<Self>, store: StoreContextMut<'_, T>) -> StoreFuture<'_, ()> {
        let Self {
            call,
            result,
            context,
        } = *self;
        let future = call(LegacyGuestScope::sequential(
            store,
            Arc::new(GuestCallFailure::default()),
            false,
        ));
        Box::pin(Self::finish(context, result, future))
    }
}

struct GuestStoreCall<T, F, R> {
    call: F,
    result: oneshot::Sender<wasmtime::Result<R>>,
    context: ReentryContext,
    reentry: Arc<ReentryState<T>>,
    guest_call_failure: Arc<GuestCallFailure>,
    root_admission: Option<RootAdmissionGuard>,
}

#[derive(Default)]
struct GuestCallFailure {
    message: OnceLock<String>,
}

impl GuestCallFailure {
    fn record(&self, error: &wasmtime::Error) {
        let _ = self.message.set(format!("{error:#}"));
    }

    fn message(&self) -> Option<String> {
        self.message.get().cloned()
    }
}

impl<T, F, R> GuestStoreCall<T, F, R>
where
    T: Send + 'static,
    F: for<'a> FnOnce(LegacyGuestScope<'a, T>) -> StoreFuture<'a, R> + Send + 'static,
    R: Send + 'static,
{
    async fn execute<'a>(
        self,
        make_scope: impl FnOnce(Arc<GuestCallFailure>) -> LegacyGuestScope<'a, T>,
    ) -> wasmtime::Result<()> {
        let Self {
            call,
            result,
            context,
            reentry,
            guest_call_failure,
            root_admission,
        } = self;
        let failure_for_scope = Arc::clone(&guest_call_failure);
        let output = scope(context, async move {
            let _active_context = reentry.enter_active_context(context);
            call(make_scope(failure_for_scope)).await
        })
        .await;
        let guest_call_failure = guest_call_failure.message();
        drop(root_admission);
        if let Some(message) = guest_call_failure {
            let output = match output {
                Ok(_) => Err(wasmtime::Error::msg(message.clone())),
                Err(error) => Err(error),
            };
            let _ = result.send(output);
            Err(wasmtime::Error::msg(message))
        } else {
            let _ = result.send(output);
            Ok(())
        }
    }
}

impl<T, F, R> GuestStoreJob<T> for GuestStoreCall<T, F, R>
where
    T: Send + 'static,
    F: for<'a> FnOnce(LegacyGuestScope<'a, T>) -> StoreFuture<'a, R> + Send + 'static,
    R: Send + 'static,
{
    fn run_concurrent(self: Box<Self>, accessor: &Accessor<T>) -> StoreFuture<'_, ()> {
        Box::pin((*self).execute(move |failure| LegacyGuestScope::concurrent(accessor, failure)))
    }

    fn run_sequential(
        self: Box<Self>,
        store: StoreContextMut<'_, T>,
        reentrant: bool,
    ) -> StoreFuture<'_, ()> {
        Box::pin(
            (*self).execute(move |failure| LegacyGuestScope::sequential(store, failure, reentrant)),
        )
    }
}

enum LegacyGuestAccess<'a, T: 'static> {
    Concurrent(&'a Accessor<T>),
    /// The Store is driven one call at a time. `reentrant` is set when the call was routed into a
    /// host import that is already running on the Store.
    Sequential {
        store: StoreContextMut<'a, T>,
        #[cfg_attr(
            not(test),
            expect(dead_code, reason = "tests assert which path routed the call")
        )]
        reentrant: bool,
    },
}

/// Capability available while one synchronous legacy guest call is active.
///
/// Store data may only be borrowed by a synchronous closure. The underlying
/// Wasmtime Store context is never exposed outside this crate.
pub struct LegacyGuestScope<'a, T: 'static> {
    access: LegacyGuestAccess<'a, T>,
    guest_call_failure: Arc<GuestCallFailure>,
}

impl<'a, T> LegacyGuestScope<'a, T>
where
    T: Send + 'static,
{
    const fn concurrent(
        accessor: &'a Accessor<T>,
        guest_call_failure: Arc<GuestCallFailure>,
    ) -> Self {
        Self {
            access: LegacyGuestAccess::Concurrent(accessor),
            guest_call_failure,
        }
    }

    const fn sequential(
        store: StoreContextMut<'a, T>,
        guest_call_failure: Arc<GuestCallFailure>,
        reentrant: bool,
    ) -> Self {
        Self {
            access: LegacyGuestAccess::Sequential { store, reentrant },
            guest_call_failure,
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_reentrant(&self) -> bool {
        matches!(
            self.access,
            LegacyGuestAccess::Sequential {
                reentrant: true,
                ..
            }
        )
    }

    #[cfg(test)]
    pub(crate) const fn accessor(&self) -> Option<&'a Accessor<T>> {
        match &self.access {
            LegacyGuestAccess::Concurrent(accessor) => Some(*accessor),
            LegacyGuestAccess::Sequential { .. } => None,
        }
    }

    pub fn with<R>(&mut self, call: impl for<'store> FnOnce(StoreDataMut<'store, T>) -> R) -> R {
        match &mut self.access {
            LegacyGuestAccess::Concurrent(accessor) => accessor.with(|mut access| {
                call(StoreDataMut {
                    data: access.data_mut(),
                })
            }),
            LegacyGuestAccess::Sequential { store, .. } => call(StoreDataMut {
                data: store.data_mut(),
            }),
        }
    }

    pub async fn call<Params, Return>(
        &mut self,
        function: TypedFunc<Params, Return>,
        params: Params,
    ) -> wasmtime::Result<Return>
    where
        Params: ComponentNamedList + Lower + 'static,
        Return: ComponentNamedList + Lift + 'static,
    {
        if let Some(message) = self.guest_call_failure.message() {
            return Err(wasmtime::Error::msg(message));
        }
        let result = match &mut self.access {
            LegacyGuestAccess::Concurrent(accessor) => {
                function.call_concurrent(&**accessor, params).await
            }
            LegacyGuestAccess::Sequential { store, .. } => {
                function.call_async(store.as_context_mut(), params).await
            }
        };
        if let Err(error) = &result {
            self.guest_call_failure.record(error);
        }
        result
    }

    /// Like [`Self::call`], for exports whose generated `TypedFunc` borrows its arguments and so
    /// cannot be moved into a `'static` job. Takes the untyped `Func` and re-types it here with
    /// owned arguments.
    pub async fn call_func<Params, Return>(
        &mut self,
        function: Func,
        params: Params,
    ) -> wasmtime::Result<Return>
    where
        Params: ComponentNamedList + Lower + 'static,
        Return: ComponentNamedList + Lift + 'static,
    {
        let function = match &self.access {
            LegacyGuestAccess::Concurrent(accessor) => {
                accessor.with(|access| function.typed::<Params, Return>(access))?
            }
            LegacyGuestAccess::Sequential { store, .. } => {
                function.typed::<Params, Return>(store.as_context())?
            }
        };
        self.call(function, params).await
    }

    /// Invokes a synchronous native WIT export on a concurrent store using a dedicated export
    /// worker pool so the concurrent `Accessor` loop and Tokio's blocking pool remain free to
    /// service host imports and reentrant guest callbacks.
    pub async fn call_native_concurrent<R>(
        &mut self,
        call: impl FnOnce() -> wasmtime::Result<R> + Send + 'static,
    ) -> wasmtime::Result<R>
    where
        R: Send + 'static,
    {
        if let Some(message) = self.guest_call_failure.message() {
            return Err(wasmtime::Error::msg(message));
        }
        let result = match &self.access {
            LegacyGuestAccess::Concurrent(_) => {
                let context = ReentryContext::current();
                let driver = SharedDriver::current();
                let (tx, rx) = oneshot::channel();
                let job: NativeExportJob = Box::new(move || {
                    let outcome = catch_unwind(AssertUnwindSafe(move || match context {
                        Some(ctx) => sync_scope(ctx, call),
                        None => call(),
                    }))
                    .unwrap_or_else(|payload| {
                        Err(wasmtime::Error::msg(format!(
                            "Native WIT guest export panicked: {}",
                            panic_message(&*payload)
                        )))
                    });
                    match driver {
                        // A waiting thread of the server may have run the export instead.
                        Some(driver) if inline_host_calls_allowed() => {
                            let _ = driver.submit_blocking(|| tx.send(outcome));
                        }
                        _ => {
                            let _ = tx.send(outcome);
                        }
                    }
                });
                let job = match context {
                    Some(context) => ParkedExportThreads::global().submit(context, job),
                    None => Some(job),
                };
                match job.map_or(Ok(()), |job| NativeExportPool::global().submit(job)) {
                    Ok(()) => rx.await.map_err(|error| {
                        wasmtime::Error::msg(format!("Native WIT guest export failed: {error}"))
                    })?,
                    Err(error) => Err(wasmtime::Error::msg(format!(
                        "Failed to schedule native WIT guest export: {error}"
                    ))),
                }
            }
            LegacyGuestAccess::Sequential { .. } => Err(wasmtime::Error::msg(
                "Concurrent native WIT exports require a concurrent store",
            )),
        };
        if let Err(error) = &result {
            self.guest_call_failure.record(error);
        }
        result
    }
}

pub struct StoreDataMut<'a, T> {
    data: &'a mut T,
}

impl<T> StoreDataMut<'_, T> {
    pub const fn data_mut(&mut self) -> &mut T {
        self.data
    }
}

enum StoreMessage<T> {
    Call(Box<dyn StoreJob<T>>),
    GuestCall(Box<dyn GuestStoreJob<T>>),
    Shutdown {
        job: Box<dyn StoreJob<T>>,
        root_admission: Option<RootAdmissionGuard>,
    },
}

enum ControlMessage {
    Dropped,
    Discarded,
}

type ReentrySender<T> = mpsc::Sender<Box<dyn GuestStoreJob<T>>>;

struct ReentryScope<T> {
    id: u64,
    sender: ReentrySender<T>,
}

type ReentryScopes<T> = HashMap<(u64, u64), Vec<ReentryScope<T>>>;

struct ReentryState<T> {
    next_scope_id: AtomicU64,
    scopes: StdMutex<ReentryScopes<T>>,
    active_contexts: StdMutex<Vec<(u64, ReentryContext)>>,
}

impl<T> ReentryState<T> {
    fn new() -> Self {
        Self {
            next_scope_id: AtomicU64::new(0),
            scopes: StdMutex::new(HashMap::new()),
            active_contexts: StdMutex::new(Vec::new()),
        }
    }

    fn enter_active_context(
        self: &Arc<Self>,
        context: ReentryContext,
    ) -> ActiveContextRegistration<T> {
        let id = self.next_scope_id.fetch_add(1, Ordering::Relaxed);
        self.active_contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((id, context));
        ActiveContextRegistration {
            state: Arc::clone(self),
            id,
        }
    }

    fn current_context(&self) -> Option<ReentryContext> {
        self.active_contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .map(|(_, context)| *context)
    }

    fn has_active_context(&self, context: ReentryContext) -> bool {
        self.active_contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|(_, active)| {
                active.admission_id == context.admission_id && active.chain_id == context.chain_id
            })
    }

    fn remove_active_context(&self, id: u64) {
        let mut contexts = self
            .active_contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = contexts
            .iter()
            .rposition(|(context_id, _)| *context_id == id)
        {
            contexts.remove(index);
        }
    }

    fn register(
        self: &Arc<Self>,
        context: ReentryContext,
    ) -> (
        ReentryRegistration<T>,
        mpsc::Receiver<Box<dyn GuestStoreJob<T>>>,
    ) {
        let scope_id = self.next_scope_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel(REENTRY_QUEUE_CAPACITY);
        let mut scopes = self
            .scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        scopes
            .entry((context.admission_id, context.chain_id))
            .or_default()
            .push(ReentryScope {
                id: scope_id,
                sender,
            });
        (
            ReentryRegistration {
                state: Arc::clone(self),
                admission_id: context.admission_id,
                chain_id: context.chain_id,
                scope_id,
                active: true,
            },
            receiver,
        )
    }

    fn sender_for(&self, context: ReentryContext) -> Option<ReentrySender<T>> {
        let scopes = self
            .scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        scopes
            .get(&(context.admission_id, context.chain_id))
            .and_then(|scopes| scopes.last())
            .map(|scope| scope.sender.clone())
    }

    fn remove(&self, admission_id: u64, chain_id: u64, scope_id: u64) {
        let mut scopes = self
            .scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let chain = (admission_id, chain_id);
        let remove_chain = scopes.get_mut(&chain).is_some_and(|chain_scopes| {
            if let Some(index) = chain_scopes.iter().rposition(|scope| scope.id == scope_id) {
                chain_scopes.remove(index);
            }
            chain_scopes.is_empty()
        });
        if remove_chain {
            scopes.remove(&chain);
        }
    }
}

struct ActiveContextRegistration<T> {
    state: Arc<ReentryState<T>>,
    id: u64,
}

impl<T> Drop for ActiveContextRegistration<T> {
    fn drop(&mut self) {
        self.state.remove_active_context(self.id);
    }
}

struct ReentryRegistration<T> {
    state: Arc<ReentryState<T>>,
    admission_id: u64,
    chain_id: u64,
    scope_id: u64,
    active: bool,
}

impl<T> ReentryRegistration<T> {
    fn close(&mut self) {
        if self.active {
            self.state
                .remove(self.admission_id, self.chain_id, self.scope_id);
            self.active = false;
        }
    }
}

impl<T> Drop for ReentryRegistration<T> {
    fn drop(&mut self) {
        self.close();
    }
}

struct StoreShared<T, P> {
    sender: mpsc::Sender<StoreMessage<T>>,
    accessor_sender: mpsc::UnboundedSender<Box<dyn AccessorJob<T>>>,
    accepting: Arc<AtomicBool>,
    guest_call_failure: Arc<GuestCallFailure>,
    send_gate: Mutex<()>,
    lifecycle: Arc<Lifecycle>,
    reentry: Arc<ReentryState<T>>,
    policy: P,
    spawner: Arc<dyn RuntimeSpawner>,
    mode: StoreMode,
    driver: Arc<SharedDriver>,
}

/// Cloneable submission and observation capability for one Wasmtime Store.
pub struct StoreHandle<T, P> {
    shared: Arc<StoreShared<T, P>>,
}

impl<T, P> Clone for StoreHandle<T, P> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T, P> StoreHandle<T, P>
where
    T: Send + 'static,
    P: StorePolicy,
{
    #[must_use]
    pub fn state(&self) -> DriverState {
        self.shared.lifecycle.state()
    }

    #[must_use]
    pub fn driver_join(&self) -> DriverJoin {
        self.shared.lifecycle.subscribe()
    }

    /// Whether the current thread is polling this Store's driver, as it does during a synchronous
    /// host import. The Store makes no progress until that returns, so blocking on a guest call
    /// here never ends.
    #[must_use]
    pub fn is_driven_by_current_thread(&self) -> bool {
        SharedDriver::current().is_some_and(|driver| Arc::ptr_eq(&driver, &self.shared.driver))
    }

    /// Queues a short synchronous operation on the Store data. Once accepted,
    /// the operation runs even if the caller stops waiting for its result.
    ///
    /// The closure cannot await, so it cannot delay other plugin work beyond its own runtime. Keep
    /// it brief; anything that needs the guest or an async host operation belongs in
    /// [`StoreHandle::call_guest`].
    pub async fn call<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        F: FnOnce(&mut T) -> R + Send + 'static,
        R: Send + 'static,
    {
        let (result, receiver) = oneshot::channel();
        let send_guard = self.shared.send_gate.lock().await;
        self.ensure_accepting("Wasm plugin store is shutting down")?;
        let permit = self
            .shared
            .sender
            .reserve()
            .await
            .map_err(|_| self.terminal_error("Wasm plugin store driver is not running"))?;
        permit.send(StoreMessage::Call(Box::new(StoreCall { call, result })));
        drop(send_guard);

        self.receive_result(receiver, "Wasm plugin store call did not complete")
            .await
    }

    /// Runs an async host operation directly on a concurrent Store's [`Accessor`] event loop.
    ///
    /// Uses a dedicated unbounded channel so native WIT host imports called from inside an active
    /// guest export or from a plugin background thread never deadlock behind queued guest calls or
    /// shutdown draining.
    pub async fn run_with_accessor<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        F: for<'a> FnOnce(&'a Accessor<T>) -> StoreFuture<'a, R> + Send + 'static,
        R: Send + 'static,
    {
        if self.shared.mode != StoreMode::Concurrent {
            return Err(wasmtime::Error::msg(
                "run_with_accessor is only supported on concurrent Wasm plugin stores",
            ));
        }
        let (result, receiver) = oneshot::channel();
        self.shared
            .accessor_sender
            .send(Box::new(AccessorCall { call, result }))
            .map_err(|_| self.terminal_error("Wasm plugin store driver is not running"))?;
        self.receive_result(receiver, "Wasm plugin accessor operation did not complete")
            .await
    }

    /// Synchronous counterpart to [`Self::run_with_accessor`] safe to call from any thread
    /// (including Tokio blocking threads, foreign Tokio runtimes, Rayon workers, and JVM threads)
    /// without calling `Handle::block_on`.
    ///
    /// When called from a native export, the calling thread runs the exports that the operation
    /// causes while it waits.
    pub fn run_with_accessor_blocking<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        F: for<'a> FnOnce(&'a Accessor<T>) -> StoreFuture<'a, R> + Send + 'static,
        R: Send + 'static,
    {
        if self.shared.mode != StoreMode::Concurrent {
            return Err(wasmtime::Error::msg(
                "run_with_accessor_blocking is only supported on concurrent Wasm plugin stores",
            ));
        }
        let caller = NativeCaller::here();
        let (result, receiver) = std::sync::mpsc::sync_channel(1);
        let (parked, done) = ReentryContext::current()
            .map(|context| ParkedExportThreads::global().park(context))
            .unzip();
        let send = || {
            self.shared
                .accessor_sender
                .send(Box::new(BlockingAccessorCall {
                    caller,
                    call,
                    result,
                    done,
                }))
        };
        let sent = if inline_host_calls_allowed() {
            self.shared.driver.submit_blocking(send)
        } else {
            send()
        };
        let sent = sent.map_err(|_| self.terminal_error("Wasm plugin store driver is not running"));
        if let Some(parked) = parked {
            parked.run_exports_until_done();
        }
        sent?;
        receiver.recv().unwrap_or_else(|_| {
            Err(self.terminal_error("Wasm plugin accessor operation did not complete"))
        })
    }

    /// Runs a short synchronous operation on the data of a concurrent Store, like
    /// [`Self::run_with_accessor_blocking`]. Native exports run it without a thread switch.
    pub fn run_with_data_blocking<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        F: FnOnce(&mut T) -> R + Send + 'static,
        R: Send + 'static,
    {
        if self.shared.mode != StoreMode::Concurrent || !inline_data_access_allowed() {
            return self.run_with_accessor_blocking(move |accessor| {
                let output = accessor.with(|mut access| call(access.data_mut()));
                Box::pin(std::future::ready(Ok(output)))
            });
        }
        let caller = NativeCaller::here();
        // SAFETY: `start` gives the driver the data of this handle's Store.
        unsafe {
            self.shared
                .driver
                .with_data(move |data| caller.sync_scope(|| call(data)))
        }
        .ok_or_else(|| self.terminal_error("Wasm plugin store driver is not running"))
    }

    fn ensure_accepting(&self, message: &'static str) -> wasmtime::Result<()> {
        match self.state() {
            DriverState::Failed(error) => Err(wasmtime::Error::msg(format!(
                "Wasm plugin store driver failed: {error}"
            ))),
            DriverState::Stopped => Err(wasmtime::Error::msg(message)),
            _ if self.shared.guest_call_failure.message().is_some() => Err(wasmtime::Error::msg(
                "Wasm plugin store failed during a guest call",
            )),
            _ if self.shared.accepting.load(Ordering::Acquire) => Ok(()),
            _ => Err(wasmtime::Error::msg(message)),
        }
    }

    fn terminal_error(&self, fallback: &'static str) -> wasmtime::Error {
        match self.state() {
            DriverState::Failed(error) => {
                wasmtime::Error::msg(format!("Wasm plugin store driver failed: {error}"))
            }
            DriverState::Stopped => wasmtime::Error::msg("Wasm plugin store driver has stopped"),
            _ => wasmtime::Error::msg(fallback),
        }
    }

    async fn receive_result<R>(
        &self,
        receiver: oneshot::Receiver<wasmtime::Result<R>>,
        fallback: &'static str,
    ) -> wasmtime::Result<R> {
        if let Ok(result) = receiver.await {
            result
        } else {
            let mut join = self.driver_join();
            match join.wait().await {
                Ok(()) => Err(wasmtime::Error::msg(fallback)),
                Err(error) => Err(wasmtime::Error::msg(format!(
                    "Wasm plugin store driver failed: {error}"
                ))),
            }
        }
    }
}

impl<T> StoreHandle<T, LegacySyncReentry>
where
    T: Send + 'static,
{
    /// Queues a synchronous guest call, or routes it through the active host
    /// frame when this Store already appears in the current causal chain.
    pub async fn call_guest<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        F: for<'a> FnOnce(LegacyGuestScope<'a, T>) -> StoreFuture<'a, R> + Send + 'static,
        R: Send + 'static,
    {
        if let Some(message) = self.shared.guest_call_failure.message() {
            return Err(wasmtime::Error::msg(format!(
                "Wasm plugin store failed during a guest call: {message}"
            )));
        }
        let (result, receiver) = oneshot::channel();
        let inherited_context = self.shared.policy.inherited_context();
        let (context, root_admission) = if let Some(context) = inherited_context {
            tracing::trace!(
                wasm_plugin_admission_id = context.admission_id,
                wasm_plugin_chain_id = context.chain_id,
                wasm_plugin_reentry_depth = context.depth,
                "Inherited legacy Wasm plugin root admission"
            );
            // Bug lock-2: an unadmitted chain that already runs in a Store must not queue for
            // another one (its holder may be the admission holder waiting for our Store).
            if context.unadmitted
                && ReentryContext::current().is_some()
                && self.shared.reentry.sender_for(context).is_none()
            {
                return Err(wasmtime::Error::msg(
                    "a plugin cannot be called synchronously from an asynchronous event handler;                      schedule the work on a synchronous task",
                ));
            }
            // A guest at the depth limit could call no host function, which would stop the Store.
            // Only this call may fail when a plugin recurses without end.
            context.child()?;
            (context, None)
        } else {
            self.ensure_accepting("Wasm plugin store is shutting down")?;
            let admission = self.shared.policy.acquire_root().await?;
            (admission.context(), Some(admission))
        };
        let mut job: Box<dyn GuestStoreJob<T>> = Box::new(GuestStoreCall {
            call,
            result,
            context,
            reentry: Arc::clone(&self.shared.reentry),
            guest_call_failure: Arc::clone(&self.shared.guest_call_failure),
            root_admission,
        });

        if let Some(context) = inherited_context
            && let Some(sender) = self.shared.reentry.sender_for(context)
        {
            match sender.send(job).await {
                Ok(()) => {
                    return self
                        .receive_result(receiver, "Wasm plugin guest call did not complete")
                        .await;
                }
                Err(error) => job = error.0,
            }
        }

        let send_guard = self.shared.send_gate.lock().await;
        self.ensure_accepting("Wasm plugin store is shutting down")?;
        let permit = self
            .shared
            .sender
            .reserve()
            .await
            .map_err(|_| self.terminal_error("Wasm plugin store driver is not running"))?;
        permit.send(StoreMessage::GuestCall(job));
        drop(send_guard);

        self.receive_result(receiver, "Wasm plugin guest call did not complete")
            .await
    }

    /// Whether [`Self::call_native_here`] is possible. It is not while this thread runs a driver,
    /// which would stand still during the export.
    #[must_use]
    pub fn can_call_native_here(&self) -> bool {
        self.shared.mode == StoreMode::Concurrent && SharedDriver::current().is_none()
    }

    /// Runs a synchronous native export on the current thread instead of an export thread.
    ///
    /// For threads that block on this future anyway and have a stack as large as that of an export
    /// thread. `prepare` and `finish` use the Store data before and after the export.
    ///
    /// # Errors
    ///
    /// Returns an error if the Store is not usable or the export fails.
    pub async fn call_native_here<A, R>(
        &self,
        prepare: impl FnOnce(&mut T) -> wasmtime::Result<A> + Send + 'static,
        export: impl FnOnce(&A) -> wasmtime::Result<R> + Send,
        finish: impl FnOnce(&mut T, A) -> wasmtime::Result<()> + Send + 'static,
    ) -> wasmtime::Result<R>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        if !self.can_call_native_here() {
            return Err(wasmtime::Error::msg(
                "A native plugin cannot be called from inside a Wasm plugin store driver",
            ));
        }
        let (context, root_admission) =
            if let Some(context) = self.shared.policy.inherited_context() {
                context.child()?;
                (context, None)
            } else {
                let admission = self.shared.policy.acquire_root().await?;
                (admission.context(), Some(admission))
            };
        if root_admission.is_some() {
            self.ensure_accepting("Wasm plugin store is shutting down")?;
        }
        if let Some(message) = self.shared.guest_call_failure.message() {
            return Err(wasmtime::Error::msg(format!(
                "Wasm plugin store failed during a guest call: {message}"
            )));
        }
        let result = direct_export(|| {
            let argument = self.run_with_data_blocking(prepare)??;
            let active_context = self.shared.reentry.enter_active_context(context);
            let result = catch_unwind(AssertUnwindSafe(|| {
                sync_scope(context, || export(&argument))
            }))
            .unwrap_or_else(|payload| {
                Err(wasmtime::Error::msg(format!(
                    "Native WIT guest export panicked: {}",
                    panic_message(&*payload)
                )))
            });
            drop(active_context);
            if let Err(error) = &result {
                self.shared.guest_call_failure.record(error);
            }
            let finished = self.run_with_data_blocking(move |data| finish(data, argument));
            if let Err(error) = &result {
                // A Store does not go on after a failed export.
                let _ = self
                    .shared
                    .accessor_sender
                    .send(Box::new(FailDriver(format!("{error:#}"))));
            }
            result.and_then(|value| finished?.map(|()| value))
        });
        drop(root_admission);
        result
    }

    /// The chain that a host operation of this Store belongs to: the one of the native thread that
    /// called it, else the one of the active guest call (Wasmtime polls the host imports of a
    /// component outside of the guest call's task-local scope).
    #[must_use]
    pub fn active_context(&self) -> Option<ReentryContext> {
        ReentryContext::current().or_else(|| self.shared.reentry.current_context())
    }

    /// Awaits host work in the active guest call's chain with the reentry depth incremented
    ///
    /// For [`StoreMode::Concurrent`] stores. A sequential store runs one guest call at a time, so
    /// guest calls made from the awaited future would queue behind the active one; use
    /// [`StoreHandle::pump_reentry`] there instead
    ///
    /// Host imports are polled by Wasmtime's own event loop, outside the guest call's task-local
    /// scope, so the context has to come from the Store's active-context registry
    /// Without an active guest call, the future runs without adding a reentry context
    ///
    /// # Errors
    ///
    /// Returns an error before polling the future if the reentry depth limit is reached
    pub async fn in_active_context<R>(
        &self,
        future: impl Future<Output = R>,
    ) -> wasmtime::Result<R> {
        let context = self
            .active_context()
            .map(ReentryContext::child)
            .transpose()?;
        Ok(match context {
            Some(context) => scope(context, future).await,
            None => future.await,
        })
    }

    /// Runs synchronous host work on Tokio's blocking pool in the active guest call's chain
    ///
    /// Increments the reentry depth before spawning so callbacks inherit the same chain and
    /// root admission on the blocking thread
    /// Without an active guest call, the operation runs without adding a reentry context
    ///
    /// # Errors
    ///
    /// Returns an error if the reentry depth limit is reached or the blocking task fails
    /// The operation is not spawned when the depth check fails
    pub async fn spawn_blocking_in_active_context<R, F>(&self, operation: F) -> wasmtime::Result<R>
    where
        R: Send + 'static,
        F: FnOnce() -> R + Send + 'static,
    {
        let context = self
            .active_context()
            .map(ReentryContext::child)
            .transpose()?;
        tokio::task::spawn_blocking(move || match context {
            Some(context) => sync_scope(context, operation),
            None => operation(),
        })
        .await
        .map_err(|error| {
            wasmtime::Error::msg(format!(
                "Synchronous Wasm plugin host operation failed: {error}"
            ))
        })
    }

    /// Waits for an outbound host operation while servicing callbacks routed
    /// back into this Store from the active synchronous chain.
    pub async fn pump_reentry<R, S, F>(&self, store: &mut S, future: F) -> wasmtime::Result<R>
    where
        S: AsContextMut<Data = T> + Send,
        F: Future<Output = R> + Send,
    {
        self.ensure_sequential()?;
        let context = self.next_reentry_context()?;
        self.pump_reentry_with_context(store, context, future).await
    }

    /// Pumping only works when guest calls run one at a time. Checked before any work starts, so a
    /// rejected call never runs its operation.
    fn ensure_sequential(&self) -> wasmtime::Result<()> {
        if self.shared.mode == StoreMode::Concurrent {
            return Err(wasmtime::Error::msg(
                "Reentrant callbacks can only be pumped on a sequential Wasm plugin store",
            ));
        }
        Ok(())
    }

    fn next_reentry_context(&self) -> wasmtime::Result<ReentryContext> {
        self.shared
            .reentry
            .current_context()
            .or_else(|| self.shared.policy.inherited_context())
            .ok_or_else(|| {
                wasmtime::Error::msg("Wasm plugin reentry requires an active admitted causal chain")
            })?
            .child()
    }

    async fn pump_reentry_with_context<R, S, F>(
        &self,
        store: &mut S,
        context: ReentryContext,
        future: F,
    ) -> wasmtime::Result<R>
    where
        S: AsContextMut<Data = T> + Send,
        F: Future<Output = R> + Send,
    {
        let (registration, receiver) = self.shared.reentry.register(context);
        Self::pump_registered(store, context, registration, receiver, future).await
    }

    /// Services callbacks routed to `registration` until `future` completes.
    async fn pump_registered<R, S, F>(
        store: &mut S,
        context: ReentryContext,
        mut registration: ReentryRegistration<T>,
        mut receiver: mpsc::Receiver<Box<dyn GuestStoreJob<T>>>,
        future: F,
    ) -> wasmtime::Result<R>
    where
        S: AsContextMut<Data = T> + Send,
        F: Future<Output = R> + Send,
    {
        let scoped_future = scope(context, future);
        tokio::pin!(scoped_future);

        let output = loop {
            tokio::select! {
                Some(job) = receiver.recv() => {
                    job.run_sequential(store.as_context_mut(), true).await?;
                }
                output = &mut scoped_future => break output,
            }
        };

        registration.close();
        receiver.close();
        while let Ok(job) = receiver.try_recv() {
            job.run_sequential(store.as_context_mut(), true).await?;
        }
        Ok(output)
    }

    /// Runs synchronous host work through the injected blocking spawner while
    /// the active Store continues servicing reentrant callbacks.
    pub async fn pump_blocking<R, S, F>(&self, store: &mut S, operation: F) -> wasmtime::Result<R>
    where
        R: Send + 'static,
        S: AsContextMut<Data = T> + Send,
        F: FnOnce() -> R + Send + 'static,
    {
        self.ensure_sequential()?;
        let context = self.next_reentry_context()?;
        // Register before spawning: the operation may route a callback into
        // this Store before this task polls again, and an unregistered
        // callback would queue behind the guest call that is waiting for it.
        let (registration, reentry_receiver) = self.shared.reentry.register(context);
        let (result, receiver) = oneshot::channel();
        self.shared
            .spawner
            .spawn_blocking(Box::new(move || {
                let output = catch_unwind(AssertUnwindSafe(|| sync_scope(context, operation)))
                    .map_err(|payload| panic_message(payload.as_ref()));
                let _ = result.send(output);
            }))
            .map_err(|error| {
                wasmtime::Error::msg(format!(
                    "Failed to spawn synchronous Wasm plugin host operation: {error}"
                ))
            })?;

        Self::pump_registered(store, context, registration, reentry_receiver, receiver)
            .await?
            .map_err(|_| {
                wasmtime::Error::msg("Synchronous Wasm plugin host operation did not complete")
            })?
            .map_err(|message| {
                wasmtime::Error::msg(format!(
                    "Synchronous Wasm plugin host operation panicked: {message}"
                ))
            })
    }
}

/// Non-cloneable owner of one Store driver's lifecycle capability.
pub struct StoreExecutor<T: 'static, P>
where
    P: StorePolicy,
{
    handle: StoreHandle<T, P>,
    control: mpsc::UnboundedSender<ControlMessage>,
    terminal_admitted: AtomicBool,
}

impl<T, P> StoreExecutor<T, P>
where
    T: Send + 'static,
    P: StorePolicy,
{
    pub async fn start(
        store: Store<T>,
        policy: P,
        spawner: Arc<dyn RuntimeSpawner>,
        mode: StoreMode,
    ) -> wasmtime::Result<Self> {
        let (sender, receiver) = mpsc::channel(STORE_QUEUE_CAPACITY);
        let (accessor_sender, accessor_receiver) = mpsc::unbounded_channel();
        let (control, control_receiver) = mpsc::unbounded_channel();
        let lifecycle = Lifecycle::new();
        let accepting = Arc::new(AtomicBool::new(true));
        let guest_call_failure = Arc::new(GuestCallFailure::default());
        let driver = SharedDriver::new();
        let shared = Arc::new(StoreShared {
            sender,
            accessor_sender,
            accepting: Arc::clone(&accepting),
            guest_call_failure,
            send_gate: Mutex::new(()),
            lifecycle: Arc::clone(&lifecycle),
            reentry: Arc::new(ReentryState::new()),
            policy,
            spawner: Arc::clone(&spawner),
            mode,
            driver: Arc::clone(&driver),
        });
        let (ready_sender, ready) = oneshot::channel();
        let policy_name = P::NAME;
        let task_guard = DriverTaskGuard::new(Arc::clone(&lifecycle), accepting);

        tracing::debug!(
            wasm_plugin_policy = policy_name,
            "Starting Wasm plugin store driver"
        );

        let shared_driver = Arc::clone(&driver);
        driver.set_future(Box::pin(async move {
            let mut task_guard = task_guard;
            let lifecycle = Arc::clone(&task_guard.lifecycle);
            run_driver(
                store,
                DriverInbox {
                    receiver,
                    accessor_receiver,
                    control: control_receiver,
                },
                lifecycle,
                ready_sender,
                policy_name,
                mode,
                shared_driver,
            )
            .await;
            task_guard.disarm();
        }));
        spawner.spawn(Box::pin(driver.run())).map_err(|error| {
            let error = Arc::new(DriverError::new(format!(
                "Failed to spawn Wasm plugin store driver: {error}"
            )));
            lifecycle.transition(DriverState::Failed(Arc::clone(&error)));
            wasmtime::Error::msg(error.to_string())
        })?;

        if ready.await.is_err() {
            let mut join = lifecycle.subscribe();
            return match join.wait().await {
                Ok(()) => Err(wasmtime::Error::msg(
                    "Wasm plugin store driver stopped before becoming ready",
                )),
                Err(error) => Err(wasmtime::Error::msg(format!(
                    "Wasm plugin store driver failed before becoming ready: {error}"
                ))),
            };
        }

        Ok(Self {
            handle: StoreHandle { shared },
            control,
            terminal_admitted: AtomicBool::new(false),
        })
    }

    #[must_use]
    pub fn handle(&self) -> StoreHandle<T, P> {
        self.handle.clone()
    }

    #[must_use]
    pub fn driver_join(&self) -> DriverJoin {
        self.handle.driver_join()
    }

    fn claim_terminal(&self) -> bool {
        self.terminal_admitted
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Stops admission and drains accepted work without running a final Store
    /// operation.
    ///
    /// This is intended for a Store whose owner was prepared but never admitted
    /// to its higher-level lifecycle. Dropping an executor without either
    /// calling this method or completing [`Self::shutdown`] remains an error.
    pub fn discard(&self) {
        if !self.claim_terminal() {
            return;
        }

        self.handle.shared.accepting.store(false, Ordering::Release);

        let _ = self.control.send(ControlMessage::Discarded);
    }
}

impl<T> StoreExecutor<T, LegacySyncReentry>
where
    T: Send + 'static,
{
    /// Stops admission, drains accepted work, runs one final Store operation,
    /// drains Wasmtime tasks, and drops the Store.
    pub async fn shutdown<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        F: for<'a> FnOnce(LegacyGuestScope<'a, T>) -> StoreFuture<'a, R> + Send + 'static,
        R: Send + 'static,
    {
        let (result, receiver) = oneshot::channel();
        self.handle
            .ensure_accepting("Wasm plugin store is already shutting down")?;
        let inherited_context = self.handle.shared.policy.inherited_context();
        let (context, root_admission) = if let Some(context) = inherited_context {
            if self.handle.shared.reentry.has_active_context(context) {
                return Err(wasmtime::Error::msg(
                    "Cannot shut down a Wasm plugin store while it is active in the current causal chain",
                ));
            }
            tracing::trace!(
                wasm_plugin_admission_id = context.admission_id,
                wasm_plugin_chain_id = context.chain_id,
                wasm_plugin_reentry_depth = context.depth,
                "Inherited legacy Wasm plugin root admission"
            );
            (context, None)
        } else {
            let admission = self.handle.shared.policy.acquire_root().await?;
            (admission.context(), Some(admission))
        };
        let send_guard = self.handle.shared.send_gate.lock().await;
        self.handle
            .ensure_accepting("Wasm plugin store is already shutting down")?;
        let permit = self.handle.shared.sender.reserve().await.map_err(|_| {
            self.handle
                .terminal_error("Wasm plugin store driver is not running")
        })?;

        if !self.claim_terminal() {
            drop(permit);
            return Err(wasmtime::Error::msg(
                "Already shutting down wasm plugin store",
            ));
        }

        self.handle.shared.accepting.store(false, Ordering::Release);

        permit.send(StoreMessage::Shutdown {
            job: Box::new(ShutdownStoreCall {
                call,
                result,
                context,
            }),
            root_admission,
        });
        drop(send_guard);

        let result = receiver.await;
        let mut join = self.driver_join();
        let terminal = join.wait().await;
        reconcile_shutdown_result(result, terminal)
    }
}

pub fn reconcile_shutdown_result<R>(
    result: Result<wasmtime::Result<R>, oneshot::error::RecvError>,
    terminal: Result<(), Arc<DriverError>>,
) -> wasmtime::Result<R> {
    match (result, terminal) {
        (Ok(Err(error)), _) => Err(error),
        (Ok(Ok(value)), Ok(())) => Ok(value),
        (Ok(Ok(_)) | Err(_), Err(error)) => Err(wasmtime::Error::msg(format!(
            "Wasm plugin store driver failed: {error}"
        ))),
        (Err(_), Ok(())) => Err(wasmtime::Error::msg(
            "Wasm plugin store shutdown did not complete",
        )),
    }
}

impl<T, P> Deref for StoreExecutor<T, P>
where
    P: StorePolicy,
{
    type Target = StoreHandle<T, P>;

    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}

impl<T, P> Drop for StoreExecutor<T, P>
where
    P: StorePolicy,
{
    fn drop(&mut self) {
        if self.terminal_admitted.load(Ordering::Acquire)
            || !self.handle.shared.accepting.swap(false, Ordering::AcqRel)
        {
            return;
        }

        let _ = self.control.send(ControlMessage::Dropped);
    }
}

pub type LegacyStore<T> = StoreExecutor<T, LegacySyncReentry>;

fn control_result(message: Option<&ControlMessage>) -> wasmtime::Result<()> {
    match message {
        Some(ControlMessage::Dropped) => Err(wasmtime::Error::msg(
            "Wasm plugin store lifecycle control was dropped before shutdown",
        )),
        Some(ControlMessage::Discarded) => Ok(()),
        None => Err(wasmtime::Error::msg(
            "Wasm plugin store submission channel closed before shutdown",
        )),
    }
}

/// The channels a store driver receives its work on.
struct DriverInbox<T> {
    receiver: mpsc::Receiver<StoreMessage<T>>,
    accessor_receiver: mpsc::UnboundedReceiver<Box<dyn AccessorJob<T>>>,
    control: mpsc::UnboundedReceiver<ControlMessage>,
}

async fn run_driver<T>(
    store: Store<T>,
    inbox: DriverInbox<T>,
    lifecycle: Arc<Lifecycle>,
    ready: oneshot::Sender<()>,
    policy_name: &'static str,
    mode: StoreMode,
    driver: Arc<SharedDriver>,
) where
    T: Send + 'static,
{
    match mode {
        StoreMode::Concurrent => {
            run_concurrent_driver(store, inbox, lifecycle, ready, policy_name, driver).await;
        }
        StoreMode::Sequential => {
            let DriverInbox {
                receiver,
                accessor_receiver,
                control,
            } = inbox;
            drop(accessor_receiver);
            run_sequential_driver(store, receiver, control, lifecycle, ready, policy_name).await;
        }
    }
}

async fn run_sequential_driver<T>(
    mut store: Store<T>,
    mut receiver: mpsc::Receiver<StoreMessage<T>>,
    mut control: mpsc::UnboundedReceiver<ControlMessage>,
    lifecycle: Arc<Lifecycle>,
    ready: oneshot::Sender<()>,
    policy_name: &'static str,
) where
    T: Send + 'static,
{
    lifecycle.transition(DriverState::Accepting);
    let _ = ready.send(());

    let result = drive_store(&mut store, &mut receiver, &mut control, &lifecycle).await;
    drop(store);

    match result {
        Ok(()) => lifecycle.transition(DriverState::Stopped),
        Err(error) => {
            let error = Arc::new(DriverError::new(format!("{error:#}")));
            tracing::error!(
                %error,
                wasm_plugin_policy = policy_name,
                "Wasm plugin store driver stopped"
            );
            lifecycle.transition(DriverState::Failed(error));
        }
    }
}

/// Outcome of handling one queued message.
enum Step {
    Continue,
    /// A shutdown job ran; the driver stops with its result.
    Finished(wasmtime::Result<()>),
}

async fn run_sequential_message<T>(
    store: &mut Store<T>,
    message: StoreMessage<T>,
    lifecycle: &Lifecycle,
) -> wasmtime::Result<Step>
where
    T: Send + 'static,
{
    match message {
        StoreMessage::Call(job) => job.run_sequential(store.as_context_mut()).await?,
        StoreMessage::GuestCall(job) => job.run_sequential(store.as_context_mut(), false).await?,
        StoreMessage::Shutdown {
            job,
            root_admission,
        } => {
            lifecycle.transition(DriverState::Stopping);
            let result = job.run_sequential(store.as_context_mut()).await;
            drop(root_admission);
            return Ok(Step::Finished(result));
        }
    }
    Ok(Step::Continue)
}

async fn drive_store<T>(
    store: &mut Store<T>,
    receiver: &mut mpsc::Receiver<StoreMessage<T>>,
    control: &mut mpsc::UnboundedReceiver<ControlMessage>,
    lifecycle: &Lifecycle,
) -> wasmtime::Result<()>
where
    T: Send + 'static,
{
    loop {
        let message = tokio::select! {
            biased;
            Some(control_message) = control.recv() => {
                lifecycle.transition(DriverState::Draining);
                receiver.close();
                while let Some(message) = receiver.recv().await {
                    if let Step::Finished(result) =
                        run_sequential_message(store, message, lifecycle).await?
                    {
                        return result;
                    }
                }
                lifecycle.transition(DriverState::Stopping);
                return control_result(Some(&control_message));
            }
            message = receiver.recv() => message,
        };
        let Some(message) = message else {
            lifecycle.transition(DriverState::Draining);
            // The owner may have closed the submission channel while its control signal is still pending
            let control_message = control.recv().await;
            lifecycle.transition(DriverState::Stopping);
            return control_result(control_message.as_ref());
        };

        if matches!(message, StoreMessage::Shutdown { .. }) {
            lifecycle.transition(DriverState::Draining);
            receiver.close();
        }
        if let Step::Finished(result) = run_sequential_message(store, message, lifecycle).await? {
            return result;
        }
    }
}

/// How long a stopping Store waits for tasks its guest left running (a loop that never ends
/// would otherwise keep the server from stopping).
const GUEST_TASK_GRACE: Duration = Duration::from_secs(5);
/// How long a stopping Store waits for the guest calls that were accepted before the stop.
const ACTIVE_CALL_GRACE: Duration = Duration::from_secs(60);

/// Waits for the tasks the guest started, at most [`GUEST_TASK_GRACE`]. Those still running end
/// with the Store.
async fn finish_guest_tasks<T: Send + 'static>(accessor: &Accessor<T>) {
    let finished = poll_fn(|cx| accessor.poll_no_interesting_tasks(cx));
    if tokio::time::timeout(GUEST_TASK_GRACE, finished)
        .await
        .is_err()
    {
        tracing::warn!(
            "A plugin still runs tasks {} s after it was unloaded; they are stopped now",
            GUEST_TASK_GRACE.as_secs()
        );
    }
}

async fn drain_active_calls_with_accessor<T: Send + 'static>(
    accessor: &Accessor<T>,
    active_calls: &mut FuturesUnordered<wasmtime::component::JoinHandle>,
    accessor_receiver: &mut mpsc::UnboundedReceiver<Box<dyn AccessorJob<T>>>,
) -> wasmtime::Result<()> {
    let deadline = tokio::time::sleep(ACTIVE_CALL_GRACE);
    tokio::pin!(deadline);
    while !active_calls.is_empty() {
        tokio::select! {
            biased;
            () = &mut deadline => {
                tracing::warn!(
                    "{} calls into a plugin are still running {} s after it began to stop; not \
                     waiting for them any longer",
                    active_calls.len(),
                    ACTIVE_CALL_GRACE.as_secs()
                );
                return Ok(());
            }
            Some(()) = active_calls.next() => {}
            Some(accessor_job) = accessor_receiver.recv() => {
                active_calls.push(
                    accessor.spawn(async move |accessor| accessor_job.run(accessor).await)?,
                );
            }
        }
    }
    Ok(())
}

async fn run_shutdown_with_accessor<T: Send + 'static>(
    accessor: &Accessor<T>,
    active_calls: &mut FuturesUnordered<wasmtime::component::JoinHandle>,
    accessor_receiver: &mut mpsc::UnboundedReceiver<Box<dyn AccessorJob<T>>>,
    job: Box<dyn StoreJob<T>>,
) -> wasmtime::Result<()> {
    let shutdown_fut = job.run_concurrent(accessor);
    tokio::pin!(shutdown_fut);
    let result = loop {
        tokio::select! {
            res = &mut shutdown_fut => break res,
            Some(()) = active_calls.next(), if !active_calls.is_empty() => {}
            Some(accessor_job) = accessor_receiver.recv() => {
                active_calls.push(
                    accessor.spawn(async move |accessor| accessor_job.run(accessor).await)?,
                );
            }
        }
    };
    drain_active_calls_with_accessor(accessor, active_calls, accessor_receiver).await?;
    result
}

#[allow(clippy::too_many_lines)]
async fn run_concurrent_driver<T>(
    mut store: Store<T>,
    inbox: DriverInbox<T>,
    lifecycle: Arc<Lifecycle>,
    ready: oneshot::Sender<()>,
    policy_name: &'static str,
    driver: Arc<SharedDriver>,
) where
    T: Send + 'static,
{
    let DriverInbox {
        mut receiver,
        mut accessor_receiver,
        mut control,
    } = inbox;
    let loop_lifecycle = Arc::clone(&lifecycle);
    let result = store
        .run_concurrent(async move |accessor| -> wasmtime::Result<()> {
            accessor.with(|mut access| driver.set_data(std::ptr::from_mut(access.data_mut())));
            loop_lifecycle.transition(DriverState::Accepting);
            let _ = ready.send(());
            let mut active_calls = FuturesUnordered::new();

            loop {
                let message = tokio::select! {
                    Some(()) = active_calls.next(), if !active_calls.is_empty() => {
                        continue;
                    }
                    Some(control_message) = control.recv() => {
                        loop_lifecycle.transition(DriverState::Draining);
                        receiver.close();
                        loop {
                            let message = tokio::select! {
                                Some(()) = active_calls.next(), if !active_calls.is_empty() => {
                                    continue;
                                }
                                Some(accessor_job) = accessor_receiver.recv() => {
                                    active_calls.push(
                                        accessor.spawn(async move |accessor| accessor_job.run(accessor).await)?,
                                    );
                                    continue;
                                }
                                message = receiver.recv() => message,
                            };
                            let Some(message) = message else {
                                break;
                            };
                            match message {
                                StoreMessage::Call(job) => {
                                    job.run_concurrent(accessor).await?;
                                }
                                StoreMessage::GuestCall(job) => {
                                    active_calls.push(accessor.spawn(async move |accessor| job.run_concurrent(accessor).await)?);
                                }
                                StoreMessage::Shutdown {
                                    job,
                                    root_admission,
                                } => {
                                    drain_active_calls_with_accessor(accessor, &mut active_calls, &mut accessor_receiver).await?;
                                    loop_lifecycle.transition(DriverState::Stopping);
                                    let result = run_shutdown_with_accessor(accessor, &mut active_calls, &mut accessor_receiver, job).await;
                                    finish_guest_tasks(accessor).await;
                                    drop(root_admission);
                                    return result;
                                }
                            }
                        }
                        drain_active_calls_with_accessor(accessor, &mut active_calls, &mut accessor_receiver).await?;
                        loop_lifecycle.transition(DriverState::Stopping);
                        finish_guest_tasks(accessor).await;
                        return control_result(Some(&control_message));
                    }
                    Some(accessor_job) = accessor_receiver.recv() => {
                        active_calls.push(
                            accessor.spawn(async move |accessor| accessor_job.run(accessor).await)?,
                        );
                        continue;
                    }
                    message = receiver.recv() => message,
                };
                let Some(message) = message else {
                    loop_lifecycle.transition(DriverState::Draining);
                    drain_active_calls_with_accessor(accessor, &mut active_calls, &mut accessor_receiver).await?;
                    // The owner may have closed the submission channel while its control signal is still pending
                    let control_message = control.recv().await;
                    loop_lifecycle.transition(DriverState::Stopping);
                    finish_guest_tasks(accessor).await;
                    return control_result(control_message.as_ref());
                };

                match message {
                    StoreMessage::Call(job) => {
                        job.run_concurrent(accessor).await?;
                    }
                    StoreMessage::GuestCall(job) => {
                        active_calls.push(accessor.spawn(async move |accessor| job.run_concurrent(accessor).await)?);
                    }
                    StoreMessage::Shutdown {
                        job,
                        root_admission,
                    } => {
                        loop_lifecycle.transition(DriverState::Draining);
                        receiver.close();
                        drain_active_calls_with_accessor(accessor, &mut active_calls, &mut accessor_receiver).await?;
                        loop_lifecycle.transition(DriverState::Stopping);
                        let result = run_shutdown_with_accessor(accessor, &mut active_calls, &mut accessor_receiver, job).await;
                        finish_guest_tasks(accessor).await;
                        drop(root_admission);
                        return result;
                    }
                }
            }
        })
        .await;
    drop(store);

    match result {
        Ok(Ok(())) => lifecycle.transition(DriverState::Stopped),
        Ok(Err(error)) | Err(error) => {
            let error = Arc::new(DriverError::new(error.to_string()));
            tracing::error!(
                %error,
                wasm_plugin_policy = policy_name,
                "Wasm plugin store driver stopped"
            );
            lifecycle.transition(DriverState::Failed(error));
        }
    }
}

struct DriverTaskGuard {
    lifecycle: Arc<Lifecycle>,
    accepting: Arc<AtomicBool>,
    armed: bool,
}

impl DriverTaskGuard {
    const fn new(lifecycle: Arc<Lifecycle>, accepting: Arc<AtomicBool>) -> Self {
        Self {
            lifecycle,
            accepting,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.accepting.store(false, Ordering::Release);
        self.armed = false;
    }
}

impl Drop for DriverTaskGuard {
    fn drop(&mut self) {
        if self.armed {
            self.accepting.store(false, Ordering::Release);
            self.lifecycle
                .transition(DriverState::Failed(Arc::new(DriverError::new(
                    "Wasm plugin store driver task ended without reporting a terminal state",
                ))));
        }
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload.downcast_ref::<&str>().map_or_else(
        || {
            payload
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_else(|| "unknown panic payload".to_owned())
        },
        |message| (*message).to_owned(),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::sync::Arc;

    use tokio::{
        sync::{mpsc, oneshot},
        time::{Duration, timeout},
    };
    use wasmtime::{Config, Engine, Store};

    use super::{
        ControlMessage, DriverInbox, DriverState, Lifecycle, ParkedExportThreads, ReentryContext,
        StoreMode, run_driver,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn submission_close_waits_for_owner_control() {
        for mode in [StoreMode::Sequential, StoreMode::Concurrent] {
            submission_close_waits_for_owner_control_in(mode).await;
        }
    }

    async fn submission_close_waits_for_owner_control_in(mode: StoreMode) {
        let mut config = Config::new();
        config.wasm_component_model(true);
        if mode == StoreMode::Concurrent {
            config.wasm_component_model_async(true);
        }
        config.concurrency_support(mode == StoreMode::Concurrent);
        let engine = Engine::new(&config).expect("test engine");
        let store = Store::new(&engine, ());
        let (sender, receiver) = mpsc::channel(1);
        let (_accessor_sender, accessor_receiver) = mpsc::unbounded_channel();
        let (control_sender, control_receiver) = mpsc::unbounded_channel();
        let lifecycle = Lifecycle::new();
        let (ready_sender, ready) = oneshot::channel();
        let driver = tokio::spawn(run_driver(
            store,
            DriverInbox {
                receiver,
                accessor_receiver,
                control: control_receiver,
            },
            Arc::clone(&lifecycle),
            ready_sender,
            "test",
            mode,
            crate::inline::SharedDriver::new(),
        ));

        timeout(Duration::from_secs(10), async {
            ready.await.expect("driver should become ready");
            drop(sender);
            while lifecycle.state() != DriverState::Draining {
                tokio::task::yield_now().await;
            }
            assert!(control_sender.send(ControlMessage::Dropped).is_ok());
            driver.await.expect("driver task should finish");
        })
        .await
        .expect("owner control should stop the driver");

        let mut join = lifecycle.subscribe();
        let error = join
            .wait()
            .await
            .expect_err("owner drop should fail the driver");
        assert!(error.to_string().contains("control was dropped"));
    }

    struct HandleSpawner(tokio::runtime::Handle);

    impl crate::RuntimeSpawner for HandleSpawner {
        fn spawn(&self, task: crate::SpawnFuture) -> Result<(), crate::SpawnError> {
            drop(self.0.spawn(task));
            Ok(())
        }

        fn spawn_blocking(
            &self,
            task: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<(), crate::SpawnError> {
            drop(self.0.spawn_blocking(task));
            Ok(())
        }
    }

    async fn start_concurrent_store() -> crate::StoreExecutor<(), crate::LegacySyncReentry> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.wasm_component_model_async(true);
        config.concurrency_support(true);
        let engine = Engine::new(&config).expect("test engine");
        crate::StoreExecutor::start(
            Store::new(&engine, ()),
            crate::LegacySyncReentry::new(),
            Arc::new(HandleSpawner(tokio::runtime::Handle::current())),
            StoreMode::Concurrent,
        )
        .await
        .expect("start concurrent store")
    }

    /// A plugin that holds a lock while it calls the host must be able to handle the event that
    /// this host call fires, so the nested export has to run on the thread that owns the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_the_thread_that_polls_a_store_is_its_driver() {
        let first = start_concurrent_store().await;
        let second = start_concurrent_store().await;
        let (first_handle, second_handle) = (first.handle(), second.handle());

        let during_call = first
            .call(move |()| {
                (
                    first_handle.is_driven_by_current_thread(),
                    second_handle.is_driven_by_current_thread(),
                )
            })
            .await
            .expect("call should complete");

        assert_eq!(during_call, (true, false));
        assert!(!first.is_driven_by_current_thread());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nested_native_export_runs_on_the_thread_waiting_for_the_host() {
        let executor = start_concurrent_store().await;
        let handle = executor.handle();

        let (outer, nested, root) = timeout(
            Duration::from_secs(10),
            executor.call_guest(move |mut guest| {
                Box::pin(async move {
                    guest
                        .call_native_concurrent(move || {
                            let outer = std::thread::current().id();
                            let store = handle.clone();
                            let nested = handle.run_with_accessor_blocking(move |_| {
                                Box::pin(async move {
                                    let guest_store = store.clone();
                                    store
                                        .in_active_context(guest_store.call_guest(|mut guest| {
                                            Box::pin(async move {
                                                guest
                                                    .call_native_concurrent(|| {
                                                        Ok(std::thread::current().id())
                                                    })
                                                    .await
                                            })
                                        }))
                                        .await?
                                })
                            })?;
                            Ok((outer, nested, ReentryContext::current()))
                        })
                        .await
                })
            }),
        )
        .await
        .expect("nested native export must not deadlock")
        .expect("nested native export should succeed");
        assert_eq!(outer, nested);

        let context = root.expect("a native export runs in a causal chain");
        assert!(
            ParkedExportThreads::global()
                .submit(context, Box::new(|| ()))
                .is_some(),
            "no thread may stay registered after its host import returned"
        );
        executor
            .shutdown(|_| Box::pin(async { Ok(()) }))
            .await
            .expect("shutdown store");
    }

    /// Exports on the threads of their events and on export threads, with host operations that
    /// finish at once, that wait, and that cause another export.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exports_from_many_threads_share_a_store() {
        const THREADS: usize = 4;
        const CALLS: usize = 300;

        let executor = start_concurrent_store().await;
        let runtime = tokio::runtime::Handle::current();
        let export = |handle: super::StoreHandle<(), crate::LegacySyncReentry>| {
            let here = std::thread::current().id();
            handle.run_with_data_blocking(|()| ())?;
            handle.run_with_accessor_blocking(|_| Box::pin(async { Ok(()) }))?;
            let store = handle.clone();
            let nested = handle.run_with_accessor_blocking(move |_| {
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    let guest_store = store.clone();
                    store
                        .in_active_context(guest_store.call_guest(|mut guest| {
                            Box::pin(async move {
                                guest
                                    .call_native_concurrent(|| Ok(std::thread::current().id()))
                                    .await
                            })
                        }))
                        .await?
                })
            })?;
            assert_eq!(here, nested);
            Ok(())
        };
        let threads: Vec<_> = (0..THREADS)
            .map(|thread| {
                let handle = executor.handle();
                let runtime = runtime.clone();
                std::thread::spawn(move || {
                    for _ in 0..CALLS {
                        let store = handle.clone();
                        if thread % 2 == 0 {
                            let here = std::thread::current().id();
                            runtime.block_on(handle.call_native_here(
                                |()| Ok(()),
                                |()| {
                                    assert_eq!(here, std::thread::current().id());
                                    export(store)
                                },
                                |(), ()| Ok(()),
                            ))
                        } else {
                            runtime.block_on(handle.call_guest(move |mut guest| {
                                Box::pin(async move {
                                    guest.call_native_concurrent(move || export(store)).await
                                })
                            }))
                        }
                        .expect("export should succeed");
                    }
                })
            })
            .collect();
        timeout(
            Duration::from_secs(60),
            tokio::task::spawn_blocking(|| {
                for thread in threads {
                    thread.join().expect("export thread");
                }
            }),
        )
        .await
        .expect("exports must not deadlock")
        .expect("join threads");
        timeout(
            Duration::from_secs(10),
            executor.shutdown(|_| Box::pin(async { Ok(()) })),
        )
        .await
        .expect("shutdown must not hang")
        .expect("shutdown store");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[expect(
        clippy::panic,
        reason = "the test is about a host operation that panics"
    )]
    async fn panic_of_a_direct_host_operation_stops_the_store() {
        let executor = start_concurrent_store().await;
        let handle = executor.handle();
        let runtime = tokio::runtime::Handle::current();
        let result = tokio::task::spawn_blocking(move || {
            runtime.block_on(handle.call_native_here(
                |()| Ok(()),
                |()| handle.run_with_data_blocking(|()| panic!("host operation")),
                |(), ()| Ok(()),
            ))
        })
        .await
        .expect("the panic must not leave the store");
        assert!(result.is_err());
        timeout(Duration::from_secs(10), executor.driver_join().wait())
            .await
            .expect("driver must end")
            .expect_err("driver must be marked as failed");
    }

    /// A host operation belongs to the chain of the native thread that calls it, whether it runs
    /// on that thread or on the driver, and to none if the thread has none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_operations_run_in_the_chain_of_the_calling_thread() {
        let executor = start_concurrent_store().await;
        let handle = executor.handle();
        let runtime = tokio::runtime::Handle::current();
        let seen = || (crate::native_host_call_here(), ReentryContext::current());
        let chainless = executor.handle();
        let (here, inline, queued, other) = tokio::task::spawn_blocking(move || {
            runtime.block_on(handle.call_native_here(
                |()| Ok(()),
                |()| {
                    let here = ReentryContext::current();
                    let inline = handle.run_with_data_blocking(move |()| seen())?;
                    let queued = handle.run_with_accessor_blocking(move |_| {
                        Box::pin(async move {
                            tokio::task::yield_now().await;
                            Ok(seen())
                        })
                    })?;
                    // A thread of the plugin's own, while the export is active in the Store.
                    let other = std::thread::spawn(move || {
                        chainless.run_with_data_blocking(move |()| seen())
                    })
                    .join()
                    .expect("plugin thread")?;
                    Ok((here, inline, queued, other))
                },
                |(), ()| Ok(()),
            ))
        })
        .await
        .expect("join caller")
        .expect("export");
        assert!(here.is_some());
        assert_eq!(inline, (true, here));
        assert_eq!(queued, (true, here));
        assert_eq!(other, (true, None));
        assert!(!crate::native_host_call_here());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_direct_export_stops_the_store() {
        let executor = start_concurrent_store().await;
        let handle = executor.handle();
        let runtime = tokio::runtime::Handle::current();
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finish = Arc::clone(&finished);
        let (first, second) = tokio::task::spawn_blocking(move || {
            let first = runtime.block_on(handle.call_native_here(
                |()| Ok(()),
                |()| Err::<(), _>(wasmtime::Error::msg("export failed")),
                move |(), ()| {
                    finish.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                },
            ));
            let second = runtime.block_on(handle.call_native_here(
                |()| Ok(()),
                |()| Ok(()),
                |(), ()| Ok(()),
            ));
            (first, second)
        })
        .await
        .expect("join caller");
        assert!(first.is_err());
        assert!(second.is_err(), "a failed store must not run more exports");
        assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
        let error = timeout(Duration::from_secs(10), executor.driver_join().wait())
            .await
            .expect("driver must end")
            .expect_err("driver must be marked as failed");
        assert!(error.to_string().contains("export failed"));
    }

    /// What a thread does as a driver must not look like part of what it was doing before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn driver_is_separate_from_the_thread_that_runs_it() {
        thread_local! {
            static STATE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        crate::isolate_thread_state(|count| STATE.replace(count));

        let executor = start_concurrent_store().await;
        let other = start_concurrent_store().await;
        let handle = executor.handle();
        let other_handle = other.handle();
        let (here, inside, after) = timeout(
            Duration::from_secs(10),
            executor.call_guest(move |mut guest| {
                Box::pin(async move {
                    guest
                        .call_native_concurrent(move || {
                            STATE.set(1);
                            let here = std::thread::current().id();
                            let inside = handle.run_with_accessor_blocking(move |_| {
                                Box::pin(async move {
                                    Ok((
                                        std::thread::current().id(),
                                        STATE.get(),
                                        other_handle.can_call_native_here(),
                                    ))
                                })
                            })?;
                            Ok((here, inside, STATE.replace(0)))
                        })
                        .await
                })
            }),
        )
        .await
        .expect("export must not deadlock")
        .expect("export should succeed");
        assert_eq!(inside, (here, 0, false));
        assert_eq!(after, 1);
        assert!(other.can_call_native_here());
    }

    #[test]
    fn native_concurrent_export_does_not_deadlock_single_blocking_thread() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("single-blocking-thread test runtime");

        runtime.block_on(async {
            let executor = start_concurrent_store().await;
            let handle = executor.handle();

            // Simulate a concurrent native export that blocks waiting on a host import which
            // itself requires Tokio's single blocking worker.
            let result = timeout(
                Duration::from_secs(5),
                executor.call_guest(move |mut guest| {
                    Box::pin(async move {
                        guest
                            .call_native_concurrent(move || {
                                handle.run_with_accessor_blocking(|_| {
                                    Box::pin(async {
                                        tokio::task::spawn_blocking(|| 42u32)
                                            .await
                                            .map_err(wasmtime::Error::msg)
                                    })
                                })
                            })
                            .await
                    })
                }),
            )
            .await
            .expect("native export must not deadlock when max_blocking_threads == 1")
            .expect("native export should succeed");
            assert_eq!(result, 42);
            executor
                .shutdown(|_| Box::pin(async { Ok(()) }))
                .await
                .expect("shutdown store");
        });
    }
}
