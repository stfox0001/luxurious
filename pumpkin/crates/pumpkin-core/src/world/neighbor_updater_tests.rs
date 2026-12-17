//! Tests of the vanilla `CollectingNeighborUpdater` port (`neighbor_updater.rs`).

use std::cell::RefCell;

use pumpkin_data::{BlockDirection, BlockId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::{
    ChainGuard, Chains, DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES, Driver, QueuedUpdate, UpdateKind,
    UpdateStack, neighbors_of, submit_with,
};

/// What the chains of this thread did while [`record`] runs.
#[derive(Default)]
pub(super) struct Recording {
    pub(super) accepted: u64,
    pub(super) skipped: u64,
    /// (accepted, skipped) entries of each chain, in start order.
    pub(super) chains: Vec<(u64, u64)>,
    /// The position of each "First skipped position" log.
    pub(super) logged: Vec<BlockPos>,
    /// (world, kind, position) of every update that ran: `M` a neighbour of a six-neighbour
    /// update, `S` a single neighbour update, `F` a single neighbour update with a captured
    /// state, `H` a shape update.
    pub(super) applied: Vec<(u64, char, BlockPos)>,
    /// The chain (index into `chains`) of each `applied` update.
    pub(super) applied_chain: Vec<usize>,
    /// Updates that ran with another region borrowed.
    pub(super) borrowed: u64,
}

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

fn with_recording(f: impl FnOnce(&mut Recording)) {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(recording) = recording.as_mut() {
            f(recording);
        }
    });
}

pub(super) fn note_entry(accepted: bool, logged: Option<&BlockPos>) {
    with_recording(|recording| {
        let chain = recording.chains.last_mut();
        if accepted {
            recording.accepted += 1;
            if let Some(chain) = chain {
                chain.0 += 1;
            }
        } else {
            recording.skipped += 1;
            if let Some(chain) = chain {
                chain.1 += 1;
            }
        }
        recording.logged.extend(logged.copied());
    });
}

pub(super) fn note_chain_start() {
    with_recording(|recording| recording.chains.push((0, 0)));
}

pub(super) fn note_borrowed_update() {
    with_recording(|recording| recording.borrowed += 1);
}

const fn tag(kind: &UpdateKind) -> char {
    match kind {
        UpdateKind::Neighbor {
            include_fluid: true,
            ..
        } => 'M',
        UpdateKind::Neighbor { .. } => 'S',
        UpdateKind::Full { .. } => 'F',
        UpdateKind::Shape { .. } => 'H',
    }
}

pub(super) fn note_applied(world: u64, kind: &UpdateKind) {
    with_recording(|recording| {
        recording.applied.push((world, tag(kind), *kind.position()));
        let chain = recording.chains.len().saturating_sub(1);
        recording.applied_chain.push(chain);
    });
}

/// Runs `f` with this thread's chains recorded.
pub(super) fn record(f: impl FnOnce()) -> Recording {
    RECORDING.with_borrow_mut(|recording| *recording = Some(Recording::default()));
    f();
    RECORDING
        .with_borrow_mut(Option::take)
        .expect("the recording")
}

const OVERWORLD: &str = "overworld";
const NETHER: &str = "nether";

fn neighbor_at(x: i32) -> UpdateKind {
    UpdateKind::Neighbor {
        position: BlockPos(Vector3::new(x, 0, 0)),
        source_position: BlockPos(Vector3::new(x, 0, 0)),
        source_block: BlockId::AIR,
        include_fluid: false,
    }
}

const fn at(x: i32) -> BlockPos {
    BlockPos(Vector3::new(x, 0, 0))
}

fn remaining_positions(stack: &UpdateStack<&'static str>) -> Vec<i32> {
    stack
        .remaining
        .iter()
        .map(|update| update.kind.position().0.x)
        .collect()
}

#[test]
fn staged_updates_are_popped_in_submission_order() {
    let mut stack = UpdateStack::new(0, DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES);
    stack.add(
        &OVERWORLD,
        &at(1),
        [neighbor_at(1), neighbor_at(2), neighbor_at(3)].into_iter(),
    );
    stack.promote_staged();

    assert_eq!(remaining_positions(&stack), vec![3, 2, 1]);
    assert_eq!(
        stack
            .remaining
            .pop()
            .map(|update| update.kind.position().0.x),
        Some(1)
    );
}

#[test]
fn updates_staged_while_running_are_handled_before_the_rest() {
    let mut stack = UpdateStack::new(0, DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES);
    stack.add(
        &OVERWORLD,
        &at(1),
        [neighbor_at(1), neighbor_at(2)].into_iter(),
    );
    stack.promote_staged();
    stack.remaining.pop();

    stack.add(&OVERWORLD, &at(10), std::iter::once(neighbor_at(10)));
    stack.add(&OVERWORLD, &at(11), std::iter::once(neighbor_at(11)));
    stack.promote_staged();

    assert_eq!(remaining_positions(&stack), vec![2, 11, 10]);
}

/// Vanilla counts entries, not neighbours: a six-neighbour update is one entry, and the entry
/// at the limit is skipped whole (with every later one), skipped ones counting too.
#[test]
fn the_limit_counts_entries_and_skips_them_whole() {
    let source = BlockPos(Vector3::new(4, 0, 0));
    let mut stack = UpdateStack::new(0, 2);
    let recording = record(|| {
        stack.add(&OVERWORLD, &at(1), std::iter::once(neighbor_at(1)));
        stack.add(
            &OVERWORLD,
            &source,
            neighbors_of(source, BlockId::AIR, None),
        );
        stack.add(
            &OVERWORLD,
            &source,
            neighbors_of(source, BlockId::AIR, Some(BlockDirection::Up)),
        );
        stack.add(&OVERWORLD, &at(9), std::iter::once(neighbor_at(9)));
    });
    stack.promote_staged();

    assert_eq!(
        stack.remaining.len(),
        7,
        "one single and all six neighbours"
    );
    assert_eq!(stack.count, 4, "skipped entries count");
    assert_eq!((recording.accepted, recording.skipped), (2, 2));
    assert_eq!(
        recording.logged,
        vec![source],
        "logged once, at the first skipped"
    );
}

#[test]
fn a_negative_limit_never_skips() {
    let mut stack = UpdateStack::new(0, -1);
    for x in 0..10_000 {
        stack.add(&OVERWORLD, &at(x), std::iter::once(neighbor_at(x)));
    }
    stack.promote_staged();
    assert_eq!(stack.remaining.len(), 10_000);
}

#[test]
#[expect(clippy::panic, reason = "Checks that unwinding resets the cascade")]
fn panic_does_not_leave_a_cascade_running() {
    let result = std::panic::catch_unwind(|| {
        super::CHAINS.with(|chains| chains.borrow_mut().push(UpdateStack::new(7, 1)));
        super::OWNED_CHUNK.set(Some((7, pumpkin_util::math::vector2::Vector2::new(1, 2))));
        let _guard = ChainGuard {
            chains: &super::CHAINS,
            index: 0,
            chain_edge: super::forget_owned_chunk,
        };
        panic!("block callback panicked");
    });
    assert!(result.is_err());
    assert!(super::CHAINS.with(|chains| chains.borrow().is_empty()));
    assert_eq!(
        super::OWNED_CHUNK.get(),
        None,
        "an unwound chain forgets its owned chunk"
    );
}

/// The synthetic block model that `neighbor_updater_vanilla.txt` was recorded with, run by the
/// vanilla 26.3 `CollectingNeighborUpdater` (the class from the server jar, whose private
/// `addAndRun` was fed proxies of its `NeighborUpdates` entries: `NuHarness.java`, see
/// `impl_vgapa.md`). Here the same model runs on [`submit_with`], so both updaters see the same
/// entries and only the updater differs.
mod model {
    use std::cell::RefCell;
    use std::fmt::Write as _;

    use pumpkin_data::{BlockDirection, BlockId, BlockStateId};
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_world::world::BlockFlags;
    use rustc_hash::FxHashSet;

    use super::super::DEFAULT_UPDATE_LIMIT;
    use super::{Chains, Driver, QueuedUpdate, UpdateKind, neighbors_of, submit_with, tag};

    #[derive(Clone, Copy)]
    struct ModelWorld;

    #[derive(Default)]
    struct State {
        limit: i32,
        /// Negative: the model never settles.
        bound: i32,
        visited: FxHashSet<(i32, i32, i32)>,
        applied: Vec<String>,
        logged: Vec<String>,
        /// The skip index (6: none) of every six-neighbour update the model submitted.
        skips: [u64; 7],
        /// The update (1-based, over all chains) that throws once it ran: an update suppressor.
        throw_at: Option<usize>,
        updates: usize,
    }

    thread_local! {
        static CHAINS: Chains<ModelWorld> = const { RefCell::new(Vec::new()) };
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    const fn no_safe_point() {}

    const DRIVER: Driver<ModelWorld> = Driver {
        chains: &CHAINS,
        execute,
        safe_point: no_safe_point,
        chain_edge: no_safe_point,
    };

    fn submit(at: BlockPos, kinds: impl Iterator<Item = UpdateKind>) {
        let limit = STATE.with_borrow(|state| state.limit);
        submit_with(&DRIVER, &ModelWorld, 0, || limit, &at, kinds);
    }

    fn multi(x: i32, y: i32, z: i32, skip: Option<BlockDirection>) {
        let index = skip.map_or(6, |skip| {
            BlockDirection::update_order()
                .iter()
                .position(|direction| *direction == skip)
                .expect("an update direction")
        });
        STATE.with_borrow_mut(|state| state.skips[index] += 1);
        let source = BlockPos::new(x, y, z);
        submit(source, neighbors_of(source, BlockId::AIR, skip));
    }

    fn single(kind: char, x: i32, y: i32, z: i32) {
        let position = BlockPos::new(x, y, z);
        let update = if kind == 'S' {
            UpdateKind::Neighbor {
                position,
                source_position: position,
                source_block: BlockId::AIR,
                include_fluid: false,
            }
        } else {
            UpdateKind::Shape {
                position,
                direction: BlockDirection::West,
                neighbor_position: position,
                neighbor_state_id: BlockStateId::AIR,
                flags: BlockFlags::NOTIFY_ALL,
                update_limit: DEFAULT_UPDATE_LIMIT,
            }
        };
        submit(position, std::iter::once(update));
    }

    /// `NuHarness.apply`.
    #[allow(clippy::needless_pass_by_value, reason = "the driver's signature")]
    fn execute(update: QueuedUpdate<ModelWorld>) {
        let kind = tag(&update.kind);
        let pos = update.kind.position().0;
        let (x, y, z) = (pos.x, pos.y, pos.z);
        let (propagates, suppress) = STATE.with_borrow_mut(|state| {
            state.applied.push(format!("{kind} {x} {y} {z}"));
            state.updates += 1;
            // A bounded model settles: each position propagates once, inside the bound only.
            (
                state.bound < 0
                    || (x.abs() + y.abs() + z.abs() <= state.bound
                        && state.visited.insert((x, y, z))),
                state.throw_at == Some(state.updates),
            )
        });
        if propagates {
            propagate(kind, x, y, z);
        }
        assert!(!suppress, "model update suppressor");
    }

    fn propagate(kind: char, x: i32, y: i32, z: i32) {
        let salt = match kind {
            'M' => 0,
            'S' => 1,
            _ => 2,
        };
        match (x * 31 + y * 17 + z * 7 + salt).rem_euclid(5) {
            0 => {
                let skip = usize::try_from(y.rem_euclid(7))
                    .ok()
                    .and_then(|index| BlockDirection::update_order().get(index).copied());
                multi(x, y, z, skip);
            }
            1 => {
                single('S', x + 1, y, z);
                single('S', x, y + 1, z);
            }
            2 => single('H', x, y, z + 1),
            4 => {
                multi(x + 2, y, z, None);
                single('S', x - 1, y, z);
            }
            _ => {}
        }
    }

    struct Case {
        header: String,
        limit: i32,
        bound: i32,
        throw_at: Option<usize>,
        starts: Vec<(char, i32, i32, i32)>,
        logged: Vec<String>,
        count: usize,
        fnv: u64,
        list: Vec<String>,
    }

    fn cases(text: &str) -> Vec<Case> {
        let mut cases = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("CASE ") {
                let mut fields = rest.split(' ');
                let mut next = || fields.next().expect("CASE field");
                let limit = next().parse().expect("limit");
                let bound = next().parse().expect("bound");
                let starts = next()
                    .split(';')
                    .map(|start| {
                        let parts: Vec<_> = start.split(',').collect();
                        let n = |i: usize| parts[i].parse::<i32>().expect("coordinate");
                        (parts[0].chars().next().expect("kind"), n(1), n(2), n(3))
                    })
                    .collect();
                let throw_at = fields.next().map(|k| k.parse().expect("throw at"));
                cases.push(Case {
                    header: line.to_owned(),
                    limit,
                    bound,
                    throw_at,
                    starts,
                    logged: Vec::new(),
                    count: 0,
                    fnv: 0,
                    list: Vec::new(),
                });
            } else if let Some(case) = cases.last_mut() {
                if let Some(position) = line.strip_prefix("LOG ") {
                    case.logged.push(position.to_owned());
                } else if let Some(count) = line.strip_prefix("COUNT ") {
                    case.count = count.parse().expect("count");
                } else if let Some(fnv) = line.strip_prefix("FNV ") {
                    case.fnv = u64::from_str_radix(fnv, 16).expect("fnv");
                } else if let Some(applied) = line.strip_prefix("A ") {
                    case.list.push(applied.to_owned());
                }
            }
        }
        cases
    }

    fn fnv(lines: &[String]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for line in lines {
            for byte in line.bytes().chain(std::iter::once(b'\n')) {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        hash
    }

    fn run(case: &Case) -> State {
        STATE.with_borrow_mut(|state| {
            *state = State {
                limit: case.limit,
                bound: case.bound,
                throw_at: case.throw_at,
                ..State::default()
            };
        });
        let recording = super::record(|| {
            for &(kind, x, y, z) in &case.starts {
                // Each chain start catches a suppressor, as vanilla's packet handler does.
                let start = std::panic::catch_unwind(|| {
                    if kind == 'M' {
                        multi(x, y, z, None);
                    } else {
                        single(kind, x, y, z);
                    }
                });
                if start.is_err() {
                    assert!(
                        CHAINS.with_borrow(Vec::is_empty),
                        "a suppressed chain is gone"
                    );
                    STATE.with_borrow_mut(|state| state.applied.push("THROWN".to_owned()));
                }
                STATE.with_borrow_mut(|state| state.applied.push("END".to_owned()));
            }
        });
        let mut state = STATE.take();
        state.logged = recording
            .logged
            .iter()
            .map(|pos| {
                let mut line = String::new();
                let _ = write!(line, "{}, {}, {}", pos.0.x, pos.0.y, pos.0.z);
                line
            })
            .collect();
        state
    }

    /// Every recorded vanilla case: the same updates in the same order, the same skipped
    /// position logged per chain, limits 0, 1, 7, 50, 64, 100, 1000, the default 1,000,000 (a
    /// chain of 3.1 million updates) and no limit (-1); most cases run two chains, so the count
    /// resets.
    #[test]
    fn chains_match_the_vanilla_updater() {
        let cases = cases(include_str!("neighbor_updater_vanilla.txt"));
        assert_eq!(cases.len(), 9);
        for case in &cases {
            let state = run(case);
            assert_eq!(state.logged, case.logged, "{}", case.header);
            if !case.list.is_empty() {
                assert_eq!(state.applied, case.list, "{}", case.header);
            }
            assert_eq!(state.applied.len(), case.count, "{}", case.header);
            assert_eq!(fnv(&state.applied), case.fnv, "{}", case.header);
        }
        assert!(cases.iter().any(
            |case| case.limit == super::DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES
                && case.count > 1_000_000
        ));
        // The recorded chains hold six-neighbour updates skipping each direction of
        // `UPDATE_ORDER` (the first and the last included) and none, compared update by update
        // in the cases with a full list.
        let listed: Vec<_> = cases
            .iter()
            .filter(|case| !case.list.is_empty())
            .map(|case| run(case).skips)
            .collect();
        for index in 0..7 {
            assert!(
                listed.iter().any(|skips| skips[index] > 0),
                "no listed case skips direction {index}: {listed:?}"
            );
        }
    }

    /// Vanilla with an update suppressor (`neighbor_updater_vanilla_throw.txt`): the update
    /// that throws and everything before it ran, the rest of its chain (queued and staged) is
    /// dropped, and the next chain counts from 0 (it logs at its own limit-th entry). Throws
    /// before the limit, after the first skipped entry and in the second chain.
    #[test]
    fn suppressed_chains_match_the_vanilla_updater() {
        let cases = cases(include_str!("neighbor_updater_vanilla_throw.txt"));
        assert_eq!(cases.len(), 5);
        for case in &cases {
            assert!(case.throw_at.is_some(), "{}", case.header);
            let state = run(case);
            assert!(
                state.applied.iter().any(|line| line == "THROWN"),
                "{}",
                case.header
            );
            assert_eq!(state.logged, case.logged, "{}", case.header);
            assert_eq!(state.applied, case.list, "{}", case.header);
            assert_eq!(state.applied.len(), case.count, "{}", case.header);
            assert_eq!(fnv(&state.applied), case.fnv, "{}", case.header);
        }
    }
}

/// Vanilla has one updater per level: an update a chain causes in another world is not queued
/// behind this chain, it starts the other world's chain, which runs to its end at once.
#[test]
fn another_worlds_update_runs_its_own_chain_at_once() {
    thread_local! {
        static CHAINS: Chains<&'static str> = const { RefCell::new(Vec::new()) };
        static LOG: RefCell<Vec<(&'static str, i32)>> = const { RefCell::new(Vec::new()) };
    }
    const fn no_safe_point() {}
    #[allow(clippy::needless_pass_by_value, reason = "the driver's signature")]
    fn execute(update: QueuedUpdate<&'static str>) {
        let x = update.kind.position().0.x;
        LOG.with_borrow_mut(|log| log.push((update.world, x)));
        if update.world == OVERWORLD && x == 1 {
            // The overworld's next update waits; the nether's chain runs now, and its own
            // follow-up (x 21) runs inside it.
            submit(OVERWORLD, 3, 2);
            submit(NETHER, 20, 1);
        }
        if update.world == NETHER && x == 20 {
            submit(NETHER, 21, 1);
            submit(OVERWORLD, 4, 2);
        }
    }
    const DRIVER: Driver<&'static str> = Driver {
        chains: &CHAINS,
        execute,
        safe_point: no_safe_point,
        chain_edge: no_safe_point,
    };
    fn submit(world: &'static str, x: i32, key: u64) {
        submit_with(
            &DRIVER,
            &world,
            key,
            || 100,
            &at(x),
            std::iter::once(neighbor_at(x)),
        );
    }

    submit(OVERWORLD, 1, 2);
    assert_eq!(
        LOG.take(),
        vec![
            (OVERWORLD, 1),
            (NETHER, 20),
            (NETHER, 21),
            (OVERWORLD, 3),
            (OVERWORLD, 4)
        ]
    );
    assert!(CHAINS.with_borrow(Vec::is_empty));
}

/// An update suppressor in another world's chain, which runs inside this world's chain: the
/// panic ends both chains (each world's `finally`), and both worlds start fresh chains after.
#[test]
#[expect(clippy::panic, reason = "an update suppressor in the inner chain")]
fn a_panic_in_another_worlds_chain_ends_both_chains() {
    thread_local! {
        static CHAINS: Chains<&'static str> = const { RefCell::new(Vec::new()) };
        static LOG: RefCell<Vec<(&'static str, i32)>> = const { RefCell::new(Vec::new()) };
    }
    const fn no_safe_point() {}
    #[allow(clippy::needless_pass_by_value, reason = "the driver's signature")]
    fn execute(update: QueuedUpdate<&'static str>) {
        let x = update.kind.position().0.x;
        LOG.with_borrow_mut(|log| log.push((update.world, x)));
        if update.world == OVERWORLD && x == 1 {
            submit(OVERWORLD, 3, 2);
            submit(NETHER, 20, 1);
        }
        if update.world == NETHER && x == 20 {
            submit(NETHER, 21, 1);
            CHAINS.with_borrow(|chains| assert_eq!(chains.len(), 2, "both chains run"));
            panic!("update suppressor in the nether");
        }
    }
    const DRIVER: Driver<&'static str> = Driver {
        chains: &CHAINS,
        execute,
        safe_point: no_safe_point,
        chain_edge: no_safe_point,
    };
    fn submit(world: &'static str, x: i32, key: u64) {
        submit_with(
            &DRIVER,
            &world,
            key,
            || 100,
            &at(x),
            std::iter::once(neighbor_at(x)),
        );
    }

    let unwound = std::panic::catch_unwind(|| submit(OVERWORLD, 1, 2));
    assert!(unwound.is_err());
    assert!(CHAINS.with_borrow(Vec::is_empty), "no chain is left");
    assert_eq!(LOG.take(), vec![(OVERWORLD, 1), (NETHER, 20)]);
    // Fresh chains: the dropped updates (nether 21, overworld 3) never run.
    submit(NETHER, 30, 1);
    submit(OVERWORLD, 40, 2);
    assert_eq!(LOG.take(), vec![(NETHER, 30), (OVERWORLD, 40)]);
    assert!(CHAINS.with_borrow(Vec::is_empty));
}

/// Real blocks: two lines of redstone wire placed with a stale power of 15, one in chunk 0,0
/// and one in chunk 1000,0. Placing stone beside the first starts a chain; a `BlockPhysicsEvent`
/// handler (as a plugin might) places stone beside the second at the chain's first update.
mod world {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use futures::future::BoxFuture;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::{Block, BlockStateId};
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_world::world::BlockFlags;

    use super::super::{OWNED_CHUNK, update_neighbor};
    use super::{DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES, Recording, record};
    use crate::plugin::api::events::block::block_physics::BlockPhysicsEvent;
    use crate::plugin::{EventPriority, EventRwHandler};
    use crate::server::Server;
    use crate::server::regions::gate::{OwnershipChecks, element, with_ownership_checks};
    use crate::server::regions::region::with_region;
    use crate::server::regions::regionizer::RegionizerConfig;
    use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
    use crate::world::World;

    const MINE: Vector2<i32> = Vector2::new(0, 0);
    const THEIRS: Vector2<i32> = Vector2::new(1000, 0);
    const THEIRS_X: i32 = 16_000;

    fn state(spec: &str) -> BlockStateId {
        let (name, props) = spec.split_once('[').unwrap_or((spec, ""));
        let block = Block::from_registry_key(name).expect("block");
        let mut id = block.default_state.id;
        for pair in props
            .trim_end_matches(']')
            .split(',')
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once('=').expect("key=value");
            let property = block.parse_property(key, value).expect("property");
            id = block.with_property(id, property).expect("property");
        }
        id
    }

    fn strict(world: &Arc<World>, x: i32, y: i32, z: i32, spec: &str) {
        world.set_block_state(
            &BlockPos::new(x, y, z),
            state(spec),
            BlockFlags::NOTIFY_LISTENERS
                | BlockFlags::UPDATE_KNOWN_SHAPE
                | BlockFlags::SKIP_DROPS
                | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
                | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
    }

    fn build(world: &Arc<World>) {
        for base in [0, THEIRS_X] {
            for x in 1..=14 {
                strict(world, base + x, 63, 1, "stone");
                strict(
                    world,
                    base + x,
                    64,
                    1,
                    "redstone_wire[power=15,east=side,west=side]",
                );
            }
        }
    }

    fn trigger(world: &Arc<World>, x: i32) {
        world.set_block_state(
            &BlockPos::new(x, 64, 1),
            state("stone"),
            BlockFlags::NOTIFY_ALL,
        );
    }

    /// The handler: the first physics event places the second trigger.
    struct Bridge {
        world: Arc<World>,
        done: AtomicBool,
    }

    impl EventRwHandler<BlockPhysicsEvent> for Bridge {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            _event: &'a mut BlockPhysicsEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                if !self.done.swap(true, Ordering::SeqCst) {
                    trigger(&self.world, THEIRS_X);
                }
            })
        }
    }

    async fn server(
        folder: &tempfile::TempDir,
    ) -> Result<(Arc<Server>, Arc<World>), Box<dyn std::error::Error>> {
        let server = crate::entity::ai::test_support::server(folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for chunk in [MINE, THEIRS] {
            world.level.loaded_chunks.insert(
                chunk,
                pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
            );
        }
        server
            .plugin_manager
            .register_blocking::<BlockPhysicsEvent, _>(
                Arc::new(Bridge {
                    world: world.clone(),
                    done: AtomicBool::new(false),
                }),
                EventPriority::Normal,
                None,
            );
        Ok((server, world))
    }

    /// The (kind, position) list of what ran, and the wires afterwards.
    type Outcome = (Vec<(char, BlockPos)>, Vec<BlockStateId>);

    fn outcome(world: &Arc<World>, recording: &Recording) -> Outcome {
        let applied = recording
            .applied
            .iter()
            .map(|(id, kind, pos)| {
                assert_eq!(*id, world.instance_id);
                (*kind, *pos)
            })
            .collect();
        let wires = [0, THEIRS_X]
            .into_iter()
            .flat_map(|base| (1..=14).map(move |x| BlockPos::new(base + x, 64, 1)))
            .map(|pos| world.get_block_state_id(&pos))
            .collect();
        (applied, wires)
    }

    /// The one chain that reached the limit: exactly `limit` entries ran in it, and it ran
    /// updates in both chunks.
    fn assert_one_cut_chain(outcome: &Outcome, recording: &Recording, limit: u64) {
        let cut: Vec<_> = (0..recording.chains.len())
            .filter(|chain| recording.chains[*chain].1 > 0)
            .collect();
        assert_eq!(cut.len(), 1, "{:?}", recording.chains);
        assert_eq!(recording.chains[cut[0]].0, limit, "{:?}", recording.chains);
        let chunks: Vec<_> = outcome
            .0
            .iter()
            .zip(&recording.applied_chain)
            .filter(|(_, chain)| **chain == cut[0])
            .map(|((_, pos), _)| pos.chunk_position())
            .collect();
        assert!(chunks.contains(&MINE) && chunks.contains(&THEIRS));
        assert_eq!(recording.logged.len(), 1);
    }

    fn reaches_theirs(outcome: &Outcome) -> bool {
        outcome
            .0
            .iter()
            .any(|(_, pos)| pos.chunk_position() == THEIRS)
    }

    async fn global(limit: i32) -> Result<(Outcome, Recording), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let (_server, world) = server(&folder).await?;
        assert_eq!(
            world.max_chained_neighbor_updates(),
            DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES,
            "the server's max-chained-neighbor-updates"
        );
        world.set_max_chained_neighbor_updates(limit);
        build(&world);
        let recording = std::thread::spawn(move || {
            let recording = record(|| trigger(&world, 0));
            (outcome(&world, &recording), recording)
        })
        .join()
        .map_err(|_| "chain thread panicked")?;
        Ok(recording)
    }

    /// `max-chained-neighbor-updates` of the server's configuration reaches every world.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_world_takes_the_configured_limit() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server_with(&folder, |config| {
            config.allow_nether = true;
            config.allow_end = true;
            config.max_chained_neighbor_updates = 64;
        })
        .await?;
        let worlds = server.worlds.load();
        assert_eq!(worlds.len(), 3);
        for world in worlds.iter() {
            assert_eq!(
                world.max_chained_neighbor_updates(),
                64,
                "{}",
                world.dimension.minecraft_name
            );
        }
        Ok(())
    }

    /// The limit cuts the chain in global mode: exactly `limit` entries ran, the rest was
    /// skipped and logged once; without a limit nothing is skipped.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_world_chain_stops_at_its_limit() -> Result<(), Box<dyn std::error::Error>> {
        let (full, unlimited) = global(-1).await?;
        assert_eq!(unlimited.skipped, 0);
        assert!(unlimited.logged.is_empty());
        assert!(reaches_theirs(&full));
        assert!(
            unlimited.accepted > 64,
            "the full chain is longer than the limit: {}",
            unlimited.accepted
        );

        assert!(unlimited.chains.iter().any(|chain| chain.0 > 64));
        let (cut, limited) = global(64).await?;
        assert_one_cut_chain(&cut, &limited, 64);
        assert!(cut.0.len() < full.0.len());
        assert_eq!(
            limited.borrowed + unlimited.borrowed,
            0,
            "no regions, no borrows"
        );
        assert_ne!(cut.1, full.1, "skipped updates leave stale wires");
        Ok(())
    }

    /// Region scope, the two lines in two regions: the handler's write in the other region
    /// joins the running chain, and the chain counts both regions' updates against one limit,
    /// exactly as the same chain does in global mode. The other region's updates run with that
    /// region borrowed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_chain_across_regions_is_one_chain_with_one_counter()
    -> Result<(), Box<dyn std::error::Error>> {
        let (expected, expected_recording) = global(64).await?;
        assert!(reaches_theirs(&expected));

        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world) = server(&folder).await?;
        world.set_max_chained_neighbor_updates(64);
        build(&world);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 2);
        let mine = regions.region_of_chunk(MINE).ok_or("mine")?;
        assert!(regions.region_of_chunk(THEIRS).is_some());
        assert!(server.plugin_manager.install_core_roots(roots()));
        let admitted_before = roots().admitted.load(Ordering::Relaxed);
        let seen = Arc::new(Mutex::new(None));
        let region_seen = seen.clone();
        std::thread::spawn(move || {
            with_ownership_checks(OwnershipChecks::Panic, || {
                element(&mine.gate, || {
                    with_region(&mine, || {
                        let recording = record(|| trigger(&world, 0));
                        assert_eq!(OWNED_CHUNK.get(), None, "a chain forgets its owned chunk");
                        // A cache left from an earlier element or borrow (THEIRS as if owned)
                        // must not let a new chain skip the borrow.
                        OWNED_CHUNK.set(Some((world.instance_id, THEIRS)));
                        let stale = record(|| {
                            update_neighbor(
                                &world,
                                &BlockPos::new(THEIRS_X + 5, 63, 1),
                                &Block::STONE,
                            );
                        });
                        assert_eq!(stale.borrowed, 1, "a new chain borrows the other region");
                        *region_seen.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some((outcome(&world, &recording), recording));
                    });
                });
            });
        })
        .join()
        .map_err(|_| "region thread panicked")?;
        let (got, recording) = seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or("no outcome")?;
        assert_one_cut_chain(&got, &recording, 64);
        assert_eq!(
            recording.chains, expected_recording.chains,
            "one counter for both regions"
        );
        assert_eq!(recording.logged, expected_recording.logged);
        assert_eq!(
            got, expected,
            "the same updates in the same order as global mode"
        );
        assert!(
            recording.borrowed > 0
                && roots().admitted.load(Ordering::Relaxed) >= admitted_before + recording.borrowed,
            "the other region's updates ran as roots that borrowed it"
        );
        Ok(())
    }
}
