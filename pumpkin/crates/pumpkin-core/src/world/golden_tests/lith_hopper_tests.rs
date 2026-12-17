//! Hopper sleeping (`pumpkin_util::lith::HOPPER_SLEEPING`, Lithium `block.hopper` and
//! `world.block_entity_ticking.sleeping.hopper`): hopper machines run with the optimisations off
//! and on, in global and region scope, and must give the same world hash after every tick. The
//! optimised runs must also have put hoppers to sleep and woken them again, so the comparison
//! is not vacuous. The golden machines (hopper sorter, TNT duplicator, ...) are compared in
//! `lith_tests` with every switch, this one included.
//!
//! Further: a hopper woken from a chain that borrowed its region (the S8 path) moves its item
//! in the same tick as without sleeping, also when the write races its tick; a chunk stamp, a
//! chunk loaded through the chunk system, a real region merge and split, and a plugin that starts
//! listening wake it.

use std::{cell::Cell, collections::BTreeMap, sync::Arc};

use pumpkin_data::{dimension::Dimension, entity::EntityType, item::Item};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};

use super::lith_tests::{AllOn, drop_item};
use super::{
    Area, Mask, Scenario, StepMode, assert_one_region, at, enable_one_region, fill, hash_world,
    load_chunks, no_action, put, put_strict, quiet_rules, set_items, step_in,
};
use crate::block::entities::OwnSleep;
use crate::block::entities::hopper::HopperBlockEntity;
use crate::world::World;
use crate::world::probe::LITH_SWITCHES as SWITCHES;

thread_local! {
    /// Whether the run on this thread is the optimised one, for the check messages.
    static OPTIMISED: Cell<bool> = const { Cell::new(false) };
}

/// Sleep statistics of one run.
#[derive(Debug, Default)]
struct Sleeps {
    /// Most hoppers asleep after one tick.
    most: usize,
    /// Hoppers that were asleep after one tick and awake after the next.
    wakes: usize,
    /// The same for furnaces.
    most_furnaces: usize,
    furnace_wakes: usize,
}

/// The sleep of a furnace, blast furnace or smoker.
fn cooker_sleep(entity: &dyn std::any::Any) -> Option<&OwnSleep> {
    use crate::block::entities::{
        blasting_furnace::BlastingFurnaceBlockEntity, furnace::FurnaceBlockEntity,
        smoker::SmokerBlockEntity,
    };
    entity
        .downcast_ref::<FurnaceBlockEntity>()
        .map(|furnace| &furnace.sleep)
        .or_else(|| {
            entity
                .downcast_ref::<BlastingFurnaceBlockEntity>()
                .map(|furnace| &furnace.sleep)
        })
        .or_else(|| {
            entity
                .downcast_ref::<SmokerBlockEntity>()
                .map(|smoker| &smoker.sleep)
        })
}

/// Positions of the sleeping furnaces, blast furnaces and smokers in `area`.
fn sleeping_furnaces(world: &World, area: Area) -> Vec<BlockPos> {
    let mut asleep = Vec::new();
    for chunk in area.chunks() {
        if let Some(entities) = world.block_entities.get(&chunk) {
            for (pos, entity) in entities.iter() {
                if area.contains(*pos)
                    && cooker_sleep(entity.as_any()).is_some_and(OwnSleep::is_sleeping)
                {
                    asleep.push(*pos);
                }
            }
        }
    }
    asleep
}

fn hoppers_in(world: &World, area: Area) -> Vec<Arc<HopperBlockEntity>> {
    let mut hoppers = Vec::new();
    for chunk in area.chunks() {
        if let Some(entities) = world.block_entities.get(&chunk) {
            for (pos, entity) in entities.iter() {
                if area.contains(*pos)
                    && let Ok(hopper) = Arc::downcast::<HopperBlockEntity>(entity.clone())
                {
                    hoppers.push(hopper);
                }
            }
        }
    }
    hoppers.sort_by_key(|hopper| {
        (
            hopper.position.0.x,
            hopper.position.0.y,
            hopper.position.0.z,
        )
    });
    hoppers
}

/// The per-tick hashes of one run of `scenario`, and how its hoppers slept.
async fn run(
    scenario: &Scenario,
    regions: bool,
    optimised: bool,
) -> Result<(Vec<u32>, Sleeps), Box<dyn std::error::Error>> {
    pumpkin_util::lith::set_all(optimised);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 2);
    if regions {
        enable_one_region(&world);
    }
    OPTIMISED.set(optimised);
    (scenario.build)(&world);
    world.flush_block_updates();
    let mut out = Vec::with_capacity(scenario.ticks);
    let mut sleeps = Sleeps::default();
    let mut asleep_before: Vec<BlockPos> = Vec::new();
    let mut furnaces_before: Vec<BlockPos> = Vec::new();
    for tick in 0..scenario.ticks {
        (scenario.before_tick)(&world, tick);
        step_in(&server, &world, StepMode::Lockstep, tick);
        let (hash, items) = hash_world(&world, scenario.area, scenario.mask);
        (scenario.check)(&world, tick, &items);
        out.push(hash.combined());
        let asleep: Vec<BlockPos> = hoppers_in(&world, scenario.area)
            .iter()
            .filter(|hopper| hopper.is_sleeping())
            .map(|hopper| hopper.position)
            .collect();
        sleeps.most = sleeps.most.max(asleep.len());
        sleeps.wakes += asleep_before
            .iter()
            .filter(|pos| !asleep.contains(pos))
            .count();
        asleep_before = asleep;
        let furnaces = sleeping_furnaces(&world, scenario.area);
        sleeps.most_furnaces = sleeps.most_furnaces.max(furnaces.len());
        sleeps.furnace_wakes += furnaces_before
            .iter()
            .filter(|pos| !furnaces.contains(pos))
            .count();
        furnaces_before = furnaces;
    }
    if regions {
        assert_one_region(&world, scenario.name);
    }
    server.shutdown().await;
    Ok((out, sleeps))
}

/// Runs `scenario` without and with the optimisations and compares tick by tick.
async fn compare(scenario: &Scenario, regions: bool) -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let (plain, plain_sleeps) = run(scenario, regions, false).await?;
    let (optimised, sleeps) = run(scenario, regions, true).await?;
    let distinct: std::collections::HashSet<_> = plain.iter().collect();
    assert!(
        distinct.len() >= 10,
        "{}: the machine looks idle ({} distinct states)",
        scenario.name,
        distinct.len()
    );
    assert_eq!(
        plain_sleeps.most + plain_sleeps.most_furnaces,
        0,
        "{}: slept with the switch off",
        scenario.name
    );
    if matches!(
        scenario.name,
        "lith_hopper_furnaces" | "lith_hopper_cookers"
    ) {
        assert!(
            sleeps.most_furnaces > 0 && sleeps.furnace_wakes > 0,
            "no furnace slept and woke: {sleeps:?}"
        );
    }
    assert!(
        sleeps.most > 0 && sleeps.wakes > 0,
        "{} (regions {regions}): no hopper slept and woke: {sleeps:?}",
        scenario.name
    );
    for (tick, (a, b)) in plain.iter().zip(&optimised).enumerate() {
        assert_eq!(
            a, b,
            "{} (regions {regions}): optimised run differs after tick {tick} ({sleeps:?})",
            scenario.name
        );
    }
    assert_eq!(plain.len(), optimised.len());
    Ok(())
}

fn total_check<const N: i64>(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let total: i64 = items.values().sum();
    assert_eq!(
        total,
        N,
        "items lost or doubled after tick {tick} (optimised {}): {items:?}",
        OPTIMISED.get()
    );
}

fn fill_chest(world: &Arc<World>, pos: (i32, i32, i32), stacks: &[(usize, u8, &str)]) {
    put(world, pos, "chest[facing=south]");
    set_items(world, pos, stacks);
}

/// A chain with turns from a chest into an almost full chest, so the chain backs up and its
/// hoppers fill; a comparator reads the end chest into a lamp, another reads a chain hopper.
fn build_chain(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (10, 62, 8), "stone");
    fill_chest(
        world,
        (0, 66, 0),
        &[
            (0, 64, "cobblestone"),
            (1, 64, "cobblestone"),
            (2, 64, "dirt"),
            (3, 20, "oak_planks"),
        ],
    );
    put(world, (0, 65, 0), "hopper[facing=down]");
    for x in 0..=5 {
        put(world, (x, 64, 0), "hopper[facing=east]");
    }
    for z in 0..=3 {
        put(world, (6, 64, z), "hopper[facing=south]");
    }
    put(world, (6, 64, 4), "hopper[facing=down]");
    let mut end: Vec<(usize, u8, &str)> = (0..26).map(|slot| (slot, 64, "stone")).collect();
    end.push((26, 40, "cobblestone"));
    fill_chest(world, (6, 63, 4), &end);
    put(world, (8, 63, 4), "redstone_lamp");
    put(world, (7, 63, 4), "comparator[facing=west,mode=compare]");
    put(world, (2, 63, 1), "stone");
    put(world, (2, 64, 2), "redstone_lamp");
    put(world, (2, 64, 1), "comparator[facing=north,mode=compare]");
}

/// Two hoppers facing each other; a comparator reads the second, and through a repeater, eleven
/// wires and a last repeater it locks the first: the items run back and forth, the first hopper
/// locked half of the time.
fn build_clock(world: &Arc<World>) {
    fill(world, (-2, 63, -3), (4, 63, 4), "stone");
    put(world, (0, 64, 0), "hopper[facing=east]");
    set_items(world, (0, 64, 0), &[(0, 10, "cobblestone"), (1, 3, "dirt")]);
    put(world, (1, 64, 0), "hopper[facing=west]");
    put(world, (1, 64, 1), "comparator[facing=north,mode=compare]");
    put(world, (1, 64, 2), "repeater[facing=north,delay=1]");
    let wires = [
        ((1, 64, 3), "north=side,east=side"),
        ((2, 64, 3), "west=side,east=side"),
        ((3, 64, 3), "west=side,north=side"),
        ((3, 64, 2), "north=side,south=side"),
        ((3, 64, 1), "north=side,south=side"),
        ((3, 64, 0), "north=side,south=side"),
        ((3, 64, -1), "north=side,south=side"),
        ((3, 64, -2), "south=side,west=side"),
        ((2, 64, -2), "east=side,west=side"),
        ((1, 64, -2), "east=side,west=side"),
        ((0, 64, -2), "east=side,south=side"),
    ];
    for (pos, sides) in wires {
        put(world, pos, &format!("redstone_wire[{sides}]"));
    }
    put(world, (0, 64, -1), "repeater[facing=north,delay=2]");
}

/// One unit of the golden item sorter at `x0` (see `build_hoppers` in `golden_tests`).
fn sorter_unit(world: &Arc<World>, x0: i32, filter: &str) {
    put(world, (x0, 64, 1), "stone");
    put(world, (x0, 64, 2), "stone");
    for z in 0..=2 {
        put(world, (x0 + 1, 63, z), "stone");
    }
    put(world, (x0, 63, 0), "chest[facing=south]");
    put(world, (x0 + 2, 64, 0), "redstone_block");
    put(
        world,
        (x0 + 1, 64, 0),
        "comparator[facing=east,mode=subtract]",
    );
    put(world, (x0, 64, 0), "hopper[facing=down]");
    put(world, (x0 + 1, 64, 1), "repeater[facing=south,delay=1]");
    put(world, (x0 + 1, 64, 2), "redstone_wire[west=up,north=side]");
    put(world, (x0, 65, 2), "redstone_wire[north=side,east=side]");
    put(world, (x0, 65, 0), "hopper[facing=north]");
    set_items(
        world,
        (x0, 65, 0),
        &[
            (0, 18, filter),
            (1, 1, "stick"),
            (2, 1, "stick"),
            (3, 1, "stick"),
            (4, 1, "stick"),
        ],
    );
    put(world, (x0, 65, 1), "comparator[facing=north,mode=compare]");
}

/// Three sorter units under one hopper line; what no unit takes ends in the last chest.
fn build_sorters(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (19, 62, 4), "stone");
    fill_chest(
        world,
        (0, 67, 0),
        &[
            (0, 64, "cobblestone"),
            (1, 64, "dirt"),
            (2, 64, "oak_planks"),
            (3, 10, "stick"),
            (4, 20, "gravel"),
        ],
    );
    for x in 0..=16 {
        put(world, (x, 66, 0), "hopper[facing=east]");
    }
    put(world, (17, 66, 0), "chest[facing=south]");
    sorter_unit(world, 2, "cobblestone");
    sorter_unit(world, 7, "dirt");
    sorter_unit(world, 12, "oak_planks");
}

/// Four furnaces fed with raw iron from a chest over a hopper line above and with coal from the side, their
/// output collected by a hopper line below into a chest.
fn build_furnaces(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (9, 62, 3), "stone");
    fill_chest(
        world,
        (0, 67, 0),
        &[(0, 64, "raw_iron"), (1, 20, "raw_iron")],
    );
    for x in 0..=7 {
        put(world, (x, 66, 0), "hopper[facing=east]");
    }
    put(world, (8, 66, 0), "chest[facing=south]");
    for k in 0..4 {
        let x = 2 * k;
        put(world, (x, 65, 0), "hopper[facing=down]");
        put(world, (x, 64, 0), "furnace[facing=south]");
        put(world, (x, 64, 1), "hopper[facing=north]");
        fill_chest(world, (x, 65, 1), &[(0, 3, "coal")]);
    }
    for x in 0..=7 {
        put(world, (x, 63, 0), "hopper[facing=east]");
    }
    put(world, (8, 63, 0), "chest[facing=south]");
}

fn furnace_check(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let iron =
        items.get("raw_iron").copied().unwrap_or(0) + items.get("iron_ingot").copied().unwrap_or(0);
    assert_eq!(
        iron,
        84,
        "iron lost or doubled after tick {tick} (optimised {}): {items:?}",
        OPTIMISED.get()
    );
}

thread_local! {
    /// First entity id of the items the farm drops in this run (a multiple of 4, see
    /// `lith_tests::build_item_hoppers`).
    static FARM_IDS: Cell<i32> = const { Cell::new(0) };
}

/// An item farm's collection floor: 6 x 6 hoppers in rows that push east into chests, walls
/// around, a slab, a carpet and a full block over some of them; items drop in over 300 ticks.
/// Beside it a hopper minecart unloader: a chest over a hopper over a rail with a hopper
/// minecart on it, over a hopper into a chest.
fn build_farm(world: &Arc<World>) {
    fill(world, (-2, 61, -2), (10, 61, 7), "stone");
    for z in 0..6 {
        for x in 0..5 {
            put(world, (x, 63, z), "hopper[facing=east]");
        }
        put(world, (5, 63, z), "hopper[facing=down]");
        put(world, (5, 62, z), "chest[facing=south]");
    }
    for y in 64..=65 {
        fill(world, (-1, y, -1), (6, y, -1), "glass");
        fill(world, (-1, y, 6), (6, y, 6), "glass");
        fill(world, (-1, y, -1), (-1, y, 6), "glass");
        fill(world, (6, y, -1), (6, y, 6), "glass");
    }
    put(world, (1, 64, 1), "oak_slab[type=bottom]");
    put(world, (3, 64, 2), "white_carpet");
    put(world, (2, 64, 4), "stone");

    fill_chest(world, (8, 66, 2), &[(0, 20, "cobblestone")]);
    put(world, (8, 65, 2), "hopper[facing=down]");
    put_strict(world, (8, 64, 2), "rail[shape=north_south]");
    put(world, (8, 63, 2), "hopper[facing=down]");
    put(world, (8, 62, 2), "chest[facing=south]");
    let cart = crate::entity::r#type::from_type(
        &EntityType::HOPPER_MINECART,
        Vector3::new(8.5, 64.0, 2.5),
        world,
        // Far from the item UUIDs, which follow their ids (`drop_item`).
        uuid::Uuid::from_u128(1 << 100),
    );
    cart.get_entity().yaw.store(0.0);
    world.spawn_entity(cart);

    let reserved = crate::entity::Entity::reserve_ids(400);
    FARM_IDS.set(reserved + (4 - reserved.rem_euclid(4)) % 4);
}

/// Every 7th tick up to 300, three items over the floor (no motion, so no randomness).
fn farm_drops(world: &Arc<World>, tick: usize) {
    if tick > 300 || !tick.is_multiple_of(7) {
        return;
    }
    let kinds = [&Item::BONE, &Item::ROTTEN_FLESH, &Item::STRING];
    let n = (tick / 7) as i32;
    for k in 0..3 {
        let spot = n * 3 + k;
        let x = f64::from(spot % 6) + 0.3 + 0.1 * f64::from(k);
        let z = f64::from((spot / 6) % 6) + 0.6;
        drop_item(
            world,
            FARM_IDS.get() + spot,
            kinds[(spot % 3) as usize],
            (x, 67.0, z),
        );
    }
}

fn farm_check(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let dropped = 3 * 3 * (tick.min(300) / 7 + 1) as i64;
    let total: i64 = items.values().sum();
    assert_eq!(
        total,
        dropped + 20,
        "items lost or doubled after tick {tick} (optimised {}): {items:?}",
        OPTIMISED.get()
    );
}

/// A line of two `cooker`s at `z0`, fed with `item` from a chest over a hopper line and with coal
/// from the side, their output collected by a hopper line below into a chest.
fn cooker_line(world: &Arc<World>, z0: i32, cooker: &str, item: &str) {
    fill_chest(world, (0, 67, z0), &[(0, 32, item)]);
    for x in 0..=3 {
        put(world, (x, 66, z0), "hopper[facing=east]");
        put(world, (x, 63, z0), "hopper[facing=east]");
    }
    put(world, (4, 66, z0), "chest[facing=south]");
    put(world, (4, 63, z0), "chest[facing=south]");
    for x in [0, 2] {
        put(world, (x, 65, z0), "hopper[facing=down]");
        put(world, (x, 64, z0), &format!("{cooker}[facing=south]"));
        put(world, (x, 64, z0 + 1), "hopper[facing=north]");
        fill_chest(world, (x, 65, z0 + 1), &[(0, 3, "coal")]);
    }
}

/// Blast furnaces with raw iron and smokers with beef (`build_furnaces` for the other two kinds).
fn build_cookers(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (6, 62, 7), "stone");
    cooker_line(world, 0, "blast_furnace", "raw_iron");
    cooker_line(world, 4, "smoker", "beef");
}

fn cooker_check(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let count = |name: &str| items.get(name).copied().unwrap_or(0);
    assert_eq!(
        (
            count("raw_iron") + count("iron_ingot"),
            count("beef") + count("cooked_beef")
        ),
        (32, 32),
        "food or iron lost or doubled after tick {tick} (optimised {}): {items:?}",
        OPTIMISED.get()
    );
}

/// The UUID of the cart in `build_cart`, far from the item UUIDs.
const CART: u128 = 1 << 101;

/// A hopper over a chest under a rail, and a hopper minecart with 20 items parked on a rail
/// beside it; `cart_moves` moves the cart over the hopper, away again and back.
fn build_cart(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (6, 64, 2), "stone");
    put(world, (0, 63, 0), "chest[facing=south]");
    put(world, (0, 64, 0), "hopper[facing=down]");
    put_strict(world, (0, 65, 0), "rail[shape=east_west]");
    put_strict(world, (4, 65, 0), "rail[shape=east_west]");
    let cart = crate::entity::r#type::from_type(
        &EntityType::HOPPER_MINECART,
        Vector3::new(4.5, 65.0, 0.5),
        world,
        uuid::Uuid::from_u128(CART),
    );
    cart.get_entity().yaw.store(0.0);
    world.spawn_entity(cart.clone());
    let inventory = cart.get_container_inventory().expect("a hopper minecart");
    inventory.set_stack(
        0,
        pumpkin_data::item_stack::ItemStack::new(20, &Item::COBBLESTONE),
    );
}

/// Item conservation with the cart: the world hash counts item entities and block entity
/// slots, the cart's own slots are added here.
fn cart_check(world: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let cart = world
        .get_entity_by_uuid(uuid::Uuid::from_u128(CART))
        .expect("the cart");
    let inventory = cart.get_container_inventory().expect("a hopper minecart");
    let in_cart: i64 = (0..inventory.size())
        .map(|slot| i64::from(inventory.get_stack(slot).item_count))
        .sum();
    let total: i64 = items.values().sum::<i64>() + in_cart;
    assert_eq!(
        total,
        20,
        "items lost or doubled after tick {tick} (optimised {}): {items:?} and {in_cart} in the cart",
        OPTIMISED.get()
    );
}

/// The cart comes over the sleeping hopper at tick 40, leaves at 120 and comes back at 250.
fn cart_moves(world: &Arc<World>, tick: usize) {
    let x = match tick {
        40 | 250 => 0.5,
        120 => 4.5,
        _ => return,
    };
    let cart = world
        .get_entity_by_uuid(uuid::Uuid::from_u128(CART))
        .expect("the cart");
    let spot = at(0, 65, 0);
    cart.get_entity().set_pos(Vector3::new(
        f64::from(spot.0.x) + x,
        65.0,
        f64::from(spot.0.z) + 0.5,
    ));
}

/// A hopper under a single chest, beside it a single chest with items. At tick 40 the empty
/// chest turns into the right half of a double chest, at tick 70 the other one into its left
/// half: the hopper, asleep under the empty chest, wakes from the change beside its source.
fn build_double_chest(world: &Arc<World>) {
    fill(world, (-2, 62, -2), (4, 62, 2), "stone");
    put(world, (0, 63, 0), "chest[facing=south]");
    put(world, (0, 64, 0), "hopper[facing=down]");
    put(world, (0, 65, 0), "chest[facing=south]");
    put(world, (1, 65, 0), "chest[facing=south]");
    put(world, (1, 64, 0), "stone");
    set_items(world, (1, 65, 0), &[(0, 10, "dirt"), (1, 5, "gravel")]);
}

fn double_chest_joins(world: &Arc<World>, tick: usize) {
    match tick {
        40 => put_strict(world, (0, 65, 0), "chest[facing=south,type=right]"),
        70 => put_strict(world, (1, 65, 0), "chest[facing=south,type=left]"),
        _ => {}
    }
}

fn hopper_scenario(name: &'static str) -> Scenario {
    type Check = fn(&Arc<World>, usize, &BTreeMap<String, i64>);
    type Parts = (Area, fn(&Arc<World>), fn(&Arc<World>, usize), Check, usize);
    let (area, build, before_tick, check, ticks): Parts = match name {
        "lith_hopper_chain" => (
            Area::new((-2, 62, -2), (10, 67, 8)),
            build_chain,
            no_action,
            total_check::<1916>,
            500,
        ),
        "lith_hopper_clock" => (
            Area::new((-2, 63, -3), (4, 65, 4)),
            build_clock,
            no_action,
            total_check::<13>,
            400,
        ),
        "lith_hopper_sorters" => (
            Area::new((-2, 62, -2), (19, 67, 4)),
            build_sorters,
            no_action,
            total_check::<288>,
            900,
        ),
        "lith_hopper_furnaces" => (
            Area::new((-2, 62, -2), (9, 67, 3)),
            build_furnaces,
            no_action,
            furnace_check,
            900,
        ),
        "lith_hopper_farm" => (
            Area::new((-2, 61, -2), (10, 70, 7)),
            build_farm,
            farm_drops,
            farm_check,
            500,
        ),
        "lith_hopper_cookers" => (
            Area::new((-2, 62, -2), (6, 67, 7)),
            build_cookers,
            no_action,
            cooker_check,
            1200,
        ),
        "lith_hopper_cart" => (
            Area::new((-2, 62, -2), (6, 67, 2)),
            build_cart,
            cart_moves,
            cart_check,
            420,
        ),
        "lith_hopper_double_chest" => (
            Area::new((-2, 62, -2), (4, 66, 2)),
            build_double_chest,
            double_chest_joins,
            total_check::<15>,
            300,
        ),
        other => panic!("no scenario {other}"),
    };
    Scenario {
        name,
        area,
        mask: Mask::Ids,
        ticks,
        hashed_ticks: ticks,
        build,
        before_tick,
        check,
    }
}

macro_rules! identity_tests {
    ($($global:ident, $region:ident => $scenario:expr;)*) => {
        $(
            #[tokio::test(flavor = "multi_thread")]
            async fn $global() -> Result<(), Box<dyn std::error::Error>> {
                compare(&$scenario, false).await
            }

            #[tokio::test(flavor = "multi_thread")]
            async fn $region() -> Result<(), Box<dyn std::error::Error>> {
                compare(&$scenario, true).await
            }
        )*
    };
}

identity_tests! {
    lith_hopper_identity_chain, lith_hopper_identity_region_chain => hopper_scenario("lith_hopper_chain");
    lith_hopper_identity_clock, lith_hopper_identity_region_clock => hopper_scenario("lith_hopper_clock");
    lith_hopper_identity_sorters, lith_hopper_identity_region_sorters => hopper_scenario("lith_hopper_sorters");
    lith_hopper_identity_furnaces, lith_hopper_identity_region_furnaces => hopper_scenario("lith_hopper_furnaces");
    lith_hopper_identity_farm, lith_hopper_identity_region_farm => hopper_scenario("lith_hopper_farm");
    lith_hopper_identity_cookers, lith_hopper_identity_region_cookers => hopper_scenario("lith_hopper_cookers");
    lith_hopper_identity_cart, lith_hopper_identity_region_cart => hopper_scenario("lith_hopper_cart");
    lith_hopper_identity_double_chest, lith_hopper_identity_region_double_chest => hopper_scenario("lith_hopper_double_chest");
}

/// A chest over a hopper over a chest, the upper chest empty: the hopper falls asleep.
fn build_waiting_hopper(world: &Arc<World>) {
    fill(world, (-1, 61, -1), (1, 61, 1), "stone");
    put(world, (0, 62, 0), "chest[facing=south]");
    put(world, (0, 63, 0), "hopper[facing=down]");
    put(world, (0, 64, 0), "chest[facing=south]");
}

fn waiting_hopper(world: &World) -> Arc<HopperBlockEntity> {
    world
        .get_block_entity(&at(0, 63, 0))
        .and_then(|entity| Arc::downcast::<HopperBlockEntity>(entity).ok())
        .expect("the hopper")
}

fn lower_chest_count(world: &World) -> u8 {
    let chest = world
        .get_block_entity(&at(0, 62, 0))
        .and_then(crate::block::entities::BlockEntity::get_inventory)
        .expect("the chest");
    (0..chest.size())
        .map(|slot| chest.get_stack(slot).item_count)
        .sum()
}

/// Two waiting hoppers far apart, each in its own region, ticked in parallel. After 30 ticks a
/// chain that borrowed the second one's region (the S8 path, as a plugin would) fills its upper
/// chest. Returns the ticks after which each item reached the lower chest, and whether the
/// hopper slept before the fill.
async fn chain_fill(optimised: bool) -> Result<(Vec<usize>, bool), Box<dyn std::error::Error>> {
    pumpkin_util::lith::set_all(optimised);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    let far = (4096, 0);
    load_chunks(&world, 1);
    super::with_offset(far, || load_chunks(&world, 1));
    let regions = world
        .enable_regions(crate::server::regions::regionizer::RegionizerConfig::default())
        .map_err(|e| format!("{e}"))?;
    regions.set_parallel_lockstep(true);
    build_waiting_hopper(&world);
    super::with_offset(far, || build_waiting_hopper(&world));
    world.flush_block_updates();
    let mut arrivals = Vec::new();
    let mut slept = false;
    let mut last = 0;
    for tick in 0..80 {
        if tick == 30 {
            slept = super::with_offset(far, || waiting_hopper(&world).is_sleeping());
            let (chain_server, chain_world) = (server.clone(), world.clone());
            tokio::task::spawn_blocking(move || {
                let chest_pos = super::with_offset(far, || at(0, 64, 0));
                chain_server
                    .plugin_manager
                    .run_as_core_root(&chain_server, || {
                        let _ = crate::server::regions::access::ensure(
                            crate::server::regions::access::Target::Chunk(
                                chain_world.clone(),
                                chest_pos.chunk_position(),
                            ),
                            crate::server::regions::access::Access::Write,
                        );
                        let chest = chain_world
                            .get_block_entity(&chest_pos)
                            .and_then(crate::block::entities::BlockEntity::get_inventory)
                            .expect("the upper chest");
                        chest.set_stack(
                            0,
                            pumpkin_data::item_stack::ItemStack::new(3, &Item::DIAMOND),
                        );
                    });
            })
            .await?;
        }
        step_in(&server, &world, StepMode::Lockstep, tick);
        let count = super::with_offset(far, || lower_chest_count(&world));
        for _ in last..count {
            arrivals.push(tick);
        }
        last = count;
    }
    assert_eq!(regions.region_count(), 2, "one region per hopper");
    server.shutdown().await;
    Ok((arrivals, slept))
}

/// FINAL §3.9 S8: a write from a chain that borrowed the sleeping hopper's region wakes it, and
/// the items arrive in the same ticks as without sleeping.
#[tokio::test(flavor = "multi_thread")]
async fn lith_hopper_wakes_from_a_chain_in_another_region() -> Result<(), Box<dyn std::error::Error>>
{
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let (plain, plain_slept) = chain_fill(false).await?;
    let (optimised, slept) = chain_fill(true).await?;
    assert!(
        !plain_slept && slept,
        "the hopper slept only with the switch on"
    );
    assert_eq!(plain.len(), 3, "all three items arrived: {plain:?}");
    assert_eq!(plain, optimised);
    Ok(())
}

/// Where the stamp tests build: a block slot and a chunk slot (`pumpkin_util::lith::stamps`) that
/// the scenarios near the origin, which other tests run in parallel, never touch.
const QUIET_SPOT: (i32, i32) = (40 * 128 + 64, 40 * 128 + 64);

/// A chunk stamp next to a sleeping hopper and a merge or split of a region of its world (the
/// world's epoch) wake it; an unrelated stamp far away does not.
#[tokio::test(flavor = "multi_thread")]
async fn lith_hopper_wakes_on_chunk_and_epoch_stamps() -> Result<(), Box<dyn std::error::Error>> {
    use pumpkin_util::lith::stamps;
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    pumpkin_util::lith::set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    super::with_offset(QUIET_SPOT, || {
        load_chunks(&world, 1);
        build_waiting_hopper(&world);
    });
    world.flush_block_updates();
    let mut tick = 0;
    let mut settle = |world: &Arc<World>| {
        for _ in 0..3 {
            step_in(&server, world, StepMode::Lockstep, tick);
            tick += 1;
        }
    };
    settle(&world);
    let hopper = super::with_offset(QUIET_SPOT, || waiting_hopper(&world));
    assert!(hopper.is_sleeping(), "asleep once nothing changes");
    let mut step = |world: &Arc<World>| {
        step_in(&server, world, StepMode::Lockstep, tick);
        tick += 1;
    };
    let wakes = hopper.wakes();
    step(&world);
    assert_eq!(hopper.wakes(), wakes, "nothing changed");
    // Unrelated: a chunk 40 chunks away (another stamp slot).
    let chunk = hopper.position.chunk_position();
    stamps::bump_chunk(chunk.x + 40, chunk.y + 7);
    step(&world);
    assert_eq!(hopper.wakes(), wakes, "a far chunk leaves it asleep");
    stamps::bump_chunk(chunk.x, chunk.y);
    step(&world);
    // The woken tick finds nothing to do and puts it back to sleep.
    assert_eq!(hopper.wakes(), wakes + 1, "its own chunk wakes it");
    assert!(hopper.is_sleeping());
    world.wake_sleepers();
    step(&world);
    assert_eq!(hopper.wakes(), wakes + 2, "a merge or split wakes it");
    let up = hopper.position.up();
    stamps::bump_block(up.0.x, up.0.y, up.0.z);
    step(&world);
    assert_eq!(hopper.wakes(), wakes + 3, "a change of its source wakes it");
    assert!(hopper.is_sleeping());
    server.shutdown().await;
    Ok(())
}

/// The production paths behind those stamps: a chunk next to a sleeping hopper loaded through the
/// chunk system (`Level::get_or_fetch_chunk`, `GenerationSchedule::publish_chunk`), and a real
/// merge of the hopper's region with another one over a bridge of active chunks, and its split
/// once the bridge expired, each wake it.
#[tokio::test(flavor = "multi_thread")]
async fn lith_hopper_wakes_on_chunk_load_merge_and_split() -> Result<(), Box<dyn std::error::Error>>
{
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    pumpkin_util::lith::set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    // The hopper sits at the east edge of its chunk: the sides of its source reach into the
    // next chunk, which is not loaded yet.
    let far = (QUIET_SPOT.0 + 40 * 16, QUIET_SPOT.1);
    super::with_offset(QUIET_SPOT, || {
        load_chunks(&world, 0);
        fill(&world, (14, 61, -1), (15, 61, 1), "stone");
        put(&world, (15, 62, 0), "chest[facing=south]");
        put(&world, (15, 63, 0), "hopper[facing=down]");
        put(&world, (15, 64, 0), "chest[facing=south]");
    });
    super::with_offset(far, || {
        load_chunks(&world, 0);
        build_waiting_hopper(&world);
    });
    let regions = world
        .enable_regions(crate::server::regions::regionizer::RegionizerConfig::default())
        .map_err(|e| format!("{e}"))?;
    regions.set_parallel_lockstep(true);
    world.flush_block_updates();
    let hopper = world
        .get_block_entity(&super::with_offset(QUIET_SPOT, || at(15, 63, 0)))
        .and_then(|entity| Arc::downcast::<HopperBlockEntity>(entity).ok())
        .expect("the hopper");
    let mut tick = 0;
    let mut step = |world: &Arc<World>, n: usize| {
        for _ in 0..n {
            step_in(&server, world, StepMode::Lockstep, tick);
            tick += 1;
        }
    };
    step(&world, 3);
    assert!(hopper.is_sleeping(), "asleep once nothing changes");
    assert_eq!(regions.region_count(), 2);

    // Real chunk publication of the next chunk.
    let wakes = hopper.wakes();
    let next = Vector2::new(
        hopper.position.chunk_position().x + 1,
        hopper.position.chunk_position().y,
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(300),
        world.level.get_or_fetch_chunk(next, |_| ()),
    )
    .await?;
    step(&world, 1);
    assert!(
        hopper.wakes() > wakes,
        "the loaded chunk beside it wakes it"
    );
    step(&world, 2);
    assert!(hopper.is_sleeping());

    // A bridge of active chunks merges the two regions. It grows one chunk per tick from the far
    // region towards the hopper, as tickets do, so the pending merge is applied before the gap
    // between the regions falls under the hard gap (protocol rule `pending_merge_gap`).
    let home = hopper.position.chunk_position();
    let bridge: Vec<_> = (home.x + 1..home.x + 40)
        .rev()
        .map(|x| Vector2::new(x, home.y))
        .collect();
    let wakes = hopper.wakes();
    let mut added = 0;
    while added < bridge.len() && regions.region_count() == 2 {
        regions.active_edges(&bridge[added..=added], &[], world.region_now());
        added += 1;
        step(&world, 1);
    }
    for _ in 0..20 {
        if regions.region_count() == 1 {
            break;
        }
        step(&world, 1);
    }
    assert_eq!(regions.region_count(), 1, "the bridge merged the regions");
    regions.active_edges(&bridge[added..], &[], world.region_now());
    step(&world, 1);
    assert!(hopper.wakes() > wakes, "the merge wakes it");
    step(&world, 2);
    assert!(hopper.is_sleeping());

    // Without the bridge the regions split again once its sections expired.
    regions.active_edges(&[], &bridge, world.region_now());
    let wakes = hopper.wakes();
    for _ in 0..600 {
        if regions.region_count() == 2 {
            break;
        }
        step(&world, 1);
    }
    assert_eq!(regions.region_count(), 2, "the regions split again");
    step(&world, 1);
    assert!(hopper.wakes() > wakes, "the split wakes it");
    server.shutdown().await;
    Ok(())
}

/// Counts the hopper searches plugins hear.
struct SearchCounter(std::sync::atomic::AtomicUsize);

impl
    crate::plugin::EventRwHandler<
        crate::plugin::api::events::inventory::hopper_inventory_search::HopperInventorySearchEvent,
    > for SearchCounter
{
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<crate::server::Server>,
        _event: &'a mut crate::plugin::api::events::inventory::hopper_inventory_search::HopperInventorySearchEvent,
    ) -> crate::plugin::BoxFuture<'a, ()> {
        Box::pin(async move {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })
    }
}

/// The hopper searches a plugin hears per tick, when it starts listening at tick 20 to a waiting
/// hopper; and whether the hopper slept before.
async fn searches_after_registration(
    optimised: bool,
) -> Result<(Vec<usize>, bool), Box<dyn std::error::Error>> {
    pumpkin_util::lith::set_all(optimised);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 1);
    build_waiting_hopper(&world);
    world.flush_block_updates();
    let counter = Arc::new(SearchCounter(std::sync::atomic::AtomicUsize::new(0)));
    let mut slept = false;
    let mut counts = Vec::new();
    for tick in 0..40 {
        if tick == 20 {
            slept = waiting_hopper(&world).is_sleeping();
            server.plugin_manager.register_blocking(
                counter.clone(),
                crate::plugin::api::events::EventPriority::Normal,
                None,
            );
        }
        let before = counter.0.load(std::sync::atomic::Ordering::Relaxed);
        step_in(&server, &world, StepMode::Lockstep, tick);
        if tick >= 20 {
            counts.push(counter.0.load(std::sync::atomic::Ordering::Relaxed) - before);
        }
    }
    server.shutdown().await;
    Ok((counts, slept))
}

/// A plugin that starts listening to hopper events while a hopper sleeps hears every search
/// from the next hopper tick on, as without sleeping.
#[tokio::test(flavor = "multi_thread")]
async fn lith_hopper_wakes_when_a_plugin_starts_listening() -> Result<(), Box<dyn std::error::Error>>
{
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let (plain, plain_slept) = searches_after_registration(false).await?;
    let (optimised, slept) = searches_after_registration(true).await?;
    assert!(
        !plain_slept && slept,
        "the hopper slept only with the switch on"
    );
    assert!(
        plain.iter().all(|n| *n > 0),
        "the plugin heard every tick: {plain:?}"
    );
    assert_eq!(plain, optimised);
    Ok(())
}

/// A write from another thread through the S8 path (`run_as_core_root`, as a plugin would) while
/// the regions tick in parallel: each of 30 single items put into the upper chest of a sleeping
/// hopper at a random moment of a tick must leave it within two ticks after the write returned,
/// so no write is lost between the hopper's stamp snapshot and its sleep.
#[tokio::test(flavor = "multi_thread")]
async fn lith_hopper_wakes_from_writes_during_its_tick() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    pumpkin_util::lith::set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    let far = (4096 + 64, 64);
    load_chunks(&world, 1);
    super::with_offset(far, || load_chunks(&world, 1));
    let regions = world
        .enable_regions(crate::server::regions::regionizer::RegionizerConfig::default())
        .map_err(|e| format!("{e}"))?;
    regions.set_parallel_lockstep(true);
    build_waiting_hopper(&world);
    super::with_offset(far, || build_waiting_hopper(&world));
    world.flush_block_updates();
    let chest_pos = super::with_offset(far, || at(0, 64, 0));
    let upper_count = |world: &World| -> u8 {
        let chest = world
            .get_block_entity(&chest_pos)
            .and_then(crate::block::entities::BlockEntity::get_inventory)
            .expect("the upper chest");
        (0..chest.size())
            .map(|slot| chest.get_stack(slot).item_count)
            .sum()
    };
    let mut tick = 0;
    let mut slept = 0;
    for round in 0..30u64 {
        // Settle: the item of the last round went down (8 ticks after its pull), the hopper
        // cooled down (8 more) and sleeps.
        for _ in 0..20 {
            step_in(&server, &world, StepMode::Lockstep, tick);
            tick += 1;
        }
        if super::with_offset(far, || waiting_hopper(&world).is_sleeping()) {
            slept += 1;
        }
        let (chain_server, chain_world) = (server.clone(), world.clone());
        let writer = std::thread::spawn(move || {
            // Spread the write over the tick that runs meanwhile.
            std::thread::sleep(std::time::Duration::from_micros((round * 137) % 1500));
            chain_server
                .plugin_manager
                .run_as_core_root(&chain_server, || {
                    let _ = crate::server::regions::access::ensure(
                        crate::server::regions::access::Target::Chunk(
                            chain_world.clone(),
                            chest_pos.chunk_position(),
                        ),
                        crate::server::regions::access::Access::Write,
                    );
                    let chest = chain_world
                        .get_block_entity(&chest_pos)
                        .and_then(crate::block::entities::BlockEntity::get_inventory)
                        .expect("the upper chest");
                    chest.set_stack(
                        0,
                        pumpkin_data::item_stack::ItemStack::new(1, &Item::DIAMOND),
                    );
                });
        });
        step_in(&server, &world, StepMode::Lockstep, tick);
        tick += 1;
        writer.join().map_err(|_| "the writer panicked")?;
        for _ in 0..2 {
            step_in(&server, &world, StepMode::Lockstep, tick);
            tick += 1;
        }
        assert_eq!(
            upper_count(&world),
            0,
            "round {round}: the item stayed in the chest of the sleeping hopper"
        );
    }
    assert!(
        slept >= 25,
        "the hopper slept before most writes ({slept} of 30)"
    );
    assert_eq!(regions.region_count(), 2, "one region per hopper");
    server.shutdown().await;
    Ok(())
}
