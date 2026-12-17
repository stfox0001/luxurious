//! The save cut of region mode (FINAL §3.12, step S12).
//!
//! A save serializes every live entity and player while no region is inside an element: one
//! core root borrows every region of the saved worlds (they drain to element boundaries and
//! stay lent), the entities and players are serialized into memory, the root ends (the regions
//! go on), and the files are written afterwards. Every live entity is in exactly one world's
//! list at the cut, and no `change_world` or teleport (they run under the borrows of both
//! regions) can straddle it, so each entity is written exactly once, also across worlds.
//!
//! `global`, and region mode without core roots (S7's config region mode, which has nothing to
//! borrow with): the save runs as before, without a cut.
//!
//! Regions whose driver hung at shutdown are excluded ([`exclude_regions`]): their chunks and
//! players are never saved again in this process (FINAL §3.12 step 2, "never saved
//! concurrently"); their entities count as strays, so the chunks they left keep their old
//! records.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::level::SyncEntityChunk;
use tracing::error;

use super::Server;
use super::regions::borrow;
use super::regions::gate::ChainId;
use super::regions::regionizer::RegionId;
use crate::data::player_server::PlayerWrite;
use crate::entity::player::Player;
use crate::world::World;

/// Taker ids of the final cut ([`Server::with_final_cut`]), apart from the merge takers.
static NEXT_TAKER: AtomicU64 = AtomicU64::new(0);
const SAVE_TAKERS: u64 = 1 << 62;

/// How long the final cut waits for the main token without region loops (with them:
/// `shutdown_join_timeout_ms`).
const FINAL_CUT_WAIT: Duration = Duration::from_secs(10);

/// How long a quit waits for the save cut that writes its player (s12t review fix); then it
/// writes the player itself, as without the cuts.
const QUIT_CUT_WAIT: Duration = Duration::from_secs(5);

/// Regions taken by the final cut without the main token; given back on drop.
pub struct TakenRegions(ChainId);

impl Drop for TakenRegions {
    fn drop(&mut self) {
        borrow::main_token().end_take(self.0);
    }
}

/// Where a [`BorrowingRoot`] is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The helper waits for the main token.
    Waiting,
    /// The caller gave up waiting: the helper ends its root at once when it gets one.
    Abandoned,
    /// The helper has the main token and borrows the regions: the caller no longer gives up
    /// (S12 fix: giving up here would find healthy regions draining for the helper's own
    /// chain, and leave them out of the save).
    Borrowing,
    /// The helper's chain borrowed the regions; the caller saves.
    Ready,
    /// The caller is done: the helper ends its root.
    Finished,
}

/// A core root on a helper thread that borrowed the regions for a caller that must not wait for
/// the main token without a limit (the final cut). Waiting is given up without cancelling the
/// admission: a helper that gets the main token later finds [`Phase::Abandoned`] and ends.
struct BorrowingRoot {
    sync: Arc<(Mutex<Phase>, Condvar)>,
    helper: Option<std::thread::JoinHandle<()>>,
}

impl BorrowingRoot {
    /// `None`: the main token did not come within `wait`.
    fn start(
        server: &Arc<Server>,
        worlds: &[Arc<World>],
        excluded: &[RegionId],
        wait: Duration,
    ) -> Option<Self> {
        let sync = Arc::new((Mutex::new(Phase::Waiting), Condvar::new()));
        let helper = {
            let (server, worlds, excluded, sync) = (
                server.clone(),
                worlds.to_vec(),
                excluded.to_vec(),
                sync.clone(),
            );
            std::thread::Builder::new()
                .name("Save-Cut".into())
                .spawn(move || {
                    let (phase, cv) = &*sync;
                    let lock = || phase.lock().unwrap_or_else(PoisonError::into_inner);
                    server.plugin_manager.run_as_core_root(&server, || {
                        let mut phase = lock();
                        if *phase == Phase::Abandoned {
                            return;
                        }
                        *phase = Phase::Borrowing;
                        drop(phase);
                        if let Some(chain) = borrow::current_chain() {
                            borrow_regions(chain, &worlds, &excluded);
                        }
                        let mut phase = lock();
                        *phase = Phase::Ready;
                        cv.notify_all();
                        while *phase != Phase::Finished {
                            phase = cv.wait(phase).unwrap_or_else(PoisonError::into_inner);
                        }
                    });
                })
        };
        let Ok(helper) = helper else {
            error!("could not start the save cut's thread; taking the regions without it");
            return None;
        };
        let deadline = Instant::now() + wait;
        let (phase, cv) = &*sync;
        let mut state = phase.lock().unwrap_or_else(PoisonError::into_inner);
        while *state == Phase::Waiting {
            let now = Instant::now();
            if now >= deadline {
                *state = Phase::Abandoned;
                drop(state);
                tracing::warn!(
                    "a plugin chain holds the main token at the final save for more than {} ms; \
                     saving without it",
                    wait.as_millis()
                );
                // Not joined: it ends when the stuck chain lets it in.
                return None;
            }
            state = cv
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        // Admitted: the borrows end (the loops are stopped, so draining is short).
        while *state == Phase::Borrowing {
            state = cv.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        drop(state);
        Some(Self {
            sync,
            helper: Some(helper),
        })
    }
}

impl Drop for BorrowingRoot {
    fn drop(&mut self) {
        let (phase, cv) = &*self.sync;
        *phase.lock().unwrap_or_else(PoisonError::into_inner) = Phase::Finished;
        cv.notify_all();
        if let Some(helper) = self.helper.take() {
            let _ = helper.join();
        }
    }
}

/// Regions left out of every save (their driver did not end at shutdown).
static EXCLUDED: Mutex<Vec<RegionId>> = Mutex::new(Vec::new());
/// Whether [`EXCLUDED`] has an entry: the common case is one load.
static ANY_EXCLUDED: AtomicBool = AtomicBool::new(false);

/// Leaves `regions` out of every later save of this process (FINAL §3.12 step 2).
pub fn exclude_regions(regions: &[RegionId]) {
    if regions.is_empty() {
        return;
    }
    let mut excluded = EXCLUDED.lock().unwrap_or_else(PoisonError::into_inner);
    for region in regions {
        if !excluded.contains(region) {
            excluded.push(*region);
        }
    }
    ANY_EXCLUDED.store(true, Ordering::Release);
}

/// Whether region `id` is excluded from saves.
#[must_use]
pub fn is_excluded(id: RegionId) -> bool {
    ANY_EXCLUDED.load(Ordering::Acquire)
        && EXCLUDED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id)
}

fn excluded() -> Vec<RegionId> {
    if !ANY_EXCLUDED.load(Ordering::Acquire) {
        return Vec::new();
    }
    EXCLUDED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Whether `player` stands in a chunk of an excluded region: its files keep their last save.
#[must_use]
pub fn is_player_excluded(player: &Player) -> bool {
    if !ANY_EXCLUDED.load(Ordering::Acquire) {
        return false;
    }
    let entity = &player.living_entity.entity;
    let world = entity.world.load();
    world
        .regions()
        .and_then(|regions| regions.owner_id(entity.chunk_pos.load()))
        .is_some_and(is_excluded)
}

/// Test hook: forgets the excluded regions.
#[cfg(test)]
pub fn clear_excluded() {
    EXCLUDED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    ANY_EXCLUDED.store(false, Ordering::Release);
}

/// The autosave cuts of one server: requests that come in while a cut runs are served by the
/// next one, and requests made before a cut started are served by that cut. So the worlds
/// whose autosaves fall on the same tick share one cut.
#[derive(Default)]
pub struct SaveCutState {
    requested: AtomicU64,
    done: AtomicU64,
    running: tokio::sync::Mutex<()>,
    /// The order in which the cuts of `save-all` and the autosaves write (s12t fix).
    order: WriteOrder,
    /// Players that left the world lists and whose leave a cut saves (s12t fix).
    departed: Mutex<Vec<Departure>>,
    /// The final save of the players at the stop succeeded: the stop then deletes a journal an
    /// earlier cut left (its files are all older than the stop's).
    final_players_saved: AtomicBool,
    /// Test hooks (s12t review), per server so that no other test's cut takes them.
    #[cfg(test)]
    pub hooks: TestHooks,
}

/// Test hooks of [`SaveCutState`].
#[cfg(test)]
#[derive(Default)]
pub struct TestHooks {
    /// The next cut stops right after committing its journal, as if the process were killed.
    pub kill_after_journal: AtomicBool,
    /// The cuts' entity writes fail (nothing is written), as a full disk would.
    pub fail_entity_writes: AtomicBool,
    /// The cuts' journal commits fail.
    pub fail_journal_commit: AtomicBool,
    /// The next autosave cut stops after it serialized (before its journal): it sends on the
    /// first channel and goes on once the second one has a message (or is dropped).
    pub pause_after_cut: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

/// The cuts write in the order they were taken (s12t fix, found by the hard-kill loop): two
/// saves whose writes overlap can leave the entity files of the older cut over those of the
/// newer one while the (stamped) player files are the newer, so an item a player picked up in
/// between is then in a player file and on the ground. A cut takes its turn while it holds the
/// regions; its writes wait for the turns before it. Nothing is held while a cut waits for the
/// main token, so a caller that holds it (a plugin's `save-all`) never waits for a cut that
/// waits for it.
#[derive(Default)]
struct WriteOrder {
    taken: AtomicU64,
    /// The turn that writes now, and the later turns that already ended.
    turns: Mutex<(u64, std::collections::BTreeSet<u64>)>,
    changed: tokio::sync::Notify,
}

/// A turn of [`WriteOrder`]; it ends when dropped (written, failed or never written).
pub struct WriteTurn {
    server: Arc<Server>,
    turn: u64,
}

impl WriteTurn {
    /// Takes the next turn; called inside the cut.
    fn take(server: &Arc<Server>) -> Self {
        let turn = server
            .save_cut_state
            .order
            .taken
            .fetch_add(1, Ordering::AcqRel);
        Self {
            server: server.clone(),
            turn,
        }
    }

    /// Waits until every earlier turn ended.
    async fn wait(&self) {
        let order = &self.server.save_cut_state.order;
        loop {
            let changed = order.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if order.turns.lock().unwrap_or_else(PoisonError::into_inner).0 >= self.turn {
                return;
            }
            changed.await;
        }
    }
}

impl Drop for WriteTurn {
    fn drop(&mut self) {
        let order = &self.server.save_cut_state.order;
        let mut turns = order.turns.lock().unwrap_or_else(PoisonError::into_inner);
        turns.1.insert(self.turn);
        loop {
            let next = turns.0;
            if !turns.1.remove(&next) {
                break;
            }
            turns.0 = next + 1;
        }
        drop(turns);
        order.changed.notify_waiters();
    }
}

/// Where the save of a departed player stands ([`SaveCutState::departed`]).
const QUEUED: u8 = 0;
const IN_A_CUT: u8 = 1;
const SAVED: u8 = 2;
const NOT_SAVED: u8 = 3;

/// A player that left the world lists and whose files a cut writes ([`Server::depart`]).
pub struct Departure {
    player: Arc<Player>,
    state: Arc<DepartureState>,
}

#[derive(Default)]
pub struct DepartureState {
    status: std::sync::atomic::AtomicU8,
    changed: tokio::sync::Notify,
}

impl DepartureState {
    fn set(&self, status: u8) {
        self.status.store(status, Ordering::Release);
        self.changed.notify_waiters();
    }
}

/// The departed players a cut serialized: saved once the cut wrote its player files,
/// otherwise (a failed write, a cut given up at the stop) their quits write them.
struct DrainedDepartures {
    states: Vec<Arc<DepartureState>>,
    written: bool,
}

impl Drop for DrainedDepartures {
    fn drop(&mut self) {
        let status = if self.written { SAVED } else { NOT_SAVED };
        for state in &self.states {
            state.set(status);
        }
    }
}

impl DrainedDepartures {
    /// Keeps the departures the cut serialized (`included`, in drain order); the others (in a
    /// region the cut leaves out, or no longer persisting) are not saved by it, and their quits
    /// write them (s12t review fix).
    fn keep_included(&mut self, included: &[bool]) {
        let mut included = included.iter();
        self.states.retain(|state| {
            let keep = included.next().copied().unwrap_or(false);
            if !keep {
                state.set(NOT_SAVED);
            }
            keep
        });
    }
}

/// The players of one cut: the departed ones it serialized, the player data for its journal,
/// and the writer of their files.
struct CutPlayers {
    departed: DrainedDepartures,
    journal: Vec<(uuid::Uuid, pumpkin_nbt::compound::NbtCompound)>,
    write: Box<dyn FnOnce() -> PlayerWrite + Send>,
}

/// One entity chunk of a cut, frozen at the cut (s12t review fix B1): `copy` holds the records
/// as the cut serialized them and nothing else changes it, so the cut journals and writes
/// exactly that moment even when a later cut already put newer records into `source`.
pub struct FrozenChunk {
    pos: Vector2<i32>,
    source: SyncEntityChunk,
    copy: SyncEntityChunk,
}

/// Freezes the changed chunks of a cut (inside the cut). The dirty flag of a source is
/// cleared here, under its lock, so a change after the cut marks it again and the next cut
/// takes it: an earlier write can no longer clear the mark of a newer change.
fn freeze(chunks: Vec<(Vector2<i32>, SyncEntityChunk)>) -> Vec<FrozenChunk> {
    use pumpkin_world::chunk::io::Dirtiable;
    chunks
        .into_iter()
        .filter_map(|(pos, source)| {
            let data = source.data.lock().unwrap_or_else(PoisonError::into_inner);
            if !source.is_dirty() {
                return None;
            }
            let copy = pumpkin_world::chunk::ChunkEntityData::empty(pos.x, pos.y, false);
            (*copy.data.lock().unwrap_or_else(PoisonError::into_inner)).clone_from(&data);
            copy.mark_dirty(true);
            source.mark_dirty(false);
            drop(data);
            Some(FrozenChunk {
                pos,
                source,
                copy: Arc::new(copy),
            })
        })
        .collect()
}

/// Writes the frozen chunks of a cut into the files of `world`. A chunk unloaded since the cut
/// is left out: its unload wrote (or writes) newer records. After a failure the sources are
/// marked changed again, so the next cut writes them.
async fn write_frozen(world: &World, chunks: &[FrozenChunk]) -> Result<(), String> {
    use pumpkin_world::chunk::io::Dirtiable;
    let live = |chunk: &&FrozenChunk| chunk.source.live.load(Ordering::Acquire);
    let to_write: Vec<_> = chunks
        .iter()
        .filter(live)
        .map(|chunk| (chunk.pos, chunk.copy.clone()))
        .collect();
    let result = world.level.write_entity_chunks_durably(to_write).await;
    if result.is_err() {
        for chunk in chunks.iter().filter(live) {
            chunk.source.mark_dirty(true);
        }
    }
    result
}

/// K3/K5: generated entities still waiting for their chunk's owner enter the world inside the
/// cut, on its chain (which borrowed every region it saves; an unowned chunk is the chain's
/// to write), so the cut serializes them. Those of a region the cut leaves out stay for their
/// owner. The final cut of a shutdown takes no chain on this thread: there the world's
/// shutdown writes what waits into the chunks' records (`World::store_generated_records`).
fn add_waiting_generated(worlds: &[Arc<World>], cut: &Cut) {
    for world in worlds {
        world.add_cut_generated(&|chunk| cut.skips_chunk(world, chunk));
    }
}

/// What a running cut leaves out.
pub struct Cut {
    excluded: Vec<RegionId>,
}

impl Cut {
    /// Whether this cut leaves a region out.
    #[must_use]
    pub const fn leaves_out_regions(&self) -> bool {
        !self.excluded.is_empty()
    }

    /// Whether `chunk` of `world` belongs to an excluded region.
    #[must_use]
    pub fn skips_chunk(&self, world: &World, chunk: Vector2<i32>) -> bool {
        !self.excluded.is_empty()
            && world
                .regions()
                .and_then(|regions| regions.owner_id(chunk))
                .is_some_and(|owner| self.excluded.contains(&owner))
    }

    /// Whether `player` stands in a chunk of an excluded region.
    #[must_use]
    pub fn skips_player(&self, player: &Player) -> bool {
        let entity = &player.living_entity.entity;
        !self.excluded.is_empty() && self.skips_chunk(&entity.world.load(), entity.chunk_pos.load())
    }
}

/// Borrows for `chain` every live region of `worlds` but the excluded ones, until no new one
/// appears (a region born while the others drained).
fn borrow_regions(chain: ChainId, worlds: &[Arc<World>], excluded: &[RegionId]) {
    let token = borrow::main_token();
    for _ in 0..16 {
        let missing: Vec<_> = worlds
            .iter()
            .filter_map(|world| world.regions())
            .flat_map(|regions| regions.regions())
            .filter(|region| {
                !region.is_dead()
                    && !excluded.contains(&region.id)
                    && !token.holds(chain, region.id)
            })
            .map(|region| Arc::clone(&region.gate))
            .collect();
        if missing.is_empty() {
            return;
        }
        if let Err(error) = token.borrow_all(chain, &missing) {
            error!("the save cut could not borrow a region: {error:?}");
            return;
        }
    }
    tracing::warn!("regions kept appearing during the save cut; saving anyway");
}

impl Server {
    /// Leaves `regions` out of every later save of this process (FINAL §3.12 step 2): their
    /// entities and players ([`exclude_regions`]) and the block data of their loaded chunks
    /// (S12 fix: the chunk system would otherwise write a state from the middle of a tick next
    /// to the old entities and player files, which duplicates items).
    pub(crate) fn exclude_regions_from_saves(&self, regions: &[RegionId]) {
        if regions.is_empty() {
            return;
        }
        exclude_regions(regions);
        for world in self.worlds.load().iter() {
            let Some(world_regions) = world.regions() else {
                continue;
            };
            let chunks: Vec<_> = world
                .level
                .loaded_chunks
                .iter()
                .map(|entry| *entry.key())
                .filter(|chunk| {
                    world_regions
                        .owner_id(*chunk)
                        .is_some_and(|owner| regions.contains(&owner))
                })
                .collect();
            world.level.exclude_chunks_from_save(chunks);
        }
    }

    /// The longest the stop waits for the main token (the final cut, a quit at stop).
    pub(crate) fn final_cut_wait(&self) -> Duration {
        self.region_loops()
            .map_or(FINAL_CUT_WAIT, |loops| loops.join_timeout())
    }

    /// [`crate::plugin::PluginManager::run_as_core_root_async`] that waits for the main token at
    /// most `wait` (the stop, S12 fix: a stuck chain must not hold the stop up). `None`: the
    /// token did not come in time and `body` did not run. The admission is not cancelled: a
    /// root admitted later is dropped at once.
    pub(crate) async fn run_as_core_root_within<T: Send>(
        &self,
        wait: Duration,
        body: impl std::future::Future<Output = T> + Send,
    ) -> Option<T> {
        use futures::FutureExt;
        let Some(roots) = self.plugin_manager.core_roots() else {
            return Some(body.await);
        };
        if roots.holds_main_token() || roots.in_unadmitted_chain() {
            return Some(self.plugin_manager.run_as_core_root_async(body).await);
        }
        let mut acquire = tokio::spawn(roots.acquire());
        let root = match tokio::time::timeout(wait, &mut acquire).await {
            Ok(Ok(Some(root))) => root,
            // The admission is closed: as `run_as_core_root_async`, without a root.
            Ok(Ok(None)) => return Some(body.await),
            Ok(Err(_)) | Err(_) => return None,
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
        out
    }

    /// Takes the region that owns `chunk` of `world` without the main token (the stop's
    /// fallback when a chain holds the token too long). `Ok(None)`: the chunk has no owner.
    /// `Err(region)`: the region is lent to a chain and cannot be taken.
    pub(crate) fn take_region_of(
        world: &World,
        chunk: Vector2<i32>,
    ) -> Result<Option<TakenRegions>, RegionId> {
        let Some(region) = world
            .regions()
            .and_then(|regions| regions.region_of_chunk(chunk))
        else {
            return Ok(None);
        };
        let taken = TakenRegions(super::regions::gate::taker_id(
            SAVE_TAKERS | NEXT_TAKER.fetch_add(1, Ordering::Relaxed),
        ));
        if borrow::main_token().try_take(taken.0, &region.gate) {
            Ok(Some(taken))
        } else {
            Err(region.id)
        }
    }

    /// Whether saves take the cut: region mode with core roots and a world in region scope.
    #[must_use]
    pub(crate) fn saves_take_cut(&self) -> bool {
        super::regions::access::regions_active()
            && self.plugin_manager.core_roots().is_some()
            && self
                .worlds
                .load()
                .iter()
                .any(|world| world.regions().is_some())
    }

    /// Runs `f` inside the save cut over `worlds`: one core root that borrowed every region of
    /// them (but the excluded ones). Without the cut (see [`Self::saves_take_cut`]) `f` runs
    /// at once. Blocking: never on a Tokio worker, never inside an element.
    pub(crate) fn with_save_cut<R>(
        self: &Arc<Self>,
        worlds: &[Arc<World>],
        f: impl FnOnce(&Cut) -> R,
    ) -> R {
        let cut = Cut {
            excluded: excluded(),
        };
        if !self.saves_take_cut() {
            return f(&cut);
        }
        self.plugin_manager.run_as_core_root(self, || {
            if let Some(chain) = borrow::current_chain() {
                borrow_regions(chain, worlds, &cut.excluded);
            }
            add_waiting_generated(worlds, &cut);
            f(&cut)
        })
    }

    /// The final cut of a shutdown (FINAL §3.12 step 4). The ticker and the region loops are
    /// stopped, so normally the only chains left are short ones (a teleport, a quit): the cut
    /// waits for the main token as long as shutdown waits for a driver
    /// (`shutdown_join_timeout_ms`) and then borrows every region, as every other save does.
    /// If a plugin chain is stuck with the main token, the cut does not wait for it: it takes
    /// the regions without the main token and without waiting (`try_take`, rule R7). A region
    /// that cannot be taken (lent to the stuck chain) is reported and left out of this save like
    /// an excluded region; a chain that wants a taken region waits until the cut ends.
    ///
    /// Blocking: never on a Tokio worker, never inside an element.
    pub(crate) fn with_final_cut<R>(
        self: &Arc<Self>,
        worlds: &[Arc<World>],
        f: impl FnOnce(&Cut) -> R,
    ) -> R {
        let mut cut = Cut {
            excluded: excluded(),
        };
        if !self.saves_take_cut()
            || self
                .plugin_manager
                .core_roots()
                .is_some_and(|roots| roots.holds_main_token())
        {
            return self.with_save_cut(worlds, f);
        }
        let wait = self.final_cut_wait();
        let Some(_root) = BorrowingRoot::start(self, worlds, &cut.excluded, wait) else {
            let _taken = self.take_regions(worlds, &mut cut);
            return f(&cut);
        };
        // `_root` keeps the regions borrowed until `f` returned (or unwound).
        f(&cut)
    }

    /// The fallback of [`Self::with_final_cut`]: takes every region of `worlds` that is not
    /// excluded without the main token; those that cannot be taken join `cut.excluded` and are
    /// excluded from every later save of this process (S12 fix: the two final cuts and the kick
    /// between them must agree on them). The regions are given back when the returned guard
    /// drops.
    fn take_regions(&self, worlds: &[Arc<World>], cut: &mut Cut) -> TakenRegions {
        let token = borrow::main_token();
        let taken = TakenRegions(super::regions::gate::taker_id(
            SAVE_TAKERS | NEXT_TAKER.fetch_add(1, Ordering::Relaxed),
        ));
        let regions: Vec<_> = worlds
            .iter()
            .filter_map(|world| world.regions())
            .flat_map(|regions| regions.regions())
            .filter(|region| !region.is_dead() && !cut.excluded.contains(&region.id))
            .collect();
        for region in regions {
            if !token.try_take(taken.0, &region.gate) {
                error!(
                    "region {} is lent to a plugin chain that did not end at the final save; it \
                     is left out and keeps its last save",
                    region.id
                );
                cut.excluded.push(region.id);
                self.exclude_regions_from_saves(&[region.id]);
            }
        }
        taken
    }

    /// [`Self::with_save_cut`] from async code, on a blocking thread. A caller that already
    /// holds the main token (its chain would wait for the blocking thread's new root) takes the
    /// cut on its own thread.
    ///
    /// # Errors
    /// The cut's thread panicked.
    pub(crate) async fn save_cut<R: Send + 'static>(
        self: &Arc<Self>,
        worlds: Vec<Arc<World>>,
        f: impl FnOnce(&Cut) -> R + Send + 'static,
    ) -> Result<R, String> {
        if self
            .plugin_manager
            .core_roots()
            .is_some_and(|roots| roots.holds_main_token())
        {
            // S12 fix: the drain and the serialization block; a multi-thread runtime moves the
            // worker's other tasks away meanwhile.
            let multi_thread = tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            });
            return Ok(if multi_thread {
                tokio::task::block_in_place(|| self.with_save_cut(&worlds, f))
            } else {
                self.with_save_cut(&worlds, f)
            });
        }
        let server = self.clone();
        self.runtime
            .spawn_blocking(move || server.with_save_cut(&worlds, f))
            .await
            .map_err(|error| format!("the save cut failed: {error}"))
    }

    /// `/save-all` and the management save in region mode: players, advancements and the
    /// entities of every world are serialized in one cut; then the files are written as
    /// [`Self::save_all`] writes them.
    pub(crate) async fn save_all_cut(self: &Arc<Self>) -> Result<(), String> {
        self.management_hub.broadcast_server_saving();

        let world_info_result = self.save_world_info_async().await.map_err(|err| {
            error!("Failed to save world info: {err}");
            format!("Failed to save world info: {err}")
        });

        let worlds = self.worlds.load().to_vec();
        let (server, cut_worlds) = (self.clone(), worlds.clone());
        let (turn, players, frozen) = self
            .save_cut(worlds.clone(), move |cut| {
                // s12t fix: the writes in the order of the cuts ([`WriteOrder`]), and the
                // players that left meanwhile with the online ones.
                let turn = WriteTurn::take(&server);
                let players = server.snapshot_cut_players(cut);
                let frozen: Vec<_> = cut_worlds
                    .iter()
                    .map(|world| {
                        freeze(world.snapshot_entities(&|chunk| cut.skips_chunk(world, chunk)))
                    })
                    .collect();
                (turn, players, frozen)
            })
            .await?;
        turn.wait().await;
        let frozen: Vec<_> = worlds.iter().cloned().zip(frozen).collect();
        let written = self.write_cut(Some(players), &frozen).await;
        // s12t review fix (B4): the turn ends before the rest of the worlds' saves, which fire
        // `WorldSaveEvent` (its handlers take the main token; a plugin chain that holds it may
        // wait for this turn in its own `save-all`).
        drop(turn);
        for world in &worlds {
            world.save_with(Some(Vec::new())).await;
        }
        if let Err(err) = written {
            error!("Failed to save: {err}");
            return Err(format!("Failed to save: {err}"));
        }

        world_info_result?;
        self.management_hub.broadcast_server_saved();
        Ok(())
    }

    /// The players of a cut (inside it): the online ones and those that departed into the
    /// cuts; a departed player the cut does not serialize is given back to its quit.
    fn snapshot_cut_players(self: &Arc<Self>, cut: &Cut) -> CutPlayers {
        let (mut departed, players) = self.drain_departed();
        let snapshot = self.player_data_storage.snapshot_players_with(
            self,
            &|player| cut.skips_player(player),
            &players,
        );
        departed.keep_included(&snapshot.departed_included);
        CutPlayers {
            departed,
            journal: snapshot.journal,
            write: Box::new(snapshot.write),
        }
    }

    /// The writes of one cut, in its turn (s12t review fixes):
    /// 1. the journal is committed (`cut_journal`); without it nothing is written (the
    ///    sources are marked changed again and the departed players go back to their quits);
    ///    a cut with nothing to write deletes an older journal instead;
    /// 2. the player files, then the entity chunks (also after a failed player write, so the
    ///    files get as close to the journal as they can);
    /// 3. the journal is deleted only if every player data and entity write succeeded and the
    ///    entity chunks are in their files; otherwise it stays (a kill now is written again at
    ///    the start) until a later cut replaces it.
    ///
    /// A failed statistics or advancements write is reported but keeps the journal's fate
    /// apart: those files hold nothing that moves between a player and the ground.
    ///
    /// # Errors
    /// What failed.
    #[expect(
        clippy::too_many_lines,
        reason = "the steps of one cut's writes, in order"
    )]
    async fn write_cut(
        self: &Arc<Self>,
        players: Option<CutPlayers>,
        worlds: &[(Arc<World>, Vec<FrozenChunk>)],
    ) -> Result<(), String> {
        let root = self.basic_config.get_world_path();
        let nothing = players
            .as_ref()
            .is_none_or(|players| players.journal.is_empty())
            && worlds.iter().all(|(_, chunks)| chunks.is_empty());
        let committed = if nothing {
            // Nothing to make atomic: an older journal is superseded by this cut (its
            // chunks were marked changed again and would be in it, its players are online).
            Ok(())
        } else {
            let journal_players = players
                .as_ref()
                .map(|players| players.journal.clone())
                .unwrap_or_default();
            let journal_worlds: Vec<_> = worlds
                .iter()
                .filter(|(_, chunks)| !chunks.is_empty())
                .map(|(world, chunks)| super::cut_journal::JournalWorld {
                    root: world.level.level_folder.root_folder.clone(),
                    dimension: world.dimension.minecraft_name.to_string(),
                    chunks: chunks
                        .iter()
                        .map(|chunk| (chunk.pos, chunk.copy.clone()))
                        .collect::<Vec<_>>(),
                })
                .collect();
            #[cfg(test)]
            let fail = self
                .save_cut_state
                .hooks
                .fail_journal_commit
                .load(Ordering::Acquire);
            #[cfg(not(test))]
            let fail = false;
            let folder = root.clone();
            self.runtime
                .spawn_blocking(move || {
                    if fail {
                        return Err(std::io::Error::other("test: the journal commit fails"));
                    }
                    super::cut_journal::commit(&folder, &journal_players, &journal_worlds)
                })
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(|error| error.to_string()))
        };
        if let Err(error) = committed {
            // Not written without it. An older journal must not be written again over the
            // files of later writes (chunk unloads, quits) either: this cut's sources are
            // marked changed again, its players are online or written by their quits.
            self.clear_cut_journal(&root).await;
            for (_, chunks) in worlds {
                use pumpkin_world::chunk::io::Dirtiable;
                for chunk in chunks {
                    if chunk.source.live.load(Ordering::Acquire) {
                        chunk.source.mark_dirty(true);
                    }
                }
            }
            return Err(format!(
                "the journal of the save cut could not be written ({error}); nothing of this \
                 cut was written, the next save tries again"
            ));
        }
        #[cfg(test)]
        if self
            .save_cut_state
            .hooks
            .kill_after_journal
            .swap(false, Ordering::AcqRel)
        {
            return Ok(());
        }

        let mut failures = Vec::new();
        let mut other_failures = Vec::new();
        if let Some(CutPlayers {
            mut departed,
            write,
            ..
        }) = players
        {
            let written = self
                .runtime
                .spawn_blocking(write)
                .await
                .unwrap_or_else(|error| PlayerWrite {
                    data: Err(error.to_string()),
                    other: Ok(()),
                });
            match written.data {
                Ok(()) => departed.written = true,
                Err(error) => failures.push(error),
            }
            if let Err(error) = written.other {
                other_failures.push(error);
            }
        }
        for (world, chunks) in worlds {
            #[cfg(test)]
            if self
                .save_cut_state
                .hooks
                .fail_entity_writes
                .load(Ordering::Acquire)
            {
                use pumpkin_world::chunk::io::Dirtiable;
                for chunk in chunks {
                    chunk.source.mark_dirty(true);
                }
                if !chunks.is_empty() {
                    failures.push("test: the entity writes fail".to_string());
                }
                continue;
            }
            if let Err(error) = write_frozen(world, chunks).await {
                failures.push(format!(
                    "Failed to save the entities of {}: {error}",
                    world.dimension.minecraft_name
                ));
            }
        }
        if failures.is_empty() {
            self.clear_cut_journal(&root).await;
        } else {
            error!(
                "A save cut could not write all its files; its journal stays, so a restart \
                 writes them again, and the next save writes newer ones: {}",
                failures.join("; ")
            );
        }
        failures.extend(other_failures);
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    /// A ticket for [`Self::autosave_entities_cut`], taken synchronously by the autosave of a
    /// world before its task starts (S12 fix: so every world whose autosave falls on this tick
    /// asked before the first cut reads what it serves, and they share that cut).
    pub(crate) fn request_autosave_cut(&self) -> u64 {
        self.save_cut_state.requested.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Whether the autosave cuts save the players too (s12t fix): region mode with the cut and
    /// a world that autosaves (autosave on and not `save-off`). Then the separate player
    /// snapshot timer (`save_player_cron_interval`) does not run, and a quit's player files are
    /// written by a cut ([`Self::save_leaving_player`]): a player file newer or older than the
    /// entity files of the same moment doubles or loses what the player picked up or dropped
    /// between them when the process is killed (vanilla saves players and chunks in one
    /// autosave too). Without such a world the timer and the quits save the players as before.
    pub(crate) fn autosave_cut_saves_players(&self) -> bool {
        self.saves_take_cut()
            && self.worlds.load().iter().any(|world| {
                world.level.autosave_ticks > 0 && world.level.save_enabled.load(Ordering::Relaxed)
            })
    }

    /// Called by a quit as the player leaves the world lists, inside the same core root (s12t
    /// fix): from now on every cut saves the player with the entities until its quit collected
    /// the result ([`Self::save_leaving_player`]). So no cut writes entity files without the
    /// player's last state (what it picked up is then in neither or both), and the quit's
    /// player file is written together with the entity files of the same moment.
    pub(crate) fn depart(&self, player: &Arc<Player>) {
        if self.is_admission_closed()
            || !player.client.should_persist_player_data()
            || is_player_excluded(player)
            || !self.autosave_cut_saves_players()
        {
            return;
        }
        self.save_cut_state
            .departed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Departure {
                player: player.clone(),
                state: Arc::default(),
            });
    }

    /// The departed players no cut has taken yet, marked as taken by the cut that calls this
    /// (inside the cut).
    fn drain_departed(&self) -> (DrainedDepartures, Vec<Arc<Player>>) {
        let departed = self
            .save_cut_state
            .departed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut states = Vec::new();
        let mut players = Vec::new();
        for departure in departed.iter() {
            if departure
                .state
                .status
                .compare_exchange(QUEUED, IN_A_CUT, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                states.push(departure.state.clone());
                players.push(departure.player.clone());
            }
        }
        (
            DrainedDepartures {
                states,
                written: false,
            },
            players,
        )
    }

    /// Saves the files of a player that just left the world lists ([`crate::entity::player::Player::remove`])
    /// (s12t fix). If the player departed into the cuts ([`Self::depart`]) a cut writes them
    /// with the entities of the same moment (one asked for now; cuts asked for meanwhile share
    /// one); if no cut can (the stop, a failed write, no autosave cuts) they are written here
    /// directly, as before.
    ///
    /// # Errors
    /// The player's files could not be written.
    pub async fn save_leaving_player(self: &Arc<Self>, player: &Arc<Player>) -> Result<(), String> {
        let state = self
            .save_cut_state
            .departed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|departure| Arc::ptr_eq(&departure.player, player))
            .map(|departure| departure.state.clone());
        let saved_by_a_cut = match state {
            Some(state) => {
                if !self.is_admission_closed() && self.autosave_cut_saves_players() {
                    // s12t review fix: the cut runs as its own task and the quit waits for its
                    // outcome at most `QUIT_CUT_WAIT`: a cut that does not end (a region that
                    // never drains) must not hold the quit, and with it every login of this
                    // player. Quits that come meanwhile share the next cut.
                    let ticket = self.request_autosave_cut();
                    let server = self.clone();
                    self.spawn_task(async move { server.autosave_entities_cut(ticket).await });
                }
                let wait = async {
                    loop {
                        let changed = state.changed.notified();
                        tokio::pin!(changed);
                        changed.as_mut().enable();
                        match state.status.load(Ordering::Acquire) {
                            SAVED => break true,
                            NOT_SAVED => break false,
                            // No cut took it (the stop, no autosave cuts any more): written below.
                            QUEUED
                                if state
                                    .status
                                    .compare_exchange(
                                        QUEUED,
                                        NOT_SAVED,
                                        Ordering::AcqRel,
                                        Ordering::Acquire,
                                    )
                                    .is_ok() =>
                            {
                                break false;
                            }
                            _ => changed.await,
                        }
                    }
                };
                let saved = tokio::time::timeout(QUIT_CUT_WAIT, wait)
                    .await
                    .unwrap_or_else(|_| {
                        // The cut may still write the player later: the same data (a departed
                        // player no longer changes), so writing it here too does no harm.
                        tracing::warn!(
                            "The save cut of the quit of {} did not end within {} s; writing \
                             the player directly",
                            player.gameprofile.name,
                            QUIT_CUT_WAIT.as_secs()
                        );
                        false
                    });
                self.save_cut_state
                    .departed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .retain(|departure| !Arc::ptr_eq(&departure.state, &state));
                saved
            }
            None => false,
        };
        if saved_by_a_cut {
            return Ok(());
        }
        let (server, player) = (self.clone(), player.clone());
        self.runtime
            .spawn_blocking(move || server.player_data_storage.handle_player_leave(&player))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    }

    /// Deletes the cut journal in the world folder `root` (its cut wrote all its files, or a
    /// newer cut or the stop superseded it).
    async fn clear_cut_journal(&self, root: &std::path::Path) {
        let root = root.to_path_buf();
        match self
            .runtime
            .spawn_blocking(move || super::cut_journal::clear(&root))
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => error!("Failed to delete the journal of a save cut: {error}"),
            Err(error) => error!("Failed to delete the journal of a save cut: {error}"),
        }
    }

    /// Resolves once the server stops (its admission closed, the first step of the stop).
    async fn stopping(&self) {
        while !self.is_admission_closed() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The entities of an autosave in region mode: one cut over every world that saves, shared
    /// by the autosaves that fall on the same tick ([`SaveCutState`]), then the writes
    /// ([`Self::write_cut`]). With [`Self::autosave_cut_saves_players`] the players (online and
    /// departed) are serialized in the same cut and written first, as `save-all` does.
    ///
    /// s12t fixes: the cut is given up when the server stops while it waits for the main token
    /// (the stop saves everything itself, and must not wait for a stuck chain here); a failed
    /// write keeps the cut's journal and the next autosave tries again.
    pub(crate) async fn autosave_entities_cut(self: &Arc<Self>, ticket: u64) {
        let state = &self.save_cut_state;
        // A caller that holds the main token takes the cut on its own thread at once: waiting
        // for `running` here could wait for an autosave that waits for the main token.
        let holds_main_token = self
            .plugin_manager
            .core_roots()
            .is_some_and(|roots| roots.holds_main_token());
        let _running = if holds_main_token {
            None
        } else {
            Some(state.running.lock().await)
        };
        if state.done.load(Ordering::Acquire) >= ticket {
            return;
        }
        let served = state.requested.load(Ordering::Acquire);
        let all_worlds = self.worlds.load().to_vec();
        let saving: Vec<_> = all_worlds
            .iter()
            .filter(|world| world.level.save_enabled.load(Ordering::Relaxed))
            .cloned()
            .collect();
        let with_players = self.autosave_cut_saves_players();
        // s12t fix: the players of every world are serialized, so the cut borrows every world
        // then (not only those that save their entities).
        let cut_worlds = if with_players {
            all_worlds
        } else {
            saving.clone()
        };
        let server = self.clone();
        let cut = self.save_cut(cut_worlds, move |cut| {
            if server.is_admission_closed() {
                return None;
            }
            let turn = WriteTurn::take(&server);
            let players = with_players.then(|| server.snapshot_cut_players(cut));
            let worlds = saving
                .iter()
                .map(|world| {
                    let chunks = world.snapshot_entities(&|chunk| cut.skips_chunk(world, chunk));
                    (world.clone(), freeze(chunks))
                })
                .collect::<Vec<_>>();
            Some((turn, players, worlds))
        });
        let snapshot = tokio::select! {
            snapshot = cut => snapshot,
            () = self.stopping() => return,
        };
        match snapshot {
            Ok(Some((turn, players, worlds))) => {
                #[cfg(test)]
                {
                    let pause = state
                        .hooks
                        .pause_after_cut
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take();
                    if let Some((reached, resume)) = pause {
                        let _ = reached.send(());
                        let _ = resume.await;
                    }
                }
                turn.wait().await;
                if let Err(err) = self.write_cut(players, &worlds).await {
                    error!("Autosave failed: {err}");
                }
                drop(turn);
            }
            Ok(None) => return,
            Err(err) => {
                error!("Autosave of the entities failed: {err}");
                return;
            }
        }
        state.done.fetch_max(served, Ordering::AcqRel);
    }

    /// The players and advancements of a shutdown in region mode (FINAL §3.12 step 5),
    /// serialized in a cut that takes the stopped regions ([`Self::with_final_cut`]) and
    /// written after it, after the writes of every earlier cut (s12t review fix).
    pub(crate) async fn save_players_cut(self: &Arc<Self>) -> Result<(), String> {
        let server = self.clone();
        let (turn, write) = self
            .runtime
            .spawn_blocking(move || {
                server.with_final_cut(&server.worlds.load().to_vec(), |cut| {
                    let turn = WriteTurn::take(&server);
                    let write = server
                        .player_data_storage
                        .snapshot_players(&server, &|player| cut.skips_player(player));
                    (turn, write)
                })
            })
            .await
            .map_err(|error| format!("the save cut failed: {error}"))?;
        turn.wait().await;
        let result = self
            .runtime
            .spawn_blocking(write)
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        drop(turn);
        if result.is_ok() {
            self.save_cut_state
                .final_players_saved
                .store(true, Ordering::Release);
        }
        result
    }

    /// The worlds of a shutdown in region mode (FINAL §3.12 step 4): the region loops and the
    /// ticker are stopped, so the cut takes every free region without the main token
    /// ([`Self::with_final_cut`]); an excluded or busy one is left out. Written after the
    /// writes of every earlier cut; then a journal an earlier cut left is deleted if the
    /// players were saved too (s12t review fix: every file is newer than it now).
    pub(crate) async fn shutdown_worlds_cut(self: &Arc<Self>) {
        let worlds = self.worlds.load().to_vec();
        let cut_worlds = worlds.clone();
        let server = self.clone();
        let snapshot = self
            .runtime
            .spawn_blocking(move || {
                server.with_final_cut(&cut_worlds, |cut| {
                    let turn = WriteTurn::take(&server);
                    if cut.leaves_out_regions() {
                        // S12 fix: an entity that left an excluded region since its last save
                        // is saved in its new home, so the excluded chunks drop its old record.
                        let mut moved = rustc_hash::FxHashSet::default();
                        for world in &cut_worlds {
                            world.saved_entity_uuids(
                                &|chunk| cut.skips_chunk(world, chunk),
                                &mut moved,
                            );
                        }
                        for world in &cut_worlds {
                            world
                                .drop_moved_records(&|chunk| cut.skips_chunk(world, chunk), &moved);
                        }
                    }
                    let entities = cut_worlds
                        .iter()
                        .map(|world| {
                            world.shutdown_entities(&|chunk| cut.skips_chunk(world, chunk))
                        })
                        .collect::<Vec<_>>();
                    (turn, entities)
                })
            })
            .await
            .map_err(|error| format!("the save cut failed: {error}"));
        match snapshot {
            Ok((turn, snapshot)) => {
                turn.wait().await;
                for (world, entities) in worlds.iter().zip(snapshot) {
                    world.shutdown_with(Some(entities)).await;
                }
                drop(turn);
                if self
                    .save_cut_state
                    .final_players_saved
                    .load(Ordering::Acquire)
                {
                    self.clear_cut_journal(&self.basic_config.get_world_path())
                        .await;
                }
            }
            Err(err) => {
                error!("The final save cut failed ({err}); saving the worlds without it");
                for world in &worlds {
                    world.shutdown().await;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "save_cut_tests.rs"]
mod tests;
