//! Entry point of the region access protocol (FINAL §3.9.3).
//!
//! Every class-B host op of `pumpkin-wasm-host-v0_2` (see its `host_ops` table) calls [`ensure`]
//! at its entry, before it touches any world state; core entry points reachable by chains
//! (command selectors, cross-region mechanics) call it too. Since S8 it is real:
//!
//! - the chain that holds the main token borrows the owner regions of the target (lazily, on its
//!   first access to each region, and keeps them until the chain ends);
//! - region code (inside an element) may access its own region; an access to another region is
//!   a `cross_region_access` violation (it must go through a core root, FINAL §3.11);
//! - a thread without a chain reads as today and writes as `async_structural_write` says.
//!
//! While [`regions_active`] is false every function here returns at once and changes nothing. It is
//! false in `mode = "global"`; [`activate`] sets it once a world runs in region scope, so
//! `global` runs today's code plus one relaxed load per class-B host op.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use rayon::prelude::*;

use super::borrow::{current_chain, main_token};
use super::gate::{self, ChainId, RegionGate, protocol_violation};
use super::region::Region;
use super::regionizer::ChunkPos;
use crate::entity::EntityBase;
use crate::world::World;

/// `true` once the server runs in `mode = "regions"` (FINAL §3.1 `REGIONS_ACTIVE`).
///
/// Set by [`activate`] (a world switching to region scope does it), never cleared.
static REGIONS_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Turns the region half of the access rules on, for the rest of the process.
///
/// Called when the
/// core roots are installed ([`crate::plugin::PluginManager::install_core_roots`], by
/// `install_regions` or a test): without them nothing could borrow, and region code reaching
/// another region would only be reported (S7's config region mode stays as it was). Worlds that
/// do not run in region scope are unaffected, since every rule looks up the target world's
/// regions.
pub fn activate() {
    REGIONS_ACTIVE.store(true, Ordering::Relaxed);
}

/// Worlds in region scope, for the multi-world targets ([`Target::AllWorlds`],
/// [`Target::ChunkInEveryWorld`]), which name no world.
static REGION_WORLDS: Mutex<Vec<Weak<World>>> = Mutex::new(Vec::new());

/// Records a world that switched to region scope. The rules turn on with [`activate`].
pub fn register_world(world: &Arc<World>) {
    let mut worlds = REGION_WORLDS.lock().unwrap_or_else(PoisonError::into_inner);
    worlds.retain(|known| known.strong_count() > 0);
    if !worlds
        .iter()
        .any(|known| std::ptr::eq(known.as_ptr(), Arc::as_ptr(world)))
    {
        worlds.push(Arc::downgrade(world));
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only: this thread sees no world in region scope, whatever other tests of the
    /// process registered (`AllWorlds` would otherwise resolve their live regions).
    static NO_REGION_WORLDS_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The live worlds in region scope.
fn region_worlds() -> Vec<Arc<World>> {
    #[cfg(test)]
    if NO_REGION_WORLDS_HERE.get() {
        return Vec::new();
    }
    REGION_WORLDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect()
}

/// What a write from a thread without a chain does in region mode (FINAL §3.1
/// `async_structural_write`, §3.9.3 step 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsyncWrite {
    /// `"queue"` (the default). Core writes that carry their work as a closure are queued to the
    /// owner region ([`super::tasks`]). A host op cannot be queued yet (its body follows the
    /// `ensure` call), so until the host-op queue exists (S9) it is rejected as with `"reject"`:
    /// running it now would race the owner's elements (S8 review fix, see `impl_S8.md`).
    Queue,
    /// `"reject"` (Paper's `AsyncCatcher`): [`AccessError::AsyncWrite`].
    Reject,
}

static ASYNC_WRITE: AtomicU8 = AtomicU8::new(0);

/// Sets the `async_structural_write` rule.
pub fn set_async_write(rule: AsyncWrite) {
    ASYNC_WRITE.store(rule as u8, Ordering::Relaxed);
}

/// The `async_structural_write` rule.
#[must_use]
pub fn async_write() -> AsyncWrite {
    if ASYNC_WRITE.load(Ordering::Relaxed) == AsyncWrite::Reject as u8 {
        AsyncWrite::Reject
    } else {
        AsyncWrite::Queue
    }
}

/// Whether the region machinery is on. `false` in `mode = "global"`.
#[inline]
#[must_use]
pub fn regions_active() -> bool {
    REGIONS_ACTIVE.load(Ordering::Relaxed)
}

/// What a host op does with its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    Read,
    Write,
}

/// Host-op classes (FINAL §3.9.3).
///
/// - `A` never borrows: reads of atomics and snapshots, event objects, packet sends, permission
///   checks, plugin-owned objects and leaf-locked global state.
/// - `B` borrows the owner region of its target: block states, block entities, inventories, entity
///   lists and area queries, spawn, remove, teleport, damage, effects, attributes, chunk loads.
///
/// An op without a class is `B`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostOpClass {
    A,
    B,
}

/// How far (blocks) an entity's hitbox can reach past its position.
///
/// Half the width of the widest entity (the ender dragon, 16 wide). Entity area queries and entity
/// rays widen their box by this before they name chunks, so an entity that stands just outside the
/// box but overlaps it with its hitbox is in a borrowed chunk too.
pub const ENTITY_QUERY_MARGIN: f64 = 8.0;

/// What a host op touches. [`ensure`] maps it to the regions that own it.
///
/// Owned (`Arc`s and chunk positions), so a host op can resolve its target while it holds the
/// plugin store and call [`ensure`] after it released the store (FINAL §3.9.6: the store driver
/// lock ranks below region borrows, so [`ensure`] must never wait while a store is held).
#[derive(Clone)]
pub enum Target {
    /// One chunk of a world.
    Chunk(Arc<World>, ChunkPos),
    /// Every chunk in the inclusive chunk rectangle `min..=max` of a world (area queries, rays).
    Area(Arc<World>, ChunkPos, ChunkPos),
    /// The same chunk in every world: a block entity that is in no world's block-entity map (it
    /// was removed or replaced while the plugin held its handle), so only its position is known.
    ChunkInEveryWorld(ChunkPos),
    /// An entity; its owner is the owner of the chunk it stands in.
    Entity(Arc<dyn EntityBase>),
    /// Every region of one world (world-wide lists, world clock and weather writes, world save).
    World(Arc<World>),
    /// Every region of every world (world creation and unloading, datapack reloads, save-all).
    AllWorlds,
    /// The arguments do not name an owner. Used only by command dispatch (`execute_command`,
    /// `perform_command`, `chat`, `execute_function`, `set_success_count`) and game-test ops
    /// (generic inventory handles resolve their owner since S8, todo 19). Its S8 meaning is fixed
    /// in FINAL §3.9.3 ("`Unresolved` targets"). S8: a chain borrows nothing for it up front;
    /// what the command touches is borrowed lazily (selectors, core write entry points). Without
    /// a chain a write is an asynchronous write (`async_structural_write`).
    Unresolved,
}

impl Target {
    /// The chunk that holds block column `(x, z)`.
    #[must_use]
    pub const fn block(world: Arc<World>, x: i32, z: i32) -> Self {
        Self::Chunk(world, chunk_of_block(x, z))
    }

    /// The chunk that holds world position `(x, z)`.
    #[must_use]
    pub const fn position(world: Arc<World>, x: f64, z: f64) -> Self {
        Self::Chunk(world, chunk_of_position(x, z))
    }

    /// The chunks of the box spanned by two world positions, in any order, widened by `margin`
    /// blocks on every side.
    #[must_use]
    pub fn area(world: Arc<World>, a: (f64, f64), b: (f64, f64), margin: f64) -> Self {
        let min = chunk_of_position(a.0.min(b.0) - margin, a.1.min(b.1) - margin);
        let max = chunk_of_position(a.0.max(b.0) + margin, a.1.max(b.1) + margin);
        Self::Area(world, min, max)
    }
}

/// The chunk that holds block column `(x, z)`.
#[must_use]
pub const fn chunk_of_block(x: i32, z: i32) -> ChunkPos {
    ChunkPos::new(x >> 4, z >> 4)
}

/// The chunk that holds world position `(x, z)`. Saturates outside the `i32` block range.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "block coordinates are i32; the float to int cast saturates"
)]
pub const fn chunk_of_position(x: f64, z: f64) -> ChunkPos {
    chunk_of_block(x.floor() as i32, z.floor() as i32)
}

/// Why a class-B access was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    /// A value-returning structural write from a thread without a chain
    /// (`async_structural_write = "reject"`, FINAL §3.9.3 step 4). Java sees an
    /// `IllegalStateException`.
    AsyncWrite,
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AsyncWrite => f.write_str(
                "structural world write from an asynchronous thread; run it from a synchronous task",
            ),
        }
    }
}

impl std::error::Error for AccessError {}

/// FINAL §6 `no_leaf_lock` at `ensure()` (rule R1).
///
/// A class-B host op must not be entered while the thread holds a core leaf lock, because from S8
/// on its borrow may wait for a region's in-flight elements, and those may wait for that leaf
/// lock.
///
/// Runs in every debug build, `global` mode included (the `host_ensure!` macro calls it before it
/// checks [`regions_active`]), so goldens and the PB suite check R1's precondition today. Compiles
/// to nothing in release builds.
#[inline]
#[track_caller]
pub fn debug_entry_check() {
    debug_assert_eq!(
        pumpkin_inventory::packet_lock::leaf_locks_held(),
        0,
        "class-B host op / regions::access::ensure entered while holding a core leaf lock (R1)"
    );
}

/// Makes `target` safe to access for the calling chain (FINAL §3.9.3).
///
/// Called at the entry of every class-B host op, before the op takes any core lock, and never while
/// the plugin store is held (the `host_ensure!` macro resolves the target inside the store and calls
/// this after it). With [`regions_active`] false it returns `Ok` after the debug entry check.
///
/// In region mode:
/// 1. the chain that holds the main token borrows every owner region of `target` it has not
///    borrowed yet (all set draining first, then waited for), and checks the owners again
///    afterwards (a merge or a moving entity can change them meanwhile);
/// 2. region code may access its own region and chunks without an owner; another region is a
///    `cross_region_access` violation (logged, the access goes on);
/// 3. a thread without a chain reads as today; its writes are refused (both [`async_write`]
///    rules, until host ops can be queued).
///
/// Step 3's time context (S10): a chain's target with one owner region makes that region's
/// time `rt` what `World::get_world_age` reads for the chain until its next borrow (a target
/// with several owners or none: the world clock), so the mechanics the op runs (a block write's
/// neighbour updates, a block entity's stamps, a spawned mob) count on the owner's clock.
/// Entity stamps go further: they are written with the entity's own clock time
/// (`Entity::clock_now`). Plugin-visible time (`getFullTime`, the Wasm world-age getter) stays
/// on the world clock.
///
/// # Errors
///
/// [`AccessError::AsyncWrite`] for a write from a thread without a chain into a region-owned
/// target (or an unresolved one).
#[inline]
#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "host ops resolve an owned target inside the store and hand it over"
)]
pub fn ensure(target: Target, kind: Access) -> Result<(), AccessError> {
    debug_entry_check();
    if !regions_active() {
        return Ok(());
    }
    ensure_active(&target, kind)
}

/// [`ensure`] for code that may not wait for a region, because it holds a plugin store.
///
/// `Ok(false)`: the chain has to wait for a region of the target first. The caller gives the
/// store back, calls [`ensure`] and tries again.
///
/// # Errors
///
/// As [`ensure`].
pub fn ensure_without_waiting(target: &Target, kind: Access) -> Result<bool, AccessError> {
    debug_entry_check();
    if !regions_active() {
        return Ok(true);
    }
    let Some(chain) = current_chain() else {
        return ensure_active(target, kind).map(|()| true);
    };
    let token = main_token();
    let mut owners = Vec::new();
    resolve(target, &mut owners);
    for owner in &owners {
        if !token.holds(chain, owner.id) && !token.try_borrow(chain, &owner.gate).unwrap_or(false) {
            return Ok(false);
        }
    }
    super::region::set_chain_time(
        chain,
        if owners.len() == 1 {
            owners.first()
        } else {
            None
        },
    );
    Ok(true)
}

/// The region-mode half of [`ensure`], kept apart so `global` stays one load and one branch.
#[cold]
#[inline(never)]
fn ensure_active(target: &Target, kind: Access) -> Result<(), AccessError> {
    if let Some(chain) = current_chain() {
        borrow_for(chain, target);
        return Ok(());
    }
    let mut owners = Vec::new();
    resolve(target, &mut owners);
    if gate::in_element() {
        if let Some(here) = gate::current_gate().map(|gate| gate.region())
            && let Some(other) = owners.iter().find(|owner| owner.id != here)
        {
            protocol_violation(
                "cross_region_access",
                format_args!(
                    "region {here} code accesses region {} without a core root ({kind:?})",
                    other.id
                ),
            );
        }
        return Ok(());
    }
    // Both rules reject a host-op write for now (see [`AsyncWrite::Queue`]).
    if kind == Access::Write && (!owners.is_empty() || matches!(target, Target::Unresolved)) {
        return Err(AccessError::AsyncWrite);
    }
    Ok(())
}

/// Borrows for `chain` every owner region of `target` it does not hold yet, until the owners
/// stay put (FINAL §3.9.3 step 3 "re-validate").
fn borrow_for(chain: ChainId, target: &Target) {
    let token = main_token();
    for _ in 0..16 {
        let mut owners = Vec::new();
        resolve(target, &mut owners);
        let missing: Vec<Arc<RegionGate>> = owners
            .iter()
            .filter(|owner| !token.holds(chain, owner.id))
            .map(|owner| Arc::clone(&owner.gate))
            .collect();
        if missing.is_empty() {
            // S10 time context: the one owner's time, or the world clock.
            super::region::set_chain_time(
                chain,
                if owners.len() == 1 {
                    owners.first()
                } else {
                    None
                },
            );
            return;
        }
        if let Err(error) = token.borrow_all(chain, &missing) {
            tracing::error!("region borrow for chain {chain} failed: {error:?}");
            return;
        }
    }
    tracing::warn!("the owners of a target of chain {chain} kept changing; going on");
}

/// Borrows the region that owns `chunk` of `world` for the current chain.
///
/// Only if a chain holds the main token (the lazy borrow at core write entry points: block writes, entity adds and
/// removals, scheduled ticks, block events; FINAL §3.9.3 "core entry points"). One `SeqCst`
/// load when nobody holds the main token. Returns whether a chain holds it.
pub fn borrow_chunk_for_current_chain(world: &World, chunk: ChunkPos) -> bool {
    let Some(chain) = current_chain() else {
        return false;
    };
    let Some(regions) = world.regions() else {
        return true;
    };
    let token = main_token();
    for _ in 0..16 {
        let Some(owner) = regions.region_of_chunk(chunk) else {
            // S10 time context: an unowned chunk runs on the world clock.
            super::region::set_chain_time(chain, None);
            return true;
        };
        if token.holds(chain, owner.id) {
            super::region::set_chain_time(chain, Some(&owner));
            return true;
        }
        if let Err(error) = token.borrow(chain, &owner.gate) {
            tracing::error!("region borrow for chain {chain} failed: {error:?}");
            return true;
        }
    }
    true
}

/// Whether every owner of `target` is the region `here` (chunks without an owner count as
/// owned): then region code needs no core root for it. An unresolved target is never owned.
#[must_use]
pub fn owned_by(target: &Target, here: Option<super::regionizer::RegionId>) -> bool {
    if matches!(target, Target::Unresolved) {
        return false;
    }
    let mut owners = Vec::new();
    resolve(target, &mut owners);
    owners.iter().all(|owner| Some(owner.id) == here)
}

/// Most sections an area target looks up one by one; a larger area borrows its whole world.
const MAX_AREA_SECTIONS: i64 = 1024;

/// The live owner regions of `target`, each once.
fn resolve(target: &Target, out: &mut Vec<Arc<Region>>) {
    match target {
        Target::Chunk(world, chunk) => push_owner(world, *chunk, out),
        Target::Area(world, min, max) => area_owners(world, *min, *max, out),
        Target::ChunkInEveryWorld(chunk) => {
            for world in region_worlds() {
                push_owner(&world, *chunk, out);
            }
        }
        Target::Entity(entity) => {
            let base = entity.get_entity();
            let world = base.world.load_full();
            push_owner(&world, base.chunk_pos.load(), out);
        }
        Target::World(world) => world_owners(world, out),
        Target::AllWorlds => {
            for world in region_worlds() {
                world_owners(&world, out);
            }
        }
        Target::Unresolved => {}
    }
}

fn push(out: &mut Vec<Arc<Region>>, region: Arc<Region>) {
    if !out.iter().any(|known| known.id == region.id) {
        out.push(region);
    }
}

fn push_owner(world: &World, chunk: ChunkPos, out: &mut Vec<Arc<Region>>) {
    if let Some(region) = world
        .regions()
        .and_then(|regions| regions.region_of_chunk(chunk))
    {
        push(out, region);
    }
}

fn world_owners(world: &World, out: &mut Vec<Arc<Region>>) {
    if let Some(regions) = world.regions() {
        for region in regions.regions() {
            push(out, region);
        }
    }
}

fn area_owners(world: &World, min: ChunkPos, max: ChunkPos, out: &mut Vec<Arc<Region>>) {
    let Some(regions) = world.regions() else {
        return;
    };
    let shift = regions.owner_map().section_shift();
    let (x0, x1) = (min.x.min(max.x) >> shift, min.x.max(max.x) >> shift);
    let (z0, z1) = (min.y.min(max.y) >> shift, min.y.max(max.y) >> shift);
    let sections = (i64::from(x1) - i64::from(x0) + 1) * (i64::from(z1) - i64::from(z0) + 1);
    if sections > MAX_AREA_SECTIONS {
        world_owners(world, out);
        return;
    }
    for sx in x0..=x1 {
        for sz in z0..=z1 {
            if let Some(region) = regions.region_of_chunk(ChunkPos::new(sx << shift, sz << shift)) {
                push(out, region);
            }
        }
    }
}

/// Whether the calling thread may use the ambient rayon pool (rules R2 and R4).
///
/// Always `true` in `global` (no thread is ever inside an element there). In region mode two
/// kinds of code run serially, everything else (drivers between elements, the parallel phases'
/// own loops, threads without a chain) keeps today's parallel loops (todo item 18):
/// - the chain that holds the main token: it must never wait for a job of a region pool
///   (FINAL §3.9.6 R4: it could be a stolen element of a region the chain borrowed);
/// - a thread inside a counted element (R2, "an element holder never waits for a rayon join"),
///   B1: a join inside an element (the chunk encoding of `Player::tick`) hands its other half to
///   another worker of the region's pool, which steals, while it waits in its own half's join,
///   the turn of another player of the same region. That turn holds no element of the region
///   yet, so it waits at the gate while a chain drains the region; the chain waits for the
///   element whose join waits for that turn. The serial loop never waits for anybody.
///
/// One thread-local read in `global`.
#[inline]
#[must_use]
pub fn parallel_allowed_here() -> bool {
    !gate::in_element() && (!regions_active() || current_chain().is_none())
}

/// The rayon `with_min_len` for loops that use rayon adapters directly (rule R4).
///
/// The S2 helper `world::tick_scope::par_min_len()` returns this: `1` (today's
/// splitting) where [`parallel_allowed_here`] is true, `usize::MAX` elsewhere, which keeps the
/// whole loop as one job on the calling thread, so it never waits for a pool job (FINAL §3.9.6 R4).
#[inline]
#[must_use]
pub fn par_min_len() -> usize {
    if parallel_allowed_here() {
        1
    } else {
        usize::MAX
    }
}

/// `items.par_iter().map(f).collect()`, or the same serially where [`parallel_allowed_here`] is
/// false (FINAL §3.9.6 R2, R4). Results keep the order of `items` either way.
pub fn par_or_serial<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync + Send,
{
    if parallel_allowed_here() {
        items.par_iter().map(f).collect()
    } else {
        items.iter().map(f).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_mode_is_inert() {
        // `regions_active` is process-wide (region tests turn it on); targets in worlds outside
        // region scope, or no world at all, never borrow or fail. `AllWorlds` resolves every
        // live region of the process, and other tests (region goldens, region loops) may have
        // region worlds meanwhile: this thread ignores them.
        NO_REGION_WORLDS_HERE.set(true);
        assert!(parallel_allowed_here());
        assert_eq!(par_min_len(), 1);
        assert_eq!(ensure(Target::AllWorlds, Access::Write), Ok(()));
        assert_eq!(ensure(Target::Unresolved, Access::Read), Ok(()));
    }

    #[test]
    fn chunk_math() {
        assert_eq!(chunk_of_block(0, 15), ChunkPos::new(0, 0));
        assert_eq!(chunk_of_block(16, -1), ChunkPos::new(1, -1));
        assert_eq!(chunk_of_block(-17, -16), ChunkPos::new(-2, -1));
        assert_eq!(chunk_of_position(-0.5, 31.9), ChunkPos::new(-1, 1));
        assert_eq!(
            chunk_of_position(f64::MAX, f64::MIN),
            ChunkPos::new(i32::MAX >> 4, i32::MIN >> 4)
        );
    }

    #[test]
    fn par_or_serial_keeps_order() {
        let items: Vec<u32> = (0..1000).collect();
        let out = par_or_serial(&items, |x| x * 2);
        assert_eq!(out, items.iter().map(|x| x * 2).collect::<Vec<_>>());
    }

    #[test]
    fn region_half_accepts_without_leaf_locks() {
        // See `global_mode_is_inert`: no live region of another test may be resolved.
        NO_REGION_WORLDS_HERE.set(true);
        assert_eq!(ensure_active(&Target::AllWorlds, Access::Write), Ok(()));
    }

    /// R1 is checked in `global` mode too (debug builds), before the `regions_active` branch.
    #[cfg(debug_assertions)]
    #[test]
    fn ensure_asserts_no_leaf_lock_in_global_mode() {
        let lock = pumpkin_inventory::packet_lock::LeafMutex::new(());
        let guard = lock.lock().unwrap();
        let hit = std::panic::catch_unwind(|| ensure(Target::AllWorlds, Access::Read));
        let hit_entry = std::panic::catch_unwind(debug_entry_check);
        drop(guard);
        assert!(
            hit.is_err() && hit_entry.is_err(),
            "ensure with a leaf lock held must trip the R1 assertion"
        );
        debug_entry_check();
    }
}
