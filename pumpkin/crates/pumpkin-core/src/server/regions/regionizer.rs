//! The regionizer: chunk footprint → regions, as a pure data structure.
//!
//! The map of one world is cut into square **sections** of `2^section_shift` × `2^section_shift`
//! chunks. A **footprint chunk** is a chunk that has a ticket or is loaded; a **live section**
//! holds at least one footprint chunk. Every live section belongs to exactly one region. A section
//! whose last footprint chunk went away stays with its region as a **dead section** until a split
//! plan prunes it (after `dead_section_ttl`), so a player walking back and forth over a section
//! border does not make regions flap. Dead sections count like live ones for RI and for merge
//! detection, as in Folia: a section born within `merge_link` of another region's dead section
//! starts a pending merge.
//!
//! # Invariants (checked by [`Regionizer::check_invariants`])
//!
//! - **RI**: two sections of different regions are at Chebyshev distance ≥ `merge_link + 1`,
//!   unless both regions are in the same pending merge group. So there are at least `merge_link`
//!   empty sections between regions that are not about to merge.
//! - Every live section has exactly one region; every region has at least one section.
//! - The [`OwnerMap`] mirrors `section_region` exactly after every operation.
//! - The owned sections of a pinned unit belong to one region, or to regions of one pending group.
//!
//! # Operations
//!
//! - [`Regionizer::add_chunk`] / [`Regionizer::remove_chunk`]: called on ticket 0↔1 transitions
//!   and chunk publish/unpublish. A newly live section with no region within `merge_link` sections
//!   creates a region; with one such region it joins it; with two or more it joins the **nearest**
//!   one (live sections first, then distance, then the smallest id) and records a **pending
//!   merge** of all of them. Joining the nearest region means a section grown contiguously from
//!   region A joins A, so the gap between the group's members at detection is at least
//!   `(merge_link - 1) << section_shift` chunks.
//! - [`Regionizer::apply_merge`]: applied by whoever holds every partner region (the
//!   [`RegionHolder`] proof). It never waits; when the proof fails nothing changes.
//! - [`Regionizer::plan_split`] / [`Regionizer::apply_split`]: the owning region's driver plans a
//!   split at its tick end (pruning expired dead sections, separating components that are at least
//!   `split_link` sections apart) and applies it. A plan made stale by a later change is refused.
//! - [`Regionizer::pin_unit`]: a set of sections (the dragon arena) that births and splits treat
//!   as one node, so it always ends up in one region.
//!
//! Footprint operations and merges cost the sections they touch (plus, while a merge is pending,
//! the close section pairs of the touched section). A split plan costs the region's sections, but
//! returns at once for a region that did not change since its last empty plan. Nothing waits. The
//! structure is not internally synchronized: the caller keeps it behind a short lock that is never
//! held across a wait (holding it across a whole batch of footprint changes is fine, since no
//! operation waits). Only the [`OwnerMap`] is shared with readers that do not take that lock.
//!
//! # Clock
//!
//! Every `now` passed to one regionizer ([`Regionizer::remove_chunk`], [`Regionizer::plan_split`])
//! must come from the same world-wide monotonic counter (the G tick), never from a region's own
//! game time: dead-section timestamps move between regions on merge and split.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dashmap::DashMap;
use pumpkin_util::math::vector2::Vector2;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

/// Region id: global across worlds, never reused.
pub type RegionId = u64;

/// Chunk coordinates (`x`, `y` = chunk x, chunk z), as used by the world code.
pub type ChunkPos = Vector2<i32>;

/// Id of a pinned unit (see [`Regionizer::pin_unit`]).
pub type UnitId = u64;

/// Source of region ids for regionizers created with [`Regionizer::new`].
static NEXT_REGION_ID: AtomicU64 = AtomicU64::new(1);

/// Largest accepted `section_shift`: 64×64 chunks per section.
pub const MAX_SECTION_SHIFT: u32 = 6;

/// Position of a section: `(chunk.x >> shift, chunk.z >> shift)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SectionPos {
    /// Section x.
    pub x: i32,
    /// Section z.
    pub z: i32,
}

impl SectionPos {
    /// Creates a section position.
    #[must_use]
    pub const fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }

    /// The section holding `chunk` for the given section shift.
    #[must_use]
    pub const fn of_chunk(chunk: ChunkPos, shift: u32) -> Self {
        Self {
            x: chunk.x >> shift,
            z: chunk.y >> shift,
        }
    }

    /// Chebyshev distance in sections.
    #[must_use]
    pub const fn chebyshev(self, other: Self) -> u32 {
        let dx = self.x.abs_diff(other.x);
        let dz = self.z.abs_diff(other.z);
        if dx > dz { dx } else { dz }
    }

    const fn offset(self, dx: i32, dz: i32) -> Self {
        Self {
            x: self.x + dx,
            z: self.z + dz,
        }
    }
}

/// Number of chunks strictly between two chunks (Chebyshev).
const fn chunks_between(a: ChunkPos, b: ChunkPos) -> u32 {
    let dx = a.x.abs_diff(b.x);
    let dz = a.y.abs_diff(b.y);
    let d = if dx > dz { dx } else { dz };
    d.saturating_sub(1)
}

/// Geometry parameters of one world's regionizer. Defaults are the FINAL design values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionizerConfig {
    /// A section is `2^section_shift` chunks wide (default 3: 8×8 chunks).
    pub section_shift: u32,
    /// A section born within this many sections of another region starts a pending merge
    /// (default 2: gap ≥ 8 chunks at detection, ≥ 16 chunks in steady state).
    pub merge_link_sections: u32,
    /// A split separates only components at least this many sections apart (default 4, gap ≥ 24
    /// chunks). Must be ≥ `merge_link_sections + 1`; anything above that is hysteresis.
    pub split_link_sections: u32,
    /// A dead section is pruned by a split plan once it has been dead for this many ticks
    /// (default 100). Ticks are the caller's world-wide monotonic `now` values.
    pub dead_section_ttl: u64,
    /// The owning driver plans a split every this many region ticks (default 20), or earlier when
    /// [`Regionizer::wants_split_check`] says so. Only read by the caller.
    pub split_check_interval: u64,
}

impl Default for RegionizerConfig {
    fn default() -> Self {
        Self {
            section_shift: 3,
            merge_link_sections: 2,
            split_link_sections: 4,
            dead_section_ttl: 100,
            split_check_interval: 20,
        }
    }
}

/// A [`RegionizerConfig`] that cannot keep the invariants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// `section_shift` above [`MAX_SECTION_SHIFT`].
    SectionShiftTooLarge(u32),
    /// `merge_link_sections` is 0 (regions could touch) or above 16.
    BadMergeLink(u32),
    /// `split_link_sections` is not in `merge_link_sections + 1 ..= 64`.
    BadSplitLink(u32),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SectionShiftTooLarge(v) => {
                write!(f, "section_shift {v} is above {MAX_SECTION_SHIFT}")
            }
            Self::BadMergeLink(v) => write!(f, "merge_link_sections {v} must be in 1..=16"),
            Self::BadSplitLink(v) => {
                write!(
                    f,
                    "split_link_sections {v} must be in merge_link_sections+1..=64"
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl RegionizerConfig {
    /// Checks that the invariants can hold with these values.
    pub const fn validate(&self) -> Result<(), ConfigError> {
        if self.section_shift > MAX_SECTION_SHIFT {
            return Err(ConfigError::SectionShiftTooLarge(self.section_shift));
        }
        if self.merge_link_sections == 0 || self.merge_link_sections > 16 {
            return Err(ConfigError::BadMergeLink(self.merge_link_sections));
        }
        if self.split_link_sections <= self.merge_link_sections || self.split_link_sections > 64 {
            return Err(ConfigError::BadSplitLink(self.split_link_sections));
        }
        Ok(())
    }

    /// Minimum unloaded gap in chunks when a merge is detected in a contiguous footprint growth:
    /// `(merge_link - 1) << section_shift`.
    #[must_use]
    pub const fn detection_gap_chunks(&self) -> u32 {
        (self.merge_link_sections - 1) << self.section_shift
    }

    /// Minimum unloaded gap in chunks between regions that are not pending a merge:
    /// `merge_link << section_shift`.
    #[must_use]
    pub const fn steady_gap_chunks(&self) -> u32 {
        self.merge_link_sections << self.section_shift
    }
}

/// Why a chunk is part of the footprint. A chunk counts once however many kinds it has.
///
/// The regionizer keeps one bit per kind, not a count: the caller reports **edges** only.
/// `Ticket` is added when the chunk's ticket count goes 0 → 1 and removed when it goes 1 → 0 (the
/// ticket level-change hook), however many tickets (players, forced, game test, dragon) overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FootprintKind {
    /// The chunk has at least one ticket (player area, forced, game test, dragon fight).
    Ticket = 1,
    /// The chunk is published (loaded), until it is unpublished.
    Loaded = 2,
}

/// Section → region map shared with readers that do not hold the regionizer lock. Mirrors the
/// regionizer's `section_region` after every operation; updates touch only the changed sections.
///
/// Consistency contract (this replaces the `ArcSwap` snapshot of the design, whose copy would cost
/// every section per operation):
/// - One lookup is atomic: it returns the owner before or after an operation, never garbage.
/// - Two lookups are not a snapshot: a merge or split rewrites its sections one by one. A reader
///   that combines several lookups (chunk-set build, debug checker) either holds the regionizer
///   lock or brackets its reads with [`Self::epoch`] / [`Self::unchanged_since`] and retries.
/// - A returned id may already be absorbed by a merge (the region record must forward it, the
///   design's `Dead{into}`) or have been removed by a split. A new id is announced to the
///   [`RegionLifecycle`] hook before it appears here.
pub struct OwnerMap {
    shift: u32,
    /// Even while stable, odd while a multi-section rewrite is in progress (seqlock).
    epoch: AtomicU64,
    map: DashMap<SectionPos, RegionId, FxBuildHasher>,
}

impl OwnerMap {
    fn new(shift: u32) -> Self {
        Self {
            shift,
            epoch: AtomicU64::new(0),
            map: DashMap::with_hasher(FxBuildHasher),
        }
    }

    /// The region owning `section` (live or dead), if any.
    #[must_use]
    pub fn get(&self, section: SectionPos) -> Option<RegionId> {
        self.map.get(&section).map(|r| *r)
    }

    /// The region owning the section of `chunk`, if any.
    #[must_use]
    pub fn owner_of_chunk(&self, chunk: ChunkPos) -> Option<RegionId> {
        self.get(SectionPos::of_chunk(chunk, self.shift))
    }

    /// The section shift of this map's world.
    #[must_use]
    pub const fn section_shift(&self) -> u32 {
        self.shift
    }

    /// The rewrite epoch: even when no multi-section rewrite is in progress. Read it before a
    /// group of lookups and pass it to [`Self::unchanged_since`] after them.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// True when the lookups made since [`Self::epoch`] returned `start` saw one consistent map:
    /// `start` was even and no multi-section rewrite happened since.
    #[must_use]
    pub fn unchanged_since(&self, start: u64) -> bool {
        start.is_multiple_of(2) && self.epoch.load(Ordering::Acquire) == start
    }

    fn begin_rewrite(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    fn end_rewrite(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// Number of owned sections.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True when no section is owned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// A copy of the whole map (tests, debugging, statistics). O(sections).
    #[must_use]
    pub fn snapshot(&self) -> FxHashMap<SectionPos, RegionId> {
        self.map.iter().map(|e| (*e.key(), *e.value())).collect()
    }
}

impl fmt::Debug for OwnerMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerMap")
            .field("shift", &self.shift)
            .field("sections", &self.map.len())
            .field("epoch", &self.epoch())
            .finish()
    }
}

/// Proof that the caller holds (has exclusive control of) regions, required by
/// [`Regionizer::apply_merge`]. Implemented for `Fn(RegionId) -> bool`.
pub trait RegionHolder {
    /// True if the caller holds `region` right now.
    fn holds(&self, region: RegionId) -> bool;
}

impl<F: Fn(RegionId) -> bool> RegionHolder for F {
    fn holds(&self, region: RegionId) -> bool {
        self(region)
    }
}

/// Region lifecycle hook, called when a region id appears or disappears.
///
/// It runs inside regionizer operations (so under the regionizer lock), before the [`OwnerMap`]
/// is written. The caller creates
/// the region record (gate, clock, hot structures) in `on_created`, so no reader of the owner map
/// can see an id without a record, and turns absorbed or removed records into tombstones. Hooks
/// must not wait and must not call back into the regionizer.
pub trait RegionLifecycle: Send + Sync {
    /// `region` was created (a section birth or a split child); `parent` is the split region.
    fn on_created(&mut self, region: RegionId, parent: Option<RegionId>);
    /// `region` is absorbed by `into` in a merge; its sections move to `into` next.
    fn on_absorbed(&mut self, region: RegionId, into: RegionId);
    /// `region` lost its last section in a split (every section was pruned).
    fn on_removed(&mut self, region: RegionId);
}

/// A new or extended pending merge, reported by [`Regionizer::add_chunk`] and
/// [`Regionizer::pin_unit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeDetected {
    /// All members of the pending merge group after this detection, sorted by id.
    pub group: Vec<RegionId>,
}

/// What a footprint change did to the geometry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FootprintChange {
    /// No footprint chunk appeared or disappeared (the flag was already in that state, or the
    /// chunk keeps its other flag).
    None,
    /// A footprint chunk appeared in or disappeared from a section that stays live.
    Chunk {
        /// The chunk's section.
        section: SectionPos,
        /// Its region.
        region: RegionId,
    },
    /// A section became live: newly born, or a dead section revived.
    SectionLive {
        /// The section.
        section: SectionPos,
        /// The region it belongs to now.
        region: RegionId,
        /// True when the region was created for this section.
        created: bool,
        /// Set when this birth started or extended a pending merge.
        merge: Option<MergeDetected>,
    },
    /// The section's last footprint chunk went away; it stays with `region` as a dead section.
    SectionDead {
        /// The section.
        section: SectionPos,
        /// Its region.
        region: RegionId,
    },
}

/// Result of [`Regionizer::apply_merge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    /// The surviving region.
    pub into: RegionId,
    /// The regions that no longer exist (their sections moved to `into`), sorted.
    pub absorbed: Vec<RegionId>,
    /// Number of sections that changed owner.
    pub moved_sections: usize,
    /// The sections that moved, per absorbed region (same order as `absorbed`, unsorted
    /// sections), for moving hot-structure entries.
    pub moved: Vec<(RegionId, Vec<SectionPos>)>,
}

/// Why [`Regionizer::apply_merge`] changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeError {
    /// The region is not in a pending merge group (or does not exist).
    NotPending(RegionId),
    /// `into` is not a member of the group.
    NotInGroup(RegionId),
    /// The proof does not hold this member.
    NotHeld(RegionId),
}

/// A split planned by [`Regionizer::plan_split`]; apply it with [`Regionizer::apply_split`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitPlan {
    region: RegionId,
    version: u64,
    prune: Vec<SectionPos>,
    components: Vec<Vec<SectionPos>>,
}

impl SplitPlan {
    /// The region the plan is for.
    #[must_use]
    pub const fn region(&self) -> RegionId {
        self.region
    }

    /// Dead sections that will leave the region (sorted).
    #[must_use]
    pub fn prune(&self) -> &[SectionPos] {
        &self.prune
    }

    /// The remaining sections, by component: the first (largest) keeps the region id, every other
    /// one becomes a new region. Each component is sorted. Empty when the region disappears.
    #[must_use]
    pub fn components(&self) -> &[Vec<SectionPos>] {
        &self.components
    }
}

/// Result of [`Regionizer::apply_split`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitOutcome {
    /// The split region; it keeps the first component unless `removed`.
    pub region: RegionId,
    /// True when no section remained and the region no longer exists.
    pub removed: bool,
    /// Ids of the new regions, one per component after the first, in plan order.
    pub children: Vec<RegionId>,
    /// Dead sections that left the region and now have no owner (sorted). They hold no footprint
    /// chunk, but hot-structure entries positioned there (unsent changes, block events) lose
    /// their owner: the caller flushes or drops them.
    pub pruned: Vec<SectionPos>,
}

/// Why [`Regionizer::apply_split`] changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitError {
    /// The region no longer exists.
    UnknownRegion(RegionId),
    /// The region changed after the plan was made; plan again.
    Stale(RegionId),
    /// The region is in a pending merge group; merge first.
    PendingMerge(RegionId),
}

/// Why [`Regionizer::pin_unit`] refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinError {
    /// The unit has no section.
    Empty,
    /// This section already belongs to another unit.
    Overlap(SectionPos),
}

#[derive(Debug, Default)]
struct RegionSections {
    /// All sections (live and dead).
    sections: FxHashSet<SectionPos>,
    /// Dead sections and the `now` they died at.
    dead: FxHashMap<SectionPos, u64>,
    /// Changes on every geometry, link or merge-group change; split plans carry it.
    version: u64,
    /// `version + 1` of the last [`Regionizer::plan_split`] that found nothing to split.
    unsplittable: AtomicU64,
}

#[derive(Debug, Default)]
struct PendingGroup {
    members: FxHashSet<RegionId>,
    /// Section pairs of different members at distance ≤ `merge_link` (keys of `pair_gap`).
    pairs: FxHashSet<(SectionPos, SectionPos)>,
}

/// Ordered key of a section pair.
fn pair_key(a: SectionPos, b: SectionPos) -> (SectionPos, SectionPos) {
    if a <= b { (a, b) } else { (b, a) }
}

/// One world's regionizer. See the module documentation.
pub struct Regionizer {
    config: RegionizerConfig,
    ids: Option<Arc<AtomicU64>>,
    lifecycle: Option<Box<dyn RegionLifecycle>>,
    next_version: u64,
    next_group: u64,
    next_unit: UnitId,
    last_now: u64,
    /// Footprint flags per chunk (bits of [`FootprintKind`]); only non-zero entries are stored.
    chunk_flags: FxHashMap<ChunkPos, u8>,
    /// Footprint chunks per live section (the count is the length).
    section_refs: FxHashMap<SectionPos, Vec<ChunkPos>>,
    /// Owner of every live or dead section; mirrored into `owner_map`.
    section_region: FxHashMap<SectionPos, RegionId>,
    region_sections: FxHashMap<RegionId, RegionSections>,
    /// Pending merge groups (disjoint, ≥ 2 members each) by group id.
    pending_merges: FxHashMap<u64, PendingGroup>,
    merge_group_of: FxHashMap<RegionId, u64>,
    /// Chunk gap of every close pair of a pending group, kept up to date on footprint changes.
    pair_gap: FxHashMap<(SectionPos, SectionPos), u32>,
    /// Close-pair partners of a section.
    partners: FxHashMap<SectionPos, Vec<SectionPos>>,
    units: FxHashMap<UnitId, Vec<SectionPos>>,
    unit_of: FxHashMap<SectionPos, UnitId>,
    /// Reused by births.
    near_scratch: Vec<(RegionId, (bool, u32))>,
    owner_map: Arc<OwnerMap>,
}

impl fmt::Debug for Regionizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Regionizer")
            .field("config", &self.config)
            .field("chunks", &self.chunk_flags.len())
            .field("live_sections", &self.section_refs.len())
            .field("sections", &self.section_region.len())
            .field("regions", &self.region_sections.len())
            .field("pending_merges", &self.pending_merges.len())
            .field("units", &self.units.len())
            .finish_non_exhaustive()
    }
}

impl Regionizer {
    /// Creates an empty regionizer taking region ids from the process-wide counter.
    pub fn new(config: RegionizerConfig) -> Result<Self, ConfigError> {
        Self::build(config, None)
    }

    /// Creates an empty regionizer taking region ids from `ids` (`fetch_add(1)`).
    pub fn with_id_source(
        config: RegionizerConfig,
        ids: Arc<AtomicU64>,
    ) -> Result<Self, ConfigError> {
        Self::build(config, Some(ids))
    }

    fn build(config: RegionizerConfig, ids: Option<Arc<AtomicU64>>) -> Result<Self, ConfigError> {
        config.validate()?;
        Ok(Self {
            config,
            ids,
            lifecycle: None,
            next_version: 0,
            next_group: 0,
            next_unit: 0,
            last_now: 0,
            chunk_flags: FxHashMap::default(),
            section_refs: FxHashMap::default(),
            section_region: FxHashMap::default(),
            region_sections: FxHashMap::default(),
            pending_merges: FxHashMap::default(),
            merge_group_of: FxHashMap::default(),
            pair_gap: FxHashMap::default(),
            partners: FxHashMap::default(),
            units: FxHashMap::default(),
            unit_of: FxHashMap::default(),
            near_scratch: Vec::new(),
            owner_map: Arc::new(OwnerMap::new(config.section_shift)),
        })
    }

    /// Installs the lifecycle hook (replacing any previous one).
    pub fn set_lifecycle(&mut self, hook: Box<dyn RegionLifecycle>) {
        self.lifecycle = Some(hook);
    }

    // ---------------------------------------------------------------- queries

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> &RegionizerConfig {
        &self.config
    }

    /// The shared owner map (section → region).
    #[must_use]
    pub fn owner_map(&self) -> Arc<OwnerMap> {
        self.owner_map.clone()
    }

    /// The largest `now` any operation was given so far. A caller whose `now` was read before it
    /// took the regionizer lock passes `now.max(last_now())`, so the clock never goes backwards.
    #[must_use]
    pub const fn last_now(&self) -> u64 {
        self.last_now
    }

    /// The section of `chunk` in this world.
    #[must_use]
    pub const fn section_of(&self, chunk: ChunkPos) -> SectionPos {
        SectionPos::of_chunk(chunk, self.config.section_shift)
    }

    /// The region owning `section` (live or dead).
    #[must_use]
    pub fn region_of_section(&self, section: SectionPos) -> Option<RegionId> {
        self.section_region.get(&section).copied()
    }

    /// The region owning the section of `chunk`.
    #[must_use]
    pub fn region_of_chunk(&self, chunk: ChunkPos) -> Option<RegionId> {
        self.region_of_section(self.section_of(chunk))
    }

    /// Footprint flags of `chunk` (bits of [`FootprintKind`]; 0 = not in the footprint).
    #[must_use]
    pub fn chunk_flags(&self, chunk: ChunkPos) -> u8 {
        self.chunk_flags.get(&chunk).copied().unwrap_or(0)
    }

    /// Number of footprint chunks.
    #[must_use]
    pub fn footprint_chunk_count(&self) -> usize {
        self.chunk_flags.len()
    }

    /// Number of footprint chunks in `section` (0 for dead or unowned sections).
    #[must_use]
    pub fn live_chunk_count(&self, section: SectionPos) -> u32 {
        self.section_refs
            .get(&section)
            .map_or(0, |c| c.len() as u32)
    }

    /// The `now` at which `section` died, if it is a dead section.
    #[must_use]
    pub fn dead_since(&self, section: SectionPos) -> Option<u64> {
        let region = self.section_region.get(&section)?;
        self.region_sections
            .get(region)?
            .dead
            .get(&section)
            .copied()
    }

    /// Number of regions.
    #[must_use]
    pub fn region_count(&self) -> usize {
        self.region_sections.len()
    }

    /// All region ids, unordered: a caller that needs a deterministic order sorts them.
    pub fn regions(&self) -> impl Iterator<Item = RegionId> + '_ {
        self.region_sections.keys().copied()
    }

    /// True if the region exists.
    #[must_use]
    pub fn contains_region(&self, region: RegionId) -> bool {
        self.region_sections.contains_key(&region)
    }

    /// The sections (live and dead) of a region (unordered).
    pub fn sections(&self, region: RegionId) -> impl Iterator<Item = SectionPos> + '_ {
        self.region_sections
            .get(&region)
            .into_iter()
            .flat_map(|g| g.sections.iter().copied())
    }

    /// Number of sections (live and dead) of a region.
    #[must_use]
    pub fn section_count(&self, region: RegionId) -> usize {
        self.region_sections
            .get(&region)
            .map_or(0, |g| g.sections.len())
    }

    /// Number of dead sections of a region.
    #[must_use]
    pub fn dead_section_count(&self, region: RegionId) -> usize {
        self.region_sections
            .get(&region)
            .map_or(0, |g| g.dead.len())
    }

    /// True when enough dead sections piled up to plan a split before the regular interval:
    /// `dead ≥ max(4, sections / 6)`. Always false while the region has a pending merge (a split
    /// is refused then).
    #[must_use]
    pub fn wants_split_check(&self, region: RegionId) -> bool {
        !self.merge_group_of.contains_key(&region)
            && self.region_sections.get(&region).is_some_and(|g| {
                !g.dead.is_empty() && g.dead.len() >= (g.sections.len() / 6).max(4)
            })
    }

    /// True when the region is in a pending merge group.
    #[must_use]
    pub fn is_pending_merge(&self, region: RegionId) -> bool {
        self.merge_group_of.contains_key(&region)
    }

    /// The members of the region's pending merge group (sorted), if it has one.
    #[must_use]
    pub fn merge_group(&self, region: RegionId) -> Option<Vec<RegionId>> {
        let group = self.pending_merges.get(self.merge_group_of.get(&region)?)?;
        let mut members: Vec<RegionId> = group.members.iter().copied().collect();
        members.sort_unstable();
        Some(members)
    }

    /// All pending merge groups, each sorted, in order of their smallest member.
    #[must_use]
    pub fn pending_merge_groups(&self) -> Vec<Vec<RegionId>> {
        let mut groups: Vec<Vec<RegionId>> = self
            .pending_merges
            .values()
            .map(|g| {
                let mut v: Vec<RegionId> = g.members.iter().copied().collect();
                v.sort_unstable();
                v
            })
            .collect();
        groups.sort_unstable();
        groups
    }

    /// Smallest unloaded gap in chunks between footprint chunks of different members of the
    /// region's pending merge group (`None` if it has none). Exact below
    /// `merge_link << section_shift`; larger gaps are reported as that value. Cost: the group's
    /// close section pairs (their gaps are maintained by the footprint operations).
    #[must_use]
    pub fn pending_merge_gap(&self, region: RegionId) -> Option<u32> {
        let group = self.pending_merges.get(self.merge_group_of.get(&region)?)?;
        let cap = self.config.steady_gap_chunks();
        Some(
            group
                .pairs
                .iter()
                .filter_map(|k| self.pair_gap.get(k).copied())
                .fold(cap, u32::min),
        )
    }

    /// The smallest close-pair gap per pair of regions of every pending merge group, as
    /// `((smaller id, larger id), gap)` sorted by the pair; capped like
    /// [`Self::pending_merge_gap`], whose value for a group is the minimum over its pairs here.
    #[must_use]
    pub fn pending_merge_pair_gaps(&self) -> Vec<((RegionId, RegionId), u32)> {
        self.pair_gaps_by(|key| self.pair_gap.get(key).copied())
    }

    /// [`Self::pending_merge_pair_gaps`] counting only the footprint chunks for which `skip` is
    /// false (debug: chunks held back from their owner do not count). Cost: the footprint
    /// chunks of every close pair.
    #[must_use]
    pub fn pending_merge_pair_gaps_without(
        &self,
        skip: impl Fn(ChunkPos) -> bool,
    ) -> Vec<((RegionId, RegionId), u32)> {
        self.pair_gaps_by(|&(a, b)| {
            let (Some(ca), Some(cb)) = (self.section_refs.get(&a), self.section_refs.get(&b))
            else {
                return Some(u32::MAX);
            };
            let mut best = u32::MAX;
            for &p in ca.iter().filter(|&&p| !skip(p)) {
                for &q in cb.iter().filter(|&&q| !skip(q)) {
                    best = best.min(chunks_between(p, q));
                }
            }
            Some(best)
        })
    }

    fn pair_gaps_by(
        &self,
        gap_of: impl Fn(&(SectionPos, SectionPos)) -> Option<u32>,
    ) -> Vec<((RegionId, RegionId), u32)> {
        let cap = self.config.steady_gap_chunks();
        let mut best: FxHashMap<(RegionId, RegionId), u32> = FxHashMap::default();
        for group in self.pending_merges.values() {
            for key in &group.pairs {
                let (Some(gap), Some(&a), Some(&b)) = (
                    gap_of(key),
                    self.section_region.get(&key.0),
                    self.section_region.get(&key.1),
                ) else {
                    continue;
                };
                if a == b {
                    continue;
                }
                let entry = best.entry((a.min(b), a.max(b))).or_insert(cap);
                *entry = (*entry).min(gap);
            }
        }
        let mut pairs: Vec<_> = best.into_iter().collect();
        pairs.sort_unstable();
        pairs
    }

    /// The other regions of the pending merge of `chunk`'s region that have a footprint chunk
    /// closer than `below` chunks to `chunk` (sorted, no duplicates; empty when the chunk's
    /// section has no close pair). Cost: the close pairs of the chunk's section.
    #[must_use]
    pub fn close_foreign_regions(&self, chunk: ChunkPos, below: u32) -> Vec<RegionId> {
        let section = self.section_of(chunk);
        let (Some(partners), Some(&owner)) = (
            self.partners.get(&section),
            self.section_region.get(&section),
        ) else {
            return Vec::new();
        };
        let mut found: Vec<RegionId> = partners
            .iter()
            .filter_map(|p| self.section_region.get(p).map(|&o| (p, o)))
            .filter(|&(p, o)| o != owner && self.gap_to_section(chunk, *p) < below)
            .map(|(_, o)| o)
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Smallest number of chunks strictly between a footprint chunk of `a` and one of `b`
    /// (`u32::MAX` when one of them is dead).
    fn chunk_gap(&self, a: SectionPos, b: SectionPos) -> u32 {
        let (Some(ca), Some(cb)) = (self.section_refs.get(&a), self.section_refs.get(&b)) else {
            return u32::MAX;
        };
        let mut best = u32::MAX;
        for &p in ca {
            for &q in cb {
                best = best.min(chunks_between(p, q));
            }
        }
        best
    }

    /// Smallest gap between `chunk` and the footprint chunks of `section`.
    fn gap_to_section(&self, chunk: ChunkPos, section: SectionPos) -> u32 {
        self.section_refs.get(&section).map_or(u32::MAX, |cs| {
            cs.iter()
                .map(|&q| chunks_between(chunk, q))
                .min()
                .unwrap_or(u32::MAX)
        })
    }

    // ---------------------------------------------------------------- footprint input

    /// Marks `chunk` as part of the footprint for `kind`. Idempotent. `Ticket` is the ticket
    /// count's 0 → 1 edge (see [`FootprintKind`]).
    pub fn add_chunk(&mut self, chunk: ChunkPos, kind: FootprintKind) -> FootprintChange {
        let bit = kind as u8;
        let flags = self.chunk_flags.entry(chunk).or_insert(0);
        if *flags & bit != 0 {
            return FootprintChange::None;
        }
        let was_empty = *flags == 0;
        *flags |= bit;
        if !was_empty {
            return FootprintChange::None;
        }
        let section = self.section_of(chunk);
        let chunks = self.section_refs.entry(section).or_default();
        chunks.push(chunk);
        let first = chunks.len() == 1;
        self.chunk_added_to_pairs(section, chunk);
        match self.section_region.get(&section).copied() {
            Some(region) if !first => FootprintChange::Chunk { section, region },
            Some(region) => {
                // A dead section comes back to life in its region.
                let version = self.bump_version();
                if let Some(geom) = self.region_sections.get_mut(&region) {
                    geom.dead.remove(&section);
                    geom.version = version;
                }
                FootprintChange::SectionLive {
                    section,
                    region,
                    created: false,
                    merge: None,
                }
            }
            None => self.birth(section),
        }
    }

    /// Clears `kind` for `chunk`. `now` is the world-wide monotonic tick (see the module docs),
    /// read under the regionizer lock so calls see it in order; it is used for the dead-section
    /// TTL. Idempotent. `Ticket` is the ticket count's 1 → 0 edge.
    pub fn remove_chunk(
        &mut self,
        chunk: ChunkPos,
        kind: FootprintKind,
        now: u64,
    ) -> FootprintChange {
        debug_assert!(
            now >= self.last_now,
            "now went backwards: {now} < {}",
            self.last_now
        );
        self.last_now = self.last_now.max(now);
        let bit = kind as u8;
        let Some(&flags) = self.chunk_flags.get(&chunk) else {
            return FootprintChange::None;
        };
        if flags & bit == 0 {
            return FootprintChange::None;
        }
        let section = self.section_of(chunk);
        let region = self.section_region.get(&section).copied();
        debug_assert!(
            region.is_some(),
            "live section {section:?} without a region"
        );
        let Some(region) = region else {
            // Impossible by invariant; leave the state untouched rather than desync it.
            return FootprintChange::None;
        };
        if flags & !bit != 0 {
            self.chunk_flags.insert(chunk, flags & !bit);
            return FootprintChange::None;
        }
        self.chunk_flags.remove(&chunk);
        let dead = self.section_refs.get_mut(&section).is_none_or(|chunks| {
            if let Some(i) = chunks.iter().position(|&c| c == chunk) {
                chunks.swap_remove(i);
            }
            chunks.is_empty()
        });
        if dead {
            self.section_refs.remove(&section);
        }
        self.chunk_removed_from_pairs(section, chunk);
        if !dead {
            return FootprintChange::Chunk { section, region };
        }
        let version = self.bump_version();
        if let Some(geom) = self.region_sections.get_mut(&region) {
            geom.dead.insert(section, now);
            geom.version = version;
        }
        FootprintChange::SectionDead { section, region }
    }

    /// Updates the close pairs of `section` after `chunk` was added to it.
    fn chunk_added_to_pairs(&mut self, section: SectionPos, chunk: ChunkPos) {
        let Some(partners) = self.partners.get(&section) else {
            return;
        };
        for &p in partners {
            let gap = self.gap_to_section(chunk, p);
            if let Some(g) = self.pair_gap.get_mut(&pair_key(section, p)) {
                *g = (*g).min(gap);
            }
        }
    }

    /// Updates the close pairs of `section` after `chunk` was removed from it (already gone from
    /// `section_refs`). Only pairs whose minimum the chunk could have been are recomputed.
    fn chunk_removed_from_pairs(&mut self, section: SectionPos, chunk: ChunkPos) {
        let Some(partners) = self.partners.get(&section) else {
            return;
        };
        let mut updates: Vec<((SectionPos, SectionPos), u32)> = Vec::new();
        for &p in partners {
            let key = pair_key(section, p);
            let Some(&old) = self.pair_gap.get(&key) else {
                continue;
            };
            if self.gap_to_section(chunk, p) <= old {
                updates.push((key, self.chunk_gap(section, p)));
            }
        }
        for (key, gap) in updates {
            self.pair_gap.insert(key, gap);
        }
    }

    fn birth(&mut self, section: SectionPos) -> FootprintChange {
        let m = self.config.merge_link_sections as i32;
        // (region, (no live section near, distance)) of every region within merge_link, plus the
        // owners of the section's pinned unit at distance 0.
        let mut near = std::mem::take(&mut self.near_scratch);
        near.clear();
        let consider = |near: &mut Vec<(RegionId, (bool, u32))>, r: RegionId, key| match near
            .iter_mut()
            .find(|(x, _)| *x == r)
        {
            Some((_, k)) => *k = (*k).min(key),
            None => near.push((r, key)),
        };
        for dx in -m..=m {
            for dz in -m..=m {
                let t = section.offset(dx, dz);
                if let Some(&r) = self.section_region.get(&t) {
                    let live = self.section_refs.contains_key(&t);
                    consider(&mut near, r, (!live, section.chebyshev(t)));
                }
            }
        }
        if let Some(unit) = self.unit_of.get(&section).and_then(|u| self.units.get(u)) {
            for t in unit {
                if let Some(&r) = self.section_region.get(t) {
                    consider(&mut near, r, (false, 0));
                }
            }
        }
        let version = self.bump_version();
        let joined = near
            .iter()
            .min_by_key(|&&(r, key)| (key, r))
            .map(|&(r, _)| r);
        let (region, created) = if let Some(r) = joined {
            (r, false)
        } else {
            let id = self.next_id();
            if let Some(hook) = self.lifecycle.as_mut() {
                hook.on_created(id, None);
            }
            (id, true)
        };
        let geom = self.region_sections.entry(region).or_default();
        geom.sections.insert(section);
        geom.version = version;
        self.section_region.insert(section, region);
        self.owner_map.map.insert(section, region);
        let merge = if near.len() >= 2 {
            let mut ids: Vec<RegionId> = near.iter().map(|&(r, _)| r).collect();
            ids.sort_unstable();
            let merge = self.record_pending(&ids);
            self.add_close_pairs(section, region);
            merge
        } else {
            None
        };
        self.near_scratch = near;
        FootprintChange::SectionLive {
            section,
            region,
            created,
            merge,
        }
    }

    /// Records the close pairs between the newborn `section` (in `region`, which is in a pending
    /// group) and every foreign section within `merge_link`.
    fn add_close_pairs(&mut self, section: SectionPos, region: RegionId) {
        let Some(&gid) = self.merge_group_of.get(&region) else {
            return;
        };
        let m = self.config.merge_link_sections as i32;
        let mut found = Vec::new();
        for dx in -m..=m {
            for dz in -m..=m {
                let t = section.offset(dx, dz);
                if let Some(&o) = self.section_region.get(&t)
                    && o != region
                {
                    found.push((t, self.chunk_gap(section, t)));
                }
            }
        }
        let Some(group) = self.pending_merges.get_mut(&gid) else {
            return;
        };
        for (t, gap) in found {
            let key = pair_key(section, t);
            group.pairs.insert(key);
            self.pair_gap.insert(key, gap);
            self.partners.entry(section).or_default().push(t);
            self.partners.entry(t).or_default().push(section);
        }
    }

    /// Unions the pending groups of `near` (≥ 2 regions, sorted). Returns `None` when they already
    /// were one group.
    fn record_pending(&mut self, near: &[RegionId]) -> Option<MergeDetected> {
        let first_group = self.merge_group_of.get(&near[0]).copied();
        if first_group.is_some()
            && near
                .iter()
                .all(|r| self.merge_group_of.get(r).copied() == first_group)
        {
            return None;
        }
        let mut united = PendingGroup::default();
        for r in near {
            match self.merge_group_of.get(r).copied() {
                Some(g) => {
                    if let Some(old) = self.pending_merges.remove(&g) {
                        united.members.extend(old.members);
                        united.pairs.extend(old.pairs);
                    }
                }
                None => {
                    united.members.insert(*r);
                }
            }
        }
        let gid = self.next_group;
        self.next_group += 1;
        let version = self.bump_version();
        for r in &united.members {
            self.merge_group_of.insert(*r, gid);
            if let Some(geom) = self.region_sections.get_mut(r) {
                geom.version = version;
            }
        }
        let mut group: Vec<RegionId> = united.members.iter().copied().collect();
        group.sort_unstable();
        self.pending_merges.insert(gid, united);
        Some(MergeDetected { group })
    }

    // ---------------------------------------------------------------- pinned units

    /// Pins `sections` together as one unit (the dragon arena): a section of the unit born later
    /// joins the region owning the unit, and a split never separates the unit's sections. If the
    /// unit's owned sections belong to two or more regions, they get a pending merge (returned).
    /// The unit does not create footprint by itself. Cost: the unit's sections.
    pub fn pin_unit(
        &mut self,
        sections: &[SectionPos],
    ) -> Result<(UnitId, Option<MergeDetected>), PinError> {
        if sections.is_empty() {
            return Err(PinError::Empty);
        }
        if let Some(&s) = sections.iter().find(|s| self.unit_of.contains_key(s)) {
            return Err(PinError::Overlap(s));
        }
        let id = self.next_unit;
        self.next_unit += 1;
        let mut list: Vec<SectionPos> = sections.to_vec();
        list.sort_unstable();
        list.dedup();
        let mut owners: Vec<RegionId> = Vec::new();
        for s in &list {
            self.unit_of.insert(*s, id);
            if let Some(&r) = self.section_region.get(s)
                && !owners.contains(&r)
            {
                owners.push(r);
            }
        }
        self.units.insert(id, list);
        owners.sort_unstable();
        self.touch_regions(&owners);
        let merge = if owners.len() >= 2 {
            self.record_pending(&owners)
        } else {
            None
        };
        Ok((id, merge))
    }

    /// Removes a pinned unit; later splits may separate its sections again. Returns false when
    /// the unit does not exist.
    pub fn unpin_unit(&mut self, unit: UnitId) -> bool {
        let Some(list) = self.units.remove(&unit) else {
            return false;
        };
        let mut owners: Vec<RegionId> = Vec::new();
        for s in &list {
            self.unit_of.remove(s);
            if let Some(&r) = self.section_region.get(s)
                && !owners.contains(&r)
            {
                owners.push(r);
            }
        }
        self.touch_regions(&owners);
        true
    }

    /// Bumps the version of `regions` (their split linking changed).
    fn touch_regions(&mut self, regions: &[RegionId]) {
        let version = self.bump_version();
        for r in regions {
            if let Some(geom) = self.region_sections.get_mut(r) {
                geom.version = version;
            }
        }
    }

    // ---------------------------------------------------------------- merge

    /// Applies the pending merge of `member`'s group: every member's sections move to `into`
    /// (which must be a member) and the other members cease to exist. `proof` must hold every
    /// member; otherwise nothing changes. Never waits. Cost: the moved sections.
    pub fn apply_merge<P: RegionHolder + ?Sized>(
        &mut self,
        member: RegionId,
        into: RegionId,
        proof: &P,
    ) -> Result<MergeOutcome, MergeError> {
        let gid = *self
            .merge_group_of
            .get(&member)
            .ok_or(MergeError::NotPending(member))?;
        let Some(group) = self.pending_merges.get(&gid) else {
            return Err(MergeError::NotPending(member));
        };
        if !group.members.contains(&into) {
            return Err(MergeError::NotInGroup(into));
        }
        let mut members: Vec<RegionId> = group.members.iter().copied().collect();
        members.sort_unstable();
        if let Some(&r) = members.iter().find(|&&r| !proof.holds(r)) {
            return Err(MergeError::NotHeld(r));
        }
        let Some(group) = self.pending_merges.remove(&gid) else {
            return Err(MergeError::NotPending(member));
        };
        for key in group.pairs {
            self.pair_gap.remove(&key);
            for (a, b) in [(key.0, key.1), (key.1, key.0)] {
                if let Some(list) = self.partners.get_mut(&a) {
                    list.retain(|&x| x != b);
                    if list.is_empty() {
                        self.partners.remove(&a);
                    }
                }
            }
        }
        let mut moved = 0;
        let mut absorbed = Vec::with_capacity(members.len() - 1);
        let mut taken: Vec<(RegionId, RegionSections)> = Vec::with_capacity(members.len() - 1);
        for &r in &members {
            self.merge_group_of.remove(&r);
            if r != into {
                absorbed.push(r);
                if let Some(hook) = self.lifecycle.as_mut() {
                    hook.on_absorbed(r, into);
                }
                if let Some(geom) = self.region_sections.remove(&r) {
                    taken.push((r, geom));
                }
            }
        }
        let version = self.bump_version();
        let target = self.region_sections.entry(into).or_default();
        target.version = version;
        let mut moved_lists = Vec::with_capacity(taken.len());
        self.owner_map.begin_rewrite();
        for (r, geom) in taken {
            let mut list = Vec::with_capacity(geom.sections.len());
            for s in geom.sections {
                self.section_region.insert(s, into);
                self.owner_map.map.insert(s, into);
                target.sections.insert(s);
                list.push(s);
                moved += 1;
            }
            target.dead.extend(geom.dead);
            moved_lists.push((r, list));
        }
        self.owner_map.end_rewrite();
        Ok(MergeOutcome {
            into,
            absorbed,
            moved_sections: moved,
            moved: moved_lists,
        })
    }

    // ---------------------------------------------------------------- split

    /// Plans a split of `region` at `now`: dead sections dead for at least `dead_section_ttl`
    /// are pruned, the rest is cut into components whose sections are linked when at most
    /// `split_link - 1` sections apart (sections of one pinned unit are always linked). Returns
    /// `None` when there is nothing to do, the region does not exist, or it is in a pending merge
    /// group. Read-only; cost: the region's sections times the link neighbourhood, or only its
    /// dead sections when the region did not change since its last plan that found nothing.
    #[must_use]
    pub fn plan_split(&self, region: RegionId, now: u64) -> Option<SplitPlan> {
        if self.merge_group_of.contains_key(&region) {
            return None;
        }
        let geom = self.region_sections.get(&region)?;
        let ttl = self.config.dead_section_ttl;
        let expired = |since: u64| now.saturating_sub(since) >= ttl;
        if geom.unsplittable.load(Ordering::Relaxed) == geom.version + 1
            && !geom.dead.values().any(|&since| expired(since))
        {
            return None;
        }
        let mut prune: Vec<SectionPos> = geom
            .dead
            .iter()
            .filter(|&(_, &since)| expired(since))
            .map(|(&s, _)| s)
            .collect();
        prune.sort_unstable();
        let pruned: FxHashSet<SectionPos> = prune.iter().copied().collect();
        let alive = |s: &SectionPos| geom.sections.contains(s) && !pruned.contains(s);
        let link = self.config.split_link_sections as i32 - 1;
        let box_size = ((2 * link + 1) * (2 * link + 1)) as usize;
        let remaining = geom.sections.len() - pruned.len();

        let mut seen: FxHashSet<SectionPos> = FxHashSet::default();
        let mut components: Vec<Vec<SectionPos>> = Vec::new();
        let mut stack: Vec<SectionPos> = Vec::new();
        for &start in &geom.sections {
            if !alive(&start) || seen.contains(&start) {
                continue;
            }
            seen.insert(start);
            stack.push(start);
            let mut comp = Vec::new();
            while let Some(s) = stack.pop() {
                comp.push(s);
                if let Some(unit) = self.unit_of.get(&s).and_then(|u| self.units.get(u)) {
                    for t in unit {
                        if alive(t) && seen.insert(*t) {
                            stack.push(*t);
                        }
                    }
                }
                if box_size <= remaining {
                    for dx in -link..=link {
                        for dz in -link..=link {
                            let t = s.offset(dx, dz);
                            if alive(&t) && seen.insert(t) {
                                stack.push(t);
                            }
                        }
                    }
                } else {
                    for &t in &geom.sections {
                        if s.chebyshev(t) as i32 <= link && alive(&t) && seen.insert(t) {
                            stack.push(t);
                        }
                    }
                }
            }
            comp.sort_unstable();
            components.push(comp);
        }
        if prune.is_empty() && components.len() <= 1 {
            geom.unsplittable.store(geom.version + 1, Ordering::Relaxed);
            return None;
        }
        components.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));
        Some(SplitPlan {
            region,
            version: geom.version,
            prune,
            components,
        })
    }

    /// Applies a plan from [`Self::plan_split`]. Refused (no change) when the region changed since
    /// the plan was made. Cost: the region's sections.
    pub fn apply_split(&mut self, plan: &SplitPlan) -> Result<SplitOutcome, SplitError> {
        let region = plan.region;
        let Some(geom) = self.region_sections.get(&region) else {
            return Err(SplitError::UnknownRegion(region));
        };
        if self.merge_group_of.contains_key(&region) {
            return Err(SplitError::PendingMerge(region));
        }
        if geom.version != plan.version {
            return Err(SplitError::Stale(region));
        }
        if plan.components.is_empty() {
            if let Some(hook) = self.lifecycle.as_mut() {
                hook.on_removed(region);
            }
            self.owner_map.begin_rewrite();
            for s in &plan.prune {
                self.section_region.remove(s);
                self.owner_map.map.remove(s);
            }
            self.owner_map.end_rewrite();
            self.region_sections.remove(&region);
            return Ok(SplitOutcome {
                region,
                removed: true,
                children: Vec::new(),
                pruned: plan.prune.clone(),
            });
        }
        let version = self.bump_version();
        let mut children = Vec::with_capacity(plan.components.len() - 1);
        for _ in &plan.components[1..] {
            let id = self.next_id();
            if let Some(hook) = self.lifecycle.as_mut() {
                hook.on_created(id, Some(region));
            }
            children.push(id);
        }
        self.owner_map.begin_rewrite();
        for s in &plan.prune {
            self.section_region.remove(s);
            self.owner_map.map.remove(s);
        }
        for (comp, &id) in plan.components[1..].iter().zip(&children) {
            for s in comp {
                self.section_region.insert(*s, id);
                self.owner_map.map.insert(*s, id);
            }
        }
        self.owner_map.end_rewrite();
        let Some(geom) = self.region_sections.get_mut(&region) else {
            return Err(SplitError::UnknownRegion(region));
        };
        for s in &plan.prune {
            geom.sections.remove(s);
            geom.dead.remove(s);
        }
        geom.version = version;
        let mut new_geoms = Vec::with_capacity(children.len());
        for (comp, &id) in plan.components[1..].iter().zip(&children) {
            let mut child = RegionSections {
                version,
                ..RegionSections::default()
            };
            for s in comp {
                geom.sections.remove(s);
                if let Some(since) = geom.dead.remove(s) {
                    child.dead.insert(*s, since);
                }
                child.sections.insert(*s);
            }
            new_geoms.push((id, child));
        }
        self.region_sections.extend(new_geoms);
        Ok(SplitOutcome {
            region,
            removed: false,
            children,
            pruned: plan.prune.clone(),
        })
    }

    // ---------------------------------------------------------------- internals

    fn next_id(&self) -> RegionId {
        self.ids.as_ref().map_or_else(
            || NEXT_REGION_ID.fetch_add(1, Ordering::Relaxed),
            |ids| ids.fetch_add(1, Ordering::Relaxed),
        )
    }

    const fn bump_version(&mut self) -> u64 {
        self.next_version += 1;
        self.next_version
    }

    /// Checks every invariant (O(chunks + sections × merge-link neighbourhood + close pairs ×
    /// their chunks)). For tests and the debug per-tick checker; returns a description of the
    /// first violation.
    pub fn check_invariants(&self) -> Result<(), String> {
        // section_refs == footprint chunks per section
        let mut counts: FxHashMap<SectionPos, FxHashSet<ChunkPos>> = FxHashMap::default();
        for (&c, &flags) in &self.chunk_flags {
            if flags == 0 || flags & !3 != 0 {
                return Err(format!("chunk {c:?} has flags {flags}"));
            }
            counts.entry(self.section_of(c)).or_default().insert(c);
        }
        if counts.len() != self.section_refs.len()
            || self.section_refs.iter().any(|(s, list)| {
                counts.get(s).is_none_or(|set| {
                    set.len() != list.len() || list.iter().any(|c| !set.contains(c))
                })
            })
        {
            return Err("section_refs differ from the footprint chunks".to_string());
        }
        // regions <-> section_region
        let mut total = 0;
        for (&r, geom) in &self.region_sections {
            if geom.sections.is_empty() {
                return Err(format!("region {r} has no section"));
            }
            total += geom.sections.len();
            for s in &geom.sections {
                if self.section_region.get(s) != Some(&r) {
                    return Err(format!("section {s:?} of region {r} not mapped to it"));
                }
                let live = self.section_refs.contains_key(s);
                if live == geom.dead.contains_key(s) {
                    return Err(format!(
                        "section {s:?} of region {r}: live={live}, dead flag wrong"
                    ));
                }
            }
            if geom.dead.keys().any(|s| !geom.sections.contains(s)) {
                return Err(format!("region {r} has a dead entry outside its sections"));
            }
        }
        if total != self.section_region.len() {
            return Err("section_region has sections of no region".to_string());
        }
        if let Some(s) = self
            .section_refs
            .keys()
            .find(|s| !self.section_region.contains_key(s))
        {
            return Err(format!("live section {s:?} has no region"));
        }
        // owner map mirrors section_region
        if self.owner_map.len() != self.section_region.len() {
            return Err("owner map size differs".to_string());
        }
        if !self.owner_map.epoch().is_multiple_of(2) {
            return Err("owner map left mid-rewrite".to_string());
        }
        for (s, r) in &self.section_region {
            if self.owner_map.get(*s) != Some(*r) {
                return Err(format!("owner map differs at {s:?}"));
            }
        }
        self.check_pending_groups()?;
        // RI, and every foreign pair within merge_link is a tracked close pair
        let m = self.config.merge_link_sections as i32;
        for (&s, &r) in &self.section_region {
            for dx in -m..=m {
                for dz in -m..=m {
                    let t = s.offset(dx, dz);
                    let Some(&o) = self.section_region.get(&t) else {
                        continue;
                    };
                    if o == r {
                        continue;
                    }
                    let group = self
                        .merge_group_of
                        .get(&r)
                        .filter(|g| self.merge_group_of.get(&o) == Some(*g));
                    let Some(group) = group else {
                        return Err(format!(
                            "RI broken: {s:?} (region {r}) and {t:?} (region {o}) are {} sections apart",
                            s.chebyshev(t)
                        ));
                    };
                    if !self
                        .pending_merges
                        .get(group)
                        .is_some_and(|g| g.pairs.contains(&pair_key(s, t)))
                    {
                        return Err(format!("close pair {s:?} {t:?} not tracked"));
                    }
                }
            }
        }
        self.check_units()
    }

    fn check_pending_groups(&self) -> Result<(), String> {
        // pending groups
        let mut pair_total = 0;
        for (gid, group) in &self.pending_merges {
            if group.members.len() < 2 {
                return Err(format!("pending group {gid} has fewer than 2 members"));
            }
            for r in &group.members {
                if !self.region_sections.contains_key(r) || self.merge_group_of.get(r) != Some(gid)
                {
                    return Err(format!("pending group {gid}: member {r} inconsistent"));
                }
            }
            for &(a, b) in &group.pairs {
                let (ra, rb) = (self.section_region.get(&a), self.section_region.get(&b));
                if ra.is_none()
                    || ra == rb
                    || !ra.is_some_and(|r| group.members.contains(r))
                    || !rb.is_some_and(|r| group.members.contains(r))
                {
                    return Err(format!("pending group {gid}: bad close pair {a:?} {b:?}"));
                }
                if self.pair_gap.get(&(a, b)) != Some(&self.chunk_gap(a, b)) {
                    return Err(format!("close pair {a:?} {b:?}: stale gap"));
                }
                if !self.partners.get(&a).is_some_and(|l| l.contains(&b))
                    || !self.partners.get(&b).is_some_and(|l| l.contains(&a))
                {
                    return Err(format!("close pair {a:?} {b:?}: partners missing"));
                }
            }
            pair_total += group.pairs.len();
        }
        if pair_total != self.pair_gap.len()
            || 2 * pair_total != self.partners.values().map(Vec::len).sum::<usize>()
        {
            return Err("close pairs have stale entries".to_string());
        }
        if self.merge_group_of.len()
            != self
                .pending_merges
                .values()
                .map(|g| g.members.len())
                .sum::<usize>()
        {
            return Err("merge_group_of has stale entries".to_string());
        }
        Ok(())
    }

    fn check_units(&self) -> Result<(), String> {
        // pinned units
        for (u, list) in &self.units {
            let mut owner: Option<RegionId> = None;
            for s in list {
                if self.unit_of.get(s) != Some(u) {
                    return Err(format!("unit {u}: section {s:?} not mapped to it"));
                }
                let Some(&r) = self.section_region.get(s) else {
                    continue;
                };
                match owner {
                    None => owner = Some(r),
                    Some(o)
                        if o != r
                            && (!self.merge_group_of.contains_key(&o)
                                || self.merge_group_of.get(&o) != self.merge_group_of.get(&r)) =>
                    {
                        return Err(format!("unit {u} is owned by regions {o} and {r}"));
                    }
                    Some(_) => {}
                }
            }
        }
        if self.unit_of.len() != self.units.values().map(Vec::len).sum::<usize>() {
            return Err("unit_of has stale entries".to_string());
        }
        Ok(())
    }
}
