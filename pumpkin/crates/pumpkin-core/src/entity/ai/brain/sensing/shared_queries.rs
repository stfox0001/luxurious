//! Bounded geometry snapshots for the serial entity phase. Never share visibility results.

use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::{Arc, Weak};

use pumpkin_data::entity::EntityType;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashMap;

use crate::entity::ai::brain::BrainTick;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::server::regions::gate;
use crate::server::regions::region::{self, Region, WorldRegions};
use crate::world::tick_scope::TickScope;
use crate::world::{SectionRange, World};

use super::is_living_alive;

mod parallel;
pub(crate) use parallel::prepared_sight;

const CELL: f64 = 8.0;
const MAX_KEYS: usize = 24;
const MAX_BUILDS: usize = 32;
const MAX_HELD: usize = 16_384;
const MAX_PER_BATCH: usize = 4_096;
const LEAF: usize = 16;
const TREE_AT: usize = 64;

pub(super) fn villagers_enabled() -> bool {
    pumpkin_util::lith::CROWD_AI.on() && items_enabled()
}

pub(super) fn items_enabled() -> bool {
    pumpkin_util::lith::SHARED_SENSORS.on()
}

/// Only unusual moves dirty every batch, not normal per-entity movement.
pub(crate) fn note_jump(entity: &Entity) {
    if villagers_enabled() || items_enabled() {
        entity.world.load().sensor_position_epoch.fetch_add(1, Release);
    }
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

pub(crate) struct SerialSensorScope {
    previous: Option<Cache>,
    plan: Option<Box<parallel::Plan>>,
    // The guard restores the same thread's slot.
    _thread: PhantomData<Rc<()>>,
}

impl SerialSensorScope {
    pub(crate) fn enter(
        world: &World,
        scope: &TickScope<'_>,
        tickable: &[(&Arc<dyn EntityBase>, Vector2<i32>)],
    ) -> Option<Self> {
        if !villagers_enabled() && !items_enabled() {
            return None;
        }
        let next = Cache {
            world: world.instance_id,
            region: scope.region().map(|r| (r.region.clone(), r.regions.clone())),
            stamp: None,
            batches: FxHashMap::default(),
            ready: parallel::Prepared::default(),
            built: 0,
            held: 0,
        };
        Some(Self {
            plan: parallel::Plan::new(scope, tickable),
            previous: CACHE.replace(Some(next)),
            _thread: PhantomData,
        })
    }

    pub(crate) fn advance(&mut self, scope: &TickScope<'_>, next: usize) {
        if let Some(plan) = self.plan.as_mut() {
            plan.advance(scope, next);
        }
    }
}

impl Drop for SerialSensorScope {
    fn drop(&mut self) {
        CACHE.replace(self.previous.take());
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Query {
    Living,
    Items,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    cell: [i32; 3],
    query: Query,
}

fn finite(p: Vector3<f64>) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.z.is_finite()
}

impl Key {
    #[expect(clippy::cast_possible_truncation, reason = "floor gives the cell index")]
    fn enclosing(
        query: Query,
        pos: Vector3<f64>,
        actual: &BoundingBox,
    ) -> Option<(Self, BoundingBox)> {
        if !finite(pos) {
            return None;
        }
        let cell = [pos.x, pos.y, pos.z].map(|p| (p / CELL).floor() as i32);
        let [x, y, z] = cell.map(|n| f64::from(n) * CELL);
        let base = BoundingBox {
            min: Vector3::new(x, y, z),
            max: Vector3::new(x + CELL, y + CELL, z + CELL),
        };
        // Includes each normal visitor's body box as well as its search radii.
        let cover = match query {
            Query::Living => base.expand(50.0, 50.0, 50.0),
            Query::Items => base.expand(34.0, 18.0, 34.0),
        };
        (cover.min.x <= actual.min.x
            && cover.min.y <= actual.min.y
            && cover.min.z <= actual.min.z
            && cover.max.x >= actual.max.x
            && cover.max.y >= actual.max.y
            && cover.max.z >= actual.max.z)
            .then_some((Self { cell, query }, cover))
    }
}

struct Stamp {
    marker: (u64, u64, u64), // owner-map rewrite, gate lends, discontinuous position changes
    entities: Weak<Vec<Arc<dyn EntityBase>>>,
    players: Weak<Vec<Arc<Player>>>,
}

impl Stamp {
    fn matches(&self, world: &World, marker: (u64, u64, u64)) -> bool {
        self.marker == marker
            && self.entities.as_ptr() == Arc::as_ptr(&world.entities.load())
            && self.players.as_ptr() == Arc::as_ptr(&world.players.load())
    }
}

struct Cache {
    world: u64,
    region: Option<(Arc<Region>, Arc<WorldRegions>)>,
    stamp: Option<Stamp>,
    batches: FxHashMap<Key, Option<Batch>>,
    ready: parallel::Prepared,
    built: usize,
    held: usize,
}

impl Cache {
    fn marker(&self, world: &World) -> Option<(u64, u64, u64)> {
        if self.world != world.instance_id {
            return None;
        }
        let pos_epoch = world.sensor_position_epoch.load(Acquire);
        if let Some((region, regions)) = &self.region {
            if region.is_dead() || region::current_region_id() != Some(region.id) || !gate::in_element() {
                return None;
            }
            let epoch = regions.owner_map().epoch();
            return epoch.is_multiple_of(2).then(|| {
                (epoch, region.gate.stats().lends.load(Acquire), pos_epoch)
            });
        }
        world.regions().is_none().then_some((0, 0, pos_epoch))
    }

    fn refresh(&mut self, world: &World) -> Option<(u64, u64, u64)> {
        let marker = self.marker(world)?;
        if !self.stamp.as_ref().is_some_and(|s| s.matches(world, marker)) {
            self.batches.clear();
            self.ready.clear_ranks();
            self.held = 0;
            self.stamp = Some(Stamp {
                marker,
                entities: Arc::downgrade(&world.entities.load()),
                players: Arc::downgrade(&world.players.load()),
            });
        }
        Some(marker)
    }

    fn local(&self, cover: &BoundingBox, owner_epoch: u64) -> bool {
        let Some((region, regions)) = &self.region else {
            return true;
        };
        // Reuse the real query's extra section reach (2 blocks horizontally, 4 down).
        let Some(range) = SectionRange::of(cover) else {
            return false;
        };
        (range.min[0]..=range.max[0]).all(|x| {
            (range.min[2]..=range.max[2])
                .all(|z| regions.owner_id(Vector2::new(x, z)) == Some(region.id))
        }) && regions.owner_map().unchanged_since(owner_epoch)
    }
}

struct Row {
    entity: Arc<dyn EntityBase>,
    pos: Vector3<f64>,
    bounds: BoundingBox,
    block: BlockPos,
    id: i32,
    order: usize, // ordinal in the wide vanilla section walk; breaks distance ties
}

impl Row {
    fn new(entity: Arc<dyn EntityBase>, order: usize) -> Option<Self> {
        let body = entity.get_entity();
        let pos = body.pos.load();
        let bounds = body.bounding_box.load();
        let block = body.block_pos.load();
        let id = body.entity_id;
        (finite(pos) && finite(bounds.min) && finite(bounds.max)).then_some(Self {
            entity, pos, bounds, block, id, order,
        })
    }

    fn in_snapshot(&self, search: &BoundingBox, sections: SectionRange) -> bool {
        search.intersects(&self.bounds) && sections.contains(self.block)
    }

    fn in_live_box(&self, search: &BoundingBox, sections: SectionRange) -> bool {
        let body = self.entity.get_entity();
        !body.is_removed()
            && sections.contains(body.block_pos.load())
            && search.intersects(&body.bounding_box.load())
    }
}

struct Node {
    bounds: BoundingBox,
    points: BoundingBox,
    first_order: usize,
    first: usize,
    end: usize,
    children: Option<[usize; 2]>,
}

impl Node {
    fn build(rows: &mut [Row], first: usize, nodes: &mut Vec<Self>) -> usize {
        let mut bounds = rows[0].bounds;
        let origin = rows[0].pos;
        let mut points = BoundingBox { min: origin, max: origin };
        let mut first_order = rows[0].order;
        for row in &rows[1..] {
            bounds = bounds.minmax(&row.bounds);
            points = points.minmax(&BoundingBox { min: row.pos, max: row.pos });
            first_order = first_order.min(row.order);
        }
        let n = rows.len();
        let children = if n > LEAF {
            let x = points.max.x - points.min.x;
            let y = points.max.y - points.min.y;
            let z = points.max.z - points.min.z;
            let component = |v: Vector3<f64>| {
                if x >= y && x >= z { v.x } else if y >= z { v.y } else { v.z }
            };
            let split = n / 2;
            rows.select_nth_unstable_by(split, |a, b| {
                component(a.pos).total_cmp(&component(b.pos)).then(a.order.cmp(&b.order))
            });
            let (left, right) = rows.split_at_mut(split);
            Some([Self::build(left, first, nodes), Self::build(right, first + split, nodes)])
        } else {
            None
        };
        let index = nodes.len();
        nodes.push(Self { bounds, points, first_order, first, end: first + n, children });
        index
    }

    fn lower_bound(&self, p: Vector3<f64>) -> (u64, usize) {
        // Match the non-FMA operation order of Vector3::squared_distance_to.
        let q = Vector3::new(
            p.x.clamp(self.points.min.x, self.points.max.x),
            p.y.clamp(self.points.min.y, self.points.max.y),
            p.z.clamp(self.points.min.z, self.points.max.z),
        );
        (p.squared_distance_to_vec(&q).to_bits(), self.first_order)
    }
}

type Hit = (u64, usize, usize); // nonnegative distance^2 bits, ordinal, row index

struct Nearest<'a> {
    rows: &'a [Row],
    nodes: &'a [Node],
    // None ranks geometry only; no live entity is ever read by a worker.
    filter: Option<(&'a BoundingBox, SectionRange)>,
    pos: Vector3<f64>,
    me: i32,
    k: usize,
    heap: BinaryHeap<Hit>,
}

impl Nearest<'_> {
    fn consider(&mut self, i: usize) {
        let row = &self.rows[i];
        if row.id == self.me
            || self.filter.is_some_and(|(area, sections)| !row.in_snapshot(area, sections))
        {
            return;
        }
        let hit = (self.pos.squared_distance_to_vec(&row.pos).to_bits(), row.order, i);
        if self.heap.len() == self.k && self.heap.peek().is_some_and(|&last| hit >= last) {
            return;
        }
        if let Some((area, sections)) = self.filter
            && (!row.in_live_box(area, sections) || !is_living_alive(row.entity.as_ref()))
        {
            return;
        }
        if self.heap.len() == self.k {
            *self.heap.peek_mut().unwrap() = hit;
        } else {
            self.heap.push(hit);
        }
    }

    fn visit(&mut self, i: usize) {
        let node = &self.nodes[i];
        if self.filter.is_some_and(|(area, _)| !area.intersects(&node.bounds))
            || (self.heap.len() == self.k
                && self.heap.peek().is_some_and(|&(d, order, _)| {
                    node.lower_bound(self.pos) >= (d, order)
                }))
        {
            return;
        }
        if let Some([a, b]) = node.children {
            if self.nodes[a].lower_bound(self.pos) <= self.nodes[b].lower_bound(self.pos) {
                self.visit(a);
                self.visit(b);
            } else {
                self.visit(b);
                self.visit(a);
            }
        } else {
            for row in node.first..node.end {
                self.consider(row);
            }
        }
    }
}

enum Batch {
    Living { same: Vec<Row>, other: Vec<Row>, nodes: Vec<Node> },
    Items { rows: Vec<Row>, eyes: Vec<Vector3<f64>> },
}

impl Batch {
    fn build(kind: Query, world: &World, cover: &BoundingBox, remaining: usize) -> Option<Self> {
        #[cfg(test)]
        let _probe = crate::world::probe::span("sensor.shared_box_build");
        let candidates = match kind {
            Query::Living => world.get_all_at_box(cover),
            Query::Items => world.get_entities_of_type_at_box(cover, |kind| kind == &EntityType::ITEM),
        };
        if candidates.len() > remaining.min(MAX_PER_BATCH) {
            return None;
        }
        let mut same = Vec::new();
        let mut other = Vec::new();
        for (order, candidate) in candidates.into_iter().enumerate() {
            match kind {
                Query::Living if candidate.get_living_entity().is_some() => {
                    let row = Row::new(candidate, order)?;
                    if row.entity.get_entity().entity_type == &EntityType::VILLAGER {
                        same.push(row);
                    } else {
                        other.push(row);
                    }
                }
                Query::Items if candidate.cast_any().is::<ItemEntity>() => {
                    other.push(Row::new(candidate, order)?);
                }
                _ => {}
            }
        }
        Some(match kind {
            Query::Living => {
                let mut nodes = Vec::new();
                if same.len() >= TREE_AT {
                    Node::build(&mut same, 0, &mut nodes);
                }
                Self::Living { same, other, nodes }
            }
            Query::Items => {
                let eyes = if pumpkin_util::lith::PARALLEL_SENSORS.on()
                    && other.len() <= parallel::MAX_EXTRAS
                {
                    other.iter().map(|r| r.entity.get_entity().get_eye_pos()).collect()
                } else {
                    Vec::new()
                };
                Self::Items { rows: other, eyes }
            }
        })
    }

    fn len(&self) -> usize {
        match self {
            Self::Living { same, other, .. } => same.len() + other.len(),
            Self::Items { rows, .. } => rows.len(),
        }
    }
}

fn with_batch<T>(
    tick: &BrainTick<'_>,
    query: Query,
    search: &BoundingBox,
    pos: Vector3<f64>,
    select: impl FnOnce(&Batch, SectionRange, Option<&parallel::Rank>) -> Option<T>,
) -> Option<T> {
    if tick.mob.get_entity().entity_type != &EntityType::VILLAGER {
        return None;
    }
    let sections = SectionRange::of(search)?;
    let (key, cover) = Key::enclosing(query, pos, search)?;
    CACHE.with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        let cache = slot.as_mut()?;
        let world = tick.world;
        let marker = cache.refresh(world)?;
        if !cache.batches.contains_key(&key) {
            if cache.batches.len() >= MAX_KEYS || cache.built >= MAX_BUILDS {
                return None;
            }
            cache.built += 1;
            let batch = if cache.local(&cover, marker.0) {
                Batch::build(query, world, &cover, MAX_HELD - cache.held)
            } else {
                None
            };
            cache.held += batch.as_ref().map_or(0, Batch::len);
            cache.batches.insert(key, batch);
        }
        let rank = cache.ready.rank(tick.mob.get_entity().entity_id, key, pos);
        let result = select(cache.batches.get(&key)?.as_ref()?, sections, rank)?;
        let stable = cache.marker(world) == Some(marker)
            && cache.stamp.as_ref().is_some_and(|s| s.matches(world, marker));
        stable.then_some(result)
    })
}

pub(super) fn villagers(
    tick: &BrainTick<'_>,
    search: &BoundingBox,
    pos: Vector3<f64>,
    k: usize,
) -> Option<Vec<Arc<dyn EntityBase>>> {
    with_batch(tick, Query::Living, search, pos, |batch, sections, rank| {
        let Batch::Living { same, other, nodes } = batch else {
            return None;
        };
        if k == super::nearest_living_entities::KNOWN_OF_KIND
            && let Some(ranked) = rank.and_then(|r| r.living(same, other, search, sections))
        {
            return Some(ranked);
        }
        let me = tick.mob.get_entity().entity_id;
        let mut nearest = Nearest {
            rows: same, nodes, filter: Some((search, sections)), pos, me, k,
            heap: BinaryHeap::with_capacity(k),
        };
        // Both paths use the same rank as the final stable merge.
        if let Some(root) = nodes.len().checked_sub(1) {
            nearest.visit(root);
        } else {
            for i in 0..same.len() {
                nearest.consider(i);
            }
        }
        let mut ranked: Vec<_> = nearest.heap.into_iter()
            .map(|(d, order, i)| (d, order, &same[i].entity))
            .collect();
        ranked.extend(other.iter()
            .filter(|row| row.id != me && row.in_snapshot(search, sections)
                && row.in_live_box(search, sections) && is_living_alive(row.entity.as_ref()))
            .map(|row| (pos.squared_distance_to_vec(&row.pos).to_bits(), row.order, &row.entity)));
        ranked.sort_unstable_by_key(|&(d, order, _)| (d, order));
        Some(ranked.into_iter().map(|(_, _, entity)| Arc::clone(entity)).collect())
    })
}

pub(super) fn items(
    tick: &BrainTick<'_>,
    search: &BoundingBox,
    pos: Vector3<f64>,
) -> Option<Vec<Arc<dyn EntityBase>>> {
    with_batch(tick, Query::Items, search, pos, |batch, sections, rank| {
        let Batch::Items { rows, .. } = batch else { return None; };
        if let Some(ranked) = rank.and_then(|r| r.items(rows, search, sections)) {
            return Some(ranked);
        }
        // Items are usually few; reuse broad membership, rank by live position.
        let mut ranked: Vec<_> = rows.iter().filter(|row| row.in_live_box(search, sections))
            .map(|row| (pos.squared_distance_to_vec(&row.entity.get_entity().pos.load()), row))
            .collect();
        ranked.sort_unstable_by(|(a, ar), (b, br)| a.total_cmp(b).then(ar.order.cmp(&br.order)));
        Some(ranked.into_iter().map(|(_, row)| Arc::clone(&row.entity)).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::ai::test_support::world;
    use crate::entity::passive::cow::CowEntity;

    #[test]
    fn negative_cells_enclose_different_viewers() {
        let p = Vector3::new(-0.01, 64.0, -8.0);
        let exact = BoundingBox { min: p, max: p }.expand_all(49.0);
        let (key, cover) = Key::enclosing(Query::Living, p, &exact).unwrap();
        assert_eq!(key.cell, [-1, 8, -1]);
        assert!(cover.min.x <= exact.min.x && cover.max.y >= exact.max.y);
        assert!(Key::enclosing(Query::Living, p, &exact.expand_all(8.0)).is_none());
    }

    #[tokio::test]
    async fn tree_matches_brute_force_including_ties() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let world = world(&dir);
        let k = 32;
        for coincident in [false, true] {
            let mut rows: Vec<_> = (0..129)
                .map(|i| {
                    let x = if coincident { 0.0 } else { f64::from((i * 11) % 13 - 6) };
                    let entity: Arc<dyn EntityBase> =
                        CowEntity::new(Entity::new(world.clone(), Vector3::new(x, 64.0, 0.0), &EntityType::COW));
                    Row::new(entity, usize::try_from(i).unwrap()).unwrap()
                })
                .collect();
            let pos = Vector3::new(0.0, 64.0, 0.0);
            let me = rows[15].id;
            let search = BoundingBox { min: pos, max: pos }.expand_all(4.0);
            let sections = SectionRange::of(&search).unwrap();
            let mut expected: Vec<_> = rows.iter()
                .filter(|r| r.id != me && r.in_snapshot(&search, sections))
                .map(|r| (pos.squared_distance_to_vec(&r.pos).to_bits(), r.order))
                .collect();
            expected.sort_unstable();
            expected.truncate(k);
            let mut nodes = Vec::new();
            let root = Node::build(&mut rows, 0, &mut nodes);
            let mut query = Nearest {
                rows: &rows, nodes: &nodes, filter: Some((&search, sections)), pos, me, k,
                heap: BinaryHeap::with_capacity(k),
            };
            query.visit(root);
            let actual: Vec<_> = query.heap.into_sorted_vec()
                .into_iter().map(|(d, order, _)| (d, order)).collect();
            assert_eq!(actual, expected);
        }
        world.level.shutdown().await;
        Ok(())
    }
}
