//! Parallel part of a dense villager tick: prepare the push broad phase, never the
//! actual pushes. An earlier push can change a later mob's travel in this very tick.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pumpkin_data::entity::EntityPose;
use pumpkin_util::lith;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector2::Vector2;

use super::{CellRange, EntityIndex, Index, Registry};
use crate::entity::EntityBase;
use crate::entity::passive::villager::VillagerEntity;
use crate::plugin::api::events::entity::entity_damage::EntityDamageEvent;
use crate::server::Server;
use crate::world::entity_islands;
use crate::world::tick_scope::TickScope;

const MIN_VILLAGERS: usize = 128;
const MIN_CELL: usize = 12;
// At most 2 MiB per axis, three axes while building and one after the join.
const MAX_SLOTS: usize = 4096;
const WORD: usize = u64::BITS as usize;
// A performance hint, not a limit on how far anything may move.
const PAD: f64 = 0.25;

fn includes(outer: &BoundingBox, inner: &BoundingBox) -> bool {
    outer.min.x <= inner.min.x && outer.max.x >= inner.max.x
        && outer.min.y <= inner.min.y && outer.max.y >= inner.max.y
        && outer.min.z <= inner.min.z && outer.max.z >= inner.max.z
}

fn eligible(entity: &dyn EntityBase) -> Option<i32> {
    let mob = (entity as &dyn std::any::Any).downcast_ref::<VillagerEntity>()?;
    let base = entity.get_entity();
    (!base.is_removed()
        && !mob.is_trading.load(Ordering::Relaxed)
        && base.pose.load() != EntityPose::Sleeping
        && base.vehicle.try_lock().is_ok_and(|v| v.is_none())
        && base.passengers.try_lock().is_ok_and(|v| v.is_empty())
        && base.leashed_to.try_lock().is_ok_and(|v| v.is_none())
        && base.delayed_leash.try_lock().is_ok_and(|v| v.is_none()))
        .then_some(base.entity_id)
}

// Sweep the lower and upper endpoints separately. A pair survives exactly when
// candidate.min < source.max and candidate.max > source.min (a touch is not a hit).
fn project(
    boxes: &[BoundingBox],
    sources: &[bool],
    axis: impl Fn(&BoundingBox) -> (f64, f64),
) -> Vec<u64> {
    let n = boxes.len();
    let words = n.div_ceil(WORD);
    let mut rows = vec![0; n * words];
    let mut starts: Vec<_> = (0..n).collect();
    let mut ends = starts.clone();
    let limits: Vec<_> = boxes.iter().map(axis).collect();
    starts.sort_unstable_by(|&a, &b| limits[a].0.total_cmp(&limits[b].0));
    ends.sort_unstable_by(|&a, &b| limits[a].1.total_cmp(&limits[b].1));

    let mut mask = vec![0u64; words];
    let mut next = 0;
    for &source in &ends {
        if !sources[source] {
            continue;
        }
        while next < n && limits[starts[next]].0 < limits[source].1 {
            let slot = starts[next];
            mask[slot / WORD] |= 1 << (slot % WORD);
            next += 1;
        }
        rows[source * words..(source + 1) * words].copy_from_slice(&mask);
    }
    mask.fill(u64::MAX);
    next = 0;
    for &source in &starts {
        if !sources[source] {
            continue;
        }
        while next < n && limits[ends[next]].1 <= limits[source].0 {
            let slot = ends[next];
            mask[slot / WORD] &= !(1u64 << (slot % WORD));
            next += 1;
        }
        let row = &mut rows[source * words..(source + 1) * words];
        for (bits, allowed) in row.iter_mut().zip(&mask) {
            *bits &= *allowed;
        }
    }
    rows
}

pub(in crate::world) struct Batch {
    boxes: Vec<BoundingBox>,
    sources: Vec<bool>,
    rows: Vec<u64>,
    escaped: Vec<AtomicU64>,
}

impl Batch {
    // Only numbers and bits on Rayon. No index guard, entities, world, RNG or callbacks.
    fn build(boxes: Vec<BoundingBox>, sources: Vec<bool>) -> Self {
        let (mut x, (y, z)) = rayon::join(
            || project(&boxes, &sources, |b| (b.min.x, b.max.x)),
            || rayon::join(
                || project(&boxes, &sources, |b| (b.min.y, b.max.y)),
                || project(&boxes, &sources, |b| (b.min.z, b.max.z)),
            ),
        );
        for ((bits, y), z) in x.iter_mut().zip(&y).zip(&z) {
            *bits &= *y & *z;
        }
        let escaped = (0..boxes.len().div_ceil(WORD)).map(|_| AtomicU64::new(0)).collect();
        Self { boxes, sources, rows: x, escaped }
    }

    // Before publishing a box outside its envelope (even a resize within the same
    // index cell), permanently add this slot to every row until the batch ends.
    pub(super) fn observe(&self, slot: usize, area: &BoundingBox) {
        if !includes(&self.boxes[slot], area) {
            self.escaped[slot / WORD].fetch_or(1 << (slot % WORD), Ordering::Release);
        }
    }

    pub(super) fn hits(&self, index: &Index, id: i32, area: &BoundingBox) -> Option<Vec<usize>> {
        let source = *index.slots.get(&id)?;
        if !self.sources[source] || !includes(&self.boxes[source], area) {
            return None;
        }
        let words = self.escaped.len();
        let row = &self.rows[source * words..(source + 1) * words];
        let mut hits = Vec::new();
        // Low bits first: registry order, including ties and dirty slots. The original
        // section walk, player lookup, cramming roll and pair loop all run afterwards.
        for (word, (&bits, escaped)) in row.iter().zip(&self.escaped).enumerate() {
            let mut candidates = bits | escaped.load(Ordering::Acquire);
            while candidates != 0 {
                let slot = word * WORD + candidates.trailing_zeros() as usize;
                candidates &= candidates - 1;
                if index.pushable_kind[slot] && index.intersects(slot, area) {
                    hits.push(slot);
                }
            }
        }
        Some(hits)
    }
}

fn publish(owner: &EntityIndex, registry: &Arc<Registry>, batch: Batch) -> Option<Arc<Batch>> {
    let mut index = owner.inner.try_write().ok()?;
    if index.push_batch().is_some() || !index.matches(registry) {
        return None;
    }
    // A chain may have borrowed the region during the join. Check all slots under
    // the write side; after publication every set_bounds takes care of its own slot.
    for (slot, area) in index.bounds.iter().enumerate() {
        batch.observe(slot, &area.load());
    }
    let batch = Arc::new(batch);
    // The serial turn loop owns the only persistent strong reference. A rebuild
    // also drops the weak handle, even if the old registry is later restored.
    index.crowd = Some(Arc::downgrade(&batch));
    Some(batch)
}

pub(in crate::world) fn enter(
    world: &crate::world::World,
    server: &Server,
    scope: &TickScope<'_>,
    tickable: &[(&Arc<dyn EntityBase>, Vector2<i32>)],
    ordered: bool,
) -> Option<Arc<Batch>> {
    if !lith::PARALLEL_CROWD_PUSH.on()
        || !lith::UNPUSHABLE_SKIP.on()
        || !lith::ENTITY_BOX_QUERY.on()
        || ordered
        || !scope.world_steps()
        || tickable.len() < MIN_VILLAGERS
        || entity_islands::plugins_observe_entity_ticks(server)
        || server.plugin_manager.has_handlers::<EntityDamageEvent>()
    {
        return None;
    }
    let registry = world.entities.load_full();
    if registry.len() > MAX_SLOTS {
        return None;
    }
    let ids: Vec<_> = tickable.iter().filter_map(|(e, _)| eligible(e.as_ref())).collect();
    if ids.len() < MIN_VILLAGERS {
        return None;
    }
    let owner = world.entity_index.as_ref();
    let (boxes, sources) = {
        let index = owner.inner.try_read().ok()?;
        if !index.matches(&registry)
            || index.push_batch().is_some()
            || !index.cells.values().any(|cell| cell.len() >= MIN_CELL)
        {
            return None;
        }
        let mut sources = vec![false; registry.len()];
        for id in ids {
            sources[*index.slots.get(&id)?] = true;
        }
        let mut boxes = Vec::with_capacity(registry.len());
        for bounds in &index.bounds {
            let area = bounds.load();
            CellRange::of(&area)?;
            boxes.push(area.expand(PAD, PAD, PAD));
        }
        (boxes, sources)
    };
    pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
    let batch = scope.parallel(|| {
        crate::server::regions::access::parallel_allowed_here().then(|| Batch::build(boxes, sources))
    })?;
    publish(owner, &registry, batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{Entity, ai::test_support::world};
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    fn at(x: f64, y: f64, z: f64) -> BoundingBox {
        BoundingBox::new(Vector3::new(x, y, z), Vector3::new(x + 1.0, y + 1.0, z + 1.0))
    }

    #[test]
    fn masks_match_brute_force_including_touch_ties_and_partial_words() {
        let boxes: Vec<_> = (0..139).map(|i| {
            at(f64::from(i % 9) * 0.5 - 2.0, f64::from(i % 5) * 0.25, f64::from(i % 7) * 0.5)
        }).collect();
        let sources = (0..boxes.len()).map(|i| i % 5 != 0).collect();
        let batch = Batch::build(boxes, sources);
        let words = batch.escaped.len();
        for (i, a) in batch.boxes.iter().enumerate() {
            for (j, b) in batch.boxes.iter().enumerate() {
                let bits = batch.rows[i * words + j / WORD];
                assert_eq!(bits >> (j % WORD) & 1 != 0,
                    batch.sources[i] && a.intersects(b), "source {i}, slot {j}");
            }
            assert_eq!(batch.rows[(i + 1) * words - 1] >> (139 % WORD), 0);
        }
    }

    #[tokio::test]
    async fn live_query_tracks_moves_during_join_and_in_cell_resizes()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let make = |x| VillagerEntity::new(Entity::new(
            world.clone(), Vector3::new(x, 64.0, 1.0), &EntityType::VILLAGER,
        ));
        let a = make(1.0);
        let b = make(3.0);
        let c = make(-12.0);
        let id = a.get_entity().entity_id;
        assert_eq!(eligible(a.as_ref()), Some(id));
        a.is_trading.store(true, Ordering::Relaxed);
        assert_eq!(eligible(a.as_ref()), None);
        a.is_trading.store(false, Ordering::Relaxed);
        {
            let _busy = a.get_entity().delayed_leash.lock().map_err(|_| "leash")?;
            assert_eq!(eligible(a.as_ref()), None);
        }

        let registry: Arc<Registry> = Arc::new(vec![a.clone(), b.clone(), c.clone()]);
        world.entities.store(registry.clone());
        let owner = world.entity_index.as_ref();
        let area = a.get_entity().bounding_box.load();
        let slots = |source| owner.query_pushable(registry.clone(), area, source)
            .map(|e| e.get_entity().entity_id).collect::<Vec<_>>();
        assert_eq!(slots(None), [id]);
        let boxes = registry.iter().map(|e| e.get_entity().bounding_box.load()
            .expand(PAD, PAD, PAD)).collect();
        let batch = Batch::build(boxes, vec![true, false, false]);
        // This slot escaped between the snapshot and publication.
        c.get_entity().set_pos(Vector3::new(1.15, 64.0, 1.0));
        let scope = publish(owner, &registry, batch).ok_or("publish")?;
        let compare = |count| {
            let baseline = slots(None);
            assert_eq!(baseline.len(), count);
            assert_eq!(slots(Some(id)), baseline);
            owner.with_index(&registry, |index| {
                let result = index.push_batch().and_then(|plan| plan.hits(index, id, &area));
                assert_eq!(result, Some(index.hits(&area, |i| index.pushable_kind[i])));
            });
        };
        compare(2);
        // Same 4-block cell. Repeated movement must not insert the slot twice.
        b.get_entity().bounding_box.store(area);
        b.get_entity().bounding_box.store(area);
        compare(3);
        c.get_entity().set_pos(Vector3::new(10.0, 64.0, 1.0));
        compare(2);
        owner.with_index(&registry, |index| {
            assert!(index.push_batch().is_some_and(|plan| {
                plan.hits(index, id, &at(8.0, 64.0, 1.0)).is_none()
                    && plan.hits(index, b.get_entity().entity_id, &area).is_none()
            }));
        });
        drop(scope);
        owner.with_index(&registry, |index| assert!(index.push_batch().is_none()));
        let next = Batch::build(vec![area; 3], vec![true; 3]);
        let scope = publish(owner, &registry, next).ok_or("second publish")?;
        let other: Arc<Registry> = Arc::new(vec![b.clone()]);
        world.entities.store(other.clone());
        owner.with_index(&other, |index| assert!(index.push_batch().is_none()));
        drop(scope);
        world.entities.store(Arc::new(Vec::new()));
        world.level.shutdown().await;
        Ok(())
    }
}
