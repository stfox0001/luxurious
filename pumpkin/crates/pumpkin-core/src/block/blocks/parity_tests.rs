//! Regression tests for block behaviour that differed from vanilla (`FireBlock`, `SpongeBlock`,
//! `ScaffoldingBlock`, the update flags of growing plants).

use std::sync::Arc;

use pumpkin_data::block_properties::ScaffoldingLikeProperties;
use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::{Block, BlockStateId, dimension::Dimension};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::fire::fire::FireBlock;
use crate::block::blocks::plant::cocoa::CocoaBlock;
use crate::block::blocks::plant::sapling::SaplingBlock;
use crate::block::blocks::plant::sugar_cane::SugarCaneBlock;
use crate::block::blocks::scaffolding::ScaffoldingBlock;
use crate::block::blocks::sponge::SpongeBlock;
use crate::block::{BlockBehaviour, BonemealArgs, OnScheduledTickArgs, RandomTickArgs};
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

fn fire_tick(world: &Arc<World>, pos: BlockPos) {
    FireBlock.on_scheduled_tick(OnScheduledTickArgs {
        world,
        block: &Block::FIRE,
        position: &pos,
    });
}

fn stone_floor(world: &Arc<World>) {
    for x in -4..=4 {
        for z in -4..=4 {
            put(world, p(x, 0, z), "stone");
        }
    }
}

fn spread_everywhere(world: &World) {
    assert!(world.set_game_rule(
        &GameRule::FireSpreadRadiusAroundPlayer,
        GameRuleValue::Int(-1)
    ));
}

/// Vanilla wraps the whole fire tick in `canSpreadFireAround`: with the default radius and no
/// player online a fire neither ages nor burns anything.
#[tokio::test(flavor = "multi_thread")]
async fn fire_without_a_player_near_stays_as_it_is() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    put(&world, p(0, 1, 0), "fire");
    put(&world, p(1, 1, 0), "oak_planks");
    let fire = world.get_block_state_id(&p(0, 1, 0));
    for _ in 0..300 {
        fire_tick(&world, p(0, 1, 0));
    }
    assert_eq!(world.get_block_state_id(&p(0, 1, 0)), fire);
    assert_eq!(world.get_block(&p(1, 1, 0)), &Block::OAK_PLANKS);
    server.shutdown().await;
}

/// A fire with nothing flammable around it returns right after the fuel check (vanilla), so
/// it never ignites the air below a block of wool higher up.
#[tokio::test(flavor = "multi_thread")]
async fn fire_without_fuel_never_spreads() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    spread_everywhere(&world);
    put(&world, p(0, 4, 0), "white_wool");
    for _ in 0..600 {
        put(&world, p(0, 1, 0), "fire");
        fire_tick(&world, p(0, 1, 0));
        for x in -1..=1 {
            for y in 1..=5 {
                for z in -1..=1 {
                    if (x, y, z) != (0, 1, 0) {
                        assert_ne!(
                            world.get_block(&p(x, y, z)),
                            &Block::FIRE,
                            "fire at {x} {y} {z}"
                        );
                    }
                }
            }
        }
    }
    assert_eq!(world.get_block(&p(0, 4, 0)), &Block::WHITE_WOOL);
    server.shutdown().await;
}

/// `checkBurnOut` removes the TNT again after it may have placed a fire there: a burnt TNT
/// always leaves air.
#[tokio::test(flavor = "multi_thread")]
async fn burnt_tnt_never_leaves_a_fire() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    spread_everywhere(&world);
    let mut burnt = 0;
    for _ in 0..2000 {
        if burnt == 40 {
            break;
        }
        put(&world, p(0, 1, 0), "fire");
        put(&world, p(1, 1, 0), "tnt");
        fire_tick(&world, p(0, 1, 0));
        let at_tnt = world.get_block(&p(1, 1, 0));
        if at_tnt != &Block::TNT {
            burnt += 1;
            assert_eq!(at_tnt, &Block::AIR, "a burnt TNT left {}", at_tnt.name);
        }
    }
    assert_eq!(burnt, 40, "the TNT should burn now and then");
    server.shutdown().await;
}

/// The sponge takes the water out of waterlogged blocks and removes kelp and seagrass
/// (vanilla `BucketPickup` and the plant branch).
#[tokio::test(flavor = "multi_thread")]
async fn sponge_takes_waterlogged_blocks_and_water_plants() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    put(&world, p(0, 1, 0), "sponge");
    put(&world, p(1, 1, 0), "oak_slab[waterlogged=true]");
    put(&world, p(-1, 1, 0), "seagrass");
    put(&world, p(0, 1, 1), "water");
    put(&world, p(2, 1, 0), "water");
    // Vanilla skips a waterlogged barrier and does not search through it.
    put(&world, p(0, 1, -1), "barrier[waterlogged=true]");
    put(&world, p(0, 1, -2), "water");
    assert!(SpongeBlock::absorb_water(&world, &p(0, 1, 0)));
    assert_eq!(
        world.get_block_state_id(&p(0, 1, -1)),
        st("barrier[waterlogged=true]")
    );
    assert_eq!(world.get_block(&p(0, 1, -2)), &Block::WATER);
    assert_eq!(
        world.get_block_state_id(&p(1, 1, 0)),
        st("oak_slab[waterlogged=false]")
    );
    assert_eq!(world.get_block(&p(-1, 1, 0)), &Block::AIR);
    assert_eq!(world.get_block(&p(0, 1, 1)), &Block::AIR);
    // Reached through the slab.
    assert_eq!(world.get_block(&p(2, 1, 0)), &Block::AIR);
    assert_eq!(world.get_block(&p(0, 1, 0)), &Block::WET_SPONGE);
    server.shutdown().await;
}

/// The reach of a sponge is the path length through water (6), not the straight distance.
#[tokio::test(flavor = "multi_thread")]
async fn sponge_reach_follows_the_water() {
    let (_folder, server, world) = test_world().await;
    let channel = [
        p(1, 1, 0),
        p(2, 1, 0),
        p(3, 1, 0),
        p(3, 1, 1),
        p(3, 1, 2),
        p(3, 1, 3),
        p(2, 1, 3),
        p(1, 1, 3),
        p(0, 1, 3),
    ];
    put(&world, p(0, 1, 0), "sponge");
    for pos in channel {
        put(&world, pos, "water");
    }
    assert!(SpongeBlock::absorb_water(&world, &p(0, 1, 0)));
    for (i, pos) in channel.iter().enumerate() {
        let expected = if i < 6 { &Block::AIR } else { &Block::WATER };
        assert_eq!(world.get_block(pos), expected, "channel block {i}");
    }
    server.shutdown().await;
}

/// Vanilla `getDistance` starts from the scaffolding below and still takes a closer one beside.
#[tokio::test(flavor = "multi_thread")]
async fn scaffolding_takes_a_closer_neighbour_over_the_one_below() {
    let (_folder, server, world) = test_world().await;
    put(&world, p(0, 1, 0), "scaffolding[distance=3]");
    put(&world, p(1, 2, 0), "scaffolding[distance=0]");
    assert_eq!(
        ScaffoldingBlock::get_distance(world.as_ref(), &p(0, 2, 0)),
        1
    );
    put(&world, p(1, 2, 0), "air");
    assert_eq!(
        ScaffoldingBlock::get_distance(world.as_ref(), &p(0, 2, 0)),
        3
    );
    let _ = ScaffoldingLikeProperties::default(&Block::SCAFFOLDING);
    server.shutdown().await;
}

/// A quasi-connected piston at the origin: powered through the block above it, but it only
/// notices when a neighbour update reaches it. Returns whether it extended after `change`.
async fn qc_piston_moves(change: impl FnOnce(&Arc<World>)) -> bool {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    put(&world, p(0, 1, 0), "piston[facing=north]");
    put(&world, p(0, 3, 0), "redstone_block");
    change(&world);
    world.flush_block_updates();
    step(&server, 4);
    let moved = world.get_block_state_id(&p(0, 1, 0)) != st("piston[facing=north]");
    server.shutdown().await;
    moved
}

#[tokio::test(flavor = "multi_thread")]
async fn a_neighbour_update_does_move_the_qc_piston() {
    // The control: the setup does react to an update.
    assert!(
        qc_piston_moves(|world| {
            world.set_block_state(&p(1, 1, 0), st("stone"), BlockFlags::NOTIFY_ALL);
        })
        .await
    );
}

/// Vanilla grows cocoa with flags 2: no neighbour update.
#[tokio::test(flavor = "multi_thread")]
async fn growing_cocoa_does_not_update_its_neighbours() {
    assert!(
        !qc_piston_moves(|world| {
            put(world, p(2, 1, 0), "jungle_log");
            put(world, p(1, 1, 0), "cocoa[facing=east,age=0]");
            CocoaBlock.perform_bonemeal(BonemealArgs {
                world,
                block: &Block::COCOA,
                position: &p(1, 1, 0),
                state_id: world.get_block_state_id(&p(1, 1, 0)),
            });
            assert_eq!(
                world.get_block_state_id(&p(1, 1, 0)),
                st("cocoa[facing=east,age=1]")
            );
        })
        .await
    );
}

/// Vanilla ages sugar cane with flags 260: no neighbour update.
#[tokio::test(flavor = "multi_thread")]
async fn aging_sugar_cane_does_not_update_its_neighbours() {
    assert!(
        !qc_piston_moves(|world| {
            // Held up, or the shape update would let the sand fall and break the cane.
            put(world, p(1, -1, 0), "stone");
            put(world, p(1, 0, 0), "sand");
            put(world, p(2, 0, 0), "water");
            put(world, p(1, 1, 0), "sugar_cane[age=0]");
            SugarCaneBlock.random_tick(RandomTickArgs {
                world,
                block: &Block::SUGAR_CANE,
                position: &p(1, 1, 0),
            });
            assert_eq!(
                world.get_block_state_id(&p(1, 1, 0)),
                st("sugar_cane[age=1]")
            );
        })
        .await
    );
}

/// Vanilla moves a sapling to stage 1 with flags 260: no neighbour update.
#[tokio::test(flavor = "multi_thread")]
async fn a_sapling_stage_does_not_update_its_neighbours() {
    assert!(
        !qc_piston_moves(|world| {
            put(world, p(1, 0, 0), "dirt");
            put(world, p(1, 1, 0), "oak_sapling[stage=0]");
            SaplingBlock::advance_tree(
                world,
                &p(1, 1, 0),
                &Block::OAK_SAPLING,
                world.get_block_state_id(&p(1, 1, 0)),
            );
            assert_eq!(
                world.get_block_state_id(&p(1, 1, 0)),
                st("oak_sapling[stage=1]")
            );
        })
        .await
    );
}

/// `SimpleWaterloggedBlock.pickupBlock`: a drained block that cannot stay without its water (a
/// small dripleaf on dirt) is destroyed; the upper half goes with it, and is not put back by
/// its own snapshot. On clay the dripleaf only loses its water.
#[tokio::test(flavor = "multi_thread")]
async fn sponge_destroys_a_drained_block_that_cannot_stay() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    put(&world, p(1, 0, 0), "dirt");
    put(
        &world,
        p(1, 1, 0),
        "small_dripleaf[half=lower,waterlogged=true]",
    );
    put(
        &world,
        p(1, 2, 0),
        "small_dripleaf[half=upper,waterlogged=true]",
    );
    put(&world, p(-1, 0, 0), "clay");
    put(
        &world,
        p(-1, 1, 0),
        "small_dripleaf[half=lower,waterlogged=true]",
    );
    put(
        &world,
        p(-1, 2, 0),
        "small_dripleaf[half=upper,waterlogged=true]",
    );
    put(&world, p(0, 1, 0), "sponge");
    assert!(SpongeBlock::absorb_water(&world, &p(0, 1, 0)));
    assert_eq!(world.get_block(&p(1, 1, 0)), &Block::AIR);
    assert_eq!(world.get_block(&p(1, 2, 0)), &Block::AIR);
    assert_eq!(
        world.get_block_state_id(&p(-1, 1, 0)),
        st("small_dripleaf[half=lower,waterlogged=false]")
    );
    assert_eq!(
        world.get_block_state_id(&p(-1, 2, 0)),
        st("small_dripleaf[half=upper,waterlogged=false]")
    );
    assert_eq!(world.get_block(&p(0, 1, 0)), &Block::WET_SPONGE);
    server.shutdown().await;
}

/// Vanilla 26.3 `IceBlock.playerDestroy`: the ice becomes water only above a block of
/// `#ice_melts_when_destroyed_above` or a liquid, and a tool with an enchantment of
/// `#prevents_ice_melting` keeps it from melting.
#[tokio::test(flavor = "multi_thread")]
async fn broken_ice_melts_only_above_the_blocks_of_the_tag() {
    use pumpkin_data::tag::{self, Taggable};
    let (_folder, server, world) = test_world().await;
    let player = server
        .spawn_simulated_player(
            &world,
            "Icebreaker",
            pumpkin_util::math::vector3::Vector3::new(0.5, 10.0, 0.5),
            pumpkin_util::GameMode::Survival,
        )
        .await
        .expect("a player");
    let below = [
        "stone",
        "white_carpet",
        "snow",
        "scaffolding",
        "ladder[facing=north]",
        "torch",
        "oak_leaves",
        "cobweb",
        "water",
        "oak_slab",
        "oak_fence",
    ];
    for (i, spec) in below.iter().enumerate() {
        let x = i as i32 - 5;
        // Ground below, and something the ladder can hang on.
        put(&world, p(x, 0, 0), "stone");
        put(&world, p(x, 1, 1), "stone");
        put(&world, p(x, 1, 0), spec);
        put(&world, p(x, 2, 0), "ice");
        assert!(player.break_block(&p(x, 2, 0)).expect("a break"));
        let block = st(spec).to_block();
        let melts = block.has_tag(&tag::Block::MINECRAFT_ICE_MELTS_WHEN_DESTROYED_ABOVE)
            || pumpkin_data::BlockState::from_id(st(spec)).is_liquid();
        let expected = if melts { &Block::WATER } else { &Block::AIR };
        assert_eq!(world.get_block(&p(x, 2, 0)), expected, "ice above {spec}");
    }
    // Silk touch is in #prevents_ice_melting.
    let mut pick =
        pumpkin_data::item_stack::ItemStack::new(1, &pumpkin_data::item::Item::DIAMOND_PICKAXE);
    pick.enchant(&pumpkin_data::Enchantment::SILK_TOUCH, 1);
    player
        .set_held_item(pumpkin_util::Hand::Right, pick)
        .expect("a pickaxe");
    put(&world, p(8, 1, 0), "stone");
    put(&world, p(8, 2, 0), "ice");
    assert!(player.break_block(&p(8, 2, 0)).expect("a break"));
    assert_eq!(world.get_block(&p(8, 2, 0)), &Block::AIR);
    server.shutdown().await;
}

/// A sponge corner-on above a dripleaf on dirt in a pool (checked on a vanilla 26.3 server):
/// both halves go. The first change wakes the sponge, a nested absorb drains the rest, and the
/// outer absorb must not put its stale dry upper half back.
#[tokio::test(flavor = "multi_thread")]
async fn sponge_beside_a_dripleaf_in_a_pool_takes_both_halves() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    for x in -1..=1 {
        for y in 1..=3 {
            for z in -1..=1 {
                put(&world, p(x, y, z), "water");
            }
        }
    }
    put(&world, p(0, 0, 0), "dirt");
    put(
        &world,
        p(0, 1, 0),
        "small_dripleaf[half=lower,waterlogged=true]",
    );
    put(
        &world,
        p(0, 2, 0),
        "small_dripleaf[half=upper,waterlogged=true]",
    );
    put(&world, p(1, 3, 1), "sponge");
    assert!(SpongeBlock::absorb_water(&world, &p(1, 3, 1)));
    assert_eq!(world.get_block(&p(0, 1, 0)), &Block::AIR);
    assert_eq!(world.get_block(&p(0, 2, 0)), &Block::AIR);
    server.shutdown().await;
}

/// A sponge in a big pool drains exactly the 65 blocks a vanilla 26.3 server drains (recorded
/// there): the first change wakes the sponge, the nested absorb does the work, and the outer
/// one stops instead of draining what is left of its own snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn sponge_in_a_big_pool_drains_what_vanilla_drains() {
    let (_folder, server, world) = test_world().await;
    stone_floor(&world);
    for x in -4..=4 {
        for y in 1..=3 {
            for z in -4..=4 {
                put(&world, p(x, y, z), "water");
            }
        }
    }
    put(&world, p(0, 3, 0), "sponge");
    let vanilla: &[(i32, i32, i32)] = &[
        (-3, 3, -1),
        (-3, 3, 0),
        (-2, 2, -1),
        (-2, 2, 0),
        (-2, 2, 1),
        (-2, 3, -2),
        (-2, 3, -1),
        (-2, 3, 0),
        (-2, 3, 1),
        (-1, 1, -1),
        (-1, 1, 0),
        (-1, 1, 1),
        (-1, 2, -2),
        (-1, 2, -1),
        (-1, 2, 0),
        (-1, 2, 1),
        (-1, 2, 2),
        (-1, 3, -3),
        (-1, 3, -2),
        (-1, 3, -1),
        (-1, 3, 0),
        (-1, 3, 1),
        (-1, 3, 2),
        (0, 1, -2),
        (0, 1, -1),
        (0, 1, 0),
        (0, 1, 1),
        (0, 1, 2),
        (0, 2, -3),
        (0, 2, -2),
        (0, 2, -1),
        (0, 2, 0),
        (0, 2, 1),
        (0, 2, 2),
        (0, 2, 3),
        (0, 3, -4),
        (0, 3, -3),
        (0, 3, -2),
        (0, 3, -1),
        (0, 3, 1),
        (0, 3, 2),
        (0, 3, 3),
        (1, 1, -1),
        (1, 1, 0),
        (1, 1, 1),
        (1, 2, -2),
        (1, 2, -1),
        (1, 2, 0),
        (1, 2, 1),
        (1, 2, 2),
        (1, 3, -3),
        (1, 3, -2),
        (1, 3, -1),
        (1, 3, 0),
        (1, 3, 1),
        (1, 3, 2),
        (2, 2, -1),
        (2, 2, 0),
        (2, 2, 1),
        (2, 3, -2),
        (2, 3, -1),
        (2, 3, 0),
        (2, 3, 1),
        (3, 3, -1),
        (3, 3, 0),
    ];
    assert!(SpongeBlock::absorb_water(&world, &p(0, 3, 0)));
    let mut drained = Vec::new();
    for x in -4..=4 {
        for y in 1..=3 {
            for z in -4..=4 {
                if world.get_block(&p(x, y, z)) == &Block::AIR {
                    drained.push((x, y, z));
                }
            }
        }
    }
    assert_eq!(drained, vanilla);
    assert_eq!(world.get_block(&p(0, 3, 0)), &Block::WET_SPONGE);
    server.shutdown().await;
}

/// Vanilla `IceBlock.melt` sends `block_destroy` (a sculk sensor hears ice melt).
#[tokio::test(flavor = "multi_thread")]
async fn melting_ice_sends_the_block_destroy_game_event() {
    use std::sync::Mutex;
    type Record = Vec<(String, pumpkin_util::math::vector3::Vector3<f64>)>;
    struct Heard(Arc<Mutex<Record>>);
    impl
        crate::plugin::EventRwHandler<
            crate::plugin::api::events::world::generic_game::GenericGameEvent,
        > for Heard
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut crate::plugin::api::events::world::generic_game::GenericGameEvent,
        ) -> crate::plugin::BoxFuture<'a, ()> {
            Box::pin(async move {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((event.event_key.clone(), event.position));
            })
        }
    }
    let (_folder, server, world) = test_world().await;
    let heard = Arc::new(Mutex::new(Vec::new()));
    server.plugin_manager.register_blocking(
        Arc::new(Heard(heard.clone())),
        crate::plugin::EventPriority::Normal,
        None,
    );
    stone_floor(&world);
    put(&world, p(0, 1, 0), "ice");
    crate::block::blocks::ice::melt(&world, &p(0, 1, 0));
    assert_eq!(world.get_block(&p(0, 1, 0)), &Block::WATER);
    let heard = heard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        heard.iter().any(|(key, pos)| key.ends_with("block_destroy")
            && (pos.x - 0.5).abs() < 1e-9
            && (pos.y - 1.5).abs() < 1e-9
            && (pos.z - 0.5).abs() < 1e-9),
        "heard {heard:?}"
    );
    server.shutdown().await;
}

/// Issue 4940: a block entity left on another block read the properties of its own block there,
/// which ended the server. Vanilla does not tick it.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_entity_on_a_wrong_block_does_not_tick() {
    use crate::block::entities::{
        create_block_entity_for_state, daylight_detector::DaylightDetectorBlockEntity, fits_state,
    };

    let (_folder, server, world) = test_world().await;
    put(&world, p(0, 1, 0), "grass_block");
    world.add_block_entity(Arc::new(DaylightDetectorBlockEntity::new(p(0, 1, 0))));
    put(&world, p(1, 1, 0), "daylight_detector");
    // Every 20 ticks a detector looks at the sky.
    step(&server, 45);
    assert!(world.get_block_entity(&p(0, 1, 0)).is_some());
    assert_eq!(world.get_block_state_id(&p(0, 1, 0)), st("grass_block"));

    // No kind of block entity is refused on its own block.
    for id in (0..).map_while(BlockStateId::new) {
        if let Some(block_entity) = create_block_entity_for_state(id, p(0, 1, 0)) {
            let name = block_entity.resource_location();
            let block = Block::from_state_id(id).name;
            assert!(fits_state(name, id.to_state()), "{name} on {block}");
        }
    }
}
