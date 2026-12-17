use std::future::Future;

use crate::chain::{
    AdmissionKind, ReentryContext, RootAdmission, RootAdmissionGuard, scope, unadmitted_here,
};

mod sealed {
    pub trait StorePolicy {}
}

#[doc(hidden)]
pub trait StorePolicy: sealed::StorePolicy + Clone + Send + Sync + 'static {
    const NAME: &'static str;
}

/// Serializes synchronous guest roots while allowing callbacks from the active
/// causal chain to re-enter stores already on that chain.
#[derive(Clone, Debug)]
pub struct LegacySyncReentry {
    root_admission: RootAdmission,
}

impl LegacySyncReentry {
    pub const NAME: &'static str = "LegacySyncReentry";

    /// Creates one admission authority. Clone and share this policy across all
    /// Stores that can participate in the same synchronous plugin call graph.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root_admission: RootAdmission::new(),
        }
    }

    /// Like [`Self::new`] with the given admission gate. `regions` mode uses
    /// [`AdmissionKind::Fair`]; [`Self::new`] keeps today's semaphore.
    #[must_use]
    pub fn with_admission(kind: AdmissionKind) -> Self {
        Self {
            root_admission: RootAdmission::with_kind(kind),
        }
    }

    #[must_use]
    pub fn admission_kind(&self) -> AdmissionKind {
        self.root_admission.kind()
    }

    /// The context of the current task when it belongs to a chain of this authority. Inside
    /// [`crate::unadmitted`] without a chain: a new chain of this authority that does not hold
    /// the admission, so the call runs without waiting for it (bug lock-2).
    #[must_use]
    pub fn inherited_context(&self) -> Option<ReentryContext> {
        ReentryContext::current()
            .filter(|context| self.root_admission.admits(*context))
            .or_else(|| unadmitted_here().then(|| self.root_admission.unadmitted_context()))
    }

    /// Admits a new root chain. Core roots (commands, cross-region mechanics, one root per
    /// event dispatch) take it like guest roots and run their work in
    /// [`crate::context_scope`] with the guard's context, so nested guest calls inherit it.
    pub async fn acquire_root(&self) -> wasmtime::Result<RootAdmissionGuard> {
        self.root_admission.acquire_root().await
    }

    /// Chain id of the root that holds the admission right now.
    #[must_use]
    pub fn holder(&self) -> Option<u64> {
        self.root_admission.holder()
    }

    /// Whether the current task belongs to the chain that holds the admission (the main
    /// token, FINAL §3.9.2).
    #[must_use]
    pub fn current_task_holds_admission(&self) -> bool {
        self.inherited_context()
            .is_some_and(|context| self.root_admission.is_held_by(context))
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn root_context(&self) -> ReentryContext {
        self.root_admission.root_context()
    }

    /// Runs Store bootstrap work under the same admission authority used by
    /// subsequent guest calls.
    pub async fn scope_bootstrap<T>(
        &self,
        future: impl Future<Output = wasmtime::Result<T>>,
    ) -> wasmtime::Result<T> {
        if let Some(context) = self.inherited_context() {
            tracing::trace!(
                wasm_plugin_admission_id = context.admission_id,
                wasm_plugin_chain_id = context.chain_id,
                wasm_plugin_reentry_depth = context.depth,
                "Inherited legacy Wasm plugin root admission"
            );
            return scope(context, future).await;
        }

        let admission = self.acquire_root().await?;
        let context = admission.context();
        let output = scope(context, future).await;
        drop(admission);
        output
    }
}

impl Default for LegacySyncReentry {
    fn default() -> Self {
        Self::new()
    }
}

impl sealed::StorePolicy for LegacySyncReentry {}

impl StorePolicy for LegacySyncReentry {
    const NAME: &'static str = Self::NAME;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod unadmitted_tests {
    use std::time::Duration;

    use super::LegacySyncReentry;
    use crate::chain::{ReentryContext, unadmitted};

    /// Bug lock-2: code in `unadmitted` runs guest work while another root holds the admission
    /// (an `AsyncPlayerPreLoginEvent` handler beside the server tick), in a chain of the same
    /// authority that never holds it; admitted chains inside it are unchanged.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unadmitted_work_does_not_wait_for_the_admission() {
        let policy = LegacySyncReentry::new();
        let held = policy.acquire_root().await.expect("root");
        assert!(policy.inherited_context().is_none(), "no chain here");

        let inside = tokio::time::timeout(
            Duration::from_secs(5),
            unadmitted(async {
                let context = policy.inherited_context().expect("an unadmitted chain");
                let holds = policy.current_task_holds_admission();
                let bootstrapped = policy.scope_bootstrap(async { Ok(7) }).await.expect("ran");
                (context, holds, bootstrapped)
            }),
        )
        .await
        .expect("unadmitted work must not wait for the held admission");
        let (context, holds, bootstrapped) = inside;
        assert_ne!(context.chain_id, held.context().chain_id);
        assert!(!holds, "an unadmitted chain never holds the admission");
        assert_eq!(bootstrapped, 7);

        // Inside an admitted chain, `unadmitted` keeps that chain.
        let chain = held.context();
        let kept =
            crate::chain::scope(chain, unadmitted(async { ReentryContext::current() })).await;
        assert_eq!(kept, Some(chain));
        drop(held);
    }
}
