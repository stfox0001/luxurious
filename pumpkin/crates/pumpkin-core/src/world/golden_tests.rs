//! Golden tick hashes: small machines run for a fixed number of ticks on a test server, and a
//! hash of the world state after every tick is compared with a file under `golden/`.
//!
//! A change that alters game behaviour changes the hashes. Record new goldens only when the
//! change is meant to alter behaviour:
//! `PUMPKIN_GOLDEN_RECORD=1 cargo test -p pumpkin-core golden_`
//!
//! Each line of a golden file is the hash of one tick (32 bits, hex). The hash covers, inside the
//! scenario's box: block states, entity data (in list order and as a sorted set), block entity
//! data, the scheduled block and fluid ticks, the world's block event queue and the item totals.
//! Fields that are random in vanilla too (UUIDs, and for the TNT scenario the launch impulse)
//! are left out, as are entity ids, which come from a counter shared by all tests.

use std::{collections::BTreeMap, fmt::Write as _, sync::Arc};

use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockStateId, dimension::Dimension, item::Item};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::world::BlockFlags;

use crate::{server::Server, world::World};

const TICKS: usize = 2000;
const GOLDEN_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/golden");

thread_local! {
    /// Where the scenario that is built, run or hashed sits, in blocks (x, z; multiples of 16).
    /// `None` is the origin of the single-area goldens. Set by [`with_offset`] for the
    /// multi-area region tests (S7), which place several scenarios far apart in one world.
    static OFFSET: std::cell::Cell<Option<(i32, i32)>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the scenario placed at `offset` (blocks, x and z).
fn with_offset<R>(offset: (i32, i32), f: impl FnOnce() -> R) -> R {
    struct Restore(Option<(i32, i32)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OFFSET.set(self.0);
        }
    }
    let _restore = Restore(OFFSET.replace(Some(offset)));
    f()
}

/// The current scenario offset ((0, 0) at the origin).
fn offset() -> (i32, i32) {
    OFFSET.get().unwrap_or((0, 0))
}

/// A scenario position moved to where the scenario sits.
fn at(x: i32, y: i32, z: i32) -> BlockPos {
    let (ox, oz) = offset();
    BlockPos::new(x + ox, y, z + oz)
}

/// Whether a thing in `chunk` belongs to the current scenario: always at the origin; with an
/// offset, when it is within 64 chunks of the scenario.
fn near_scenario(chunk: Vector2<i32>) -> bool {
    OFFSET.get().is_none_or(|(ox, oz)| {
        (chunk.x - (ox >> 4)).abs() <= 64 && (chunk.y - (oz >> 4)).abs() <= 64
    })
}

/// FNV-1a, 64 bits: stable across builds and platforms, unlike `DefaultHasher`.
struct Fnv(u64);

impl Fnv {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.bytes(&value.to_le_bytes());
    }

    fn str(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.bytes(value.as_bytes());
    }

    fn pos(&mut self, pos: BlockPos) {
        self.i64(i64::from(pos.0.x));
        self.i64(i64::from(pos.0.y));
        self.i64(i64::from(pos.0.z));
    }
}

/// What the entity hash leaves out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mask {
    /// Only UUIDs.
    Ids,
    /// UUIDs plus position, motion and what follows from them: for entities launched with a
    /// random impulse.
    Motion,
}

fn skipped_key(key: &str, mask: Mask) -> bool {
    const IDS: [&str; 5] = ["UUID", "Owner", "Thrower", "owner", "thrower"];
    const MOTION: [&str; 7] = [
        "Pos",
        "Motion",
        "Rotation",
        "FallDistance",
        "fall_distance",
        "OnGround",
        "on_ground",
    ];
    IDS.contains(&key) || key.ends_with("UUID") || (mask == Mask::Motion && MOTION.contains(&key))
}

/// Hashes a tag with compound keys sorted, so the `HashMap` order does not matter.
fn hash_tag(h: &mut Fnv, tag: &NbtTag, mask: Mask) {
    h.bytes(&[tag.get_type_id()]);
    match tag {
        NbtTag::End => {}
        NbtTag::Byte(v) => h.i64(i64::from(*v)),
        NbtTag::Short(v) => h.i64(i64::from(*v)),
        NbtTag::Int(v) => h.i64(i64::from(*v)),
        NbtTag::Long(v) => h.i64(*v),
        NbtTag::Float(v) => h.u64(u64::from(v.to_bits())),
        NbtTag::Double(v) => h.u64(v.to_bits()),
        NbtTag::ByteArray(v) => {
            h.u64(v.len() as u64);
            for b in v {
                h.i64(i64::from(*b));
            }
        }
        NbtTag::String(v) => h.str(v),
        NbtTag::List(v) => {
            h.u64(v.len() as u64);
            for t in v {
                hash_tag(h, t, mask);
            }
        }
        NbtTag::Compound(c) => hash_compound(h, c, mask),
        NbtTag::IntArray(v) => {
            h.u64(v.len() as u64);
            for i in v {
                h.i64(i64::from(*i));
            }
        }
        NbtTag::LongArray(v) => {
            h.u64(v.len() as u64);
            for i in v {
                h.i64(*i);
            }
        }
    }
}

fn hash_compound(h: &mut Fnv, compound: &NbtCompound, mask: Mask) {
    // An item stack without changed components is written without `components` (as vanilla
    // does) or with an empty one; both are the same stack. The goldens were recorded with the
    // empty compound.
    let no_components = NbtTag::Compound(NbtCompound::new());
    let is_stack = compound.child_tags.contains_key("id")
        && compound.child_tags.contains_key("count")
        && !compound.child_tags.contains_key("components");
    let mut tags: Vec<_> = compound
        .child_tags
        .iter()
        .filter(|(key, _)| !skipped_key(key, mask))
        .map(|(key, tag)| (&**key, tag))
        .collect();
    if is_stack {
        tags.push(("components", &no_components));
    }
    tags.sort_unstable_by_key(|(key, _)| *key);
    h.u64(tags.len() as u64);
    for (key, tag) in tags {
        h.str(key);
        hash_tag(h, tag, mask);
    }
}

fn compound_hash(compound: &NbtCompound, mask: Mask) -> u64 {
    let mut h = Fnv::new();
    hash_compound(&mut h, compound, mask);
    h.0
}

/// An inclusive box of block positions.
#[derive(Clone, Copy)]
struct Area {
    min: BlockPos,
    max: BlockPos,
}

impl Area {
    const fn new(min: (i32, i32, i32), max: (i32, i32, i32)) -> Self {
        Self {
            min: BlockPos::new(min.0, min.1, min.2),
            max: BlockPos::new(max.0, max.1, max.2),
        }
    }

    const fn contains(&self, pos: BlockPos) -> bool {
        pos.0.x >= self.min.0.x
            && pos.0.x <= self.max.0.x
            && pos.0.y >= self.min.0.y
            && pos.0.y <= self.max.0.y
            && pos.0.z >= self.min.0.z
            && pos.0.z <= self.max.0.z
    }

    fn chunks(&self) -> Vec<Vector2<i32>> {
        let mut chunks = Vec::new();
        for cx in (self.min.0.x >> 4)..=(self.max.0.x >> 4) {
            for cz in (self.min.0.z >> 4)..=(self.max.0.z >> 4) {
                chunks.push(Vector2::new(cx, cz));
            }
        }
        chunks
    }
}

/// The parts of one tick's hash, kept apart so a mismatch can say which part changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TickHash {
    blocks: u64,
    entities_sorted: u64,
    entities_order: u64,
    block_entities: u64,
    scheduled_ticks: u64,
    block_events: u64,
    items: u64,
}

impl TickHash {
    fn combined(&self) -> u32 {
        let mut h = Fnv::new();
        for part in [
            self.blocks,
            self.entities_sorted,
            self.entities_order,
            self.block_entities,
            self.scheduled_ticks,
            self.block_events,
            self.items,
        ] {
            h.u64(part);
        }
        (h.0 ^ (h.0 >> 32)) as u32
    }
}

fn add_item(items: &mut BTreeMap<String, i64>, stack: &ItemStack) {
    if !stack.is_empty() {
        *items
            .entry(stack.get_item().registry_key.to_string())
            .or_default() += i64::from(stack.item_count);
    }
}

/// Hashes the state the golden files cover, plus the item totals by item name.
#[allow(clippy::too_many_lines)]
fn hash_world(world: &Arc<World>, area: Area, mask: Mask) -> (TickHash, BTreeMap<String, i64>) {
    let mut out = TickHash::default();
    let mut items = BTreeMap::new();

    // With an offset every position is hashed relative to the scenario, so a moved scenario
    // gives the hashes of the one at the origin.
    let (ox, oz) = offset();
    let rel = |pos: BlockPos| BlockPos::new(pos.0.x - ox, pos.0.y, pos.0.z - oz);
    let mut h = Fnv::new();
    for x in area.min.0.x..=area.max.0.x {
        for y in area.min.0.y..=area.max.0.y {
            for z in area.min.0.z..=area.max.0.z {
                h.u64(u64::from(world.get_block_state_id(&at(x, y, z)).as_u16()));
            }
        }
    }
    out.blocks = h.0;

    let mut order = Fnv::new();
    let mut records = Vec::new();
    for entity in world.entities.load().iter() {
        let base = entity.get_entity();
        if !near_scenario(base.chunk_pos.load()) {
            continue;
        }
        let mut nbt = NbtCompound::new();
        entity.write_nbt(&mut nbt);
        if (ox, oz) != (0, 0)
            && let Some(NbtTag::List(pos)) = nbt.child_tags.get_mut("Pos")
            && let [NbtTag::Double(x), _, NbtTag::Double(z)] = &mut pos[..]
        {
            *x -= f64::from(ox);
            *z -= f64::from(oz);
        }
        nbt.put_bool("golden_removed", base.is_removed());
        if let Some(NbtTag::Compound(item)) = nbt.child_tags.get("Item")
            && let (Some(id), Some(count)) = (item.get_string("id"), item.get_int("count"))
        {
            *items
                .entry(id.trim_start_matches("minecraft:").to_string())
                .or_default() += i64::from(count);
        }
        let record = compound_hash(&nbt, mask);
        order.u64(record);
        records.push(record);
    }
    out.entities_order = order.0;
    records.sort_unstable();
    let mut sorted = Fnv::new();
    for record in records {
        sorted.u64(record);
    }
    out.entities_sorted = sorted.0;

    let chunks: Vec<Vector2<i32>> = area
        .chunks()
        .into_iter()
        .map(|chunk| Vector2::new(chunk.x + (ox >> 4), chunk.y + (oz >> 4)))
        .collect();
    let mut block_entities = Vec::new();
    for chunk in &chunks {
        let Some(chunk_entities) = world.block_entities.get(chunk) else {
            continue;
        };
        for (pos, block_entity) in chunk_entities.iter() {
            if area.contains(rel(*pos)) {
                block_entities.push((rel(*pos), block_entity.clone()));
            }
        }
    }
    block_entities.sort_unstable_by_key(|(pos, _)| (pos.0.x, pos.0.y, pos.0.z));
    let mut h = Fnv::new();
    for (pos, block_entity) in block_entities {
        let mut nbt = NbtCompound::new();
        block_entity.write_internal(&mut nbt);
        // `pos` is already relative; so are the coordinates the NBT carries.
        nbt.put_int("x", pos.0.x);
        nbt.put_int("z", pos.0.z);
        h.pos(pos);
        h.u64(compound_hash(&nbt, Mask::Ids));
        if let Some(inventory) = block_entity.get_inventory() {
            for slot in 0..inventory.size() {
                add_item(&mut items, &inventory.get_stack(slot));
            }
        }
    }
    out.block_entities = h.0;

    let mut h = Fnv::new();
    for chunk in &chunks {
        let Some(data) = world.level.loaded_chunks.get(chunk).map(|c| c.clone()) else {
            continue;
        };
        for tick in data.block_ticks.to_vec() {
            h.i64(i64::from(tick.delay));
            h.i64(tick.priority as i64);
            h.pos(rel(tick.position));
            h.u64(u64::from(tick.value.id.as_u16()));
        }
        h.u64(u64::MAX);
        for tick in data.fluid_ticks.to_vec() {
            h.i64(i64::from(tick.delay));
            h.i64(tick.priority as i64);
            h.pos(rel(tick.position));
            h.u64(u64::from(tick.value.id));
        }
        h.u64(u64::MAX);
    }
    out.scheduled_ticks = h.0;

    let mut h = Fnv::new();
    // The world's queue, and in region scope the regions' queues.
    for event in world.waiting_block_events() {
        if !near_scenario(event.pos.chunk_position()) {
            continue;
        }
        h.pos(rel(event.pos));
        h.u64(u64::from(event.block.as_u16()));
        h.u64(u64::from(event.r#type));
        h.u64(u64::from(event.data));
    }
    out.block_events = h.0;

    let mut h = Fnv::new();
    for (name, count) in &items {
        h.str(name);
        h.i64(*count);
    }
    out.items = h.0;
    (out, items)
}

/// `name[key=value,...]` to a state id.
fn st(spec: &str) -> BlockStateId {
    let (name, props) = spec.split_once('[').unwrap_or((spec, ""));
    let block = Block::from_registry_key(name).unwrap_or_else(|| panic!("unknown block {name}"));
    let mut id = block.default_state.id;
    for pair in props
        .trim_end_matches(']')
        .split(',')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').expect("key=value");
        let property = block
            .parse_property(key, value)
            .unwrap_or_else(|_| panic!("bad property {pair} for {name}"));
        id = block
            .with_property(id, property)
            .unwrap_or_else(|| panic!("bad property {pair} for {name}"));
    }
    id
}

/// Like `/setblock`.
fn put(world: &Arc<World>, (x, y, z): (i32, i32, i32), spec: &str) {
    let pos = at(x, y, z);
    let old = world.get_block_state_id(&pos);
    world.set_block_state(
        &pos,
        st(spec),
        BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK,
    );
    world.update_neighbours_on_block_set(&pos, old);
}

/// Like `/setblock ... strict`: no updates, no placement callbacks.
fn put_strict(world: &Arc<World>, (x, y, z): (i32, i32, i32), spec: &str) {
    world.set_block_state(
        &at(x, y, z),
        st(spec),
        BlockFlags::NOTIFY_LISTENERS
            | BlockFlags::UPDATE_KNOWN_SHAPE
            | BlockFlags::SKIP_DROPS
            | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
            | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
    );
}

fn fill(world: &Arc<World>, from: (i32, i32, i32), to: (i32, i32, i32), spec: &str) {
    for x in from.0..=to.0 {
        for y in from.1..=to.1 {
            for z in from.2..=to.2 {
                put_strict(world, (x, y, z), spec);
            }
        }
    }
}

fn set_items(world: &Arc<World>, (x, y, z): (i32, i32, i32), stacks: &[(usize, u8, &str)]) {
    let inventory = world
        .get_block_entity(&at(x, y, z))
        .and_then(crate::block::entities::BlockEntity::get_inventory)
        .expect("a container");
    for &(slot, count, name) in stacks {
        let item = Item::from_registry_key(name).expect("known item");
        inventory.set_stack(slot, ItemStack::new(count, item));
    }
}

/// Empty chunks around the origin, kept ticking like `/forceload`.
///
/// `/forceload` also gives the chunks a loading ticket, which keeps their entities in memory.
/// A ticket would generate terrain over these chunks, so they get a watcher instead, as the
/// dragon arena does. Without either, the memory cleanup of every 100th tick unloads their
/// entities in a background task: a lit TNT spawned before that task ran was saved to disk
/// and gone from the world, so about one run in 35 lost a duplicated TNT.
fn load_chunks(world: &World, radius: i32) {
    let mut forced = world
        .forced_chunks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut chunks = Vec::new();
    let (ox, oz) = offset();
    for cx in (ox >> 4) - radius..=(ox >> 4) + radius {
        for cz in (oz >> 4) - radius..=(oz >> 4) + radius {
            let chunk = Vector2::new(cx, cz);
            world
                .level
                .loaded_chunks
                .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
            forced.insert(chunk);
            chunks.push(chunk);
        }
    }
    world.level.mark_chunks_as_newly_watched(&chunks);
}

/// Game rules that would bring in randomness the scenarios do not test.
fn quiet_rules(world: &World) {
    for (rule, value) in [
        (GameRule::RandomTickSpeed, GameRuleValue::Int(0)),
        (GameRule::SpawnMobs, GameRuleValue::Bool(false)),
        (GameRule::SpawnPatrols, GameRuleValue::Bool(false)),
        (GameRule::SpawnPhantoms, GameRuleValue::Bool(false)),
        (GameRule::SpawnWanderingTraders, GameRuleValue::Bool(false)),
        (GameRule::AdvanceWeather, GameRuleValue::Bool(false)),
    ] {
        assert!(world.set_game_rule(&rule, value), "game rule {rule}");
    }
}

/// One server tick the way the ticker runs it, without the plugin events.
fn step(server: &Arc<Server>) {
    server.tick_rate_manager.tick();
    server.tick();
    server.update_tick_times(50_000_000);
}

/// How the regions of a golden run tick (S9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepMode {
    /// Inside the server tick (lockstep), as the ticker runs a world in region scope with
    /// loops paused.
    Lockstep,
    /// On "their own loops": the server tick is G's (the loops are free), then the test ticks
    /// each region with `tick_region_free` in id order, on the simulation pool, as a driver
    /// would; deterministic, with no driver thread.
    Free,
    /// Lockstep and free in turns of 100 ticks (mode switches at G tick boundaries).
    Switching,
}

/// Loops for [`StepMode::Free`]: no driver thread, the test ticks the regions itself.
fn manual_loops() -> crate::server::regions::scheduler::LoopConfig {
    crate::server::regions::scheduler::LoopConfig {
        drivers: 0,
        max_compensation: 0,
        inner: pumpkin_config::world::InnerParallelism::Serial,
        single_region_lockstep: false,
        force_lockstep: false,
        join_timeout: std::time::Duration::from_secs(1),
        tps_source: pumpkin_config::world::PluginTpsSource::MinWithPlayers,
    }
}

/// One tick in `mode` (`tick` counts from 0).
fn step_in(server: &Arc<Server>, world: &Arc<World>, mode: StepMode, tick: usize) {
    let free = match mode {
        StepMode::Lockstep => false,
        StepMode::Free => true,
        StepMode::Switching => (tick / 100) % 2 == 1,
    };
    if mode == StepMode::Lockstep {
        step(server);
        return;
    }
    let loops = server.region_loops().cloned().unwrap_or_else(|| {
        assert!(server.set_region_loops(manual_loops()));
        server.region_loops().expect("just set").clone()
    });
    if !free {
        loops.pause(|| true);
        step(server);
        return;
    }
    loops.resume();
    step(server);
    let regions = world.regions().expect("region scope").clone();
    for region in regions.regions() {
        let outcome = server
            .simulation_pool
            .install(|| world.tick_region_free(server, &regions, &region));
        assert_ne!(
            outcome,
            crate::server::regions::scheduler::FreeTick::Later,
            "region {} could not tick",
            region.id
        );
    }
}

struct Scenario {
    name: &'static str,
    area: Area,
    mask: Mask,
    ticks: usize,
    /// Only these first ticks are compared; the later ones are random in vanilla too.
    hashed_ticks: usize,
    build: fn(&Arc<World>),
    /// Runs before tick `n` (0-based).
    before_tick: fn(&Arc<World>, usize),
    /// Checked after every tick with the item totals.
    check: fn(&Arc<World>, usize, &BTreeMap<String, i64>),
}

fn no_action(_: &Arc<World>, _: usize) {}
fn no_check(_: &Arc<World>, _: usize, _: &BTreeMap<String, i64>) {}

fn golden_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(GOLDEN_DIR).join(format!("{name}.txt"))
}

/// For `PUMPKIN_GOLDEN_VERBOSE`: what the machine looks like now.
#[expect(
    clippy::print_stderr,
    reason = "asked for with an environment variable"
)]
fn describe(world: &Arc<World>, scenario: &Scenario, tick: usize, items: &BTreeMap<String, i64>) {
    let mut entities = BTreeMap::new();
    for entity in world.entities.load().iter() {
        *entities
            .entry(entity.get_entity().entity_type.resource_name)
            .or_insert(0) += 1;
    }
    let mut blocks = BTreeMap::new();
    let area = scenario.area;
    for x in area.min.0.x..=area.max.0.x {
        for y in area.min.0.y..=area.max.0.y {
            for z in area.min.0.z..=area.max.0.z {
                let block = world.get_block(&BlockPos::new(x, y, z));
                *blocks.entry(block.name).or_insert(0) += 1;
            }
        }
    }
    eprintln!(
        "[golden {}] after tick {tick}: entities {entities:?} items {items:?} blocks {blocks:?}",
        scenario.name
    );
}

async fn run_scenario(scenario: &Scenario) -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_in(scenario, false).await
}

/// Runs a scenario, with `regions` in region scope (S6 gate: one region in lockstep must give
/// the `global` goldens bit for bit).
async fn run_scenario_in(
    scenario: &Scenario,
    regions: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_with(scenario, regions, StepMode::Lockstep).await
}

/// [`run_scenario_in`] with the regions ticking in `mode` (S9).
async fn run_scenario_with(
    scenario: &Scenario,
    regions: bool,
    mode: StepMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 2);
    if regions {
        enable_one_region(&world);
    }
    (scenario.build)(&world);
    world.flush_block_updates();
    run_ticks(&server, &world, scenario, mode).await?;
    if regions {
        assert_one_region(&world, scenario.name);
    }
    Ok(())
}

/// Switches `world` to region scope; its loaded scenario chunks form one region.
fn enable_one_region(world: &Arc<World>) {
    let regions = world
        .enable_regions(crate::server::regions::regionizer::RegionizerConfig::default())
        .expect("default region config");
    assert_eq!(
        regions.region_count(),
        1,
        "the scenario chunks are one region"
    );
}

fn assert_one_region(world: &Arc<World>, name: &str) {
    let regions = world.regions().expect("region scope");
    assert_eq!(regions.region_count(), 1, "{name}: still one region");
    let region = &regions.regions()[0];
    assert_eq!(
        region.game_time(),
        world.world_clock_age(),
        "{name}: the only region's time is the world's age"
    );
    assert!(
        region
            .region_tick
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
    );
}

/// Runs the ticks of a built scenario, then compares or records the hashes.
async fn run_ticks(
    server: &Arc<Server>,
    world: &Arc<World>,
    scenario: &Scenario,
    mode: StepMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let world = world.clone();
    let verbose = std::env::var_os("PUMPKIN_GOLDEN_VERBOSE").is_some();
    let mut hashes = Vec::with_capacity(scenario.ticks);
    let mut parts = Vec::with_capacity(scenario.ticks);
    for tick in 0..scenario.ticks {
        (scenario.before_tick)(&world, tick);
        step_in(server, &world, mode, tick);
        let (hash, items) = hash_world(&world, scenario.area, scenario.mask);
        (scenario.check)(&world, tick, &items);
        if verbose && tick % 100 == 99 {
            describe(&world, scenario, tick, &items);
        }
        if tick < scenario.hashed_ticks {
            hashes.push(hash.combined());
            parts.push(hash);
        }
    }
    server.shutdown().await;

    let distinct: std::collections::HashSet<_> = hashes.iter().collect();
    assert!(
        distinct.len() >= 10,
        "{}: the machine looks idle ({} distinct states)",
        scenario.name,
        distinct.len()
    );

    let text = hashes.iter().fold(String::new(), |mut text, h| {
        let _ = writeln!(text, "{h:08x}");
        text
    });
    let path = golden_path(scenario.name);
    if std::env::var_os("PUMPKIN_GOLDEN_RECORD").is_some() {
        std::fs::create_dir_all(GOLDEN_DIR)?;
        std::fs::write(&path, text)?;
        return Ok(());
    }
    let golden = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "{}: {e}; record it with PUMPKIN_GOLDEN_RECORD=1",
            path.display()
        )
    })?;
    let golden: Vec<_> = golden.lines().collect();
    for (tick, hash) in hashes.iter().enumerate() {
        let expected = golden.get(tick).copied().unwrap_or("<missing>");
        assert_eq!(
            format!("{hash:08x}"),
            expected,
            "{}: first difference after tick {tick}; parts of this run: {:?}",
            scenario.name,
            parts[tick]
        );
    }
    assert_eq!(golden.len(), hashes.len(), "{}: tick count", scenario.name);
    Ok(())
}

/// A torch and repeater clock, comparators in compare and subtract mode, and a torch that
/// burns out and recovers.
fn build_redstone(world: &Arc<World>) {
    fill(world, (-2, 63, -2), (14, 63, 9), "stone");
    // Clock: the loop of repeaters powers B, which turns its torch off.
    put(world, (0, 64, 0), "stone");
    put(
        world,
        (1, 64, 0),
        "redstone_wall_torch[facing=east,lit=true]",
    );
    put(
        world,
        (2, 64, 0),
        "redstone_wire[west=side,east=side,south=side]",
    );
    put(world, (2, 64, 1), "repeater[facing=north,delay=4]");
    put(world, (2, 64, 2), "redstone_wire[north=side,west=side]");
    put(world, (1, 64, 2), "repeater[facing=east,delay=4]");
    put(world, (0, 64, 2), "redstone_wire[east=side,north=side]");
    put(world, (0, 64, 1), "repeater[facing=south,delay=2]");
    // Comparators read the clock; the subtract one leaves 15 - 14 = 1 for the lamp.
    put(world, (3, 64, 0), "comparator[facing=west,mode=compare]");
    put(world, (4, 64, 0), "redstone_wire[west=side,east=side]");
    put(world, (5, 64, 3), "redstone_block");
    put(world, (5, 64, 2), "redstone_wire[north=side,south=side]");
    put(world, (5, 64, 1), "redstone_wire[north=side,south=side]");
    put(world, (5, 64, 0), "comparator[facing=west,mode=subtract]");
    put(world, (6, 64, 0), "redstone_wire[west=side,east=side]");
    put(world, (7, 64, 0), "redstone_lamp");
    // Burnout: the torch powers its own block through one repeater.
    put(world, (10, 64, 5), "stone");
    put(
        world,
        (11, 64, 5),
        "redstone_wall_torch[facing=east,lit=true]",
    );
    put(world, (11, 64, 6), "repeater[facing=north,delay=1]");
    put(world, (11, 64, 7), "redstone_wire[north=side,west=side]");
    put(world, (10, 64, 7), "redstone_wire[east=side,north=side]");
    put(world, (10, 64, 6), "redstone_wire[north=side,south=side]");
}

/// An observer clock that drives a sticky piston with slime across a chunk border, and a
/// repeater that drives a piston pushing a row of blocks.
fn build_pistons(world: &Arc<World>) {
    fill(world, (6, 63, -2), (22, 63, 12), "stone");
    for z in 3..=8 {
        put(world, (11, 64, z), "stone");
    }
    put(world, (12, 64, 0), "observer[facing=east]");
    put(world, (14, 64, 0), "sticky_piston[facing=east]");
    put(world, (15, 64, 0), "slime_block");
    put(world, (15, 65, 0), "slime_block");
    put(world, (16, 64, 0), "stone");
    put(world, (16, 65, 0), "oak_planks");
    put(world, (15, 64, 1), "honey_block");
    put(world, (11, 64, 0), "redstone_wire[east=side,south=side]");
    put(world, (11, 64, 1), "repeater[facing=north,delay=4]");
    put(world, (11, 64, 2), "piston[facing=south]");
    // The second observer starts the clock.
    put(world, (13, 64, 0), "observer[facing=west]");
}

/// The TNT duplicator of vanilla: the piston moves the slime with the coral fan and the powered
/// TNT, which is lit after its state was taken. Rebuilt every 100 ticks. The fan arrives before
/// the slime it hangs on and stays (vanilla 26.3: a moving piston is sturdy by the shape of its
/// block entity; `pk/sandtest/probe_golden_tnt.py`, `D:/mcmod_build/lux_sand/pgt_v.log`). The
/// golden was re-recorded by sandfix: it had the fan break and its water run out.
fn build_tnt(world: &Arc<World>) {
    fill(world, (-2, 63, -2), (8, 63, 5), "stone");
}

/// The lit TNT is taken away right after it was counted: its launch impulse is random in
/// vanilla too, and so would be where it explodes.
fn discard_lit_tnt(world: &Arc<World>) {
    for entity in world.entities.load().iter() {
        let base = entity.get_entity();
        if base.entity_type == &pumpkin_data::entity::EntityType::TNT
            && near_scenario(base.chunk_pos.load())
        {
            base.remove();
        }
    }
}

fn tnt_cycle(world: &Arc<World>, tick: usize) {
    match tick % 100 {
        0 => {
            fill(world, (0, 64, 0), (7, 68, 4), "air");
            put(world, (1, 64, 1), "piston[facing=east]");
            put(world, (2, 64, 1), "slime_block");
            put(world, (3, 64, 1), "slime_block");
            put(world, (3, 65, 1), "slime_block");
            put(world, (3, 64, 2), "dead_tube_coral_wall_fan[facing=south]");
            put(world, (3, 65, 2), "tnt");
            put_strict(world, (3, 66, 2), "redstone_block");
        }
        5 => put(world, (0, 64, 1), "redstone_block"),
        7 => discard_lit_tnt(world),
        _ => {}
    }
}

/// Right after the push of every cycle the duplicated TNT is lit, and once the moved blocks
/// arrived the TNT block is still there.
fn tnt_check(world: &Arc<World>, tick: usize, _: &BTreeMap<String, i64>) {
    let (expect_lit, expect_blocks) = match tick % 100 {
        6 => (1, 0),
        20 => (0, 1),
        _ => return,
    };
    let lit = world
        .entities
        .load()
        .iter()
        .filter(|e| {
            let e = e.get_entity();
            e.entity_type == &pumpkin_data::entity::EntityType::TNT
                && !e.is_removed()
                && near_scenario(e.chunk_pos.load())
        })
        .count();
    let mut blocks = 0;
    for x in 0..=7 {
        for y in 64..=68 {
            for z in 0..=4 {
                blocks += usize::from(world.get_block(&at(x, y, z)) == &Block::TNT);
            }
        }
    }
    assert!(
        lit == expect_lit && blocks == expect_blocks,
        "no duplication in the cycle of tick {tick}: {lit} lit TNT, {blocks} TNT blocks"
    );
}

/// A hopper line carrying mixed items over a filter hopper. The comparator logic unlocks the
/// hopper under it only while it holds one cobblestone more than its filter.
fn build_hoppers(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (7, 62, 4), "stone");
    put(world, (0, 67, 0), "chest[facing=south]");
    set_items(
        world,
        (0, 67, 0),
        &[
            (0, 64, "cobblestone"),
            (1, 64, "dirt"),
            (2, 64, "cobblestone"),
            (3, 32, "oak_planks"),
            (4, 10, "cobblestone"),
        ],
    );
    for x in 0..=4 {
        put(world, (x, 66, 0), "hopper[facing=east]");
    }
    put(world, (5, 66, 0), "chest[facing=south]");
    put(world, (2, 64, 1), "stone");
    put(world, (2, 64, 2), "stone");
    put(world, (3, 63, 0), "stone");
    put(world, (3, 63, 1), "stone");
    put(world, (3, 63, 2), "stone");
    put(world, (2, 63, 0), "chest[facing=south]");
    put(world, (4, 64, 0), "redstone_block");
    put(world, (3, 64, 0), "comparator[facing=east,mode=subtract]");
    put(world, (2, 64, 0), "hopper[facing=down]");
    put(world, (3, 64, 1), "repeater[facing=south,delay=1]");
    put(world, (3, 64, 2), "redstone_wire[west=up,north=side]");
    put(world, (2, 65, 2), "redstone_wire[north=side,east=side]");
    put(world, (2, 65, 0), "hopper[facing=north]");
    set_items(
        world,
        (2, 65, 0),
        &[
            (0, 18, "cobblestone"),
            (1, 1, "stick"),
            (2, 1, "stick"),
            (3, 1, "stick"),
            (4, 1, "stick"),
        ],
    );
    put(world, (2, 65, 1), "comparator[facing=north,mode=compare]");
}

fn hopper_check(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let total: i64 = items.values().sum();
    assert_eq!(
        total,
        64 + 64 + 64 + 32 + 10 + 22,
        "items lost or doubled after tick {tick}"
    );
}

/// Water falling off a platform, lava on the floor and lava falling onto the water.
fn build_fluids(world: &Arc<World>) {
    fill(world, (-8, 63, -8), (24, 63, 24), "stone");
    fill(world, (0, 64, 0), (3, 67, 3), "stone");
    put(world, (6, 64, 6), "stone");
    fill(world, (6, 64, 6), (6, 69, 6), "stone");
    put(world, (1, 68, 1), "water");
    put(world, (12, 64, 8), "lava");
    put(world, (6, 70, 6), "lava");
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_redstone_clock() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario(&Scenario {
        name: "redstone_clock",
        area: Area::new((-2, 63, -2), (14, 66, 9)),
        mask: Mask::Ids,
        ticks: TICKS,
        hashed_ticks: TICKS,
        build: build_redstone,
        before_tick: no_action,
        check: no_check,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_redstone_clock() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_in(
        &Scenario {
            name: "redstone_clock",
            area: Area::new((-2, 63, -2), (14, 66, 9)),
            mask: Mask::Ids,
            ticks: TICKS,
            hashed_ticks: TICKS,
            build: build_redstone,
            before_tick: no_action,
            check: no_check,
        },
        true,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_pistons() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario(&Scenario {
        name: "pistons",
        area: Area::new((6, 63, -2), (22, 67, 12)),
        mask: Mask::Ids,
        ticks: TICKS,
        hashed_ticks: TICKS,
        build: build_pistons,
        before_tick: no_action,
        check: no_check,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_pistons() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_in(
        &Scenario {
            name: "pistons",
            area: Area::new((6, 63, -2), (22, 67, 12)),
            mask: Mask::Ids,
            ticks: TICKS,
            hashed_ticks: TICKS,
            build: build_pistons,
            before_tick: no_action,
            check: no_check,
        },
        true,
    )
    .await
}

/// The memory cleanup of every 100th tick runs in a background task; whenever it runs, the
/// entities of the scenario chunks stay. Here it runs right after an entity was spawned.
#[tokio::test(flavor = "multi_thread")]
async fn scenario_chunks_keep_their_entities_through_the_cleanup()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::entity::{EntityBase, tnt::TNTEntity};

    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 2);
    build_tnt(&world);
    world.flush_block_updates();
    // The entity data of the forced chunks is loaded in the background.
    let origin = Vector2::new(0, 0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while world.level.get_entity_chunk_sync(&origin).is_none()
        && std::time::Instant::now() < deadline
    {
        step(&server);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        world.level.get_entity_chunk_sync(&origin).is_some(),
        "entity chunk loaded"
    );
    let tnt = TNTEntity::primed(
        &world,
        &BlockPos::new(3, 64, 2),
        TNTEntity::DEFAULT_FUSE,
        None,
    );
    let id = tnt.get_entity().entity_id;
    assert!(world.spawn_entity(tnt));
    let cleaned = world.level.clean_memory();
    world.remove_entities_in_chunks(&cleaned).await;
    world.level.clean_entity_chunks(&cleaned);
    let kept = world
        .entities
        .load()
        .iter()
        .any(|e| e.get_entity().entity_id == id && !e.get_entity().is_removed());
    server.shutdown().await;
    assert!(kept, "the cleanup unloaded the TNT of a scenario chunk");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_tnt_duplicator() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario(&Scenario {
        name: "tnt_duplicator",
        area: Area::new((-2, 63, -2), (8, 68, 5)),
        mask: Mask::Motion,
        ticks: TICKS,
        hashed_ticks: TICKS,
        build: build_tnt,
        before_tick: tnt_cycle,
        check: tnt_check,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_tnt_duplicator() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_in(
        &Scenario {
            name: "tnt_duplicator",
            area: Area::new((-2, 63, -2), (8, 68, 5)),
            mask: Mask::Motion,
            ticks: TICKS,
            hashed_ticks: TICKS,
            build: build_tnt,
            before_tick: tnt_cycle,
            check: tnt_check,
        },
        true,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_hopper_sorter() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario(&Scenario {
        name: "hopper_sorter",
        area: Area::new((-2, 62, -2), (7, 67, 4)),
        mask: Mask::Ids,
        ticks: TICKS,
        hashed_ticks: TICKS,
        build: build_hoppers,
        before_tick: no_action,
        check: hopper_check,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_hopper_sorter() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_in(
        &Scenario {
            name: "hopper_sorter",
            area: Area::new((-2, 62, -2), (7, 67, 4)),
            mask: Mask::Ids,
            ticks: TICKS,
            hashed_ticks: TICKS,
            build: build_hoppers,
            before_tick: no_action,
            check: hopper_check,
        },
        true,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_fluids() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario(&Scenario {
        name: "fluids",
        area: Area::new((-8, 63, -8), (24, 71, 24)),
        mask: Mask::Ids,
        ticks: TICKS,
        hashed_ticks: TICKS,
        build: build_fluids,
        before_tick: no_action,
        check: no_check,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_fluids() -> Result<(), Box<dyn std::error::Error>> {
    run_scenario_in(
        &Scenario {
            name: "fluids",
            area: Area::new((-8, 63, -8), (24, 71, 24)),
            mask: Mask::Ids,
            ticks: TICKS,
            hashed_ticks: TICKS,
            build: build_fluids,
            before_tick: no_action,
            check: no_check,
        },
        true,
    )
    .await
}

/// The exit portal of the dragon scenario.
const DRAGON_PORTAL: BlockPos = BlockPos::new(0, 64, 0);

/// Before tick 0, the four crystals of a respawn are placed (as by the end crystal item); the
/// respawn sequence then runs to the new dragon. The torches of the podium are taken away
/// once it was placed again, because the crystal explosions at the end would break them and
/// their drops are random. The spikes are not in the box: their fire has random ticks.
fn dragon_respawn(world: &Arc<World>, tick: usize) {
    use crate::entity::{Entity, EntityBase, decoration::end_crystal::EndCrystalEntity};
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    match tick {
        0 => {
            for (dx, dz) in [(0, -3), (0, 3), (-3, 0), (3, 0)] {
                let pos = Vector3::new(
                    f64::from(DRAGON_PORTAL.0.x + dx) + 0.5,
                    f64::from(DRAGON_PORTAL.0.y + 1),
                    f64::from(DRAGON_PORTAL.0.z + dz) + 0.5,
                );
                let crystal = EndCrystalEntity::new(Entity::new(
                    world.clone(),
                    pos,
                    &EntityType::END_CRYSTAL,
                ));
                crystal.set_show_bottom(false);
                let crystal: Arc<dyn EntityBase> = Arc::new(crystal);
                world.spawn_entity(crystal);
            }
            let fight = world.dragon_fight.as_ref().expect("an end fight");
            crate::world::dragon_fight::DragonFight::try_respawn(fight, world);
        }
        // Re-placing the podium pops two torches, as in vanilla. They fly off at random and
        // may merge, so they go once counted.
        1 => {
            for entity in world.entities.load().iter() {
                if entity.get_entity().entity_type == &EntityType::ITEM {
                    entity.get_entity().remove();
                }
            }
        }
        10 => {
            let (x, y, z) = (DRAGON_PORTAL.0.x, DRAGON_PORTAL.0.y + 2, DRAGON_PORTAL.0.z);
            for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                put_strict(world, (x + dx, y, z + dz), "air");
            }
        }
        // The sequence ended with a new dragon.
        649 => {
            let fight = world.dragon_fight.as_ref().expect("an end fight");
            let fight = fight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(fight.respawn_stage.is_none() && !fight.dragon_killed);
            let dragon = fight.dragon_uuid.expect("a new dragon");
            drop(fight);
            assert!(
                world
                    .entities
                    .load()
                    .iter()
                    .any(|e| e.get_entity().entity_uuid == dragon)
            );
        }
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_dragon_respawn() -> Result<(), Box<dyn std::error::Error>> {
    dragon_golden(false, StepMode::Lockstep).await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_dragon_respawn() -> Result<(), Box<dyn std::error::Error>> {
    dragon_golden(true, StepMode::Lockstep).await
}

/// FINAL §5 S9: the dragon's arena as one region, switched between lockstep-single and its own
/// loop every 100 ticks.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_dragon_respawn_switching() -> Result<(), Box<dyn std::error::Error>> {
    dragon_golden(true, StepMode::Switching).await
}

async fn dragon_golden(regions: bool, mode: StepMode) -> Result<(), Box<dyn std::error::Error>> {
    let (_folder, server, end) = dragon_setup(regions).await?;
    run_ticks(&server, &end, &dragon_scenario(), mode).await?;
    if regions {
        assert_one_region(&end, "dragon_respawn");
    }
    Ok(())
}

/// The dragon scenario's ticks; its world comes from [`dragon_setup`].
fn dragon_scenario() -> Scenario {
    Scenario {
        name: "dragon_respawn",
        area: Area::new((-4, 62, -4), (4, 70, 4)),
        mask: Mask::Motion,
        ticks: 650,
        // The new dragon flies and blows up blocks at random.
        hashed_ticks: 600,
        build: |_| {},
        before_tick: dragon_respawn,
        check: no_check,
    }
}

/// A server with the End's arena loaded, the podium placed and a killed dragon whose respawn
/// [`dragon_respawn`] starts; the folder must outlive the server.
async fn dragon_setup(
    regions: bool,
) -> Result<(tempfile::TempDir, Arc<Server>, Arc<World>), Box<dyn std::error::Error>> {
    use pumpkin_config::{AdvancedConfiguration, BasicConfiguration};

    let folder = tempfile::tempdir()?;
    crate::entity::ai::test_support::existing_world(&folder)?;
    let mut advanced_config = AdvancedConfiguration::default();
    // Pinned: this test means the global tick, not the default regions mode.
    advanced_config.world.regions.mode = pumpkin_config::world::RegionMode::Global;
    advanced_config.update_checker.enabled = false;
    advanced_config.networking.java.online_mode = false;
    advanced_config.networking.bedrock.enabled = false;
    let server = Server::new(
        BasicConfiguration {
            default_level_name: folder.path().to_string_lossy().into_owned(),
            allow_nether: false,
            allow_end: true,
            allow_chat_reports: false,
            ..Default::default()
        },
        advanced_config,
        crate::data::VanillaData::default(),
        Vec::new(),
    )
    .await?;
    let end = server.get_world_from_dimension(&Dimension::THE_END);
    quiet_rules(&end);
    // The whole arena, which the fight keeps loaded: no chunk gets generated during the run.
    load_chunks(&end, crate::world::dragon_fight::ARENA_SIZE_CHUNKS);
    if regions {
        enable_one_region(&end);
    }
    crate::world::end_podium::place(&end, DRAGON_PORTAL, true);
    let mut fight = end
        .dragon_fight
        .as_ref()
        .ok_or("an end fight")?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fight.skip_arena_loaded_check();
    fight.needs_state_scanning = false;
    fight.dragon_killed = true;
    fight.previously_killed = true;
    fight.exit_portal_location = Some(DRAGON_PORTAL);
    // The fight only runs with a player near.
    fight.keep_bossbar_player(&end, uuid::Uuid::from_u128(1));
    drop(fight);
    end.flush_block_updates();
    Ok((folder, server, end))
}

/// The flight of a new fight dragon with a seeded random, as `(x, y, z, yaw)` bits per tick.
async fn dragon_flight(
    regions: bool,
    mode: StepMode,
) -> Result<Vec<(u64, u64, u64, u32, i32)>, Box<dyn std::error::Error>> {
    use crate::entity::boss::ender_dragon::EnderDragonEntity;
    use pumpkin_config::{AdvancedConfiguration, BasicConfiguration};

    let folder = tempfile::tempdir()?;
    crate::entity::ai::test_support::existing_world(&folder)?;
    let mut advanced_config = AdvancedConfiguration::default();
    // Pinned: this test means the global tick, not the default regions mode.
    advanced_config.world.regions.mode = pumpkin_config::world::RegionMode::Global;
    advanced_config.update_checker.enabled = false;
    advanced_config.networking.java.online_mode = false;
    advanced_config.networking.bedrock.enabled = false;
    let server = Server::new(
        BasicConfiguration {
            default_level_name: folder.path().to_string_lossy().into_owned(),
            allow_nether: false,
            allow_end: true,
            allow_chat_reports: false,
            ..Default::default()
        },
        advanced_config,
        crate::data::VanillaData::default(),
        Vec::new(),
    )
    .await?;
    let end = server.get_world_from_dimension(&Dimension::THE_END);
    quiet_rules(&end);
    load_chunks(&end, crate::world::dragon_fight::ARENA_SIZE_CHUNKS);
    if regions {
        enable_one_region(&end);
    }
    crate::world::end_podium::place(&end, DRAGON_PORTAL, true);
    let uuid = {
        let mut fight = end
            .dragon_fight
            .as_ref()
            .ok_or("an end fight")?
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        fight.skip_arena_loaded_check();
        fight.needs_state_scanning = false;
        fight.previously_killed = true;
        fight.exit_portal_location = Some(DRAGON_PORTAL);
        fight.keep_bossbar_player(&end, uuid::Uuid::from_u128(1));
        fight.create_new_dragon(&end).ok_or("a dragon")?
    };
    end.flush_block_updates();
    let dragon = end
        .get_entity_by_uuid(uuid)
        .ok_or("the dragon is in the world")?;
    let dragon_entity = dragon
        .cast_any()
        .downcast_ref::<EnderDragonEntity>()
        .ok_or("an ender dragon")?;
    dragon_entity.set_random_seed(12345);
    dragon.get_entity().yaw.store(0.0);
    let mut flight = Vec::new();
    for tick in 0..400 {
        step_in(&server, &end, mode, tick);
        let entity = dragon.get_entity();
        let pos = entity.pos.load();
        // The parts follow the dragon and can be found by their ids, like vanilla's `getEntity`.
        let head = &dragon_entity.parts[0];
        assert!(end.get_entity_by_id(head.entity.entity_id).is_some());
        assert!(head.entity.pos.load().squared_distance_to_vec(&pos) < 64.0);
        flight.push((
            pos.x.to_bits(),
            pos.y.to_bits(),
            pos.z.to_bits(),
            entity.yaw.load().to_bits(),
            dragon_entity.phase().id(),
        ));
    }
    if regions {
        assert_one_region(&end, "dragon_flight");
    }
    server.shutdown().await;
    Ok(flight)
}

/// The dragon flies the same in a region (in lockstep and switched to its own loop) as in
/// `global`, and it does fly: it leaves its spawn and keeps to the holding pattern.
#[tokio::test(flavor = "multi_thread")]
async fn region_dragon_flies_like_global() -> Result<(), Box<dyn std::error::Error>> {
    let global = dragon_flight(false, StepMode::Lockstep).await?;
    let first = global.first().ok_or("ticks")?;
    let last = global.last().ok_or("ticks")?;
    assert_ne!((first.0, first.2), (last.0, last.2), "the dragon moved");
    assert!(
        global
            .iter()
            .all(|step| step.4 == 0 || step.4 == 2 || step.4 == 3)
    );
    assert_eq!(global, dragon_flight(true, StepMode::Lockstep).await?);
    assert_eq!(global, dragon_flight(true, StepMode::Switching).await?);
    Ok(())
}

// ------------------------------------------------------------------------------------------
// S7: several areas in one world, each its own region, ticked in lockstep.

/// The non-dragon scenarios by name, as their single-area tests define them.
fn scenario(name: &'static str) -> Scenario {
    let (area, mask, build, before_tick, check): (Area, Mask, fn(&Arc<World>), _, _) = match name {
        "redstone_clock" => (
            Area::new((-2, 63, -2), (14, 66, 9)),
            Mask::Ids,
            build_redstone,
            no_action as fn(&Arc<World>, usize),
            no_check as fn(&Arc<World>, usize, &BTreeMap<String, i64>),
        ),
        "pistons" => (
            Area::new((6, 63, -2), (22, 67, 12)),
            Mask::Ids,
            build_pistons,
            no_action,
            no_check,
        ),
        "tnt_duplicator" => (
            Area::new((-2, 63, -2), (8, 68, 5)),
            Mask::Motion,
            build_tnt,
            tnt_cycle,
            tnt_check,
        ),
        "hopper_sorter" => (
            Area::new((-2, 62, -2), (7, 67, 4)),
            Mask::Ids,
            build_hoppers,
            no_action,
            hopper_check,
        ),
        "fluids" => (
            Area::new((-8, 63, -8), (24, 71, 24)),
            Mask::Ids,
            build_fluids,
            no_action,
            no_check,
        ),
        other => panic!("no scenario {other}"),
    };
    Scenario {
        name,
        area,
        mask,
        ticks: TICKS,
        hashed_ticks: TICKS,
        build,
        before_tick,
        check,
    }
}

/// What [`run_areas`] saw of the regions.
#[derive(Debug, Default)]
struct RegionHistory {
    /// Region count after every tick.
    counts: Vec<usize>,
    /// Ticks at which the count went down (merges) and up (splits).
    merges: usize,
    splits: usize,
    /// The regions that owned the first area's centre, each time it changed.
    first_area_owners: Vec<u64>,
}

/// The scenarios whose block entities never appear or vanish (no moving pistons).
const CONSTANT_BLOCK_ENTITIES: [&str; 2] = ["redstone_clock", "hopper_sorter"];

/// Block entities in the chunks of `area`, at the current offset.
fn block_entity_count(world: &World, area: Area) -> usize {
    let (ox, oz) = offset();
    area.chunks()
        .into_iter()
        .map(|chunk| Vector2::new(chunk.x + (ox >> 4), chunk.y + (oz >> 4)))
        .filter_map(|chunk| {
            world
                .block_entities
                .get(&chunk)
                .map(|entities| entities.iter().count())
        })
        .sum()
}

/// Runs `areas` (a scenario and its offset in blocks) in one world in region scope for `ticks`
/// ticks and compares each area's hash after every tick with its single-area golden file (as
/// far as the golden goes). `between` runs before every tick (the churn of the merge/split
/// tests). `parallel` ticks the regions in parallel (the S8 path) instead of one after another.
///
/// After every tick: no live entity is in the world twice (UUID), the areas without moving
/// pistons keep their block entity count, and each scenario's own check holds (the hopper item
/// total).
async fn run_areas(
    areas: &[(Scenario, (i32, i32))],
    ticks: usize,
    parallel: bool,
    between: impl FnMut(&Arc<World>, &crate::server::regions::region::WorldRegions, usize),
) -> Result<RegionHistory, Box<dyn std::error::Error>> {
    run_areas_with(areas, ticks, parallel, StepMode::Lockstep, between).await
}

/// [`run_areas`] with the regions ticking in `mode` (S9).
async fn run_areas_with(
    areas: &[(Scenario, (i32, i32))],
    ticks: usize,
    parallel: bool,
    mode: StepMode,
    mut between: impl FnMut(&Arc<World>, &crate::server::regions::region::WorldRegions, usize),
) -> Result<RegionHistory, Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    for (_, offset) in areas {
        with_offset(*offset, || load_chunks(&world, 2));
    }
    let regions = world
        .enable_regions(crate::server::regions::regionizer::RegionizerConfig::default())
        .map_err(|e| format!("{e}"))?;
    regions.set_parallel_lockstep(parallel);
    for (scenario, offset) in areas {
        with_offset(*offset, || (scenario.build)(&world));
    }
    world.flush_block_updates();
    let mut goldens = Vec::new();
    for (scenario, _) in areas {
        let text = std::fs::read_to_string(golden_path(scenario.name))?;
        goldens.push(text.lines().map(str::to_string).collect::<Vec<_>>());
    }
    let block_entities: Vec<usize> = areas
        .iter()
        .map(|(scenario, offset)| {
            with_offset(*offset, || block_entity_count(&world, scenario.area))
        })
        .collect();
    let first_centre = areas
        .first()
        .map(|(_, (x, z))| Vector2::new(x >> 4, z >> 4));
    let mut history = RegionHistory::default();
    for tick in 0..ticks {
        for (scenario, offset) in areas {
            with_offset(*offset, || (scenario.before_tick)(&world, tick));
        }
        between(&world, regions.as_ref(), tick);
        step_in(&server, &world, mode, tick);
        let count = regions.region_count();
        if let Some(&last) = history.counts.last() {
            history.merges += usize::from(count < last);
            history.splits += usize::from(count > last);
        }
        history.counts.push(count);
        if let Some(owner) = first_centre.and_then(|chunk| regions.owner_id(chunk))
            && history.first_area_owners.last() != Some(&owner)
        {
            history.first_area_owners.push(owner);
        }
        for (((scenario, offset), golden), &entities) in
            areas.iter().zip(&goldens).zip(&block_entities)
        {
            let (hash, items) =
                with_offset(*offset, || hash_world(&world, scenario.area, scenario.mask));
            with_offset(*offset, || (scenario.check)(&world, tick, &items));
            if tick < scenario.hashed_ticks.min(golden.len()) {
                assert_eq!(
                    format!("{:08x}", hash.combined()),
                    golden[tick],
                    "{} at offset {offset:?} with {count} regions: first difference after tick \
                     {tick}; parts: {hash:?}",
                    scenario.name
                );
            }
            if CONSTANT_BLOCK_ENTITIES.contains(&scenario.name) {
                assert_eq!(
                    with_offset(*offset, || block_entity_count(&world, scenario.area)),
                    entities,
                    "{}: block entity count after tick {tick}",
                    scenario.name
                );
            }
        }
        let mut uuids = std::collections::HashSet::new();
        for entity in world.entities.load().iter() {
            let base = entity.get_entity();
            assert!(
                base.is_removed() || uuids.insert(base.entity_uuid),
                "entity {} is in the world twice after tick {tick}",
                base.entity_uuid
            );
        }
    }
    server.shutdown().await;
    Ok(history)
}

const INDEPENDENT_AREAS: [&str; 5] = [
    "redstone_clock",
    "pistons",
    "tnt_duplicator",
    "hopper_sorter",
    "fluids",
];

async fn areas_tick_independently(parallel: bool) -> Result<(), Box<dyn std::error::Error>> {
    let areas: Vec<_> = INDEPENDENT_AREAS
        .iter()
        .zip(0..)
        .map(|(name, k)| (scenario(name), (k * 4096, -k * 2048)))
        .collect();
    let history = run_areas(&areas, TICKS, parallel, |_, _, _| {}).await?;
    assert!(
        history
            .counts
            .iter()
            .all(|&count| count == INDEPENDENT_AREAS.len()),
        "one region per area throughout: {:?}",
        &history.counts[..10]
    );
    Ok(())
}

/// FINAL §5 S7: the scenario suite placed in far-apart areas of one world, five regions ticked
/// in lockstep, one after another (the production path until S8): each area's hash equals its
/// single-area golden after every tick.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_areas_tick_independently() -> Result<(), Box<dyn std::error::Error>> {
    areas_tick_independently(false).await
}

/// The same five regions ticked in parallel in lockstep (the path S8 turns on).
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_areas_tick_independently_in_parallel()
-> Result<(), Box<dyn std::error::Error>> {
    areas_tick_independently(true).await
}

/// FINAL §5 S9: the five areas, each its own region, ticked on "their own loops" (G's tick,
/// then each region's free tick): each area's hash still equals its single-area golden.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_areas_tick_on_free_loops() -> Result<(), Box<dyn std::error::Error>> {
    let areas: Vec<_> = INDEPENDENT_AREAS
        .iter()
        .zip(0..)
        .map(|(name, k)| (scenario(name), (k * 4096, -k * 2048)))
        .collect();
    let history = run_areas_with(&areas, TICKS, false, StepMode::Free, |_, _, _| {}).await?;
    assert!(
        history
            .counts
            .iter()
            .all(|&count| count == INDEPENDENT_AREAS.len())
    );
    Ok(())
}

/// FINAL §5 S9: switching one region between lockstep-single and its own loop every 100 ticks
/// is the identity on the goldens (all six scenarios).
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_lockstep_free_switching_is_identity()
-> Result<(), Box<dyn std::error::Error>> {
    for name in [
        "redstone_clock",
        "pistons",
        "tnt_duplicator",
        "hopper_sorter",
        "fluids",
    ] {
        let scenario = scenario(name);
        run_scenario_with(&scenario, true, StepMode::Switching).await?;
    }
    Ok(())
}

/// The same with the region always on its own loop.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_single_region_free() -> Result<(), Box<dyn std::error::Error>> {
    for name in ["redstone_clock", "pistons", "hopper_sorter"] {
        let scenario = scenario(name);
        run_scenario_with(&scenario, true, StepMode::Free).await?;
    }
    Ok(())
}

/// How far the churn areas sit from the first one, in chunks (beyond the 64 chunks in which
/// a scenario hashes entities, so the TNT of one area never enters another's hash).
const CHURN_DISTANCE: i32 = 96;
/// One churn cycle, in ticks.
const CHURN_CYCLE: usize = 400;

/// Where a bot group is in its cycle: chunks from the first area along its axis. It walks in
/// from its own area (1 chunk per tick) to 20 chunks from the first area, waits, walks back,
/// and stays home while its trail expires (dead sections live 100 ticks), so the regions split.
fn churn_distance(phase: usize) -> i32 {
    let home = CHURN_DISTANCE - 4;
    let walk = (home - 20) as usize;
    match phase {
        p if p < walk => home - p as i32,
        p if p < walk + 20 => 20,
        p if p < 2 * walk + 20 => 20 + (p - walk - 20) as i32,
        _ => home,
    }
}

/// One bot group of the churn: the 3×3 chunks around its position. `tickets` places real
/// chunk-system tickets (at the footprint level, so they own their chunks without loading them
/// to full chunks); otherwise it feeds the regionizer the active-chunk edges a group of players
/// causes.
struct BotGroup {
    /// Unit step from the first area towards the group's own area.
    axis: (i32, i32),
    /// Ticks the group's cycle is ahead.
    offset: usize,
    tickets: bool,
    chunks: Vec<Vector2<i32>>,
}

impl BotGroup {
    fn walk(
        &mut self,
        world: &World,
        regions: &crate::server::regions::region::WorldRegions,
        tick: usize,
    ) {
        let d = churn_distance((tick + self.offset) % CHURN_CYCLE);
        let (cx, cz) = (self.axis.0 * d, self.axis.1 * d);
        let next: Vec<Vector2<i32>> = (-1..=1)
            .flat_map(|dx| (-1..=1).map(move |dz| Vector2::new(cx + dx, cz + dz)))
            .collect();
        let added: Vec<_> = next
            .iter()
            .filter(|c| !self.chunks.contains(c))
            .copied()
            .collect();
        let removed: Vec<_> = self
            .chunks
            .iter()
            .filter(|c| !next.contains(c))
            .copied()
            .collect();
        if self.tickets {
            let level = pumpkin_world::chunk_system::footprint::FOOTPRINT_LEVEL;
            let mut loading = world
                .level
                .chunk_loading
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for chunk in &added {
                loading.add_ticket(*chunk, level);
            }
            for chunk in &removed {
                loading.remove_ticket(*chunk, level);
            }
            loading.send_change();
        } else {
            regions.active_edges(&added, &removed, world.region_now());
        }
        self.chunks = next;
    }
}

/// FINAL §5 S7 merge/split churn with the redstone clock, the hopper sorter, the pistons and
/// the TNT duplicator, each in its own area. Three bot groups walk from the other areas to the
/// clock's area and back, at different times: the clock's region merges with each of them and
/// splits off again, so the clock (its torch history, block events, scheduled ticks) changes
/// region several times while it runs, and the bridged areas run merged with it. One group
/// uses real chunk-system tickets (the `FootprintListener` path), the others the active-chunk
/// edges. Every area keeps its single-area golden through every merge and split; the hopper
/// item total and the block entity count stay constant; no entity is ever in the world twice;
/// and the ownership checks (`panic` in debug builds) stay silent.
async fn areas_survive_merges_and_splits(
    ticks: usize,
) -> Result<RegionHistory, Box<dyn std::error::Error>> {
    let far = CHURN_DISTANCE * 16;
    let areas = vec![
        (scenario("redstone_clock"), (0, 0)),
        (scenario("hopper_sorter"), (far, 0)),
        (scenario("pistons"), (0, far)),
        (scenario("tnt_duplicator"), (-far, 0)),
    ];
    let mut groups = [
        BotGroup {
            axis: (1, 0),
            offset: 0,
            tickets: true,
            chunks: Vec::new(),
        },
        BotGroup {
            axis: (0, 1),
            offset: 130,
            tickets: false,
            chunks: Vec::new(),
        },
        BotGroup {
            axis: (-1, 0),
            offset: 260,
            tickets: false,
            chunks: Vec::new(),
        },
    ];
    let history = run_areas(&areas, ticks, false, |world, regions, tick| {
        for group in &mut groups {
            group.walk(world, regions, tick);
        }
    })
    .await?;
    assert!(
        history.merges >= 5 && history.splits >= 5,
        "merges {} splits {} counts {:?}",
        history.merges,
        history.splits,
        history.counts.iter().step_by(20).collect::<Vec<_>>()
    );
    assert!(
        history.first_area_owners.len() >= 3,
        "the clock's region changes with the merges and splits: {:?}",
        history.first_area_owners
    );
    Ok(history)
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_areas_survive_merges_and_splits() -> Result<(), Box<dyn std::error::Error>> {
    areas_survive_merges_and_splits(TICKS).await?;
    Ok(())
}

/// The hopper and piston stamps in loaded block entities that are ahead of their owning
/// region's time (FINAL §5 S10 "no future stamps"), as text.
fn future_block_entity_stamps(
    world: &World,
    regions: &crate::server::regions::region::WorldRegions,
) -> Vec<String> {
    use crate::block::entities::hopper::HopperBlockEntity;
    use crate::block::entities::piston::PistonBlockEntity;
    let mut future = Vec::new();
    for entry in &world.block_entities {
        let Some(region) = regions.region_of_chunk(*entry.key()) else {
            continue;
        };
        let rt = region.game_time();
        for entity in entry.value().values() {
            let any = entity.as_any();
            let stamp = if let Some(hopper) = any.downcast_ref::<HopperBlockEntity>() {
                hopper
                    .ticked_game_time
                    .load(std::sync::atomic::Ordering::Relaxed)
            } else if let Some(piston) = any.downcast_ref::<PistonBlockEntity>() {
                piston.last_ticked()
            } else {
                continue;
            };
            if stamp > rt {
                future.push(format!(
                    "{:?} at {:?}: {stamp} > rt {rt}",
                    entity.resource_location(),
                    entity.get_position()
                ));
            }
        }
    }
    future
}

/// FINAL §5 S10: the hopper sorter's and the pistons' regions run 2000 ticks behind the world
/// clock (the test lag stands in for S9's lagging loop) until a bot group's region merges with
/// them; the merged region runs at the later time, the block entity stamps of the lagging
/// member move with the jump (the BE shift list). Every area keeps its single-area golden
/// through the lag and from the merge tick on, no hopper or piston stamp is ever ahead of its
/// region's time, and the future-stamp detector stays silent for them.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_merge_after_a_lag_keeps_the_timing() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::server::regions::clock::future_stamp_reported;
    const LAG: i64 = 2000;
    let far = CHURN_DISTANCE * 16;
    let areas = vec![
        (scenario("redstone_clock"), (0, 0)),
        (scenario("hopper_sorter"), (far, 0)),
        (scenario("pistons"), (0, far)),
    ];
    let lagging = [
        Vector2::new(CHURN_DISTANCE, 0),
        Vector2::new(0, CHURN_DISTANCE),
    ];
    let mut groups = [
        BotGroup {
            axis: (1, 0),
            offset: 0,
            tickets: false,
            chunks: Vec::new(),
        },
        BotGroup {
            axis: (0, 1),
            offset: 130,
            tickets: false,
            chunks: Vec::new(),
        },
    ];
    let mut lags_seen = [Vec::<i64>::new(), Vec::new()];
    let mut future = Vec::new();
    let history = run_areas(&areas, TICKS, false, |world, regions, tick| {
        if tick == 0 {
            // A world older than the lag (region times stay positive, as a real lag implies;
            // the scenarios hash no absolute time).
            world
                .level_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .world_age += 3 * LAG;
            for chunk in lagging {
                let region = regions
                    .region_of_chunk(chunk)
                    .expect("a lagging area region");
                region
                    .test_lag
                    .store(LAG, std::sync::atomic::Ordering::Relaxed);
            }
            regions.sync_lockstep_clocks(world.world_clock_age());
        }
        for (chunk, seen) in lagging.iter().zip(&mut lags_seen) {
            let lag = regions.region_of_chunk(*chunk).map_or(0, |r| r.lag());
            if seen.last() != Some(&lag) {
                seen.push(lag);
            }
        }
        future.extend(future_block_entity_stamps(world, regions));
        for group in &mut groups {
            group.walk(world, regions, tick);
        }
    })
    .await?;
    assert!(history.merges >= 2, "merges {}", history.merges);
    for (seen, chunk) in lags_seen.iter().zip(lagging) {
        assert_eq!(
            seen.first(),
            Some(&LAG),
            "the area at {chunk:?} lagged first: {seen:?}"
        );
        assert_eq!(
            seen.last(),
            Some(&0),
            "the area at {chunk:?} caught up in a merge: {seen:?}"
        );
    }
    assert!(future.is_empty(), "future stamps: {future:#?}");
    assert!(!future_stamp_reported("hopper.ticked_game_time"));
    assert!(!future_stamp_reported("piston.ticked_at"));
    Ok(())
}

/// The churn for one hour of game time (FINAL §5 S7); the goldens cover the first
/// [`TICKS`], the other checks every tick. Long: run with `--ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "72000 ticks; run with --ignored"]
async fn region_areas_survive_an_hour_of_churn() -> Result<(), Box<dyn std::error::Error>> {
    let history = areas_survive_merges_and_splits(72_000).await?;
    assert!(
        history.merges >= 100 && history.splits >= 100,
        "merges {} splits {}",
        history.merges,
        history.splits
    );
    Ok(())
}

#[cfg(test)]
mod lith_bench;

#[cfg(test)]
mod lith_tests;

#[cfg(test)]
mod lith_hopper_tests;
mod lith_push_tests;
/// sandfix: blocks a piston may not move, against vanilla.
#[path = "golden_piston_immovable.rs"]
mod piston_immovable;
/// vpsand: the end portal sand duper against vanilla.
#[path = "golden_sand_dupe.rs"]
mod sand_dupe;
