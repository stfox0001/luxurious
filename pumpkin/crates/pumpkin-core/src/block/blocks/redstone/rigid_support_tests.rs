//! VC-1: rails, repeaters, comparators and pressure plates need `SupportType.RIGID` below
//! (`Block.canSupportRigidBlock`, `DiodeBlock.canSurviveOn`), not a full top face, so they
//! stay on a hopper, cauldron or composter and drop off leaves or a bottom slab.

use std::sync::Arc;

use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::{Block, BlockStateId, dimension::Dimension};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::world::BlockFlags;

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

const COMPONENTS: [&str; 7] = [
    "rail",
    "powered_rail",
    "detector_rail",
    "activator_rail",
    "repeater",
    "comparator",
    "stone_pressure_plate",
];

/// Puts every component on `support` (one column each along x), then gives each a side
/// neighbour update and a shape update from below (the support is set again with updates),
/// and returns which components are still there.
async fn survivors(support: &str, support_again: &str) -> Vec<&'static str> {
    let (_folder, server, world) = test_world().await;
    for (i, _) in COMPONENTS.iter().enumerate() {
        let x = i as i32 * 3;
        put(&world, BlockPos::new(x, 0, 0), "stone");
        put(&world, BlockPos::new(x, 1, 0), support);
    }
    for (i, component) in COMPONENTS.iter().enumerate() {
        put(&world, BlockPos::new(i as i32 * 3, 2, 0), component);
    }
    for (i, _) in COMPONENTS.iter().enumerate() {
        let x = i as i32 * 3;
        // Neighbour update from the side (v5 #1 repro).
        world.set_block_state(
            &BlockPos::new(x + 1, 2, 0),
            st("stone"),
            BlockFlags::NOTIFY_ALL,
        );
        world.flush_block_updates();
        // Shape update from below.
        world.set_block_state(
            &BlockPos::new(x, 1, 0),
            st(support_again),
            BlockFlags::NOTIFY_ALL,
        );
        world.flush_block_updates();
    }
    step(&server, 4);
    let left = COMPONENTS
        .iter()
        .enumerate()
        .filter(|(i, component)| {
            world.get_block(&BlockPos::new(*i as i32 * 3, 2, 0)).name == **component
        })
        .map(|(_, component)| *component)
        .collect();
    server.shutdown().await;
    left
}

#[tokio::test(flavor = "multi_thread")]
async fn components_stay_on_a_hopper() {
    assert_eq!(
        survivors("hopper[facing=down]", "hopper[facing=north]").await,
        COMPONENTS
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn components_stay_on_a_cauldron_and_a_composter() {
    assert_eq!(
        survivors("cauldron", "water_cauldron[level=1]").await,
        COMPONENTS
    );
    assert_eq!(
        survivors("composter", "composter[level=1]").await,
        COMPONENTS
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn components_drop_off_a_bottom_slab_and_leaves() {
    // Pressure plates also take `canSupportCenter`, which neither gives.
    assert!(
        survivors("oak_slab[type=bottom]", "spruce_slab[type=bottom]")
            .await
            .is_empty()
    );
    assert!(
        survivors(
            "oak_leaves[persistent=true]",
            "birch_leaves[persistent=true]"
        )
        .await
        .is_empty()
    );
}
