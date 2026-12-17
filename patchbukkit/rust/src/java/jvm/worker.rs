use std::{
    cell::Cell,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use jni::{Env, InitArgsBuilder, JNIVersion, JavaVM};
use tokio::sync::mpsc;

use crate::{
    commands::{SimpleCommandSender, TabSuggestion},
    events::handler::{JvmEventPayload, PlayerMeta},
    java::{
        bridge_class::{CHANNEL_MANAGER, COMMAND_BRIDGE, EVENT_FACTORY},
        installation::{check_java_installation, use_java_libraries},
        jvm::commands::{JvmCommand, Location},
        native_callbacks::{
            fast_path::try_dispatch_packet_upcall, init_callback_context, initialize_callbacks,
        },
        paper::ensure_paper_server,
        plugin::{command_manager::CommandManager, event_manager::EventManager},
    },
    proto::patchbukkit::events::{FireEventResponse, event::Data},
    wit::WitContext,
};

static GLOBAL_JVM: OnceLock<Arc<JavaVM>> = OnceLock::new();
static NEXT_THREAD_ID: AtomicUsize = AtomicUsize::new(1);
static PRIMARY_LOCK: ReentrantJvmLock = ReentrantJvmLock::new();
static ACTIVE_COMMANDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_TICK_HEARTBEAT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Pumpkin stops while the background initialization runs: Paper loads and enables no more
/// plugins from its next step on. Runs on the unloading thread, beside the JVM worker that is
/// inside `HeadlessPaperServer.boot`. Returns whether plugin loading had begun (some plugins
/// may be enabled and should still be disabled); `false` before the JVM exists.
pub fn request_boot_stop() -> bool {
    let Some(jvm) = GLOBAL_JVM.get() else {
        return false;
    };
    jvm.attach_current_thread(|env| -> jni::errors::Result<bool> {
        let started = env
            .call_static_method(
                jni::jni_str!("org/patchbukkit/bootstrap/HeadlessPaperServer"),
                jni::jni_str!("requestStop"),
                jni::jni_sig!("()Z"),
                &[],
            )
            .and_then(|value| value.z());
        if started.is_err() {
            env.exception_clear();
        }
        // An unknown state counts as started: wait the longer time.
        Ok(started.unwrap_or(true))
    })
    .unwrap_or(true)
}

fn monotonic_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

thread_local! {
    static CURRENT_THREAD_ID: usize = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
    static THREAD_ATTACHED: Cell<bool> = const { Cell::new(false) };
    static IS_JVM_WORKER_THREAD: Cell<bool> = const { Cell::new(false) };
    /// How many of PatchBukkit's exports (event, command, suggestion, IPC) this thread is in.
    static IN_EXPORT: Cell<usize> = const { Cell::new(0) };
    static STACK_START: Cell<usize> = const { Cell::new(0) };
}

/// Guest calls run on threads with a stack of 16 MiB. The rest is left for the code of one event.
const MAX_NESTED_STACK: usize = 10 * 1024 * 1024;

/// Whether handlers that cause their own event or command again have used up the stack. On Paper
/// this ends in a `StackOverflowError` that the plugin manager logs, here it would end the server.
fn is_nested_too_deeply() -> bool {
    let marker = 0u8;
    let here = std::ptr::from_ref(&marker).addr();
    STACK_START.with(|start| {
        start.set(start.get().max(here));
        start.get() - here > MAX_NESTED_STACK
    })
}

#[inline]
fn current_thread_id() -> usize {
    CURRENT_THREAD_ID.with(|&id| id)
}

pub struct ReentrantJvmLock {
    owner: AtomicUsize,
    depth: AtomicUsize,
    waiters: AtomicUsize,
    wait_mutex: std::sync::Mutex<()>,
    condvar: std::sync::Condvar,
}

pub struct ReentrantJvmGuard<'a> {
    lock: &'a ReentrantJvmLock,
}

impl Default for ReentrantJvmLock {
    fn default() -> Self {
        Self::new()
    }
}

impl ReentrantJvmLock {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            owner: AtomicUsize::new(0),
            depth: AtomicUsize::new(0),
            waiters: AtomicUsize::new(0),
            wait_mutex: std::sync::Mutex::new(()),
            condvar: std::sync::Condvar::new(),
        }
    }

    #[inline]
    pub fn is_locked_by_current_thread(&self) -> bool {
        self.owner.load(Ordering::Relaxed) == current_thread_id()
    }

    #[inline]
    pub fn try_lock(&self) -> Option<ReentrantJvmGuard<'_>> {
        let tid = current_thread_id();
        if self.owner.load(Ordering::Relaxed) == tid {
            self.depth.fetch_add(1, Ordering::Relaxed);
            return Some(ReentrantJvmGuard { lock: self });
        }
        if self
            .owner
            .compare_exchange(0, tid, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            self.depth.store(1, Ordering::Relaxed);
            return Some(ReentrantJvmGuard { lock: self });
        }
        None
    }

    #[inline]
    pub fn lock(&self) -> ReentrantJvmGuard<'_> {
        self.check_taker();
        let tid = current_thread_id();
        if self.owner.load(Ordering::Relaxed) == tid {
            self.depth.fetch_add(1, Ordering::Relaxed);
            return ReentrantJvmGuard { lock: self };
        }
        if self
            .owner
            .compare_exchange(0, tid, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            self.depth.store(1, Ordering::Relaxed);
            return ReentrantJvmGuard { lock: self };
        }
        self.lock_slow(tid, None)
            .expect("waiting without a deadline ends with the lock")
    }

    /// Like [`Self::lock`], but gives up once `timeout` has passed.
    pub fn try_lock_for(&self, timeout: Duration) -> Option<ReentrantJvmGuard<'_>> {
        self.check_taker();
        self.try_lock()
            .or_else(|| self.lock_slow(current_thread_id(), Some(Instant::now() + timeout)))
    }

    /// R5 (debug builds): `PRIMARY_LOCK` is taken only inside an export, whose thread holds
    /// Pumpkin's root admission, or by the JVM worker, or again by its owner. Logged, not a
    /// panic, until the plugin suite has run with it.
    fn check_taker(&self) {
        if cfg!(debug_assertions)
            && std::ptr::eq(self, &PRIMARY_LOCK)
            && IN_EXPORT.with(Cell::get) == 0
            && !IS_JVM_WORKER_THREAD.with(Cell::get)
            && !self.is_locked_by_current_thread()
        {
            tracing::error!(
                "PRIMARY_LOCK taken outside an export on thread {:?} (R5)",
                std::thread::current().name()
            );
        }
    }

    /// Returns `None` only after `deadline`.
    #[cold]
    fn lock_slow(&self, tid: usize, deadline: Option<Instant>) -> Option<ReentrantJvmGuard<'_>> {
        let mut guard = self
            .wait_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.waiters.fetch_add(1, Ordering::SeqCst);
        loop {
            // Also after a timeout, the wakeup of the last owner may have gone to this thread.
            if self
                .owner
                .compare_exchange(0, tid, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                self.waiters.fetch_sub(1, Ordering::Relaxed);
                self.depth.store(1, Ordering::Relaxed);
                return Some(ReentrantJvmGuard { lock: self });
            }
            guard = if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    self.waiters.fetch_sub(1, Ordering::Relaxed);
                    return None;
                }
                self.condvar
                    .wait_timeout(guard, left)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
            } else {
                self.condvar
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            };
        }
    }
}

impl Drop for ReentrantJvmGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        let prev = self.lock.depth.fetch_sub(1, Ordering::Relaxed);
        if prev == 1 {
            self.lock.owner.store(0, Ordering::SeqCst);
            if self.lock.waiters.load(Ordering::SeqCst) > 0 {
                let _guard = self
                    .lock
                    .wait_mutex
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.lock.condvar.notify_one();
            }
        }
    }
}

/// Ensures the calling OS thread is permanently attached to the HotSpot JVM so
/// both JNI calls and Panama FFM upcall stubs can execute with zero attachment overhead.
#[inline]
pub fn ensure_thread_attached(jvm: &JavaVM) {
    if !THREAD_ATTACHED.with(Cell::get)
        && jvm
            .attach_current_thread(|_env| Ok::<(), jni::errors::Error>(()))
            .is_ok()
    {
        THREAD_ATTACHED.with(|flag| flag.set(true));
    }
}

/// Takes the re-entrant lock that marks the calling thread as Bukkit's primary thread.
#[must_use]
pub fn lock_primary() -> ReentrantJvmGuard<'static> {
    PRIMARY_LOCK.lock()
}

/// Marks the thread as inside one of PatchBukkit's exports while it lives.
pub struct ExportScope(std::marker::PhantomData<*const ()>);

impl ExportScope {
    #[must_use]
    pub fn enter() -> Self {
        IN_EXPORT.with(|depth| depth.set(depth.get() + 1));
        Self(std::marker::PhantomData)
    }
}

impl Drop for ExportScope {
    fn drop(&mut self) {
        IN_EXPORT.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Takes `PRIMARY_LOCK` for a thread that holds Pumpkin's root admission. `None` once the
/// plugins are no longer ready: the JVM worker then disables them while it holds the lock
/// without the admission, and the events of its host calls would wait for this thread.
#[must_use]
pub fn lock_primary_while_ready() -> Option<ReentrantJvmGuard<'static>> {
    lock_while(&PRIMARY_LOCK, plugins_ready)
}

/// Waits for `lock` while `ready` holds, checking it every few milliseconds.
fn lock_while(lock: &ReentrantJvmLock, ready: impl Fn() -> bool) -> Option<ReentrantJvmGuard<'_>> {
    loop {
        if let Some(guard) = lock.try_lock_for(Duration::from_millis(5)) {
            return Some(guard);
        }
        if !ready() {
            return None;
        }
    }
}

#[must_use]
pub fn is_jvm_worker_thread() -> bool {
    IS_JVM_WORKER_THREAD.with(Cell::get) || PRIMARY_LOCK.is_locked_by_current_thread()
}

/// Lets other threads take `PRIMARY_LOCK` during a host call (`createWorld`, `unloadWorld`),
/// then takes it back with the same depth.
///
/// Only the JVM worker yields (plugin enable and disable), as a guard for a thread that passed
/// the readiness check just before it changed and now waits for the lock. Events, commands
/// and suggestions are refused while the plugins are not ready, so nothing else waits. A guest
/// call thread keeps the lock: a yield would let another thread take it and then wait for the
/// Java monitor this thread holds (a deadlock). To be removed with the root-admission guard
/// (attack_races X4).
pub struct PrimaryLockYieldGuard {
    saved_depth: usize,
}

impl PrimaryLockYieldGuard {
    #[must_use]
    pub fn enter() -> Self {
        let tid = current_thread_id();
        if IS_JVM_WORKER_THREAD.with(Cell::get) && PRIMARY_LOCK.owner.load(Ordering::Relaxed) == tid
        {
            let saved_depth = PRIMARY_LOCK.depth.swap(0, Ordering::Relaxed);
            PRIMARY_LOCK.owner.store(0, Ordering::SeqCst);
            if PRIMARY_LOCK.waiters.load(Ordering::SeqCst) > 0 {
                let _guard = PRIMARY_LOCK
                    .wait_mutex
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                PRIMARY_LOCK.condvar.notify_all();
            }
            Self { saved_depth }
        } else {
            Self { saved_depth: 0 }
        }
    }
}

impl Drop for PrimaryLockYieldGuard {
    fn drop(&mut self) {
        if self.saved_depth > 0 {
            let guard = PRIMARY_LOCK.lock();
            PRIMARY_LOCK
                .depth
                .store(self.saved_depth, Ordering::Relaxed);
            std::mem::forget(guard);
        }
    }
}

/// Like [`dispatch_packet_direct`] but returns the Java upcall result (`None` if not dispatched).
/// For outbound packets `Some(1)` means the Java pipeline now owns delivery of the packet.
#[must_use]
pub fn dispatch_packet_direct_result(
    player: &PlayerMeta,
    packet_id: i32,
    payload: &[u8],
    is_outbound: bool,
) -> Option<i32> {
    let jvm = GLOBAL_JVM.get()?;
    ensure_thread_attached(jvm);
    EventManager::ensure_player_registered_fast(jvm, player);
    crate::java::native_callbacks::fast_path::try_dispatch_packet_upcall_result(
        player.uuid,
        packet_id,
        payload,
        is_outbound,
    )
}

/// Dispatches a wire-level packet translation directly on the calling thread via Panama FFM.
#[must_use]
pub fn dispatch_wire_translate_direct(
    conn_id: u64,
    protocol: i32,
    state: i32,
    to_client: bool,
    packet: &[u8],
) -> bool {
    let Some(jvm) = GLOBAL_JVM.get() else {
        return false;
    };
    ensure_thread_attached(jvm);
    crate::java::native_callbacks::fast_path::try_dispatch_wire_translate_upcall(
        conn_id, protocol, state, to_client, packet,
    ) == Some(1)
}

/// Queries ViaVersion's supported protocol numbers from `WireTranslator.getSupportedProtocolVersions`.
#[must_use]
pub fn query_wire_supported_protocols() -> Vec<i32> {
    let Some(jvm) = GLOBAL_JVM.get() else {
        return Vec::new();
    };
    jvm.attach_current_thread(|env| -> jni::errors::Result<Vec<i32>> {
        THREAD_ATTACHED.with(|flag| flag.set(true));
        let result = env.call_static_method(
            jni::jni_str!("org/patchbukkit/network/WireTranslator"),
            jni::jni_str!("getSupportedProtocolVersions"),
            jni::jni_sig!("()[I"),
            &[],
        );
        let obj = match result {
            Ok(val) => val.l()?,
            Err(_) => {
                env.exception_clear();
                return Ok(Vec::new());
            }
        };
        if obj.is_null() {
            return Ok(Vec::new());
        }
        let array = jni::objects::JIntArray::cast_local(env, obj)?;
        let len = array.len(env)?;
        let mut buf = vec![0i32; len];
        array.get_region(env, 0, &mut buf)?;
        Ok(buf)
    })
    .unwrap_or_default()
}

/// Drops wire-translator channels whose Pumpkin connection is no longer open.
pub fn prune_wire_channels() {
    let Some(jvm) = GLOBAL_JVM.get() else {
        return;
    };
    let _ = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
        THREAD_ATTACHED.with(|flag| flag.set(true));
        if env
            .call_static_method(
                jni::jni_str!("org/patchbukkit/network/WireTranslator"),
                jni::jni_str!("pruneClosedChannels"),
                jni::jni_sig!("()V"),
                &[],
            )
            .is_err()
        {
            env.exception_clear();
        }
        Ok(())
    });
}

/// Dispatches an inbound or outbound network packet directly on the calling thread via Panama FFM
/// without Protobuf encoding, payload cloning, or cross-thread channel hopping.
#[must_use]
pub fn dispatch_packet_direct(
    player: &PlayerMeta,
    packet_id: i32,
    payload: &[u8],
    is_outbound: bool,
) -> bool {
    let Some(jvm) = GLOBAL_JVM.get() else {
        return false;
    };
    ensure_thread_attached(jvm);
    EventManager::ensure_player_registered_fast(jvm, player);
    try_dispatch_packet_upcall(player.uuid, packet_id, payload, is_outbound)
}

#[inline]
fn is_async_bukkit_event(payload: &JvmEventPayload) -> bool {
    // The structure events come from generation threads (Paper fires them async): taking the
    // primary lock there would deadlock with a primary thread that waits for that chunk.
    match &payload.event.data {
        Some(Data::AsyncPlayerPreLogin(_) | Data::AsyncPlayerChat(_) | Data::PlayerChat(_)) => true,
        Some(Data::AsyncStructureSpawn(_)) => true,
        Some(Data::AsyncStructureGenerate(event)) => event.is_async,
        // The transformers run where the pieces are placed, like the generate event.
        Some(Data::StructureTransform(event)) => event.is_async,
        _ => false,
    }
}

/// Fires a Bukkit/Paper event directly on the calling OS thread.
///
/// - Asynchronous Bukkit events (`AsyncPlayerPreLoginEvent`, `AsyncPlayerChatEvent`) execute
///   concurrently on the calling thread without acquiring `PRIMARY_LOCK`.
/// - Synchronous Bukkit events acquire the re-entrant `PRIMARY_LOCK` and execute directly
///   in-place on the calling thread (`Server-Ticker`, `Rayon-Worker`, or `tokio-rt-worker`)
///   with zero channel hop.
#[must_use]
pub fn fire_event_direct(payload: JvmEventPayload, plugin: String) -> Option<FireEventResponse> {
    let jvm = GLOBAL_JVM.get()?;
    let original_event = payload.event.clone();
    if is_nested_too_deeply() {
        tracing::error!("Skipped an event that is nested too deeply in other events");
        return Some(FireEventResponse {
            cancelled: false,
            data: Some(original_event),
        });
    }
    let is_async = is_async_bukkit_event(&payload);
    let _guard = if is_async {
        None
    } else {
        let Some(guard) = lock_primary_while_ready() else {
            return Some(FireEventResponse {
                cancelled: false,
                data: Some(original_event),
            });
        };
        Some(guard)
    };
    let res = jvm.attach_current_thread(|env| -> anyhow::Result<FireEventResponse> {
        THREAD_ATTACHED.with(|flag| flag.set(true));
        EventManager::fire_event_static(env, payload, plugin)
    });
    match res {
        Ok(resp) => Some(resp),
        Err(e) => {
            tracing::error!("Failed to fire event directly on JVM: {e}");
            Some(FireEventResponse {
                cancelled: false,
                data: Some(original_event),
            })
        }
    }
}

/// How long a server tick waits for another thread that acts as Bukkit's primary thread.
const TICK_LOCK_TIMEOUT: Duration = Duration::from_millis(20);

/// Dispatches `ServerTickStartEvent`, which also runs the synchronous tasks of the plugins, on
/// Pumpkin's ticker thread under `PRIMARY_LOCK`.
///
/// When another thread holds the lock for longer than [`TICK_LOCK_TIMEOUT`], such as a command
/// that waits for an async task, only async tasks advance in this tick. The synchronous ones must
/// not run beside the code that holds the lock, they wait for a later tick as on Paper.
pub fn dispatch_server_tick_direct(tick: i32) {
    LAST_TICK_HEARTBEAT_MS.store(monotonic_ms(), Ordering::Relaxed);
    let Some(jvm) = GLOBAL_JVM.get() else {
        return;
    };
    if let Some(_guard) = PRIMARY_LOCK.try_lock_for(TICK_LOCK_TIMEOUT) {
        let payload = JvmEventPayload {
            event: crate::proto::patchbukkit::events::Event {
                data: Some(Data::ServerTickStart(
                    crate::proto::patchbukkit::events::ServerTickStartEvent { tick },
                )),
            },
            context: crate::events::handler::EventContext { player: None },
        };
        let _ = jvm.attach_current_thread(|env| -> anyhow::Result<FireEventResponse> {
            THREAD_ATTACHED.with(|flag| flag.set(true));
            EventManager::fire_event_static(env, payload, String::new())
        });
    } else {
        ensure_thread_attached(jvm);
        let _ = crate::java::native_callbacks::fast_path::try_dispatch_heartbeat_upcall();
    }
}

/// Keeps the async tasks of `CraftScheduler` going when a long synchronous command (such as
/// `/pbtest all`) holds Pumpkin's root guest admission permit across tick boundaries and blocks
/// `ServerTickStartEvent` from arriving.
pub fn tick_scheduler_if_command_stalled() {
    if ACTIVE_COMMANDS.load(Ordering::Acquire) == 0 {
        return;
    }
    let now = monotonic_ms();
    let last = LAST_TICK_HEARTBEAT_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 45 {
        return;
    }
    let Some(jvm) = GLOBAL_JVM.get() else {
        return;
    };
    LAST_TICK_HEARTBEAT_MS.store(now, Ordering::Relaxed);
    ensure_thread_attached(jvm);
    let _ = crate::java::native_callbacks::fast_path::try_dispatch_heartbeat_upcall();
}

#[must_use]
pub fn fire_event_reentrant(payload: JvmEventPayload, plugin: String) -> Option<FireEventResponse> {
    fire_event_direct(payload, plugin)
}

/// Folia API phase 2: runs Java task `task_id` that a Pumpkin region hands back through the
/// export `handle-task` (`FoliaBridge.runTask`), on the calling thread as Bukkit's primary
/// thread. Pumpkin calls it as a core root, so the thread holds the root admission and takes
/// `PRIMARY_LOCK` like a synchronous event. A task id with bit 31 set releases the task without
/// running it (its world went away). Not ready (plugins are being enabled or disabled, during
/// which the JVM worker holds the lock without the admission) or nested too deeply: Java queues
/// the task again for its next turn (the requeue touches no plugin code and needs no lock).
pub fn run_folia_task_direct(task_id: u32) {
    /// `FoliaBridge.runTask` modes.
    const RUN: i32 = 0;
    const REQUEUE: i32 = 1;
    const RELEASE: i32 = 2;
    let Some(jvm) = GLOBAL_JVM.get() else {
        return;
    };
    let release = task_id & (1 << 31) != 0;
    let nested = !release && is_nested_too_deeply();
    if nested {
        tracing::warn!("Folia task {task_id} is nested too deeply in other tasks; it runs later");
    }
    let guard = if release || nested || !plugins_ready() {
        None
    } else {
        lock_primary_while_ready()
    };
    let mode = match (release, guard.is_some()) {
        (true, _) => RELEASE,
        (false, true) => RUN,
        (false, false) => REQUEUE,
    };
    let java_id = (task_id & !(1 << 31)).cast_signed();
    let result = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
        THREAD_ATTACHED.with(|flag| flag.set(true));
        let ran = env.call_static_method(
            jni::jni_str!("org/patchbukkit/bootstrap/FoliaBridge"),
            jni::jni_str!("runTask"),
            jni::jni_sig!("(II)V"),
            &[
                jni::objects::JValue::Int(java_id),
                jni::objects::JValue::Int(mode),
            ],
        );
        if let Err(error) = ran {
            // The Java side catches what a task throws; this is a bridge failure.
            env.exception_describe();
            env.exception_clear();
            tracing::error!("Folia task {task_id}: FoliaBridge.runTask failed: {error:?}");
        }
        Ok(())
    });
    drop(guard);
    if let Err(error) = result {
        tracing::error!("Folia task {task_id} could not run: {error}");
    }
}

/// Whether the JVM worker is done with plugin enable or disable, during which it holds
/// `PRIMARY_LOCK` without the root admission. A guest call that holds the admission and waited
/// for the lock then could deadlock with an event of the worker's host calls.
fn plugins_ready() -> bool {
    crate::events::handler::JVM_READY.load(Ordering::Acquire)
}

/// Dispatches a command directly on the calling thread while holding the re-entrant primary lock.
#[must_use]
pub fn trigger_command_direct(
    full_command: String,
    command_sender: SimpleCommandSender,
) -> Option<anyhow::Result<()>> {
    let jvm = GLOBAL_JVM.get()?;
    if is_nested_too_deeply() {
        return Some(Err(anyhow::anyhow!(
            "/{full_command} is nested too deeply in other commands"
        )));
    }
    let not_ready = || {
        Some(Err(anyhow::anyhow!(
            "/{full_command} came while the Java plugins are not ready (starting or stopping)"
        )))
    };
    if !plugins_ready() {
        return not_ready();
    }
    let Some(_guard) = lock_primary_while_ready() else {
        return not_ready();
    };
    struct ActiveCommandGuard;
    impl Drop for ActiveCommandGuard {
        fn drop(&mut self) {
            ACTIVE_COMMANDS.fetch_sub(1, Ordering::Release);
        }
    }
    ACTIVE_COMMANDS.fetch_add(1, Ordering::AcqRel);
    let _cmd_guard = ActiveCommandGuard;
    let res = jvm
        .attach_current_thread(|env| -> anyhow::Result<()> {
            THREAD_ATTACHED.with(|flag| flag.set(true));
            CommandManager::trigger_command_static(env, full_command, command_sender)
        })
        .map_err(|e| anyhow::anyhow!("Failed to trigger command: {e}"));
    Some(res)
}

/// Computes command tab-completions directly on the calling thread while holding the re-entrant primary lock.
#[must_use]
pub fn get_tab_complete_direct(
    command_sender: SimpleCommandSender,
    full_command: String,
    location: Option<Location>,
) -> Option<Option<Vec<TabSuggestion>>> {
    let jvm = GLOBAL_JVM.get()?;
    if !plugins_ready() {
        return Some(None);
    }
    let Some(_guard) = lock_primary_while_ready() else {
        return Some(None);
    };
    let res = match jvm.attach_current_thread(|env| -> anyhow::Result<_> {
        THREAD_ATTACHED.with(|flag| flag.set(true));
        Ok(CommandManager::get_tab_complete_static(
            env,
            command_sender,
            full_command,
            location,
        ))
    }) {
        Ok(inner) => inner,
        Err(e) => {
            tracing::error!("Failed to get tab complete: {e}");
            None
        }
    };
    Some(res)
}

pub struct JvmWorker {
    command_rx: mpsc::Receiver<JvmCommand>,
    pub event_manager: EventManager,
    pub command_manager: CommandManager,
    jvm: Option<Arc<JavaVM>>,
    context: Option<Arc<WitContext>>,
}

impl JvmWorker {
    #[must_use]
    pub fn new(command_rx: mpsc::Receiver<JvmCommand>) -> Self {
        Self {
            command_rx,
            event_manager: EventManager::new(),
            command_manager: CommandManager::new(),
            jvm: None,
            context: None,
        }
    }

    pub fn attach_thread(mut self) {
        IS_JVM_WORKER_THREAD.with(|flag| flag.set(true));
        tracing::info!("JVM worker thread started");

        while let Some(command) = self.command_rx.blocking_recv() {
            match command {
                JvmCommand::Initialize {
                    jassets_path,
                    paper_cache_path,
                    paper_runtime_path,
                    plugins_dir,
                    respond_to,
                    context,
                    server,
                    runtime_handle,
                    command_tx,
                    config,
                } => {
                    let _guard = PRIMARY_LOCK.lock();
                    let _primary = crate::host_scope::PrimaryThread::enter();
                    init_callback_context(
                        context.clone(),
                        server,
                        runtime_handle,
                        command_tx,
                        config.clone(),
                    )
                    .unwrap();
                    self.context = Some(context);
                    let result = self.initialize_jvm(
                        &jassets_path,
                        &paper_cache_path,
                        &paper_runtime_path,
                        &plugins_dir,
                        &config,
                    );
                    let _ = respond_to.send(result);
                }
                JvmCommand::DisableAllPlugins { respond_to } => {
                    let _guard = PRIMARY_LOCK.lock();
                    let _primary = crate::host_scope::PrimaryThread::enter();
                    let res = if let Some(ref jvm) = self.jvm {
                        jvm.attach_current_thread(|env| -> anyhow::Result<()> {
                            THREAD_ATTACHED.with(|flag| flag.set(true));
                            // Close all wire channels before plugins (including ViaVersion) disable.
                            close_all_wire_channels(env);
                            disable_headless_paper_plugins(env)
                        })
                        .map_err(|e| anyhow::anyhow!("Failed to disable plugins: {e}"))
                    } else if crate::init_stop_requested() {
                        // Stopped before the JVM was created: no plugin ran.
                        Ok(())
                    } else {
                        Err(anyhow::anyhow!("JVM is not initialized"))
                    };

                    let _ = respond_to.send(res);
                }
                JvmCommand::Shutdown { respond_to } => {
                    let _guard = PRIMARY_LOCK.lock();
                    let _ = respond_to.send(Ok(()));
                    break;
                }
                // Events run on the thread that fires them, which holds the root admission.
                // This thread has none, so taking `PRIMARY_LOCK` here could deadlock.
                JvmCommand::FireEvent {
                    respond_to,
                    payload,
                    ..
                } => {
                    if let Some(respond_to) = respond_to {
                        let _ = respond_to.send(FireEventResponse {
                            cancelled: false,
                            data: Some(payload.event),
                        });
                    }
                }
                // Commands run only on the guest call thread, which holds the root admission.
                // This thread has none, so taking `PRIMARY_LOCK` here could deadlock.
                JvmCommand::TriggerCommand {
                    full_command,
                    respond_to,
                    ..
                } => {
                    let _ = respond_to.send(Err(anyhow::anyhow!(
                        "/{full_command} must run on the thread of the command"
                    )));
                }
                JvmCommand::GetCommandTabComplete { respond_to, .. } => {
                    let _ = respond_to.send(None);
                }
            }
        }

        tracing::info!("JVM worker thread exited");
    }

    fn initialize_jvm(
        &mut self,
        jassets_path: &PathBuf,
        paper_cache_path: &Path,
        paper_runtime_path: &Path,
        plugins_dir: &Path,
        config: &crate::config::patchbukkit::PatchBukkitConfig,
    ) -> anyhow::Result<()> {
        // Stopped before the JVM was created (Paper download, Java check): no JVM at all.
        if crate::init_stop_requested() {
            return Err(anyhow::anyhow!("the server is stopping"));
        }
        let java = check_java_installation()?;
        tracing::info!(
            "Detected Java {} ({}) at {}",
            java.major,
            java.version,
            java.java_home
                .as_deref()
                .unwrap_or(&java.java_bin)
                .display()
        );
        tracing::info!("Initializing JVM with assets path: {jassets_path:?}");

        let mut jar_paths = Vec::new();

        for entry in walkdir::WalkDir::new(jassets_path)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let path = entry.path().to_path_buf();
            if let Some(filename) = path.file_name().and_then(|n| n.to_str())
                && filename.ends_with(".jar")
            {
                jar_paths.push(path);
            }
        }

        if jar_paths.is_empty() {
            tracing::warn!(
                "No JAR files found in jassets directory ({:?})",
                jassets_path
            );
        } else {
            tracing::info!(
                "Found {} JAR entries in jassets: {:?}",
                jar_paths.len(),
                jar_paths
            );
        }

        let patchbukkit_jar = jar_paths
            .iter()
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains("patchbukkit"))
            })
            .cloned();
        if patchbukkit_jar.is_none() {
            tracing::warn!(
                "patchbukkit.jar was not found in {:?}. Server classes may fail to load!",
                jassets_path
            );
        }

        // The real Paper server (CraftBukkit + NMS) is never shipped with PatchBukkit;
        // it is downloaded and patched locally. It goes after patchbukkit.jar so our
        // bundled dependencies (such as the newer protobuf runtime) take precedence.
        let paper_jars = ensure_paper_server(paper_cache_path, &config.paper, &java.java_bin)?;
        if crate::init_stop_requested() {
            return Err(anyhow::anyhow!("the server is stopping"));
        }
        tracing::info!(
            "Using Paper {} build {} ({} classpath entries)",
            config.paper.version,
            config.paper.build,
            paper_jars.len()
        );
        jar_paths.extend(paper_jars);

        let separator = if cfg!(windows) { ";" } else { ":" };
        let classpath = jar_paths
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(separator);

        let mut builder = InitArgsBuilder::new()
            .version(JNIVersion::V21)
            .option(format!("-Djava.class.path={classpath}"))
            .option("-XX:+IgnoreUnrecognizedVMOptions")
            .option("-XX:+EnableDynamicAgentLoading")
            .option("-XX:+StartAttachListener")
            .option("-Djdk.attach.allowAttachSelf=true")
            .option("-Dnet.bytebuddy.experimental=true")
            .option("--enable-native-access=ALL-UNNAMED")
            .option("--enable-final-field-mutation=ALL-UNNAMED")
            .option("--add-opens=java.base/java.lang=ALL-UNNAMED")
            .option("--add-opens=java.base/java.lang.reflect=ALL-UNNAMED")
            .option("--add-opens=java.base/jdk.internal.vm=ALL-UNNAMED")
            .option("--add-opens=java.management/sun.management=ALL-UNNAMED")
            .option("-Dcom.google.protobuf.useUnsafe=false")
            // Pumpkin owns the console. Probing it from here blocks on the pending stdin read.
            .option("-Dterminal.jline=false")
            // No scheduler ticker thread of its own: the ticks come from Pumpkin.
            .option("-Dpatchbukkit.hosted=true");

        // Unix: the JVM takes SIGTERM, SIGINT and SIGHUP for itself and ends the process without a
        // save (Ctrl-C, systemd stop). The server handles these signals.
        #[cfg(unix)]
        {
            builder = builder.option("-Xrs");
        }

        if let Some(ref agent_jar) = patchbukkit_jar {
            builder = builder.option(format!("-javaagent:{}", agent_jar.to_string_lossy()));
        }

        if let Some(ref max_heap) = config.jvm.max_heap {
            builder = builder.option(format!("-Xmx{max_heap}"));
        }
        if let Some(ref initial_heap) = config.jvm.initial_heap {
            builder = builder.option(format!("-Xms{initial_heap}"));
        }
        for arg in &config.jvm.extra_args {
            builder = builder.option(arg.clone());
        }

        if config.diagnostics.debug_bridge {
            tracing::info!(
                "Configuring JVM: max_heap={:?}, initial_heap={:?}, extra_args={:?}",
                config.jvm.max_heap,
                config.jvm.initial_heap,
                config.jvm.extra_args
            );
        }

        let jvm_args = builder
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to build JVM init args: {e:?}"))?;

        if let Some(home) = &java.java_home {
            use_java_libraries(home);
        }
        let create_result = if let Some(libjvm) = java.libjvm_path {
            JavaVM::with_libjvm(jvm_args, || Ok(libjvm))
        } else {
            JavaVM::new(jvm_args)
        };
        let jvm = match create_result {
            Ok(jvm) => Arc::new(jvm),
            Err(e) => {
                if let Ok(existing) = JavaVM::singleton() {
                    tracing::info!("Reusing existing JavaVM in process");
                    Arc::new(existing)
                } else {
                    return Err(anyhow::anyhow!("Failed to create JavaVM: {e:?}"));
                }
            }
        };

        let _ = GLOBAL_JVM.set(jvm.clone());
        self.jvm = Some(jvm.clone());
        // Pairs with the fence in `on_unload_wit`, see there.
        std::sync::atomic::fence(Ordering::SeqCst);

        jvm.attach_current_thread(|env| -> anyhow::Result<()> {
            THREAD_ATTACHED.with(|flag| flag.set(true));
            initialize_callbacks(env).map_err(|e| {
                tracing::error!("Failed to initialize callbacks: {e:?}");
                e
            })?;

            // Stopped while the JVM started, before the unload could reach it: no Paper at all.
            if crate::init_stop_requested() {
                return Err(anyhow::anyhow!("the server is stopping"));
            }
            boot_headless_paper(env, paper_runtime_path, plugins_dir)?;
            // Only now, loading them earlier would come before Paper's classes are patched.
            for class in [&EVENT_FACTORY, &CHANNEL_MANAGER, &COMMAND_BRIDGE] {
                class.get(env)?;
            }

            Ok(())
        })
        .map_err(|e| anyhow::anyhow!("Failed to attach thread for JVM initialization: {e:?}"))?;

        tracing::info!("JVM initialized successfully");
        Ok(())
    }
}

/// Boots the real Paper server headlessly (CraftBukkit + NMS, never ticked) and loads/enables plugins.
fn boot_headless_paper(
    env: &mut Env,
    runtime_dir: &Path,
    plugins_dir: &Path,
) -> anyhow::Result<()> {
    fn call(env: &mut Env, runtime_dir: &Path, plugins_dir: &Path) -> jni::errors::Result<bool> {
        let dir = env.new_string(runtime_dir.to_string_lossy())?;
        let plugins = env.new_string(plugins_dir.to_string_lossy())?;
        env.call_static_method(
            jni::jni_str!("org/patchbukkit/bootstrap/HeadlessPaperServer"),
            jni::jni_str!("boot"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z"),
            &[(&dir).into(), (&plugins).into()],
        )?
        .z()
    }

    match call(env, runtime_dir, plugins_dir) {
        Ok(true) => {
            tracing::info!("Headless Paper server booted and plugins enabled");
            Ok(())
        }
        Ok(false) => Err(anyhow::anyhow!("HeadlessPaperServer.boot returned false")),
        Err(e) => {
            env.exception_describe();
            env.exception_clear();
            Err(anyhow::anyhow!(
                "Failed to call HeadlessPaperServer.boot: {e:?}"
            ))
        }
    }
}

/// Closes all active `WireTranslator` channels before plugins are disabled.
fn close_all_wire_channels(env: &mut Env) {
    if env
        .call_static_method(
            jni::jni_str!("org/patchbukkit/network/WireTranslator"),
            jni::jni_str!("closeAll"),
            jni::jni_sig!("()V"),
            &[],
        )
        .is_err()
    {
        env.exception_clear();
    }
}

/// Disables all loaded plugins via Paper's native plugin manager.
fn disable_headless_paper_plugins(env: &mut Env) -> anyhow::Result<()> {
    fn call(env: &mut Env) -> jni::errors::Result<bool> {
        env.call_static_method(
            jni::jni_str!("org/patchbukkit/bootstrap/HeadlessPaperServer"),
            jni::jni_str!("disablePlugins"),
            jni::jni_sig!("()Z"),
            &[],
        )?
        .z()
    }

    match call(env) {
        Ok(true) => {
            tracing::info!("Disabled all Java plugins via Paper");
            Ok(())
        }
        Ok(false) => Err(anyhow::anyhow!(
            "HeadlessPaperServer.disablePlugins returned false"
        )),
        Err(e) => {
            env.exception_describe();
            env.exception_clear();
            Err(anyhow::anyhow!(
                "Failed to call HeadlessPaperServer.disablePlugins: {e:?}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// A thread that waits for the lock gives up once the plugins stop being ready.
    #[test]
    fn waiting_for_the_lock_ends_when_the_plugins_are_not_ready() {
        let lock = ReentrantJvmLock::new();
        let ready = AtomicBool::new(true);
        let (held, release) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        std::thread::scope(|s| {
            s.spawn(|| {
                let _guard = lock.lock();
                held.wait();
                release.wait();
            });
            held.wait();
            let waiter = s.spawn(|| {
                let started = Instant::now();
                let got = lock_while(&lock, || ready.load(Ordering::Acquire)).is_some();
                (got, started.elapsed())
            });
            std::thread::sleep(Duration::from_millis(50));
            ready.store(false, Ordering::Release);
            let (got, waited) = waiter.join().unwrap();
            assert!(!got);
            assert!(waited < Duration::from_secs(2));
            release.wait();
        });
        // Free and ready: taken.
        ready.store(true, Ordering::Release);
        assert!(lock_while(&lock, || ready.load(Ordering::Acquire)).is_some());
    }

    /// Only the JVM worker gives the lock away during a host call, and gets back its depth.
    #[test]
    fn only_the_jvm_worker_yields_the_primary_lock() {
        let _export = ExportScope::enter();
        let outer = PRIMARY_LOCK.lock();
        let inner = PRIMARY_LOCK.lock();
        let tid = current_thread_id();
        {
            let _yield = PrimaryLockYieldGuard::enter();
            assert_eq!(PRIMARY_LOCK.owner.load(Ordering::Relaxed), tid);
            assert_eq!(PRIMARY_LOCK.depth.load(Ordering::Relaxed), 2);
        }
        drop((inner, outer));

        std::thread::spawn(|| {
            IS_JVM_WORKER_THREAD.with(|flag| flag.set(true));
            let outer = PRIMARY_LOCK.lock();
            let inner = PRIMARY_LOCK.lock();
            {
                let _yield = PrimaryLockYieldGuard::enter();
                let other = std::thread::spawn(|| {
                    let _export = ExportScope::enter();
                    PRIMARY_LOCK.try_lock().is_some()
                });
                assert!(
                    other.join().unwrap(),
                    "another thread can take it meanwhile"
                );
            }
            assert!(PRIMARY_LOCK.is_locked_by_current_thread());
            assert_eq!(PRIMARY_LOCK.depth.load(Ordering::Relaxed), 2);
            drop((inner, outer));
        })
        .join()
        .unwrap();
        assert_eq!(PRIMARY_LOCK.owner.load(Ordering::Relaxed), 0);
    }
}
