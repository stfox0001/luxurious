//! Speculative geometry, not a second AI scheduler. Only the regular SensorEntry::tick
//! decrements a countdown, tests a target against the world or touches brain memory.
//! A cell's first query still fixes its snapshot at the original turn. Later turns can
//! share a parallel ranking of that *same* snapshot; a rejected prediction costs a retry.

use std::sync::atomic::Ordering::Relaxed;

use pumpkin_world::clip::VisualPath;
use rayon::prelude::*;

use super::super::nearest_living_entities::KNOWN_OF_KIND;
use super::super::villager_hostiles::is_matching_entity;
use super::super::SensorType;
use super::*;
use crate::entity::ai::brain::{Brain, memory::types};
use crate::entity::passive::villager::VillagerEntity;
use crate::server::regions::access::parallel_allowed_here;

const MAX_SCANS: usize = 1_024;
const MAX_TARGETS: usize = 2_048;
pub(super) const MAX_EXTRAS: usize = 128;

#[derive(Default)]
struct Due {
    living: bool,
    items: bool,
    babies: bool,
    hostiles: bool,
}

impl Due {
    fn read(brain: &Brain) -> Self {
        let mut due = Self::default();
        for entry in &brain.sensors {
            // SensorEntry::tick subtracts one *before* testing.
            if entry.time_to_tick <= 1 {
                match entry.sensor_type() {
                    SensorType::NearestLivingEntities => due.living = true,
                    SensorType::NearestItems => due.items = true,
                    SensorType::VillagerBabies => due.babies = true,
                    SensorType::VillagerHostiles => due.hostiles = true,
                    _ => {}
                }
            }
        }
        due
    }
}

#[derive(Clone, Copy)]
struct Viewer {
    turn: usize,
    id: i32,
    pos: Vector3<f64>,
    eye: Vector3<f64>,
}

struct Target {
    id: i32,
    kind: &'static EntityType,
    pos: Vector3<f64>,
    eye: Vector3<f64>,
    age: i32,
}

impl Target {
    fn path(&self, viewer: Viewer) -> Option<(i32, VisualPath)> {
        let candidate = if self.kind == &EntityType::VILLAGER {
            self.age < 0
        } else {
            is_matching_entity(self.kind, viewer.pos.squared_distance_to_vec(&self.pos))
        };
        if !candidate {
            return None;
        }
        VisualPath::prepare(viewer.eye, self.eye).map(|path| (self.id, path))
    }
}

#[derive(Default)]
pub(super) struct Plan {
    waiting: FxHashMap<Key, Vec<Viewer>>,
    sight: Vec<(Viewer, Vec<Target>)>,
    targets: usize,
    scans: usize,
    last_build: usize,
}

impl Plan {
    pub(super) fn new(
        scope: &TickScope<'_>,
        tickable: &[(&Arc<dyn EntityBase>, Vector2<i32>)],
    ) -> Option<Box<Self>> {
        if !pumpkin_util::lith::PARALLEL_SENSORS.on()
            || tickable.len() < 128
            || rayon::current_num_threads() < 2
        {
            return None;
        }
        let mut plan = Box::<Self>::default();
        // Only the owner inspects brains. No with_brain(), lazy creation or pending clears.
        scope.element(|| {
            for (turn, (entity, _)) in tickable.iter().enumerate() {
                if plan.scans >= MAX_SCANS {
                    break;
                }
                let body = entity.get_entity();
                if body.entity_type != &EntityType::VILLAGER
                    || body.is_removed()
                    || body.region_busy.load(Acquire) != 0
                    || !scope.owns_chunk(body.chunk_pos.load())
                {
                    continue;
                }
                let Some(villager) = entity.cast_any().downcast_ref::<VillagerEntity>() else {
                    continue;
                };
                if !villager.mob_entity.is_no_ai() {
                    villager.mob_entity.peek_sensor_brain(|brain| plan.add(brain, body, turn));
                }
            }
        });
        (!plan.waiting.is_empty() || !plan.sight.is_empty()).then_some(plan)
    }

    fn add(&mut self, brain: &Brain, body: &Entity, turn: usize) {
        let due = Due::read(brain);
        if !(due.living || due.items || due.hostiles || due.babies) {
            return;
        }
        let viewer = Viewer {
            turn, id: body.entity_id, pos: body.pos.load(), eye: body.get_eye_pos(),
        };
        for (wanted, query) in [
            (due.living && villagers_enabled(), Query::Living),
            (due.items, Query::Items),
        ] {
            if wanted && self.scans < MAX_SCANS
                && let Some((key, _)) = Key::enclosing(query, viewer.pos, &body.bounding_box.load())
            {
                self.waiting.entry(key).or_default().push(viewer);
                self.scans += 1;
            }
        }
        // A due nearest-living scan replaces this memory before the other two sensors.
        if due.living || !(due.babies || due.hostiles) || self.targets >= MAX_TARGETS {
            return;
        }
        let Some(visible) = brain.state.get(types::NEAREST_VISIBLE_LIVING_ENTITIES) else {
            return;
        };
        let mut candidates = Vec::new();
        for entity in visible.nearby().iter().take(MAX_EXTRAS) {
            if self.targets == MAX_TARGETS {
                break;
            }
            let other = entity.get_entity();
            let villager = other.entity_type == &EntityType::VILLAGER;
            if (villager && !due.babies) || (!villager && !due.hostiles) {
                continue;
            }
            let age = other.age.load(Relaxed);
            if villager && age >= 0 {
                continue;
            }
            candidates.push(Target {
                id: other.entity_id, kind: other.entity_type, pos: other.pos.load(),
                eye: other.get_eye_pos(), age,
            });
            self.targets += 1;
        }
        if !candidates.is_empty() {
            self.sight.push((viewer, candidates));
        }
    }

    pub(super) fn advance(&mut self, scope: &TickScope<'_>, next: usize) {
        if self.sight.is_empty() && (self.waiting.is_empty()
            || CACHE.with_borrow(|c| c.as_ref().is_none_or(|c| c.built == self.last_build)))
        {
            return;
        }
        // Detach the TLS slot. A worker stealing an unrelated job must not see our cache;
        // no RefCell borrow, brain guard, leaf lock or region gate spans the Rayon join.
        let Some(mut cache) = CACHE.take() else { return; };
        self.last_build = cache.built;
        let mut jobs: Vec<_> = self.sight.drain(..)
            .map(|(v, targets)| Job::Sight(v, targets))
            .collect();
        let batches = &cache.batches;
        self.waiting.retain(|&key, viewers| {
            let Some(batch) = batches.get(&key) else {
                return viewers.last().is_some_and(|v| v.turn >= next);
            };
            let Some(batch) = batch.as_ref() else {
                return false;
            };
            let worthwhile = match batch {
                Batch::Living { nodes, other, .. } => !nodes.is_empty() && other.len() <= MAX_EXTRAS,
                Batch::Items { rows, .. } => (1..=MAX_EXTRAS).contains(&rows.len()),
            };
            if worthwhile {
                jobs.extend(viewers.iter().filter(|v| v.turn >= next)
                    .map(|&v| Job::Rank(v, key, batch)));
            }
            false
        });
        if jobs.len() >= 4 {
            pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
            pumpkin_world::tick::order::set_entity_order(None);
            let answers = scope.parallel(|| {
                if !parallel_allowed_here() {
                    return Vec::new();
                }
                jobs.into_par_iter().with_min_len(2).map(Job::run).collect::<Vec<_>>()
            });
            for answer in answers {
                cache.ready.install(answer);
            }
        }
        CACHE.replace(Some(cache));
    }
}

enum Job<'a> {
    Rank(Viewer, Key, &'a Batch),
    Sight(Viewer, Vec<Target>),
}

struct Answer {
    id: i32,
    rank: Option<(Key, Rank)>,
    paths: Vec<(i32, VisualPath)>,
}

impl Job<'_> {
    // Pure: use copied fields only. In particular never dereference Row::entity, look up
    // a block or ask whether the viewer wants to pick up an item on a worker.
    fn run(self) -> Answer {
        match self {
            Self::Sight(viewer, targets) => Answer {
                id: viewer.id,
                rank: None,
                paths: targets.iter().filter_map(|t| t.path(viewer)).collect(),
            },
            Self::Rank(viewer, key, batch) => {
                let mut paths = Vec::new();
                let mut hits = match batch {
                    Batch::Living { same, other, nodes } => {
                        let mut query = Nearest {
                            rows: same, nodes, filter: None, pos: viewer.pos, me: viewer.id,
                            k: KNOWN_OF_KIND, heap: BinaryHeap::with_capacity(KNOWN_OF_KIND),
                        };
                        // Called only for a batch with a built tree.
                        query.visit(nodes.len() - 1);
                        let mut hits = query.heap.into_vec();
                        hits.extend(order(viewer, other, same.len(), true));
                        hits
                    }
                    Batch::Items { rows, .. } => order(viewer, rows, 0, false).collect(),
                };
                hits.sort_unstable();
                let indices: Vec<_> = hits.into_iter().map(|(_, _, index)| index).collect();
                if let Batch::Items { rows, eyes } = batch {
                    for &i in indices.iter().take(2) {
                        if let Some(&eye) = eyes.get(i)
                            && let Some(ray) = VisualPath::prepare(viewer.eye, eye)
                        {
                            paths.push((rows[i].id, ray));
                        }
                    }
                }
                Answer {
                    id: viewer.id, paths,
                    rank: Some((key, Rank { pos: viewer.pos, indices })),
                }
            }
        }
    }
}

fn order(viewer: Viewer, rows: &[Row], offset: usize, exclude_self: bool) -> impl Iterator<Item = Hit> {
    rows.iter().enumerate()
        .filter(move |(_, row)| !exclude_self || row.id != viewer.id)
        .map(move |(i, row)| {
            (viewer.pos.squared_distance_to_vec(&row.pos).to_bits(), row.order, offset + i)
        })
}

#[derive(Default)]
pub(super) struct Prepared {
    ranks: FxHashMap<(i32, Key), Rank>,
    paths: FxHashMap<(i32, i32), VisualPath>,
}

impl Prepared {
    fn install(&mut self, answer: Answer) {
        if let Some((key, rank)) = answer.rank {
            self.ranks.insert((answer.id, key), rank);
        }
        for (target, path) in answer.paths {
            self.paths.insert((answer.id, target), path);
        }
    }

    pub(super) fn clear_ranks(&mut self) {
        self.ranks.clear();
        // Paths contain no block states and are checked against both live endpoints.
    }

    pub(super) fn rank(&self, id: i32, key: Key, pos: Vector3<f64>) -> Option<&Rank> {
        if self.ranks.is_empty() || !pumpkin_util::lith::PARALLEL_SENSORS.on() {
            return None;
        }
        self.ranks.get(&(id, key)).filter(|r| r.pos == pos)
    }
}

pub(super) struct Rank {
    pos: Vector3<f64>,
    indices: Vec<usize>,
}

impl Rank {
    pub(super) fn living(
        &self,
        same: &[Row],
        other: &[Row],
        area: &BoundingBox,
        sections: SectionRange,
    ) -> Option<Vec<Arc<dyn EntityBase>>> {
        let mut out = Vec::with_capacity(self.indices.len());
        for &index in &self.indices {
            let villager = index < same.len();
            let row = if villager { &same[index] } else { &other[index - same.len()] };
            if row.in_snapshot(area, sections) && row.in_live_box(area, sections)
                && is_living_alive(row.entity.as_ref())
            {
                out.push(Arc::clone(&row.entity));
            } else if villager {
                // Unfiltered top k is the exact filtered top k iff every winner survives.
                // Otherwise the ordinary tree must look for replacements. All other
                // species were included without a cap and can simply be filtered here.
                return None;
            }
        }
        Some(out)
    }

    pub(super) fn items(
        &self,
        rows: &[Row],
        area: &BoundingBox,
        sections: SectionRange,
    ) -> Option<Vec<Arc<dyn EntityBase>>> {
        let mut out = Vec::with_capacity(self.indices.len());
        for &index in &self.indices {
            let row = &rows[index];
            if row.in_live_box(area, sections) {
                if row.entity.get_entity().pos.load() != row.pos {
                    return None;
                }
                out.push(Arc::clone(&row.entity));
            }
        }
        Some(out)
    }
}

/// Called only after the ordinary sensing cache missed. A moved eye invalidates the
/// geometry; age, targeting, visibility and the actual clip are always decided live.
pub(crate) fn prepared_sight(mob: &Entity, target: &Entity) -> Option<bool> {
    if !pumpkin_util::lith::PARALLEL_SENSORS.on() || mob.entity_type != &EntityType::VILLAGER {
        return None;
    }
    let path = CACHE.with(|slot| {
        slot.try_borrow_mut().ok()?.as_mut()?.ready.paths.remove(&(mob.entity_id, target.entity_id))
    })?;
    let from = mob.get_eye_pos();
    let to = target.get_eye_pos();
    path.is_clear(mob.world.load_full().as_ref(), from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::ai::test_support::world;
    use crate::entity::passive::cow::CowEntity;
    use pumpkin_data::{Block, BlockState, BlockStateId};
    use pumpkin_data::{item::Item, item_stack::ItemStack};
    use pumpkin_world::clip::{ClipBlock, ClipContext, ClipFluid, clip};
    use pumpkin_world::world::BlockAccessor;

    #[test]
    fn due_preview_uses_the_original_predecrement_without_advancing_it() {
        let mut brain = Brain::default();
        for (ty, countdown) in [
            (SensorType::NearestLivingEntities, 1),
            (SensorType::NearestItems, 2),
            (SensorType::VillagerBabies, 0),
            (SensorType::VillagerHostiles, 20),
        ] {
            let mut entry = ty.create(&mut rand::rng());
            entry.time_to_tick = countdown;
            brain.sensors.push(entry);
        }
        let due = Due::read(&brain);
        assert!(due.living && due.babies && !due.items && !due.hostiles);
        assert_eq!(brain.sensors.iter().map(|e| e.time_to_tick).collect::<Vec<_>>(), [1, 2, 0, 20]);
    }

    #[test]
    fn sight_filters_and_live_occlusion_are_independent() {
        struct Blocks(bool);
        impl BlockAccessor for Blocks {
            fn get_block(&self, p: &BlockPos) -> &'static Block {
                if self.0 && p.0.x == 2 { &Block::STONE } else { &Block::AIR }
            }
            fn get_block_state(&self, p: &BlockPos) -> &'static BlockState {
                self.get_block(p).default_state
            }
            fn get_block_state_id(&self, p: &BlockPos) -> BlockStateId {
                self.get_block_state(p).id
            }
            fn get_block_and_state(&self, p: &BlockPos) -> (&'static Block, &'static BlockState) {
                (self.get_block(p), self.get_block_state(p))
            }
        }

        let from = Vector3::new(0.5, 64.5, -0.5);
        let to = Vector3::new(8.5, 64.5, -0.5);
        let viewer = Viewer { turn: 0, id: 1, pos: from, eye: from };
        let mut target = Target { id: 2, kind: &EntityType::VILLAGER, pos: to, eye: to, age: 0 };
        assert!(target.path(viewer).is_none());
        target.age = -1;
        assert!(target.path(viewer).is_some());
        target.kind = &EntityType::ZOMBIE;
        let (_, ray) = target.path(viewer).unwrap();
        target.pos.x += 0.0001;
        assert!(target.path(viewer).is_none());
        let ctx = ClipContext::new(from, to, ClipBlock::Visual, ClipFluid::None);
        for blocked in [false, true] {
            let actual = ray.is_clear(&Blocks(blocked), from, to);
            assert_eq!(actual, Some(!blocked));
            assert_eq!(actual, Some(clip(&Blocks(blocked), &ctx).is_miss));
        }
        assert!(ray.is_clear(&Blocks(false), from, target.pos).is_none());
        assert!(VisualPath::prepare(from, Vector3::new(f64::NAN, 0.0, 0.0)).is_none());
        assert!(VisualPath::prepare(from, Vector3::new(1000.0, 64.5, -0.5)).is_none());
    }

    #[tokio::test]
    async fn parallel_top_k_and_live_rejection() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let world = world(&dir);
        let pos = Vector3::new(0.0, 64.0, 0.0);
        let area = BoundingBox { min: pos, max: pos }.expand_all(16.0);
        let sections = SectionRange::of(&area).unwrap();
        let mut same: Vec<_> = (0..96).map(|i| {
            let p = Vector3::new(f64::from(i % 7 - 3), 64.0, 0.0);
            let e = CowEntity::new(Entity::new(world.clone(), p, &EntityType::COW));
            Row::new(e, usize::try_from(i + 1).unwrap()).unwrap()
        }).collect();
        let extra = CowEntity::new(Entity::new(world.clone(), pos, &EntityType::COW));
        let other = vec![Row::new(extra, 0).unwrap()];
        let mut nodes = Vec::new();
        Node::build(&mut same, 0, &mut nodes);
        let key = Key { cell: [0, 8, 0], query: Query::Living };
        let batch = Batch::Living { same, other, nodes };
        let Batch::Living { same, other, .. } = &batch else { unreachable!() };
        let answers: Vec<_> = same[..16].par_iter().map(|row| {
            let actor = Viewer { turn: 0, id: row.id, pos, eye: pos };
            Job::Rank(actor, key, &batch).run()
        }).collect();
        for answer in &answers {
            let mut expected: Vec<_> = same.iter().filter(|r| r.id != answer.id)
                .map(|r| (pos.squared_distance_to_vec(&r.pos).to_bits(), r.order, r.id))
                .collect();
            expected.sort_unstable();
            expected.truncate(KNOWN_OF_KIND);
            expected.insert(0, (0, 0, other[0].id));
            let rank = &answer.rank.as_ref().unwrap().1;
            let found = rank.living(same, other, &area, sections).unwrap();
            assert_eq!(
                found.iter().map(|e| e.get_entity().entity_id).collect::<Vec<_>>(),
                expected.iter().map(|hit| hit.2).collect::<Vec<_>>()
            );
        }
        let mut prepared = Prepared::default();
        let id = answers[0].id;
        for answer in answers { prepared.install(answer); }
        let rank = &prepared.ranks[&(id, key)];
        let victim = same[rank.indices[1]].entity.get_living_entity().unwrap();
        victim.health.store(0.0);
        assert!(rank.living(same, other, &area, sections).is_none());
        prepared.clear_ranks();
        assert!(prepared.ranks.is_empty());
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn moved_item_rejects_cached_order() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let world = world(&dir);
        let pos = Vector3::new(0.0, 64.0, 0.0);
        let actor = Viewer { turn: 1, id: -1, pos, eye: pos };
        let key = Key { cell: [0, 8, 0], query: Query::Items };
        let rows: Vec<_> = [4.0, 2.0, -2.0].into_iter().enumerate().map(|(i, x)| {
            let body = Entity::new(world.clone(), Vector3::new(x, 64.0, 0.0), &EntityType::ITEM);
            Row::new(Arc::new(ItemEntity::new(body, ItemStack::new(1, &Item::WHEAT))), i).unwrap()
        }).collect();
        let eyes = rows.iter().map(|r| r.entity.get_entity().get_eye_pos()).collect();
        let batch = Batch::Items { rows, eyes };
        let answer = Job::Rank(actor, key, &batch).run();
        let (_, rank) = answer.rank.unwrap();
        assert_eq!(rank.indices, [1, 2, 0]);
        assert_eq!(answer.paths.len(), 2);
        let Batch::Items { rows, .. } = &batch else { unreachable!() };
        let area = BoundingBox { min: pos, max: pos }.expand_all(16.0);
        let sections = SectionRange::of(&area).unwrap();
        assert_eq!(rank.items(rows, &area, sections).unwrap().len(), 3);
        rows[0].entity.get_entity().pos.store(pos);
        assert!(rank.items(rows, &area, sections).is_none());
        world.level.shutdown().await;
        Ok(())
    }
}
