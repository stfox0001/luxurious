#![allow(clippy::async_yields_async)]

use std::sync::{Arc, OnceLock, atomic::Ordering};

use tokio::sync::{mpsc, oneshot};

pub mod commands;
pub mod config;
pub mod directories;
pub mod events;
pub mod host_scope;
pub mod java;
pub mod proto;
pub mod wit;

use crate::{
    config::patchbukkit::PatchBukkitConfig,
    directories::{get_base_directory, setup_directories},
    java::{
        jvm::{commands::JvmCommand, worker::JvmWorker},
        resources::setup_resources,
    },
    wit::{WitContext, WitEventPriority, WitEventType},
};

/// Reserved WIT event handler ID for the pre-ready login gate (`block-joins-until-ready`).
pub const JOIN_GATE_HANDLER_ID: u32 = 1;

/// Reserved WIT event handler IDs for wire-level Java packet translation (ViaVersion).
pub const WIRE_PACKET_RECEIVED_HANDLER_ID: u32 = u32::MAX - 1;
pub const WIRE_PACKET_SENT_HANDLER_ID: u32 = u32::MAX;

static PLUGIN_INSTANCE: OnceLock<PatchBukkitPlugin> = OnceLock::new();

/// How long `on_unload` waits for a background initialization that is still running. Paper's
/// bootstrap cannot be interrupted, and the JVM worker only takes the disable and shutdown
/// commands after it, which on a loaded machine is minutes after `stop`.
const INIT_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The wait once Paper has begun loading plugins: those it enabled should be disabled.
/// Paper stops at its next step (loading, each enabling phase, command registration), so this
/// only bounds one such step, e.g. a plugin that hangs in `onEnable`.
const INIT_STOP_WAIT_PLUGINS: std::time::Duration = std::time::Duration::from_secs(120);

/// Whether `on_unload` has begun: the initialization stops at its next step.
pub(crate) fn init_stop_requested() -> bool {
    INIT.stopping.load(Ordering::SeqCst)
}

/// The background initialization: whether it was started, whether it has ended.
static INIT: InitState = InitState::new();

struct InitState {
    started: std::sync::atomic::AtomicBool,
    stopping: std::sync::atomic::AtomicBool,
    done: std::sync::Mutex<bool>,
    ended: std::sync::Condvar,
}

impl InitState {
    const fn new() -> Self {
        Self {
            started: std::sync::atomic::AtomicBool::new(false),
            stopping: std::sync::atomic::AtomicBool::new(false),
            done: std::sync::Mutex::new(false),
            ended: std::sync::Condvar::new(),
        }
    }

    fn finish(&self) {
        *self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.ended.notify_all();
    }

    /// `true` once the initialization has ended (or never started), waiting at most `limit`.
    fn wait(&self, limit: std::time::Duration) -> bool {
        if !self.started.load(Ordering::Acquire) {
            return true;
        }
        let done = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (done, _) = self
            .ended
            .wait_timeout_while(done, limit, |done| !*done)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *done
    }
}

/// Keeps this library loaded until the process ends: the JVM worker still runs its code after
/// an unload that did not wait for it. Windows never unloads native plugins.
#[cfg(unix)]
fn keep_library_loaded() {
    #[repr(C)]
    struct DlInfo {
        fname: *const std::ffi::c_char,
        fbase: *mut std::ffi::c_void,
        sname: *const std::ffi::c_char,
        saddr: *mut std::ffi::c_void,
    }
    unsafe extern "C" {
        fn dladdr(addr: *const std::ffi::c_void, info: *mut DlInfo) -> std::ffi::c_int;
        fn dlopen(
            filename: *const std::ffi::c_char,
            flags: std::ffi::c_int,
        ) -> *mut std::ffi::c_void;
    }
    const RTLD_NOW: std::ffi::c_int = 2;
    let mut info = DlInfo {
        fname: std::ptr::null(),
        fbase: std::ptr::null_mut(),
        sname: std::ptr::null(),
        saddr: std::ptr::null_mut(),
    };
    // SAFETY: `dladdr` fills `info` for an address inside this library; `dlopen` of its own
    // path only raises the reference count, the handle is never closed.
    unsafe {
        if dladdr(
            keep_library_loaded as *const std::ffi::c_void,
            &raw mut info,
        ) != 0
            && !info.fname.is_null()
        {
            dlopen(info.fname, RTLD_NOW);
        }
    }
}

#[cfg(not(unix))]
const fn keep_library_loaded() {}

/// Called by `init-plugin`. The Tokio runtime and the JVM worker thread are created in
/// [`on_load_wit`], and only when PatchBukkit has plugin jars to run, so an idle PatchBukkit
/// costs no threads.
pub const fn init_plugin_instance() {}

pub fn on_load_wit(context: WitContext) -> Result<(), String> {
    wit::init_wit_tracing();
    tracing::info!("Starting PatchBukkit");

    let context = Arc::new(context);
    let server = Arc::new(context.get_server());

    let base = get_base_directory(&context)?;
    std::fs::create_dir_all(&base)
        .map_err(|e| format!("Failed to create PatchBukkit base directory: {e}"))?;

    let config_path = base.join("patchbukkit.config.toml");
    let config = PatchBukkitConfig::get_or_create(config_path)
        .map_err(|e| format!("Failed to setup PatchBukkit config: {e}"))?;

    // No plugin jar: no JVM, no Paper download, no join gate (nothing would open it).
    let plugins_dir = directories::plugins_directory(&base, &config.plugins.directory);
    let has_jars = directories::has_plugin_jars(&plugins_dir).unwrap_or_else(|e| {
        // Started anyway: Paper reports the folder, and the join gate holds players back
        tracing::warn!(
            "Cannot look into {} ({e}); starting Paper",
            plugins_dir.display()
        );
        true
    });
    if !config.settings.start_without_plugins && !has_jars {
        let _ = std::fs::create_dir_all(&plugins_dir);
        tracing::info!(
            "No Bukkit/Paper plugin jar in {}: PatchBukkit stays idle (no JVM, no Paper download). \
             Put plugin jars there and restart, or set start-without-plugins = true in [settings].",
            plugins_dir.display()
        );
        return Ok(());
    }

    let plugin = PLUGIN_INSTANCE.get_or_init(PatchBukkitPlugin::new);

    if config.settings.block_joins_until_ready {
        context.register_event(
            JOIN_GATE_HANDLER_ID,
            WitEventType::PlayerLogin,
            WitEventPriority::Highest,
            true,
        );
    }

    // Setup directories
    let dirs = setup_directories(&context, &config.plugins.directory)?;

    // Manage embedded resources
    setup_resources(&dirs.jassets).map_err(|e| format!("Failed to setup resources: {e}"))?;

    let runtime_handle = plugin.runtime.handle().clone();
    let command_tx = plugin.command_tx.clone();
    let context_clone = Arc::clone(&context);
    let server_clone = Arc::clone(&server);

    // Run JVM initialization and Paper's native plugin bootstrap in a background task
    // on PatchBukkit's dedicated runtime so Pumpkin's main startup is never blocked.
    INIT.started.store(true, Ordering::Release);
    plugin.runtime.spawn(async move {
        tracing::info!("Initializing JVM and loading plugins via Paper in background...");
        // However it ends, `on_unload` stops waiting for it.
        struct Finished;
        impl Drop for Finished {
            fn drop(&mut self) {
                INIT.finish();
            }
        }
        let _finished = Finished;

        let (tx, rx) = oneshot::channel();
        if let Err(e) = command_tx
            .send(JvmCommand::Initialize {
                jassets_path: dirs.jassets.clone(),
                paper_cache_path: dirs.paper.clone(),
                paper_runtime_path: dirs.paper_runtime.clone(),
                plugins_dir: dirs.plugins.clone(),
                respond_to: tx,
                context: Arc::clone(&context_clone),
                server: Arc::clone(&server_clone),
                runtime_handle,
                command_tx: command_tx.clone(),
                config,
            })
            .await
        {
            tracing::error!("Failed to send command to initialize JVM: {e}");
            return;
        }

        match rx.await {
            // The server stopped while Paper was starting: no events, no command resend.
            Ok(Ok(())) if INIT.stopping.load(Ordering::Acquire) => {
                tracing::info!("PatchBukkit background initialization ended after stop");
            }
            Ok(Ok(())) => {
                crate::events::handler::JVM_READY.store(true, Ordering::Release);

                use crate::java::native_callbacks::events::register_wit_event;

                // PacketReceivedEvent and PacketSentEvent are registered lazily when Java
                // enables packet interception via `ffi_fast_set_packet_interception(1)` so
                // normal gameplay avoids cross-ABI packet callbacks on every outbound packet.
                register_wit_event(
                    &context_clone,
                    WitEventType::ServerTickStart,
                    WitEventPriority::Normal,
                    false,
                );

                // Lifecycle & core bridge events that must always flow to the headless Paper
                // server even before any plugin explicitly registers a listener for them.
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerJoin,
                    WitEventPriority::Normal,
                    true,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerLeave,
                    WitEventPriority::Normal,
                    true,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerChangedWorld,
                    WitEventPriority::Normal,
                    true,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerCustomPayload,
                    WitEventPriority::Normal,
                    false,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerRegisterChannel,
                    WitEventPriority::Normal,
                    false,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerUnregisterChannel,
                    WitEventPriority::Normal,
                    false,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::PlayerPermissionCheck,
                    WitEventPriority::Normal,
                    true,
                );
                register_wit_event(
                    &context_clone,
                    WitEventType::InventoryClose,
                    WitEventPriority::Normal,
                    false,
                );
                // Menus of plugins work through these events, also when no plugin listens to them.
                for event in [
                    WitEventType::InventoryClick,
                    WitEventType::InventoryOpen,
                    WitEventType::PrepareAnvil,
                    WitEventType::PlayerDeath,
                ] {
                    register_wit_event(&context_clone, event, WitEventPriority::Normal, true);
                }

                // Register wire-level translation only if ViaVersion installed its channel listener.
                let wire_versions: Vec<i32> =
                    crate::java::jvm::worker::query_wire_supported_protocols()
                        .into_iter()
                        .filter(|&protocol| protocol != 777)
                        .collect();
                if !wire_versions.is_empty() {
                    context_clone.register_event(
                        WIRE_PACKET_RECEIVED_HANDLER_ID,
                        WitEventType::JavaConnectionPacketReceived,
                        WitEventPriority::Lowest,
                        true,
                    );
                    context_clone.register_event(
                        WIRE_PACKET_SENT_HANDLER_ID,
                        WitEventType::JavaConnectionPacketSent,
                        WitEventPriority::Highest,
                        true,
                    );
                    context_clone.register_wire_translator(&wire_versions);
                    tracing::info!(
                        "Registered ViaVersion wire translator for {} Java protocol versions",
                        wire_versions.len()
                    );
                    tokio::spawn(async {
                        let mut interval =
                            tokio::time::interval(std::time::Duration::from_secs(5));
                        interval.tick().await;
                        while crate::events::handler::JVM_READY.load(Ordering::Acquire) {
                            interval.tick().await;
                            crate::java::jvm::worker::prune_wire_channels();
                        }
                    });
                }

                // Players that joined before the Java plugins finished loading were sent the
                // command tree without any Bukkit commands. Resend it so they get commands and
                // suggestions without having to rejoin.
                context_clone.reload_commands_for_everyone();

                // Background watchdog that advances `CraftScheduler` only while a long
                // synchronous command holds Pumpkin's root guest admission permit across tick
                // boundaries.
                tokio::spawn(async {
                    let mut interval = tokio::time::interval(std::time::Duration::from_millis(50));
                    while crate::events::handler::JVM_READY.load(Ordering::Acquire) {
                        interval.tick().await;
                        crate::java::jvm::worker::tick_scheduler_if_command_stalled();
                    }
                });

                tracing::info!("PatchBukkit background initialization complete");
            }
            Ok(Err(e)) if INIT.stopping.load(Ordering::Acquire) => {
                tracing::info!("PatchBukkit background initialization stopped: {e:#}");
            }
            Ok(Err(e)) => tracing::error!("Failed to initialize JVM and plugins: {e:#}"),
            Err(e) => tracing::error!("Unable to receive response from JVM initialization: {e}"),
        }
    });

    tracing::info!("PatchBukkit loaded successfully");
    Ok(())
}

pub fn on_unload_wit(_context: WitContext) -> Result<(), String> {
    INIT.stopping.store(true, Ordering::SeqCst);
    // Pairs with the fence after the JVM is published: either this unload sees the JVM and asks
    // Paper to stop, or the worker sees `stopping` before it boots Paper.
    std::sync::atomic::fence(Ordering::SeqCst);
    crate::events::handler::JVM_READY.store(false, Ordering::Release);
    let Some(plugin) = PLUGIN_INSTANCE.get() else {
        return Ok(());
    };
    // This thread waits for the JVM worker below; what plugins do in `onDisable` (giving items
    // back, removing their blocks) is written in its turn.
    let _lent = host_scope::LentChain::enter();
    if !INIT.wait(std::time::Duration::ZERO) {
        // Paper is still starting, the disable and shutdown commands would only run after it.
        // Paper loads and enables no further plugins, and those it enabled are disabled below
        // if it ends in time; otherwise the JVM ends with the process.
        let limit = if crate::java::jvm::worker::request_boot_stop() {
            INIT_STOP_WAIT_PLUGINS
        } else {
            INIT_STOP_WAIT
        };
        tracing::info!("Waiting for PatchBukkit to finish starting Paper before stopping");
        if !INIT.wait(limit) {
            tracing::warn!(
                "PatchBukkit is still starting Paper after {} s, stopping without disabling the Java plugins",
                limit.as_secs()
            );
            keep_library_loaded();
            return Ok(());
        }
    }
    // The initialization may have marked the JVM ready just before `stopping` was set.
    crate::events::handler::JVM_READY.store(false, Ordering::Release);

    {
        let (tx, rx) = oneshot::channel();
        plugin
            .command_tx
            .blocking_send(JvmCommand::DisableAllPlugins { respond_to: tx })
            .map_err(|e| format!("Failed to send command to disable all plugins: {e}"))?;
        rx.blocking_recv()
            .map_err(|e| format!("Unable to receive response from disable all plugins: {e}"))?
            .map_err(|e| format!("Failed to disable all plugins: {e}"))?;
    }

    {
        let (tx, rx) = oneshot::channel();
        plugin
            .command_tx
            .blocking_send(JvmCommand::Shutdown { respond_to: tx })
            .map_err(|e| format!("Failed to send command to shutdown: {e}"))?;
        rx.blocking_recv()
            .map_err(|e| format!("Unable to receive response from shutdown: {e}"))?
            .map_err(|e| format!("Failed to shutdown: {e}"))?;
    }

    Ok(())
}

pub struct PatchBukkitPlugin {
    pub command_tx: mpsc::Sender<JvmCommand>,
    pub runtime: Arc<tokio::runtime::Runtime>,
}

impl PatchBukkitPlugin {
    #[must_use]
    pub fn new() -> Self {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .thread_name("patchbukkit-worker")
                .enable_all()
                .build()
                .expect("Failed to create PatchBukkit Tokio runtime"),
        );

        let (tx, rx) = mpsc::channel(4096);

        std::thread::Builder::new()
            .name("patchbukkit-jvm-worker".to_string())
            .spawn(move || {
                JvmWorker::new(rx).attach_thread();
            })
            .unwrap();
        Self {
            command_tx: tx,
            runtime,
        }
    }
}

impl Default for PatchBukkitPlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod init_wait_tests {
    use std::{sync::Arc, time::Duration};

    use super::InitState;

    #[test]
    fn stop_waits_for_a_running_initialization_only_as_long_as_allowed() {
        let state = InitState::new();
        // Never started: nothing to wait for.
        assert!(state.wait(Duration::from_secs(60)));
        state
            .started
            .store(true, std::sync::atomic::Ordering::Release);
        let begin = std::time::Instant::now();
        assert!(!state.wait(Duration::from_millis(100)));
        assert!(begin.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn stop_goes_on_when_the_initialization_ends() {
        let state = Arc::new(InitState::new());
        state
            .started
            .store(true, std::sync::atomic::Ordering::Release);
        let ending = Arc::clone(&state);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            ending.finish();
        });
        let begin = std::time::Instant::now();
        assert!(state.wait(Duration::from_secs(60)));
        assert!(begin.elapsed() < Duration::from_secs(30));
        thread.join().expect("thread");
    }
}
