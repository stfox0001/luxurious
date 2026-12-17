//! Lets the threads that use a Store advance its driver themselves.
//!
//! A driver that only runs as a task of its own makes every host call of a native plugin wait for
//! two thread switches. The driver future is therefore shared: its task polls it when something
//! outside wakes it, and a thread that hands work to it polls it right there.

use std::{
    cell::{Cell, RefCell},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
};

use crate::{SpawnFuture, chain::without_context};

/// Polls of one hand-over before the driver's task takes over, for futures that keep waking.
const MAX_INLINE_POLLS: usize = 16;

thread_local! {
    static CURRENT_DRIVER: RefCell<Option<Arc<SharedDriver>>> = const { RefCell::new(None) };
    static INLINE_THREAD: Cell<bool> = const { Cell::new(false) };
    static DIRECT_EXPORTS: Cell<usize> = const { Cell::new(0) };
}

static SWAP_THREAD_STATE: OnceLock<fn(usize) -> usize> = OnceLock::new();

/// Sets how to exchange a counter that the host keeps per thread. It is zero while a thread runs a
/// driver, because what the driver does is not part of what the thread did before.
pub fn isolate_thread_state(swap: fn(usize) -> usize) {
    let _ = SWAP_THREAD_STATE.set(swap);
}

/// Marks this thread as one with enough stack to run host operations itself.
pub fn allow_inline_host_calls() {
    INLINE_THREAD.set(true);
}

pub fn inline_host_calls_allowed() -> bool {
    INLINE_THREAD.get()
}

/// Runs a native export on the thread that caused it. It then may use the Store data itself, but
/// longer host operations stay with the driver's task: on a thread of a work-stealing pool they
/// could start unrelated work in the middle of the export.
pub fn direct_export<R>(export: impl FnOnce() -> R) -> R {
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            DIRECT_EXPORTS.set(DIRECT_EXPORTS.get() - 1);
        }
    }
    DIRECT_EXPORTS.set(DIRECT_EXPORTS.get() + 1);
    let _leave = Leave;
    export()
}

pub fn inline_data_access_allowed() -> bool {
    INLINE_THREAD.get() || DIRECT_EXPORTS.get() > 0
}

/// Sends wake-ups to the thread that is polling, or to the driver's task if there is none.
struct DriverWaker {
    polling: AtomicBool,
    woken: AtomicBool,
    task: Mutex<Option<Waker>>,
}

impl DriverWaker {
    fn wake_task(&self) {
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(task) = task {
            task.wake();
        }
    }

    fn set_task(&self, waker: &Waker) {
        let mut task = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        if task.as_ref().is_none_or(|task| !task.will_wake(waker)) {
            *task = Some(waker.clone());
        }
    }
}

impl Wake for DriverWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::SeqCst);
        if !self.polling.load(Ordering::SeqCst) {
            self.wake_task();
        }
    }
}

type DriverGuard<'a> = MutexGuard<'a, Option<SpawnFuture>>;

pub struct SharedDriver {
    /// `None` once the driver has ended.
    future: Mutex<Option<SpawnFuture>>,
    waker: Arc<DriverWaker>,
    /// Set when the driver's task found the driver in use.
    task_waits: AtomicBool,
    runtime: Option<tokio::runtime::Handle>,
    /// Address of the Store data, valid while `future` is `Some`.
    data: OnceLock<usize>,
}

impl SharedDriver {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            future: Mutex::new(None),
            waker: Arc::new(DriverWaker {
                polling: AtomicBool::new(false),
                woken: AtomicBool::new(false),
                task: Mutex::new(None),
            }),
            task_waits: AtomicBool::new(false),
            runtime: tokio::runtime::Handle::try_current().ok(),
            data: OnceLock::new(),
        })
    }

    pub fn set_future(&self, future: SpawnFuture) {
        *self.future.lock().unwrap_or_else(PoisonError::into_inner) = Some(future);
    }

    pub fn set_data<T>(&self, data: *mut T) {
        let _ = self.data.set(data.expose_provenance());
    }

    /// The driver that this thread is running.
    pub fn current() -> Option<Arc<Self>> {
        CURRENT_DRIVER.with(|driver| driver.borrow().clone())
    }

    /// The part of the driver's own task.
    pub fn run(self: Arc<Self>) -> impl Future<Output = ()> + Send + 'static {
        struct EndDriver(Arc<SharedDriver>);
        impl Drop for EndDriver {
            fn drop(&mut self) {
                let future = self.0.lock().take();
                drop(future);
            }
        }
        let driver = EndDriver(self);
        std::future::poll_fn(move |cx| driver.0.poll_from_task(cx))
    }

    fn poll_from_task(self: &Arc<Self>, cx: &Context<'_>) -> Poll<()> {
        self.waker.set_task(cx.waker());
        let guard = self.try_lock().or_else(|| {
            self.task_waits.store(true, Ordering::SeqCst);
            self.try_lock()
        });
        // Without the lock, the thread that has it wakes this task when it is done.
        let Some(mut guard) = guard else {
            return Poll::Pending;
        };
        self.submit_locked(&mut guard, || {});
        if guard.is_none() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    fn lock(&self) -> DriverGuard<'_> {
        self.future.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_lock(&self) -> Option<DriverGuard<'_>> {
        match self.future.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(error)) => Some(error.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn release(&self, guard: DriverGuard<'_>) {
        drop(guard);
        if self.task_waits.swap(false, Ordering::SeqCst) {
            self.waker.wake_task();
        }
    }

    /// Runs `submit`, which hands work to the driver, and then the driver on this thread.
    pub fn submit_blocking<R>(self: &Arc<Self>, submit: impl FnOnce() -> R) -> R {
        let mut guard = self.lock();
        let result = self.submit_locked(&mut guard, submit);
        self.release(guard);
        result
    }

    fn submit_locked<R>(
        self: &Arc<Self>,
        guard: &mut DriverGuard<'_>,
        submit: impl FnOnce() -> R,
    ) -> R {
        let waker = Waker::from(Arc::clone(&self.waker));
        let mut cx = Context::from_waker(&waker);
        self.waker.polling.store(true, Ordering::SeqCst);
        let result = submit();
        for round in 1.. {
            self.waker.woken.store(false, Ordering::SeqCst);
            let ended = guard.as_mut().is_none_or(|future| {
                self.enter(|| {
                    catch_unwind(AssertUnwindSafe(|| {
                        future.as_mut().poll(&mut cx).is_ready()
                    }))
                })
                // The panic hook has reported it; dropping the driver marks it as failed.
                .unwrap_or(true)
            });
            self.waker.polling.store(false, Ordering::SeqCst);
            if ended {
                guard.take();
                self.waker.wake_task();
                break;
            }
            if !self.waker.woken.swap(false, Ordering::SeqCst) {
                break;
            }
            if round == MAX_INLINE_POLLS {
                self.waker.wake_task();
                break;
            }
            self.waker.polling.store(true, Ordering::SeqCst);
        }
        result
    }

    /// Runs `operation` on the Store data while the driver waits, or returns `None` if it ended.
    ///
    /// # Safety
    ///
    /// `T` must be the type that was given to [`Self::set_data`].
    pub unsafe fn with_data<T, R>(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let mut guard = self.lock();
        let result = match (&*guard, self.data.get()) {
            (Some(_), Some(data)) => {
                let data = std::ptr::with_exposed_provenance_mut::<T>(*data);
                self.enter(|| {
                    // SAFETY: The Store lives in the driver future, which is still there. Only a
                    // poll of it borrows the data, and the lock keeps others from polling it.
                    catch_unwind(AssertUnwindSafe(|| operation(unsafe { &mut *data })))
                })
                .map_err(|_| {
                    // As if the driver itself had run the operation.
                    guard.take();
                    self.waker.wake_task();
                })
                .ok()
            }
            _ => None,
        };
        self.release(guard);
        result
    }

    /// Runs `operation` as the driver does: in its runtime and outside of the caller's chain.
    fn enter<R>(self: &Arc<Self>, operation: impl FnOnce() -> R) -> R {
        struct Restore(Option<Arc<SharedDriver>>, usize);
        impl Drop for Restore {
            fn drop(&mut self) {
                let previous = self.0.take();
                CURRENT_DRIVER.with(|driver| driver.replace(previous));
                if let Some(swap) = SWAP_THREAD_STATE.get() {
                    swap(self.1);
                }
            }
        }
        let _runtime = tokio::runtime::Handle::try_current()
            .is_err()
            .then(|| self.runtime.as_ref().map(tokio::runtime::Handle::enter));
        let _restore = Restore(
            CURRENT_DRIVER.with(|driver| driver.replace(Some(Arc::clone(self)))),
            SWAP_THREAD_STATE.get().map_or(0, |swap| swap(0)),
        );
        without_context(operation)
    }
}
