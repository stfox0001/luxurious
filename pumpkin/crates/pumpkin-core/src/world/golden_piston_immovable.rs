//! sandfix: what a piston may not move, against vanilla 26.3.
//!
//! Vanilla `PistonBaseBlock.isPushable`: push reaction `IMMOVEABLE` (obsidian, crying obsidian,
//! the anvils, grindstone, lodestone, respawn anchor, reinforced deepslate, ...) and any block
//! with a block entity (signs, banners, shelves, chests, copper chests, spawners, hoppers,
//! ...) refuse, so the piston does not extend. A local vanilla 26.3 server
//! (`pk/sandtest/probe_piston.py`, log `D:/mcmod_build/lux_sand/probe_v.log`): a piston facing
//! up under obsidian, under stone with a birch sign on it and under a white banner does not
//! extend; under scaffolding (popped) it does.

use super::*;
use crate::block::blocks::piston::piston::PistonBlock;
use pumpkin_data::BlockDirection;

/// The blocks whose 26.3 push reaction is `IMMOVEABLE` (`assets/blocks.json`), without the
/// pistons (a retracted piston is pushed, vanilla checks them before the reaction).
const IMMOVEABLE: [&str; 15] = [
    "anvil",
    "barrier",
    "chipped_anvil",
    "crying_obsidian",
    "damaged_anvil",
    "end_gateway",
    "end_portal",
    "grindstone",
    "lodestone",
    "moving_piston",
    "nether_portal",
    "obsidian",
    "piston_head",
    "reinforced_deepslate",
    "respawn_anchor",
];

/// Block entity blocks (push reaction `PUSH_PULL`) whose names are not block entity type names
/// (the old check let them move), and a few whose names are.
const WITH_BLOCK_ENTITY: [&str; 14] = [
    "birch_wall_sign",
    "oak_sign",
    "oak_hanging_sign",
    "white_banner",
    "white_wall_banner",
    "oak_wall_hanging_sign",
    "bee_nest",
    "oak_shelf",
    "copper_chest",
    "spawner",
    "soul_campfire",
    "chest",
    "hopper",
    "furnace",
];

#[tokio::test(flavor = "multi_thread")]
async fn golden_piston_refuses_immoveable_and_block_entity_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 1);
    let pos = at(0, 100, 0);
    let movable = |name: &str| {
        let block = Block::from_registry_key(name).unwrap_or_else(|| panic!("{name}"));
        PistonBlock::is_movable(
            &world,
            &pos,
            block,
            block.default_state,
            BlockDirection::Up,
            true,
            BlockDirection::Up,
        )
    };
    for name in IMMOVEABLE.iter().chain(&WITH_BLOCK_ENTITY) {
        assert!(!movable(name), "{name} must not move");
    }
    // `POPPED` comes before the block entity check in vanilla: heads, shulker boxes, suspicious
    // sand and decorated pots are destroyed by the push, so they count as movable.
    for name in [
        "player_head",
        "white_shulker_box",
        "suspicious_sand",
        "decorated_pot",
        "stone",
        "sand",
        "white_concrete_powder",
        "slime_block",
        "observer",
    ] {
        assert!(movable(name), "{name} moves");
    }
    // Every state: `IMMOVEABLE` is `Block` (not the entity-only `Ignore`), and the block entity
    // check reads the state.
    for name in IMMOVEABLE {
        let block = Block::from_registry_key(name).unwrap_or_else(|| panic!("{name}"));
        for state in block.states {
            assert_eq!(
                state.piston_behavior,
                pumpkin_data::block_state::PistonBehavior::Block,
                "{name}"
            );
        }
    }
    for name in WITH_BLOCK_ENTITY {
        let block = Block::from_registry_key(name).unwrap_or_else(|| panic!("{name}"));
        for state in block.states {
            assert!(
                crate::block::entities::has_block_block_entity(state),
                "{name}"
            );
        }
    }
    // The piston base has no block entity, although `piston` is a block entity type name.
    assert!(!crate::block::entities::has_block_block_entity(
        Block::PISTON.default_state
    ));
    server.shutdown().await;
    Ok(())
}

/// The vanilla probe: pistons facing up, powered from below, under obsidian, under stone with a
/// birch sign on top, under a white banner (none extends), and under stone (extends).
#[tokio::test(flavor = "multi_thread")]
async fn golden_piston_does_not_push_obsidian_signs_or_banners()
-> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 1);
    let cases: [(i32, &[&str]); 4] = [
        (0, &["obsidian"]),
        (4, &["stone", "birch_sign"]),
        (8, &["white_banner"]),
        (12, &["stone"]),
    ];
    for &(x, stack) in &cases {
        put(&world, (x, 100, 0), "piston[facing=up]");
        for (dy, spec) in stack.iter().enumerate() {
            put(&world, (x, 101 + dy as i32, 0), spec);
        }
    }
    world.flush_block_updates();
    step(&server);
    for &(x, _) in &cases {
        put(&world, (x, 99, 0), "redstone_block");
    }
    for _ in 0..10 {
        step(&server);
    }
    let block = |x, y| world.get_block(&at(x, y, 0)).name;
    assert_eq!(block(0, 101), "obsidian");
    assert_eq!((block(4, 101), block(4, 102)), ("stone", "birch_sign"));
    assert_eq!(block(8, 101), "white_banner");
    assert_eq!((block(12, 101), block(12, 102)), ("piston_head", "stone"));
    for x in [0, 4, 8] {
        assert_eq!(block(x, 100), "piston", "x {x}: not extended");
    }
    server.shutdown().await;
    Ok(())
}

/// The owner's End-side TNT duper (`sand duper The_End`, schematic x 9, y 10, z 7..12): a piston
/// pushes a line north whose dead coral wall fan hangs on the block behind it. The moved blocks
/// arrive front first, so the fan's moving piston finishes while its support is still a moving
/// piston at progress 1; vanilla's `isFaceSturdy` of a moving piston is its block entity's
/// shape (the arrived block), so the fan stays (local vanilla 26.3, `pk/sandtest/probe_tnt.py`,
/// `D:/mcmod_build/lux_sand/ptnt_vs.log` tick 17). Luxurious broke the fan off, so the duper
/// lost its fan on the first reset and never lit TNT again.
#[tokio::test(flavor = "multi_thread")]
async fn golden_piston_keeps_a_wall_fan_whose_support_arrives_after_it()
-> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 1);
    fill(&world, (-1, 99, -3), (1, 99, 5), "stone");
    put_strict(&world, (0, 100, 0), "tnt");
    put_strict(
        &world,
        (0, 100, 1),
        "dead_bubble_coral_wall_fan[facing=north]",
    );
    put_strict(&world, (0, 100, 2), "redstone_block");
    put_strict(&world, (0, 100, 3), "piston[facing=north]");
    world.flush_block_updates();
    step(&server);
    put(&world, (0, 100, 4), "redstone_block");
    for _ in 0..6 {
        step(&server);
    }
    let block = |z| world.get_block(&at(0, 100, z)).name;
    assert_eq!(
        (block(-1), block(0), block(1), block(2)),
        (
            "tnt",
            "dead_bubble_coral_wall_fan",
            "redstone_block",
            "piston_head"
        ),
        "the line moved one north with its fan"
    );
    server.shutdown().await;
    Ok(())
}
