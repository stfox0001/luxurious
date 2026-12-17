//! Vanilla parity tests for `FlowingFluid` (VC-4 legacy-solid infinite sources, VC-6 lava
//! spread delay).

use std::sync::Arc;

use pumpkin_data::fluid::{Falling, FlowingFluidProperties, Fluid, Level};
use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::{Block, BlockStateId, dimension::Dimension};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::world::BlockFlags;

use super::flowing_trait::FlowingFluid;
use super::lava::{FLOWING_LAVA_TEST_HOOKS, FlowingLava};
use super::water::FlowingWater;
use crate::block::fluid::FluidBehaviour;
use crate::{server::Server, world::World};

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

fn p(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

/// Like `/setblock ... strict`: no updates, no placement callbacks.
fn put(world: &Arc<World>, pos: BlockPos, spec: &str) {
    world.set_block_state(
        &pos,
        st(spec),
        BlockFlags::NOTIFY_LISTENERS
            | BlockFlags::UPDATE_KNOWN_SHAPE
            | BlockFlags::SKIP_DROPS
            | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
            | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
    );
}

/// Like a plain `/setblock`: updates and placement callbacks.
fn set(world: &Arc<World>, pos: BlockPos, spec: &str) {
    world.set_block_state(&pos, st(spec), BlockFlags::NOTIFY_ALL);
}

async fn test_world() -> (tempfile::TempDir, Arc<Server>, Arc<World>) {
    let folder = tempfile::tempdir().expect("temp dir");
    let server = crate::entity::ai::test_support::server(&folder)
        .await
        .expect("server");
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    for (rule, value) in [
        (GameRule::RandomTickSpeed, GameRuleValue::Int(0)),
        (GameRule::SpawnMobs, GameRuleValue::Bool(false)),
        (GameRule::AdvanceWeather, GameRuleValue::Bool(false)),
    ] {
        assert!(world.set_game_rule(&rule, value));
    }
    {
        let mut forced = world
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for cx in -1..=1 {
            for cz in -1..=1 {
                let chunk = Vector2::new(cx, cz);
                world
                    .level
                    .loaded_chunks
                    .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
                forced.insert(chunk);
            }
        }
    }
    (folder, server, world)
}

fn step(server: &Arc<Server>, ticks: usize) {
    for _ in 0..ticks {
        server.tick_rate_manager.tick();
        server.tick();
        server.update_tick_times(50_000_000);
    }
}

/// A 1x3 trench at y=100 (x 0..=2, z 0) in stone, with `below` under the middle.
fn trench(world: &Arc<World>, below: &str) {
    for x in -1..=3 {
        for z in -1..=1 {
            put(world, p(x, 99, z), "stone");
            put(world, p(x, 100, z), "stone");
        }
    }
    for x in 0..=2 {
        put(world, p(x, 100, 0), "air");
    }
    put(world, p(1, 99, 0), below);
    put(world, p(1, 98, 0), "air");
}

fn props(spec: &str, fluid: &'static Fluid) -> FlowingFluidProperties {
    FlowingFluidProperties::from_state_id(st(spec), fluid).expect("a fluid state")
}

fn is_source(props: Option<FlowingFluidProperties>) -> bool {
    props.is_some_and(|p| p.level == Level::L8 && p.falling == Falling::False)
}

/// VC-4: vanilla `FlowingFluid.getNewLiquid` uses the legacy `BlockState.isSolid()` for the
/// block below, so glass, leaves, slabs and stairs hold an infinite source; carpet and snow
/// (`forceSolidOff`) do not.
#[tokio::test(flavor = "multi_thread")]
async fn infinite_water_uses_legacy_is_solid_below() {
    let (_folder, _server, world) = test_world().await;
    for (below, expected) in [
        ("stone", true),
        ("glass", true),
        ("oak_leaves", true),
        ("stone_slab", true),
        ("oak_stairs", true),
        ("dirt_path", true),
        ("white_carpet", false),
        ("snow[layers=8]", false),
    ] {
        trench(&world, below);
        put(&world, p(0, 100, 0), "water");
        put(&world, p(2, 100, 0), "water");
        put(&world, p(1, 100, 0), "water[level=1]");
        let mid = p(1, 100, 0);
        let new = FlowingWater.get_new_liquid(&world, &Fluid::FLOWING_WATER, &mid);
        assert_eq!(is_source(new), expected, "getNewLiquid over {below}");
    }
}

/// VC-4 repro: two sources poured into a 1x3 trench over glass make the middle a source.
#[tokio::test(flavor = "multi_thread")]
async fn infinite_water_forms_over_glass_in_game() {
    let (_folder, server, world) = test_world().await;
    trench(&world, "glass");
    set(&world, p(0, 100, 0), "water");
    set(&world, p(2, 100, 0), "water");
    step(&server, 10);
    assert_eq!(
        world.get_block_state_id(&p(1, 100, 0)),
        Block::WATER.default_state.id,
        "the middle is a water source"
    );
}

/// VC-6: `LavaFluid.getSpreadDelay` quadruples the delay on a rise unless
/// `nextInt(4) == 0`, and only rolls when the earlier conditions hold.
#[tokio::test(flavor = "multi_thread")]
async fn lava_spread_delay_matches_vanilla() {
    let (_folder, _server, world) = test_world().await;
    let fluid = &Fluid::FLOWING_LAVA;
    let pos = p(1, 100, 0);
    trench(&world, "stone");
    let base = FlowingLava.get_flow_speed(&world);
    assert_eq!(base, 30, "overworld lava tick delay");

    let rolls = || FLOWING_LAVA_TEST_HOOKS.with(|h| h.rolls.get());
    let force = |v: Option<u32>| FLOWING_LAVA_TEST_HOOKS.with(|h| h.forced.set(v));
    let low = props("lava[level=6]", fluid);
    let high = props("lava[level=2]", fluid);
    let falling = props("lava[level=8]", fluid);

    // Rise: x4 unless the roll is 0.
    force(Some(1));
    let before = rolls();
    assert_eq!(
        FlowingLava.get_spread_delay(&world, fluid, &pos, &low, Some(&high)),
        base * 4
    );
    assert_eq!(rolls(), before + 1);
    force(Some(0));
    assert_eq!(
        FlowingLava.get_spread_delay(&world, fluid, &pos, &low, Some(&high)),
        base
    );

    // No roll at all: drop, same height, drain, falling, lava above (both heights 1.0).
    force(Some(1));
    let before = rolls();
    for (old, new) in [
        (&high, Some(&low)),
        (&high, Some(&high)),
        (&low, None),
        (&low, Some(&falling)),
        (&falling, Some(&high)),
    ] {
        assert_eq!(
            FlowingLava.get_spread_delay(&world, fluid, &pos, old, new),
            base
        );
    }
    put(&world, p(1, 101, 0), "lava");
    assert_eq!(
        FlowingLava.get_spread_delay(&world, fluid, &pos, &low, Some(&high)),
        base
    );
    assert_eq!(rolls(), before, "the roll is short-circuited");
    force(None);

    // Water keeps the plain tick delay.
    let w = &Fluid::FLOWING_WATER;
    assert_eq!(
        FlowingWater.get_spread_delay(
            &world,
            w,
            &pos,
            &props("water[level=6]", w),
            Some(&props("water[level=1]", w))
        ),
        FlowingWater.get_flow_speed(&world)
    );
}

/// VC-6 in the tick: the level rise rolls the x4 delay, but vanilla's `setBlockAndUpdate`
/// runs `LiquidBlock.onPlace` first, which queues the tick at the flow speed; the x4 tick is
/// then dropped as a duplicate. So the next tick still comes 30 ticks later.
#[tokio::test(flavor = "multi_thread")]
async fn lava_rise_keeps_the_on_place_tick() {
    let (_folder, server, world) = test_world().await;
    let fluid = &Fluid::FLOWING_LAVA;
    trench(&world, "stone");
    put(&world, p(2, 100, 0), "stone");
    put(&world, p(0, 100, 0), "lava");
    let pos = p(1, 100, 0);
    put(&world, pos, "lava[level=6]");

    FLOWING_LAVA_TEST_HOOKS.with(|h| h.forced.set(Some(1)));
    let before = FLOWING_LAVA_TEST_HOOKS.with(|h| h.rolls.get());
    FlowingLava.on_scheduled_tick(&world, fluid, &pos);
    let after = FLOWING_LAVA_TEST_HOOKS.with(|h| h.rolls.get());
    FLOWING_LAVA_TEST_HOOKS.with(|h| h.forced.set(None));

    assert_eq!(after, before + 1, "the rise rolled getSpreadDelay");
    assert_eq!(world.get_block_state_id(&pos), st("lava[level=2]"));
    assert!(world.is_fluid_tick_scheduled(&pos, fluid));
    step(&server, 31);
    assert!(
        !world.is_fluid_tick_scheduled(&pos, fluid),
        "the onPlace tick at 30 ran, the x4 tick (120) was never queued"
    );
}

/// Vanilla `FlowingFluid.tick` schedules the self tick with `fluidState.getType()` of the new
/// state. A new source is still water, the same type `LiquidBlock.onPlace` queued, so there is
/// only one tick; a second one keyed by flowing water would run the source twice.
#[tokio::test(flavor = "multi_thread")]
async fn new_source_in_tick_queues_one_still_water_tick() {
    let (_folder, _server, world) = test_world().await;
    trench(&world, "stone");
    put(&world, p(0, 100, 0), "water");
    put(&world, p(2, 100, 0), "water");
    let mid = p(1, 100, 0);
    put(&world, mid, "water[level=1]");

    FlowingWater.on_scheduled_tick(&world, &Fluid::FLOWING_WATER, &mid);

    assert_eq!(
        world.get_block_state_id(&mid),
        Block::WATER.default_state.id
    );
    assert!(world.is_fluid_tick_scheduled(&mid, &Fluid::WATER));
    assert!(
        !world.is_fluid_tick_scheduled(&mid, &Fluid::FLOWING_WATER),
        "no second tick keyed by flowing water"
    );
}
