use std::sync::{Arc, Mutex, RwLock, Weak};

use pumpkin_data::entity::EntityType;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::entity::mob::has_game_event_listener;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crossbeam::atomic::AtomicCell;

pub(super) mod crowd_push;

type Registry = Vec<Arc<dyn EntityBase>>;
type PlayerRegistry = Vec<Arc<Player>>;
type Cell = [i32; 3];

const CELL_SIZE: f64 = 4.0;
// This limits index allocation, not entity size or query coverage.
const MAX_ENTITY_CELLS: u64 = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CellRange {
    min: Cell,
    max: Cell,
}

impl CellRange {
    fn of(area: &BoundingBox) -> Option<Self> {
        let min = [area.min.x, area.min.y, area.min.z];
        let max = [area.max.x, area.max.y, area.max.z];
        if min
            .iter()
            .zip(max)
            .any(|(min, max)| !min.is_finite() || !max.is_finite() || *min > max)
        {
            return None;
        }
        Some(Self {
            min: min.map(|n| (n / CELL_SIZE).floor() as i32),
            max: max.map(|n| (n / CELL_SIZE).floor() as i32),
        })
    }

    fn count(self) -> u64 {
        self.min
            .into_iter()
            .zip(self.max)
            .fold(1u64, |count, (min, max)| {
                count.saturating_mul((i64::from(max) - i64::from(min) + 1) as u64)
            })
    }

    fn cells(self) -> impl Iterator<Item = Cell> {
        (self.min[0]..=self.max[0]).flat_map(move |x| {
            (self.min[1]..=self.max[1])
                .flat_map(move |y| (self.min[2]..=self.max[2]).map(move |z| [x, y, z]))
        })
    }

    fn contains(self, cell: Cell) -> bool {
        (0..3).all(|axis| self.min[axis] <= cell[axis] && cell[axis] <= self.max[axis])
    }
}

#[derive(Default)]
struct Index {
    crowd: Option<Weak<crowd_push::Batch>>,
    registry: Weak<Registry>,
    slots: FxHashMap<i32, usize>,
    uuids: FxHashMap<Uuid, usize>,
    ranges: Vec<Option<CellRange>>,
    /// Copy of each entity's bounds, so exact tests skip the entity itself.
    bounds: Vec<AtomicCell<BoundingBox>>,
    types: Vec<&'static EntityType>,
    /// Whether each entity is of a kind that can ever be pushed (living, boats, minecarts);
    /// `EntityBase::is_pushable` of every other kind is always false (`unpushable_skip`).
    pushable_kind: Vec<bool>,
    /// Concrete type, not the registry key: a custom mob may report VILLAGER
    /// while overriding the solid-collision predicate.
    plain_villager: Vec<bool>,
    /// Mobs with game event listeners, in list order.
    listeners: Vec<usize>,
    cells: FxHashMap<Cell, Vec<usize>>,
    oversized: Vec<usize>,
}

impl Index {
    fn push_batch(&self) -> Option<Arc<crowd_push::Batch>> {
        self.crowd.as_ref().and_then(Weak::upgrade)
    }

    fn matches(&self, registry: &Arc<Registry>) -> bool {
        self.registry.as_ptr() == Arc::as_ptr(registry)
    }

    fn rebuild(&mut self, registry: &Arc<Registry>) {
        self.crowd = None;
        self.slots.clear();
        self.uuids.clear();
        self.ranges.clear();
        self.cells.clear();
        self.oversized.clear();
        self.types.clear();
        self.pushable_kind.clear();
        self.plain_villager.clear();
        self.bounds.clear();
        self.listeners.clear();
        for (slot, registered) in registry.iter().enumerate() {
            let entity = registered.get_entity();
            self.slots.insert(entity.entity_id, slot);
            // The first in list order wins, like a linear search.
            self.uuids.entry(entity.entity_uuid).or_insert(slot);
            self.types.push(entity.entity_type);
            self.plain_villager.push(
                (registered.as_ref() as &dyn std::any::Any)
                    .is::<crate::entity::passive::villager::VillagerEntity>(),
            );
            self.pushable_kind
                .push(registered.get_living_entity().is_some() || registered.is_pushable());
            if registered.get_mob().is_some_and(has_game_event_listener) {
                self.listeners.push(slot);
            }
            let bounds = entity.bounding_box.load();
            self.bounds.push(AtomicCell::new(bounds));
            let range = Self::entity_range(&bounds);
            self.ranges.push(range);
            self.insert(slot, range);
        }
        self.registry = Arc::downgrade(registry);
    }

    fn entity_range(area: &BoundingBox) -> Option<CellRange> {
        CellRange::of(area).filter(|range| range.count() <= MAX_ENTITY_CELLS)
    }

    fn insert(&mut self, slot: usize, range: Option<CellRange>) {
        if let Some(range) = range {
            for cell in range.cells() {
                self.cells.entry(cell).or_default().push(slot);
            }
        } else {
            self.oversized.push(slot);
        }
    }

    fn update(&mut self, entity_id: i32, area: &BoundingBox) {
        let Some(&slot) = self.slots.get(&entity_id) else {
            return;
        };
        if let Some(batch) = self.push_batch() {
            batch.observe(slot, area);
        }
        self.bounds[slot].store(*area);
        let next = Self::entity_range(area);
        let previous = self.ranges[slot];
        if previous == next {
            return;
        }
        if let Some(previous) = previous {
            for cell in previous.cells() {
                if let std::collections::hash_map::Entry::Occupied(mut entry) =
                    self.cells.entry(cell)
                {
                    entry.get_mut().retain(|member| *member != slot);
                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
        } else {
            self.oversized.retain(|member| *member != slot);
        }
        self.ranges[slot] = next;
        self.insert(slot, next);
    }

    fn intersects(&self, slot: usize, area: &BoundingBox) -> bool {
        area.intersects(&self.bounds[slot].load())
    }

    /// Slots in registry order whose type passes `matches` and whose cells touch `area`.
    fn candidates(
        &self,
        area: &BoundingBox,
        matches: impl Fn(&'static EntityType) -> bool,
    ) -> Vec<usize> {
        let matches = |slot: &usize| matches(self.types[*slot]);
        let Some(range) = CellRange::of(area) else {
            return (0..self.types.len()).filter(matches).collect();
        };
        let mut slots: Vec<usize> = self.oversized.iter().copied().filter(matches).collect();
        if range.count() <= self.cells.len() as u64 {
            for cell in range.cells() {
                if let Some(members) = self.cells.get(&cell) {
                    slots.extend(members.iter().copied().filter(matches));
                }
            }
        } else {
            for (&cell, members) in &self.cells {
                if range.contains(cell) {
                    slots.extend(members.iter().copied().filter(matches));
                }
            }
        }
        // Keep the registry order, including entities spanning several cells.
        slots.sort_unstable();
        slots.dedup();
        slots
    }

    /// The slots of [`Self::candidates`] that pass `keep` and whose bounds intersect `area`, in
    /// registry order (`entity_box_query`): the exact test runs before the sort, and an entity
    /// spanning several cells is taken only from the first cell it shares with `area`, so no
    /// dedup is needed. Same slots, same order.
    fn hits(&self, area: &BoundingBox, keep: impl Fn(usize) -> bool) -> Vec<usize> {
        let hit = |slot: usize| keep(slot) && self.intersects(slot, area);
        let Some(range) = CellRange::of(area) else {
            return (0..self.types.len()).filter(|&slot| hit(slot)).collect();
        };
        let mut slots: Vec<usize> = self.oversized.iter().copied().filter(|&s| hit(s)).collect();
        let first_shared = |slot: usize, cell: Cell| {
            self.ranges[slot].is_none_or(|own| {
                (0..3).all(|axis| cell[axis] == own.min[axis].max(range.min[axis]))
            })
        };
        let mut take = |cell: Cell, members: &Vec<usize>| {
            for &slot in members {
                if first_shared(slot, cell) && hit(slot) {
                    slots.push(slot);
                }
            }
        };
        if range.count() <= self.cells.len() as u64 {
            for cell in range.cells() {
                if let Some(members) = self.cells.get(&cell) {
                    take(cell, members);
                }
            }
        } else {
            for (&cell, members) in &self.cells {
                if range.contains(cell) {
                    take(cell, members);
                }
            }
        }
        slots.sort_unstable();
        slots
    }
}

#[derive(Default)]
struct PlayerIndex {
    registry: Weak<PlayerRegistry>,
    slots: FxHashMap<i32, usize>,
    uuids: FxHashMap<Uuid, usize>,
    ranges: Vec<Option<CellRange>>,
    bounds: Vec<AtomicCell<BoundingBox>>,
    cells: FxHashMap<Cell, Vec<usize>>,
    oversized: Vec<usize>,
}

impl PlayerIndex {
    fn matches(&self, registry: &Arc<PlayerRegistry>) -> bool {
        self.registry.as_ptr() == Arc::as_ptr(registry)
    }

    fn rebuild(&mut self, registry: &Arc<PlayerRegistry>) {
        self.slots.clear();
        self.uuids.clear();
        self.ranges.clear();
        self.cells.clear();
        self.oversized.clear();
        self.bounds.clear();
        for (slot, player) in registry.iter().enumerate() {
            let entity = player.get_entity();
            self.slots.insert(entity.entity_id, slot);
            self.uuids.entry(player.gameprofile.id).or_insert(slot);
            let bounds = entity.bounding_box.load();
            self.bounds.push(AtomicCell::new(bounds));
            let range = Index::entity_range(&bounds);
            self.ranges.push(range);
            self.insert(slot, range);
        }
        self.registry = Arc::downgrade(registry);
    }

    fn insert(&mut self, slot: usize, range: Option<CellRange>) {
        if let Some(range) = range {
            for cell in range.cells() {
                self.cells.entry(cell).or_default().push(slot);
            }
        } else {
            self.oversized.push(slot);
        }
    }

    fn update(&mut self, entity_id: i32, area: &BoundingBox) {
        let Some(&slot) = self.slots.get(&entity_id) else {
            return;
        };
        self.bounds[slot].store(*area);
        let next = Index::entity_range(area);
        let previous = self.ranges[slot];
        if previous == next {
            return;
        }
        if let Some(previous) = previous {
            for cell in previous.cells() {
                if let std::collections::hash_map::Entry::Occupied(mut entry) =
                    self.cells.entry(cell)
                {
                    entry.get_mut().retain(|member| *member != slot);
                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
        } else {
            self.oversized.retain(|member| *member != slot);
        }
        self.ranges[slot] = next;
        self.insert(slot, next);
    }

    fn intersects(&self, slot: usize, area: &BoundingBox) -> bool {
        area.intersects(&self.bounds[slot].load())
    }

    fn candidates(&self, area: &BoundingBox) -> Vec<usize> {
        let Some(range) = CellRange::of(area) else {
            return (0..self.bounds.len()).collect();
        };
        let mut slots: Vec<usize> = self.oversized.clone();
        if range.count() <= self.cells.len() as u64 {
            for cell in range.cells() {
                if let Some(members) = self.cells.get(&cell) {
                    slots.extend(members.iter().copied());
                }
            }
        } else {
            for (&cell, members) in &self.cells {
                if range.contains(cell) {
                    slots.extend(members.iter().copied());
                }
            }
        }
        slots.sort_unstable();
        slots.dedup();
        slots
    }
}

/// The entity sections vanilla's `EntitySectionStorage.forEachAccessibleNonEmptySection` visits
/// for a box: the box grown by 2 blocks sideways and 4 down (`posToSectionCoord`).
#[derive(Clone, Copy)]
pub(crate) struct SectionRange {
    pub(crate) min: [i32; 3],
    pub(crate) max: [i32; 3],
}

impl SectionRange {
    pub(crate) fn of(area: &BoundingBox) -> Option<Self> {
        let min = [area.min.x - 2.0, area.min.y - 4.0, area.min.z - 2.0];
        let max = [area.max.x + 2.0, area.max.y, area.max.z + 2.0];
        if min.iter().chain(&max).any(|n| !n.is_finite()) {
            return None;
        }
        // `Mth.floor` then `>> 4`.
        Some(Self {
            min: min.map(|n| (n.floor() as i32) >> 4),
            max: max.map(|n| (n.floor() as i32) >> 4),
        })
    }

    pub(crate) fn contains(self, block_pos: BlockPos) -> bool {
        let section = [block_pos.0.x >> 4, block_pos.0.y >> 4, block_pos.0.z >> 4];
        (0..3).all(|axis| self.min[axis] <= section[axis] && section[axis] <= self.max[axis])
    }
}

/// Puts box query results in vanilla's order and drops what vanilla's section walk misses.
///
/// Vanilla `EntitySectionStorage.getEntities(AABB)` walks the sections in `SectionPos.asLong`
/// order of its `LongAVLTreeSet` and lists each section's entities in the order they entered it.
/// An entity whose position lies outside the sections walked is not found even if its box
/// touches the area (only entities taller than 4 or wider than 4 blocks can be so).
fn vanilla_section_order<T>(
    found: &mut Vec<T>,
    area: &BoundingBox,
    entity: impl Fn(&T) -> &Entity,
) {
    in_vanilla_sections(found, area, &entity);
    sort_in_section_order(found, |item| entity(item).section_order());
}

/// Sorts `found` by vanilla's section order, the key read once per item: the keys are atomics that
/// a player moving in a parallel phase can change, and a sort that read them again could see two
/// orders at once.
pub fn sort_in_section_order<T>(found: &mut [T], key: impl Fn(&T) -> (i64, u64)) {
    // Most results are one entity, or already in order (one section, registry order).
    if found.len() < 2 {
        return;
    }
    thread_local! {
        /// The keys with their item's index, reused so a query allocates nothing here once warm.
        static KEYS: std::cell::RefCell<Vec<((i64, u64), usize)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let sort = |found: &mut [T], keys: &mut Vec<((i64, u64), usize)>| {
        keys.clear();
        let mut sorted = true;
        for (index, item) in found.iter().enumerate() {
            let item_key = key(item);
            if keys.last().is_some_and(|(last, _)| *last > item_key) {
                sorted = false;
            }
            keys.push((item_key, index));
        }
        if sorted {
            return;
        }
        // Stable, so equal keys keep their order.
        keys.sort_by_key(|(item_key, _)| *item_key);
        permute(found, keys);
    };
    KEYS.with(|keys| match keys.try_borrow_mut() {
        Ok(mut keys) => sort(found, &mut keys),
        // Only if `key` itself sorted again on this thread.
        Err(_) => sort(found, &mut Vec::with_capacity(found.len())),
    });
}

/// Puts the item that was at `order[i].1` at place `i`, in place (each cycle followed once).
fn permute<T>(found: &mut [T], order: &mut [((i64, u64), usize)]) {
    const DONE: usize = usize::MAX;
    for start in 0..order.len() {
        if order[start].1 == DONE {
            continue;
        }
        let mut place = start;
        loop {
            let from = order[place].1;
            order[place].1 = DONE;
            if from == start {
                break;
            }
            found.swap(place, from);
            place = from;
        }
    }
}

/// Drops what vanilla's section walk for `area` misses (see [`vanilla_section_order`]).
fn in_vanilla_sections<T>(found: &mut Vec<T>, area: &BoundingBox, entity: impl Fn(&T) -> &Entity) {
    if let Some(range) = SectionRange::of(area) {
        found.retain(|item| range.contains(entity(item).block_pos.load()));
    }
}

/// Releases a reserved entity UUID when `World::add_entity_silent` finishes or unwinds.
pub struct PendingUuidGuard<'a> {
    pending_uuids: &'a Mutex<FxHashSet<Uuid>>,
    uuid: Uuid,
}

impl Drop for PendingUuidGuard<'_> {
    fn drop(&mut self) {
        self.pending_uuids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.uuid);
    }
}

/// Live broad phase for the world's non-player entity queries.
#[derive(Default)]
pub struct EntityIndex {
    inner: RwLock<Index>,
    players: RwLock<PlayerIndex>,
    pending_uuids: Mutex<FxHashSet<Uuid>>,
}

impl EntityIndex {
    /// Atomically reserves `uuid` if neither another pending registration nor `is_taken` owns it.
    pub fn try_claim_entity_uuid(
        &self,
        uuid: Uuid,
        is_taken: impl FnOnce() -> bool,
    ) -> Option<PendingUuidGuard<'_>> {
        let mut pending = self
            .pending_uuids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.contains(&uuid) || is_taken() {
            return None;
        }
        pending.insert(uuid);
        drop(pending);
        Some(PendingUuidGuard {
            pending_uuids: &self.pending_uuids,
            uuid,
        })
    }
    fn with_index<T>(&self, registry: &Arc<Registry>, query: impl FnOnce(&Index) -> T) -> T {
        let index = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if index.matches(registry) {
            return query(&index);
        }
        drop(index);
        let mut index = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !index.matches(registry) {
            index.rebuild(registry);
        }
        query(&index)
    }

    fn with_players<T>(
        &self,
        registry: &Arc<PlayerRegistry>,
        query: impl FnOnce(&PlayerIndex) -> T,
    ) -> T {
        let index = self
            .players
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if index.matches(registry) {
            return query(&index);
        }
        drop(index);
        let mut index = self
            .players
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !index.matches(registry) {
            index.rebuild(registry);
        }
        query(&index)
    }

    pub fn query(
        &self,
        registry: Arc<Registry>,
        area: BoundingBox,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<> {
        self.query_types(registry, area, |_| true)
    }

    /// [`Self::query`] in no particular order, for callers that only test what is there.
    #[expect(clippy::needless_pass_by_value)]
    pub fn query_unordered(
        &self,
        registry: Arc<Registry>,
        area: BoundingBox,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<> {
        let slots = self.with_index(&registry, |index| {
            let mut slots = index.candidates(&area, |_| true);
            slots.retain(|&slot| index.intersects(slot, &area));
            slots
        });
        let mut found: Vec<_> = slots
            .into_iter()
            .map(|slot| registry[slot].clone())
            .collect();
        in_vanilla_sections(&mut found, &area, |entity| entity.get_entity());
        found.into_iter()
    }

    /// Like [`Self::query`], limited to entity types that pass `matches`.
    #[expect(clippy::needless_pass_by_value)]
    pub fn query_types<F: Fn(&'static EntityType) -> bool>(
        &self,
        registry: Arc<Registry>,
        area: BoundingBox,
        matches: F,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<F> {
        let slots = self.with_index(&registry, |index| {
            if pumpkin_util::lith::ENTITY_BOX_QUERY.on() {
                return index.hits(&area, |slot| matches(index.types[slot]));
            }
            let mut slots = index.candidates(&area, matches);
            slots.retain(|&slot| index.intersects(slot, &area));
            slots
        });
        let mut found: Vec<_> = slots
            .into_iter()
            .map(|slot| registry[slot].clone())
            .collect();
        vanilla_section_order(&mut found, &area, |entity| entity.get_entity());
        found.into_iter()
    }

    /// Solid obstacles for a villager's own travel, NOT the push query. Ordinary
    /// villagers use Mob's unconditional false for is_collidable. Filter before
    /// loading boxes, sorting or cloning, not after collecting the whole crowd.
    pub(crate) fn mob_obstacles(
        &self,
        registry: &Arc<Registry>,
        area: &BoundingBox,
    ) -> Vec<Arc<dyn EntityBase>> {
        let slots = self.with_index(registry, |index| {
            index.hits(area, |slot| !index.plain_villager[slot])
        });
        let mut found: Vec<_> = slots.into_iter().map(|slot| registry[slot].clone()).collect();
        vanilla_section_order(&mut found, area, |entity| entity.get_entity());
        for entity in &found {
            super::entity_islands::check_reached(entity.get_entity().entity_id);
        }
        found
    }

    /// Like [`Self::query`], without the entities of kinds that can never be pushed
    /// (`unpushable_skip`, Lithium `entity.collisions.unpushable_cramming`): the pushing and
    /// cramming check drops those anyway, so it gets the same list without them.
    #[expect(clippy::needless_pass_by_value)]
    pub fn query_pushable(
        &self,
        registry: Arc<Registry>,
        area: BoundingBox,
        pusher: Option<i32>,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<> {
        let slots = self.with_index(&registry, |index| {
            if let Some(id) = pusher
                && let Some(batch) = index.push_batch()
                && let Some(hits) = batch.hits(index, id, &area)
            {
                return hits;
            }
            if pumpkin_util::lith::ENTITY_BOX_QUERY.on() {
                return index.hits(&area, |slot| index.pushable_kind[slot]);
            }
            let mut slots = index.candidates(&area, |_| true);
            slots.retain(|&slot| index.pushable_kind[slot] && index.intersects(slot, &area));
            slots
        });
        // Same order as `query` (vphash): the pushes run in vanilla's section order.
        let mut found: Vec<_> = slots
            .into_iter()
            .map(|slot| registry[slot].clone())
            .collect();
        vanilla_section_order(&mut found, &area, |entity| entity.get_entity());
        found.into_iter()
    }

    #[expect(clippy::needless_pass_by_value)]
    pub fn query_players(
        &self,
        registry: Arc<PlayerRegistry>,
        area: BoundingBox,
    ) -> impl Iterator<Item = Arc<Player>> + use<> {
        let slots = self.with_players(&registry, |index| {
            let mut slots = index.candidates(&area);
            slots.retain(|&slot| index.intersects(slot, &area));
            slots
        });
        let mut found: Vec<_> = slots
            .into_iter()
            .map(|slot| registry[slot].clone())
            .collect();
        vanilla_section_order(&mut found, &area, |player| player.get_entity());
        found.into_iter()
    }

    /// Mobs with game event listeners whose body overlaps `area`, in list order.
    pub fn listeners(
        &self,
        registry: Arc<Registry>,
        area: BoundingBox,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<> {
        let slots: Vec<usize> = self.with_index(&registry, |index| {
            index
                .listeners
                .iter()
                .copied()
                .filter(|&slot| index.intersects(slot, &area))
                .collect()
        });
        slots.into_iter().map(move |slot| registry[slot].clone())
    }

    /// Every mob with a game event listener as its id and current bounds, in list order: what
    /// [`Self::listeners`] filters, taken once (island planning, `island_report_memo`).
    pub fn listener_bounds(&self, registry: &Arc<Registry>) -> Vec<(i32, BoundingBox)> {
        self.with_index(registry, |index| {
            index
                .listeners
                .iter()
                .map(|&slot| {
                    (
                        registry[slot].get_entity().entity_id,
                        index.bounds[slot].load(),
                    )
                })
                .collect()
        })
    }

    pub fn by_id(&self, registry: &Arc<Registry>, id: i32) -> Option<Arc<dyn EntityBase>> {
        let slot = self.with_index(registry, |index| index.slots.get(&id).copied())?;
        Some(registry[slot].clone())
    }

    /// The first entity with `uuid` in registry order, without a scan.
    pub fn by_uuid(&self, registry: &Arc<Registry>, uuid: Uuid) -> Option<Arc<dyn EntityBase>> {
        let slot = self.with_index(registry, |index| index.uuids.get(&uuid).copied())?;
        Some(registry[slot].clone())
    }

    pub fn player_by_id(&self, registry: &Arc<PlayerRegistry>, id: i32) -> Option<Arc<Player>> {
        let slot = self.with_players(registry, |index| index.slots.get(&id).copied())?;
        Some(registry[slot].clone())
    }

    pub fn player_by_uuid(
        &self,
        registry: &Arc<PlayerRegistry>,
        uuid: Uuid,
    ) -> Option<Arc<Player>> {
        let slot = self.with_players(registry, |index| index.uuids.get(&uuid).copied())?;
        Some(registry[slot].clone())
    }

    pub fn set_bounds(&self, entity_id: i32, bounds: &AtomicCell<BoundingBox>, area: BoundingBox) {
        let index = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Index::entity_range(&area);
        match index.slots.get(&entity_id) {
            None => {
                bounds.store(area);
                return;
            }
            Some(&slot) if index.ranges[slot] == next => {
                if let Some(batch) = index.push_batch() {
                    batch.observe(slot, &area);
                }
                index.bounds[slot].store(area);
                bounds.store(area);
                return;
            }
            Some(_) => {}
        }
        drop(index);
        let mut index = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        index.update(entity_id, &area);
        bounds.store(area);
    }

    pub fn set_player_bounds(
        &self,
        entity_id: i32,
        bounds: &AtomicCell<BoundingBox>,
        area: BoundingBox,
    ) {
        let index = self
            .players
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Index::entity_range(&area);
        match index.slots.get(&entity_id) {
            None => {
                bounds.store(area);
                return;
            }
            Some(&slot) if index.ranges[slot] == next => {
                index.bounds[slot].store(area);
                bounds.store(area);
                return;
            }
            Some(_) => {}
        }
        drop(index);
        let mut index = self
            .players
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        index.update(entity_id, &area);
        bounds.store(area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{
        Entity, ai::test_support::world, interaction::InteractionEntity, passive::cow::CowEntity,
    };
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    fn ids(world: &super::super::World, area: &BoundingBox) -> Vec<i32> {
        world
            .get_entities_at_box(area)
            .iter()
            .map(|entity| entity.get_entity().entity_id)
            .collect()
    }

    #[tokio::test]
    async fn queries_follow_moves_resizes_and_registry_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let body = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(-4.7, 64.0, 0.0),
            &EntityType::COW,
        ));
        world.entities.store(Arc::new(vec![body.clone()]));
        let area = BoundingBox::new(
            Vector3::new(-4.2, 64.0, -0.1),
            Vector3::new(-4.1, 65.0, 0.1),
        );
        assert!(ids(&world, &area).is_empty());
        assert!(
            world
                .get_entity_by_uuid(body.get_entity().entity_uuid)
                .is_some()
        );
        // A bound change within the same grid cells still changes exact membership.
        body.get_entity().set_pos(Vector3::new(-4.6, 64.0, 0.0));
        assert_eq!(ids(&world, &area), [body.get_entity().entity_id]);
        body.get_entity().set_pos(Vector3::new(-12.0, 64.0, 0.0));
        assert!(ids(&world, &area).is_empty());
        body.get_entity().bounding_box.store(BoundingBox::new(
            Vector3::new(-13.0, 64.0, -13.0),
            Vector3::new(21.0, 65.0, 13.0),
        ));
        assert_eq!(ids(&world, &area), [body.get_entity().entity_id]);
        // Vanilla walks only the sections within 2 blocks of the area: the same box around a
        // position in a farther section is not found.
        body.get_entity().set_pos(Vector3::new(8.0, 64.0, 0.0));
        body.get_entity().bounding_box.store(BoundingBox::new(
            Vector3::new(-5.0, 64.0, -13.0),
            Vector3::new(21.0, 65.0, 13.0),
        ));
        assert!(ids(&world, &area).is_empty());
        body.get_entity().set_pos(Vector3::new(-12.0, 64.0, 0.0));
        body.get_entity().bounding_box.store(BoundingBox::new(
            Vector3::new(-13.0, 64.0, -13.0),
            Vector3::new(21.0, 65.0, 13.0),
        ));
        assert_eq!(ids(&world, &area), [body.get_entity().entity_id]);
        body.get_entity()
            .set_pose(pumpkin_data::entity::EntityPose::Dying);
        assert!(ids(&world, &area).is_empty());
        let replacement = InteractionEntity::new(Entity::new(
            world.clone(),
            Vector3::new(-4.0, 64.0, 0.0),
            &EntityType::INTERACTION,
        ));
        world.entities.store(Arc::new(vec![replacement.clone()]));
        assert_eq!(ids(&world, &area), [replacement.entity.entity_id]);
        assert!(
            world
                .get_entity_by_id(body.get_entity().entity_id)
                .is_none()
        );
        assert!(
            world
                .get_entity_by_uuid(body.get_entity().entity_uuid)
                .is_none()
        );
        assert!(
            world
                .get_entity_by_uuid(replacement.entity.entity_uuid)
                .is_some()
        );
        world.entities.store(Arc::new(Vec::new()));
        let removed = Arc::downgrade(&replacement);
        assert!(ids(&world, &area).is_empty());
        drop(replacement);
        assert!(removed.upgrade().is_none());
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn queries_keep_order_and_coverage_across_cells_and_oversized_bounds()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let near = InteractionEntity::new(Entity::new(
            world.clone(),
            Vector3::new(-0.1, 64.0, 0.0),
            &EntityType::INTERACTION,
        ));
        let wide = InteractionEntity::new(Entity::new(
            world.clone(),
            Vector3::new(100.0, 64.0, 0.0),
            &EntityType::INTERACTION,
        ));
        wide.set_width(220.0);
        world
            .entities
            .store(Arc::new(vec![wide.clone(), near.clone()]));
        let area = BoundingBox::new(Vector3::new(-1.0, 63.0, -1.0), Vector3::new(1.0, 66.0, 1.0));
        // Vanilla's section walk misses `wide`: its position is 100 blocks away.
        assert_eq!(ids(&world, &area), [near.entity.entity_id]);
        let near_wide = BoundingBox::new(
            Vector3::new(-1.0, 63.0, -1.0),
            Vector3::new(95.0, 66.0, 1.0),
        );
        // Section order (x = -1 before x = 6), not registry order.
        assert_eq!(
            ids(&world, &near_wide),
            [near.entity.entity_id, wide.entity.entity_id]
        );
        let huge = BoundingBox::new(
            Vector3::new(-1e20, -1e20, -1e20),
            Vector3::new(1e20, 1e20, 1e20),
        );
        assert_eq!(
            ids(&world, &huge),
            [near.entity.entity_id, wide.entity.entity_id]
        );
        // The registry order does not change the order.
        world
            .entities
            .store(Arc::new(vec![near.clone(), wide.clone()]));
        assert_eq!(
            ids(&world, &near_wide),
            [near.entity.entity_id, wide.entity.entity_id]
        );
        wide.set_width(1.0);
        assert_eq!(ids(&world, &area), [near.entity.entity_id]);
        let mut found = Vec::new();
        world.extend_entities_in_box_where(&mut found, usize::MAX, area, |_| true);
        assert_eq!(
            found
                .iter()
                .map(|entity| entity.get_entity().entity_id)
                .collect::<Vec<_>>(),
            [near.entity.entity_id]
        );
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn transferred_bounds_update_the_destination_index()
    -> Result<(), Box<dyn std::error::Error>> {
        let source_folder = tempfile::tempdir()?;
        let destination_folder = tempfile::tempdir()?;
        let source = world(&source_folder);
        let destination = world(&destination_folder);
        let body = CowEntity::new(Entity::new(
            source.clone(),
            Vector3::new(1.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        let area = BoundingBox::new(Vector3::new(0.0, 63.0, -1.0), Vector3::new(2.0, 66.0, 1.0));
        source.entities.store(Arc::new(vec![body.clone()]));
        assert_eq!(ids(&source, &area), [body.get_entity().entity_id]);
        source.entities.store(Arc::new(Vec::new()));
        body.get_entity().set_world(destination.clone());
        destination.entities.store(Arc::new(vec![body.clone()]));
        assert_eq!(ids(&destination, &area), [body.get_entity().entity_id]);
        body.get_entity().set_pos(Vector3::new(20.0, 64.0, 0.0));
        assert!(ids(&source, &area).is_empty());
        assert!(ids(&destination, &area).is_empty());
        assert_eq!(
            ids(&destination, &area.expand(20.0, 0.0, 0.0)),
            [body.get_entity().entity_id]
        );
        source.level.shutdown().await;
        destination.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn queries_follow_vanilla_section_order() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let make = |x: f64, y: f64, z: f64| {
            InteractionEntity::new(Entity::new(
                world.clone(),
                Vector3::new(x, y, z),
                &EntityType::INTERACTION,
            ))
        };
        let a = make(1.5, 64.0, 1.5); // section (0, 4, 0)
        let b = make(-1.5, 64.0, 1.5); // (-1, 4, 0): x is compared signed
        let c = make(1.5, 64.0, -1.5); // (0, 4, -1): z is packed unsigned, after z = 0
        let d = make(2.5, 64.0, 2.5); // (0, 4, 0), entered after `a`
        let e = make(1.5, -10.0, 1.5); // (0, -1, 0): y is packed unsigned, after y = 4
        world.entities.store(Arc::new(vec![
            d.clone(),
            c.clone(),
            e.clone(),
            a.clone(),
            b.clone(),
        ]));
        let area = BoundingBox::new(
            Vector3::new(-4.0, -20.0, -4.0),
            Vector3::new(4.0, 70.0, 4.0),
        );
        let id = |entity: &Arc<InteractionEntity>| entity.entity.entity_id;
        assert_eq!(ids(&world, &area), [id(&b), id(&a), id(&d), id(&e), id(&c)]);
        // `a` leaves its section and comes back: it is added last.
        a.entity.set_pos(Vector3::new(1.5, 64.0, 17.5));
        a.entity.set_pos(Vector3::new(1.5, 64.0, 1.5));
        assert_eq!(ids(&world, &area), [id(&b), id(&d), id(&a), id(&e), id(&c)]);
        // Moving inside a section keeps the place.
        d.entity.set_pos(Vector3::new(3.5, 65.0, 3.5));
        assert_eq!(ids(&world, &area), [id(&b), id(&d), id(&a), id(&e), id(&c)]);
        // Without players `get_all_at_box` keeps that order (players merged in:
        // `player_section_order_tests::all_at_box_merges_players_by_section_entry`).
        assert_eq!(
            world
                .get_all_at_box(&area)
                .iter()
                .map(|entity| entity.get_entity().entity_id)
                .collect::<Vec<_>>(),
            [id(&b), id(&d), id(&a), id(&e), id(&c)]
        );
        world.level.shutdown().await;
        Ok(())
    }

    struct SplitMix(u64);

    impl SplitMix {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn rnd(&mut self, bound: i32) -> i32 {
            ((self.next() >> 33) % bound as u64) as i32
        }
    }

    /// `(seed, sections visited, checksum)` from `SectionOrder.java`: vanilla
    /// `forEachAccessibleNonEmptySection` over a fastutil `LongAVLTreeSet` of `SectionPos.asLong`.
    const SECTION_REFERENCE: [(u64, usize, u64); 20] = [
        (1, 12, 0x3651131ae64038a4),
        (2, 76, 0x890386355fb2cbf5),
        (3, 32, 0x3dd5c525cd38e0ed),
        (4, 29, 0x5ac5ab223d9cd26),
        (5, 73, 0x728235c9a353250b),
        (6, 71, 0x8f482f72e981b740),
        (7, 20, 0x30fd76d633d4848),
        (8, 57, 0x5886205ae12db305),
        (9, 24, 0x2cc51528b0712832),
        (10, 28, 0x58d91a36dc9d9b81),
        (11, 74, 0x7f909de1d2e0af0d),
        (12, 17, 0x5ee0d6d27f805d4f),
        (13, 83, 0x7085f603074dec3e),
        (14, 47, 0x80e46b930db54fc4),
        (15, 11, 0x544fb5faa391dc7a),
        (16, 45, 0xe7b86e781ba94b8b),
        (17, 66, 0x99eb96f2ac63a939),
        (18, 87, 0x572c86d9ad6ec3a4),
        (19, 63, 0xe803b6c3262d570c),
        (20, 69, 0xcc2b6be47875cffe),
    ];

    #[test]
    fn section_keys_sort_like_vanilla_section_walk() {
        const P: u64 = 0x0100_0000_01b3;
        for &(seed, visited, checksum) in &SECTION_REFERENCE {
            let mut r = SplitMix(5000 + seed);
            let (mut cx, cy, mut cz) = (r.rnd(5) - 2, r.rnd(5) - 2, r.rnd(5) - 2);
            if seed % 3 == 0 {
                cx += r.rnd(3_000_000) - 1_500_000;
                cz += r.rnd(3_000_000) - 1_500_000;
            }
            let n = 20 + r.rnd(200);
            let mut sections: Vec<[i32; 3]> = (0..n)
                .map(|_| [cx + r.rnd(9) - 4, cy + r.rnd(9) - 4, cz + r.rnd(9) - 4])
                .collect();
            let key = |s: &[i32; 3]| {
                crate::entity::section_key(BlockPos(pumpkin_util::math::vector3::Vector3::new(
                    s[0] << 4,
                    s[1] << 4,
                    s[2] << 4,
                )))
            };
            sections.sort_by_key(key);
            sections.dedup();
            let range = SectionRange {
                min: [cx - 3, cy - 3, cz - 3],
                max: [cx + 3, cy + 3, cz + 3],
            };
            let mut c = 0xcbf2_9ce4_8422_2325u64;
            let mut count = 0;
            for s in &sections {
                if range.contains(BlockPos(pumpkin_util::math::vector3::Vector3::new(
                    s[0] << 4,
                    s[1] << 4,
                    s[2] << 4,
                ))) {
                    for v in s {
                        c = (c ^ u64::from(*v as u32)).wrapping_mul(P);
                    }
                    count += 1;
                }
            }
            assert_eq!((count, c), (visited, checksum), "seed {seed}");
        }
    }

    #[test]
    fn section_range_grows_like_vanilla() {
        // `posToSectionCoord(minX - 2)` .. `posToSectionCoord(maxX + 2)`, y from `minY - 4`.
        let range = SectionRange::of(&BoundingBox::new(
            Vector3::new(32.5, 4.0, -0.5),
            Vector3::new(45.9, 16.0, 13.9),
        ))
        .expect("finite");
        assert_eq!(range.min, [1, 0, -1]);
        assert_eq!(range.max, [2, 1, 0]);
    }

    /// Every way into a world puts the entity last in its section: `add_entity_silent`,
    /// `spawn_entity_non_save` and a world change (`set_world`), whatever the creation order.
    #[tokio::test]
    async fn adds_and_world_changes_enter_sections_last() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let other_folder = tempfile::tempdir()?;
        let other = world(&other_folder);
        let world = world(&folder);
        let make = |in_world: &Arc<super::super::World>, x: f64| {
            InteractionEntity::new(Entity::new(
                in_world.clone(),
                Vector3::new(x, 64.0, 1.5),
                &EntityType::INTERACTION,
            ))
        };
        // Created in this order: `traveller`, `late`, `early`.
        let traveller = make(&other, 3.5);
        let late = make(&world, 1.5);
        let early = make(&world, 2.5);
        assert!(world.add_entity_silent(early.clone()));
        world.spawn_entity_non_save(late.clone());
        let id = |entity: &Arc<InteractionEntity>| entity.entity.entity_id;
        let area = BoundingBox::new(Vector3::new(0.0, 63.0, 0.0), Vector3::new(8.0, 66.0, 4.0));
        assert_eq!(ids(&world, &area), [id(&early), id(&late)]);
        traveller.entity.set_world(world.clone());
        world.entities.rcu(|current| {
            let mut entities = (**current).clone();
            entities.insert(0, traveller.clone());
            entities
        });
        assert_eq!(ids(&world, &area), [id(&early), id(&late), id(&traveller)]);
        world.level.shutdown().await;
        other.level.shutdown().await;
        Ok(())
    }

    /// An entity entering a section while it ticks in a parallel island takes the island's
    /// order slot, so the order is the one sequential ticking gives.
    #[tokio::test]
    async fn section_entry_takes_the_ticking_entity_order() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let body = InteractionEntity::new(Entity::new(
            world.clone(),
            Vector3::new(1.5, 64.0, 1.5),
            &EntityType::INTERACTION,
        ));
        pumpkin_world::tick::order::set_entity_order(Some(77));
        body.entity.set_pos(Vector3::new(17.5, 64.0, 1.5));
        pumpkin_world::tick::order::set_entity_order(None);
        assert_eq!(
            body.entity
                .section_entry
                .load(std::sync::atomic::Ordering::Relaxed),
            77
        );
        world.level.shutdown().await;
        Ok(())
    }

    /// The section keys are atomics that move in parallel phases: the sort reads each one once,
    /// so it cannot see two orders of one entity.
    #[test]
    fn section_sort_reads_each_key_once() {
        let reads = std::cell::Cell::new(0);
        let mut found = vec![(3, 1), (1, 7), (2, 0), (1, 2), (0, 9)];
        sort_in_section_order(&mut found, |&(section, entry)| {
            reads.set(reads.get() + 1);
            (section, entry)
        });
        assert_eq!(found, [(0, 9), (1, 2), (1, 7), (2, 0), (3, 1)]);
        assert_eq!(reads.get(), 5);
    }

    /// The in-place permutation gives what a stable sort gives, equal keys in their order; a
    /// sorted list is left alone with each key read once.
    #[test]
    fn section_sort_matches_a_stable_sort() {
        let mut seed: u64 = 0x9e37_79b9;
        for len in 0..40 {
            let mut found: Vec<(i64, u64, usize)> = (0..len)
                .map(|index| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    ((seed >> 60) as i64 - 4, (seed >> 33) % 3, index)
                })
                .collect();
            let mut expected = found.clone();
            expected.sort_by_key(|&(section, entry, _)| (section, entry));
            sort_in_section_order(&mut found, |&(section, entry, _)| (section, entry));
            assert_eq!(found, expected);
            let reads = std::cell::Cell::new(0);
            sort_in_section_order(&mut found, |&(section, entry, _)| {
                reads.set(reads.get() + 1);
                (section, entry)
            });
            assert_eq!(found, expected);
            // One item or none needs no key.
            assert_eq!(reads.get(), if len < 2 { 0 } else { len });
        }
    }

    /// Vanilla `getEntities(..., maxResults)` stops once the list holds `maxResults`: no extra
    /// match is added and no further predicate runs (a selector's `predicate=` may draw random
    /// numbers).
    #[tokio::test]
    async fn entity_limit_stops_at_the_limit() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let make = |x: f64| {
            InteractionEntity::new(Entity::new(
                world.clone(),
                Vector3::new(x, 64.0, 1.5),
                &EntityType::INTERACTION,
            ))
        };
        world
            .entities
            .store(Arc::new(vec![make(1.5), make(2.5), make(3.5)]));
        let area = BoundingBox::new(Vector3::new(0.0, 63.0, 0.0), Vector3::new(8.0, 66.0, 4.0));
        let tests = std::cell::Cell::new(0);
        let predicate = |_: &dyn EntityBase| {
            tests.set(tests.get() + 1);
            true
        };
        let mut found = Vec::new();
        world.extend_entities_in_box_where(&mut found, 2, area, predicate);
        assert_eq!((found.len(), tests.get()), (2, 2));
        tests.set(0);
        let mut found = Vec::new();
        world.extend_entities_where(&mut found, 1, predicate);
        assert_eq!((found.len(), tests.get()), (1, 1));
        world.level.shutdown().await;
        Ok(())
    }

    /// `getNearestEntity` keeps the first of equally near entities in section order.
    #[tokio::test]
    async fn nearest_entity_ties_follow_section_order() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let make = |x: f64, z: f64| {
            InteractionEntity::new(Entity::new(
                world.clone(),
                Vector3::new(x, 64.0, z),
                &EntityType::INTERACTION,
            ))
        };
        // Sections x = -1 and x = 0, equally near (0, 64, 0.5).
        let west = make(-1.5, 0.5);
        let east = make(1.5, 0.5);
        // One section, equally near (5, 64, 8): `first` entered it first.
        let first = make(5.0, 7.0);
        let second = make(5.0, 9.0);
        world.entities.store(Arc::new(vec![
            east.clone(),
            west.clone(),
            second.clone(),
            first.clone(),
        ]));
        let nearest = |x: f64, z: f64| {
            world
                .get_nearest_entity(Vector3::new(x, 64.0, z), 3.0, None, |_| true)
                .map(|entity| entity.get_entity().entity_id)
        };
        assert_eq!(nearest(0.0, 0.5), Some(west.entity.entity_id));
        assert_eq!(nearest(5.0, 8.0), Some(first.entity.entity_id));
        world.level.shutdown().await;
        Ok(())
    }
}
