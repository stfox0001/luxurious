//! The main token's side of the access protocol: who holds MT, which regions its chain borrowed
//! (FINAL §3.9.2, §3.9.3).
//!
//! MT itself is the plugin root admission in `pumpkin-plugin-runtime` (a fair gate in `regions`
//! mode). That crate does not know the core; its `RootAdmissionHook` is implemented next to both
//! (`pumpkin-wasm-host-common`) and reports admissions here: [`MainToken::acquired`] after a root
//! is admitted and [`MainToken::release`] before the admission is handed on. So a chain's borrows
//! are reopened before the next root can run.

use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use dashmap::DashMap;

use super::{
    gate::{BorrowError, ChainId, RegionGate, in_element, is_taker, protocol_violation},
    regionizer::RegionId,
};

/// The core's record of the main token: its holder and the regions each chain borrowed.
#[derive(Debug, Default)]
pub struct MainToken {
    holder: AtomicU64,
    borrows: DashMap<ChainId, Vec<Arc<RegionGate>>>,
}

static MAIN_TOKEN: LazyLock<Arc<MainToken>> = LazyLock::new(|| Arc::new(MainToken::default()));

thread_local! {
    /// The chain this thread was admitted for: the fallback of `no_mt_in_element` when no chain
    /// probe is installed (tests with their own [`MainToken`]).
    static ADMITTED_HERE: RefCell<Option<(Arc<MainToken>, ChainId)>> = const { RefCell::new(None) };
    /// The chain of the code running on this thread, set by [`with_chain`] (core roots).
    static CHAIN_HERE: Cell<ChainId> = const { Cell::new(0) };
}

/// Reads the chain of the current task (the runtime's `ReentryContext`), installed by the root
/// admission hook.
static CHAIN_PROBE: OnceLock<fn() -> Option<ChainId>> = OnceLock::new();

/// The server's main token.
#[must_use]
pub fn main_token() -> &'static Arc<MainToken> {
    &MAIN_TOKEN
}

/// Installs the probe that names the chain of the current task. False if one was installed.
pub fn set_chain_probe(probe: fn() -> Option<ChainId>) -> bool {
    CHAIN_PROBE.set(probe).is_ok()
}

/// Runs `f` as code of `chain` on this thread (core roots that do not run in the runtime's
/// context scope), so `no_mt_in_element` knows it.
pub fn with_chain<R>(chain: ChainId, f: impl FnOnce() -> R) -> R {
    struct Restore(ChainId);
    impl Drop for Restore {
        fn drop(&mut self) {
            CHAIN_HERE.set(self.0);
        }
    }
    let _restore = Restore(CHAIN_HERE.replace(chain));
    f()
}

/// sandfix: runs `f`, which polls futures that may admit a main-token chain on this thread and
/// may hand them on unfinished (a portal search over its wait finishes on a task), and then
/// forgets any chain admitted here meanwhile: its code goes on elsewhere, so this thread's next
/// element (the region's tick) is not code of that chain for `no_mt_in_element`.
pub(crate) fn admissions_stay_inside<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(Option<(Arc<MainToken>, ChainId)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take();
            ADMITTED_HERE.with_borrow_mut(|admitted| *admitted = before);
        }
    }
    let _restore = Restore(ADMITTED_HERE.with_borrow(Clone::clone));
    f()
}

/// The chain the code on this thread belongs to, if it holds `token`'s MT.
fn holding_chain() -> Option<ChainId> {
    if let Some(holder) = main_token().holder() {
        let here = CHAIN_HERE.get();
        if here == holder {
            return Some(here);
        }
        if let Some(probe) = CHAIN_PROBE.get()
            && probe() == Some(holder)
        {
            return Some(holder);
        }
    }
    ADMITTED_HERE.with_borrow_mut(|admitted| {
        let (token, chain) = admitted.as_ref()?;
        let chain = *chain;
        if token.holder() == Some(chain) {
            return Some(chain);
        }
        // The chain ended (its root dropped on another thread): forget it.
        *admitted = None;
        None
    })
}

/// The chain that holds the server's main token, if the code on this thread belongs to it.
///
/// [`with_chain`] (core roots outside the runtime's context), else the chain probe (the
/// runtime's task context). Without a probe (tests) the thread that was admitted counts.
///
/// This is the "current chain" of the access protocol (FINAL §3.9.3 step 3): only it borrows.
/// Unlike the `no_mt_in_element` check it never trusts the admitting thread once a probe is
/// installed, because a tokio worker that admitted a chain runs unrelated tasks afterwards.
/// One `SeqCst` load when nobody holds MT.
#[must_use]
pub fn current_chain() -> Option<ChainId> {
    let holder = main_token().holder()?;
    if CHAIN_HERE.get() == holder {
        return Some(holder);
    }
    if let Some(probe) = CHAIN_PROBE.get() {
        return (probe() == Some(holder)).then_some(holder);
    }
    ADMITTED_HERE.with_borrow(|admitted| {
        admitted
            .as_ref()
            .filter(|(token, chain)| *chain == holder && Arc::ptr_eq(token, main_token()))
            .map(|_| holder)
    })
}

/// `no_mt_in_element` (FINAL §6): an element must not start in code of the chain that holds MT.
pub(crate) fn check_no_mt_in_element() {
    if let Some(chain) = holding_chain() {
        protocol_violation(
            "no_mt_in_element",
            format_args!("an element started in code of main-token chain {chain}"),
        );
    }
}

impl MainToken {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The chain that holds MT.
    #[must_use]
    pub fn holder(&self) -> Option<ChainId> {
        match self.holder.load(Ordering::SeqCst) {
            0 => None,
            chain => Some(chain),
        }
    }

    /// MT was admitted to `chain` on the current thread.
    pub fn acquired(self: &Arc<Self>, chain: ChainId) {
        debug_assert_ne!(chain, 0, "chain id 0 means no chain");
        let previous = self.holder.swap(chain, Ordering::SeqCst);
        if previous != 0 {
            protocol_violation(
                "single_holder",
                format_args!("chain {chain} admitted while chain {previous} holds the main token"),
            );
        }
        ADMITTED_HERE.with_borrow_mut(|admitted| *admitted = Some((Arc::clone(self), chain)));
        // S11 FIX: the region whose code dispatches the chain (an event or command of its tick),
        // for the plugin-visible numbers of handlers that run on another thread.
        if let Some(region) = super::region::current_innermost() {
            super::region::set_dispatch_region(chain, Some(region));
        }
    }

    /// `chain` ends: reopens every region it borrowed. Called before MT is handed on.
    pub fn release(&self, chain: ChainId) {
        // Cleared first: a region born from now on is not lent to this chain (see `new_gate`).
        let _ = self
            .holder
            .compare_exchange(chain, 0, Ordering::SeqCst, Ordering::SeqCst);
        super::region::clear_chain_time(chain);
        if let Some((_, gates)) = self.borrows.remove(&chain) {
            for gate in gates {
                gate.release(chain);
            }
        }
        ADMITTED_HERE.with_borrow_mut(|admitted| {
            if admitted.as_ref().is_some_and(|(_, held)| *held == chain) {
                *admitted = None;
            }
        });
    }

    fn check_holder(&self, chain: ChainId) -> Result<(), BorrowError> {
        let holder = self.holder.load(Ordering::SeqCst);
        if holder == chain && chain != 0 {
            return Ok(());
        }
        protocol_violation(
            "only_holder_borrows",
            format_args!("chain {chain} borrows while chain {holder} holds the main token"),
        );
        Err(BorrowError::NotHolder { chain, holder })
    }

    /// Borrows one region for `chain`, which must hold MT: waits for its in-flight elements and
    /// keeps it paused until the chain ends.
    pub fn borrow(&self, chain: ChainId, gate: &Arc<RegionGate>) -> Result<(), BorrowError> {
        self.borrow_all(chain, std::slice::from_ref(gate))
    }

    /// Borrows several regions: all are set draining first, then each is waited for, so the
    /// latency is the largest drain, not the sum (AR X1).
    pub fn borrow_all(&self, chain: ChainId, gates: &[Arc<RegionGate>]) -> Result<(), BorrowError> {
        self.check_holder(chain)?;
        if in_element() {
            protocol_violation(
                "no_element_while_waiting",
                format_args!("chain {chain} borrows from inside an element"),
            );
        }
        let leaf_locks = pumpkin_inventory::packet_lock::leaf_locks_held();
        if leaf_locks != 0 {
            protocol_violation(
                "no_leaf_lock",
                format_args!("chain {chain} borrows with {leaf_locks} leaf locks held"),
            );
        }
        let mut draining = Vec::with_capacity(gates.len());
        for gate in gates {
            if gate.is_lent_to(chain) {
                continue;
            }
            gate.start_drain(chain)?;
            // Recorded before waiting, so the release reopens it whatever happens next.
            self.record(chain, gate);
            draining.push(gate);
        }
        for gate in draining {
            gate.finish_drain(chain);
        }
        Ok(())
    }

    /// Takes a region for `chain` only if that needs no wait (merges, the save cut: rule R7).
    pub fn try_borrow(&self, chain: ChainId, gate: &Arc<RegionGate>) -> Result<bool, BorrowError> {
        self.check_holder(chain)?;
        if gate.is_lent_to(chain) {
            return Ok(true);
        }
        if gate.try_lend(chain) {
            self.record(chain, gate);
            return Ok(true);
        }
        Ok(false)
    }

    /// Takes a region for `taker` (a [`super::gate::taker_id`]: a driver applying a merge at its
    /// tick end, the save cut) without MT and without waiting (rule R7, FINAL §3.2, §3.12).
    /// False: an element is in flight or a chain or another taker holds it. A chain that wants
    /// the region meanwhile waits until [`MainToken::end_take`].
    pub fn try_take(&self, taker: ChainId, gate: &Arc<RegionGate>) -> bool {
        debug_assert!(is_taker(taker), "{taker} is not a taker id");
        if gate.try_lend(taker) {
            self.record(taker, gate);
            return true;
        }
        false
    }

    /// Gives back every region `taker` took.
    pub fn end_take(&self, taker: ChainId) {
        debug_assert!(is_taker(taker), "{taker} is not a taker id");
        if let Some((_, gates)) = self.borrows.remove(&taker) {
            for gate in gates {
                gate.release(taker);
            }
        }
    }

    fn record(&self, chain: ChainId, gate: &Arc<RegionGate>) {
        let mut borrows = self.borrows.entry(chain).or_default();
        if !borrows.iter().any(|held| Arc::ptr_eq(held, gate)) {
            borrows.push(Arc::clone(gate));
        }
    }

    /// Whether `chain` (or a taker) holds `region`.
    #[must_use]
    pub fn holds(&self, chain: ChainId, region: RegionId) -> bool {
        self.borrows.get(&chain).is_some_and(|gates| {
            gates
                .iter()
                .any(|gate| gate.region() == region && gate.is_lent_to(chain))
        })
    }

    /// Regions borrowed by `chain`, in borrow order.
    #[must_use]
    pub fn borrowed(&self, chain: ChainId) -> Vec<RegionId> {
        self.borrows
            .get(&chain)
            .map(|gates| gates.iter().map(|gate| gate.region()).collect())
            .unwrap_or_default()
    }

    /// The proof for `Regionizer::apply_merge` that `chain` holds the partners.
    pub fn holder_proof(&self, chain: ChainId) -> impl Fn(RegionId) -> bool + '_ {
        move |region| self.holds(chain, region)
    }

    /// The gate of a region born now: lent to the MT holder if a chain is active (FINAL §3.2),
    /// so a plugin writing into a fresh area cannot race the new region's first tick.
    #[must_use]
    pub fn new_gate(&self, region: RegionId) -> Arc<RegionGate> {
        let holder = self.holder.load(Ordering::SeqCst);
        if holder == 0 {
            return Arc::new(RegionGate::new(region));
        }
        let gate = Arc::new(RegionGate::new_lent(region, holder));
        self.record(holder, &gate);
        if self.holder.load(Ordering::SeqCst) != holder {
            // The chain ended meanwhile and its release may have missed this gate.
            if let Some(mut gates) = self.borrows.get_mut(&holder) {
                gates.retain(|held| !Arc::ptr_eq(held, &gate));
            }
            self.borrows.remove_if(&holder, |_, gates| gates.is_empty());
            gate.release(holder);
        }
        gate
    }
}
