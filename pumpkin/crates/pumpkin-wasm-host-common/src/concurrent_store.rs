use std::sync::Arc;

use pumpkin_core::plugin::PluginManager;
use pumpkin_plugin_runtime::{RuntimeSpawner, SpawnError, SpawnFuture, StoreExecutor};
use wasmtime::Store;

use super::state::PluginHostState;

pub use pumpkin_plugin_runtime::{LegacyGuestScope, LegacySyncReentry, StoreMode};

pub type LegacyStore = StoreExecutor<PluginHostState, LegacySyncReentry>;

pub struct TokioSpawner {
    runtime: tokio::runtime::Handle,
}

impl TokioSpawner {
    #[must_use]
    pub const fn new(runtime: tokio::runtime::Handle) -> Self {
        Self { runtime }
    }
}

impl RuntimeSpawner for TokioSpawner {
    fn spawn(&self, task: SpawnFuture) -> Result<(), SpawnError> {
        drop(self.runtime.spawn(task));
        Ok(())
    }

    fn spawn_blocking(&self, task: Box<dyn FnOnce() + Send + 'static>) -> Result<(), SpawnError> {
        drop(self.runtime.spawn_blocking(task));
        Ok(())
    }
}

pub async fn start_legacy_store(
    store: Store<PluginHostState>,
    policy: LegacySyncReentry,
    spawner: Arc<dyn RuntimeSpawner>,
    mode: StoreMode,
) -> wasmtime::Result<LegacyStore> {
    pumpkin_plugin_runtime::isolate_thread_state(PluginManager::replace_blocked_dispatches);
    StoreExecutor::start(store, policy, spawner, mode).await
}

/// Logs a failed call into a plugin. The same failure is logged once a minute with a count: a
/// plugin that stopped fails on every event (issue 4292).
pub fn log_plugin_failure(what: &str, plugin: &str, id: u32, error: &wasmtime::Error) {
    let message = format!("{error:#}");
    if let Some(left_out) =
        pumpkin_plugin_runtime::admit_log(&format!("{what}\0{plugin}\0{message}"))
    {
        if left_out == 0 {
            tracing::error!(plugin, id, "{what}: {message}");
        } else {
            tracing::error!(
                plugin,
                id,
                "{what}: {message} ({left_out} more since the last one)"
            );
        }
    }
}
