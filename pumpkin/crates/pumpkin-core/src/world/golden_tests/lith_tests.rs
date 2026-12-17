//! Lithium-style optimisations (`pumpkin_util::lith`): every golden machine (the dragon respawn
//! included) and two new deterministic ones (items on hoppers in a water stream, a crowd of mobs
//! without AI) run with all optimisations off and with all on (the scenarios with mobs also with
//! each optimisation alone), in global and region scope, and must give the same hash after
//! every tick, and the recorded golden where there is one (required for the golden machines).
//! Mob AI draws from an unseeded thread RNG, so scenarios with AI cannot be compared run
//! against run; for those the optimisations' answers are checked directly (the village test
//! below, the unit tests next to each optimisation, and the debug-build check of every village
//! distance cache hit).

use std::{collections::BTreeMap, sync::Arc};

use pumpkin_data::{dimension::Dimension, entity::EntityType, item::Item};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::{
    Area, Mask, Scenario, StepMode, assert_one_region, dragon_scenario, dragon_setup,
    enable_one_region, fill, golden_path, hash_world, load_chunks, no_action, no_check, put,
    put_strict, quiet_rules, scenario, set_items, st, step_in,
};
use crate::world::World;

/// The switches are process-wide: one comparison at a time.
use crate::world::probe::LITH_SWITCHES as SWITCHES;

/// Turns every optimisation back on when a comparison ends or fails.
pub(super) struct AllOn;

impl Drop for AllOn {
    fn drop(&mut self) {
        pumpkin_util::lith::set_all(true);
    }
}

/// Which switches a run has on: none, one of them alone (by name), or all.
#[derive(Clone, Copy, Debug)]
enum Switches {
    None,
    Only(&'static str),
    All,
}

impl Switches {
    fn apply(self) {
        match self {
            Self::None => pumpkin_util::lith::set_all(false),
            Self::All => pumpkin_util::lith::set_all(true),
            Self::Only(name) => {
                pumpkin_util::lith::set_all(false);
                assert!(pumpkin_util::lith::set(name, true), "no switch {name}");
            }
        }
    }
}

/// The per-tick hashes of one run of `scenario`, and how many of its island plans were
/// compared with the island optimisations flipped (`probe::check_plan`).
async fn hashes(
    scenario: &Scenario,
    regions: bool,
    switches: Switches,
) -> Result<(Vec<u32>, usize), Box<dyn std::error::Error>> {
    switches.apply();
    let (_folder, server, world) = if scenario.name == "dragon_respawn" {
        dragon_setup(regions).await?
    } else {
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
        (folder, server, world)
    };
    let mut out = Vec::with_capacity(scenario.hashed_ticks);
    for tick in 0..scenario.ticks {
        (scenario.before_tick)(&world, tick);
        step_in(&server, &world, StepMode::Lockstep, tick);
        let (hash, items) = hash_world(&world, scenario.area, scenario.mask);
        (scenario.check)(&world, tick, &items);
        if tick < scenario.hashed_ticks {
            out.push(hash.combined());
        }
    }
    if regions {
        assert_one_region(&world, scenario.name);
    }
    let checked = crate::world::probe::checked_plans(&world);
    server.shutdown().await;
    Ok((out, checked))
}

/// The scenarios with mobs, which also run with each optimisation alone.
const WITH_MOBS: [&str; 3] = ["lith_item_hoppers", "lith_noai_crowd", "dragon_respawn"];

/// Runs `scenario` without the optimisations and with all of them (and, for the scenarios with
/// mobs, with each one alone), compares tick by tick, and compares the plain run with the
/// golden file, which the golden machines must have (the `lith_` scenarios have none).
async fn compare(scenario: &Scenario, regions: bool) -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let (plain, _) = hashes(scenario, regions, Switches::None).await?;
    let mut runs = vec![Switches::All];
    if WITH_MOBS.contains(&scenario.name) {
        runs.extend(
            pumpkin_util::lith::ALL
                .iter()
                .map(|switch| Switches::Only(switch.name())),
        );
    }
    for switches in runs {
        // Every island plan of a test run is also made with the island optimisations flipped
        // (`probe::check_plan`): same islands, same order.
        let (optimised, checked) = hashes(scenario, regions, switches).await?;
        if scenario.name.starts_with("lith_") {
            assert!(
                checked > 0,
                "{} ({switches:?}): no island plan was compared",
                scenario.name
            );
        }
        same_hashes(scenario, regions, switches, &plain, &optimised);
    }
    if scenario.name.starts_with("lith_") {
        return Ok(());
    }
    let path = golden_path(scenario.name);
    let golden = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let golden: Vec<_> = golden.lines().collect();
    assert_eq!(golden.len(), plain.len(), "{}: tick count", scenario.name);
    for (tick, (hash, expected)) in plain.iter().zip(golden).enumerate() {
        assert_eq!(
            format!("{hash:08x}"),
            expected,
            "{}: plain run differs from the golden after tick {tick}",
            scenario.name
        );
    }
    Ok(())
}

fn same_hashes(
    scenario: &Scenario,
    regions: bool,
    switches: Switches,
    plain: &[u32],
    optimised: &[u32],
) {
    let distinct: std::collections::HashSet<_> = plain.iter().collect();
    assert!(
        distinct.len() >= 10,
        "{}: the machine looks idle ({} distinct states)",
        scenario.name,
        distinct.len()
    );
    for (tick, (a, b)) in plain.iter().zip(optimised).enumerate() {
        assert_eq!(
            a, b,
            "{} (regions {regions}, {switches:?}): optimised run differs after tick {tick}",
            scenario.name
        );
    }
    assert_eq!(plain.len(), optimised.len());
}

/// Items dropped without motion (so without randomness) onto hoppers, slabs and a water stream
/// that carries them on; equal stacks merge. Item physics, collisions, fluids, merging, hopper
/// pick-up and transfer.
fn build_item_hoppers(world: &Arc<World>) {
    fill(world, (-4, 62, -4), (12, 62, 8), "stone");
    // A water stream along x on y 63, closed by walls, over a row of hoppers that feed chests.
    fill(world, (-3, 63, 0), (9, 63, 0), "stone");
    fill(world, (-3, 63, 4), (9, 63, 4), "stone");
    fill(world, (-3, 63, 1), (-3, 63, 3), "stone");
    fill(world, (9, 63, 1), (9, 63, 3), "stone");
    put(world, (-1, 63, 2), "water");
    for z in 1..=3 {
        put(world, (6, 62, z), "hopper[facing=down]");
        put(world, (6, 61, z), "chest[facing=south]");
    }
    // Hoppers under a slab ledge and a full block: what lies on top is sucked through the slab.
    put(world, (0, 63, 6), "hopper[facing=down]");
    put(world, (0, 62, 6), "chest[facing=south]");
    put(world, (0, 64, 6), "oak_slab[type=bottom]");
    put(world, (2, 63, 6), "hopper[facing=down]");
    put(world, (2, 62, 6), "chest[facing=south]");
    set_items(world, (2, 62, 6), &[(0, 60, "cobblestone")]);
    let kinds = [&Item::COBBLESTONE, &Item::DIRT, &Item::BONE];
    // Resting items move every 4th tick offset by their id, and merges go by id: give the
    // items the same ids modulo 4, in the same order, in every run.
    let reserved = crate::entity::Entity::reserve_ids(32);
    let mut next_id = reserved + (4 - reserved.rem_euclid(4)) % 4;
    let mut n = 0;
    for x in [-1.5, 0.0, 1.5, 3.0, 4.5] {
        for z in [1.2, 2.0, 2.8] {
            drop_item(
                world,
                next_id,
                kinds[n % kinds.len()],
                (x, 66.0 + f64::from(n as u8) * 0.25, z),
            );
            next_id += 1;
            n += 1;
        }
    }
    for (x, z) in [(0.5, 6.5), (2.5, 6.5), (0.3, 6.7), (2.7, 6.2)] {
        drop_item(world, next_id, &Item::DIRT, (x, 67.0, z));
        next_id += 1;
    }
}

pub(super) fn drop_item(
    world: &Arc<World>,
    id: i32,
    item: &'static Item,
    (x, y, z): (f64, f64, f64),
) {
    let entity = crate::entity::Entity::from_uuid_with_id(
        id,
        uuid::Uuid::from_u128(id as u128),
        world.clone(),
        Vector3::new(x, y, z),
        &EntityType::ITEM,
    );
    let item = crate::entity::item::ItemEntity::new_with_velocity(
        entity,
        pumpkin_data::item_stack::ItemStack::new(3, item),
        Vector3::default(),
        10,
    );
    item.get_entity().yaw.store(0.0);
    world.spawn_entity(Arc::new(item));
}

fn item_hopper_check(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let total: i64 = items.values().sum();
    assert_eq!(
        total,
        19 * 3 + 60,
        "items lost or doubled after tick {tick}"
    );
}

/// A field of 144 items without motion on stone in a walled pen, partly over hoppers into
/// chests and wooden pressure plates, with water spreading from the middle over part of it:
/// island planning with many entities, contact blocks, merging, hopper pick-up and fluids.
fn build_item_field(world: &Arc<World>) {
    build_item_field_blocks(world);
    spawn_item_field(world);
}

fn build_item_field_blocks(world: &Arc<World>) {
    fill(world, (-8, 62, -8), (8, 62, 8), "stone");
    fill(world, (-8, 63, -8), (8, 63, -8), "stone");
    fill(world, (-8, 63, 8), (8, 63, 8), "stone");
    fill(world, (-8, 63, -8), (-8, 63, 8), "stone");
    fill(world, (8, 63, -8), (8, 63, 8), "stone");
    put(world, (0, 63, 0), "water");
    for x in -6..=-4 {
        put(world, (x, 63, -1), "oak_pressure_plate");
    }
    put(world, (-2, 61, 2), "redstone_lamp");
    for x in -6..=-3 {
        put(world, (x, 62, -6), "hopper[facing=down]");
        put(world, (x, 61, -6), "chest[facing=south]");
    }
}

fn spawn_item_field(world: &Arc<World>) {
    let kinds = [&Item::COBBLESTONE, &Item::DIRT, &Item::BONE];
    let reserved = crate::entity::Entity::reserve_ids(160);
    let first_id = reserved + (4 - reserved.rem_euclid(4)) % 4;
    for (i, id) in (0u8..144).zip(first_id..) {
        let (col, row) = (i % 12, i / 12);
        // Pairs of equal stacks 0.45 apart merge; the next pair is another item.
        drop_item(
            world,
            id,
            kinds[usize::from(i / 2) % kinds.len()],
            (
                f64::from(col) * 0.45 - 6.3,
                63.0 + f64::from(row % 3) * 0.3,
                f64::from(row) * 0.7 - 6.5,
            ),
        );
    }
}

fn item_field_check(_: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let total: i64 = items.values().sum();
    assert_eq!(total, 144 * 3, "items lost or doubled after tick {tick}");
}

/// The golden hopper sorter with 24 item entities dropped onto its hopper line.
fn build_item_sorter(world: &Arc<World>) {
    super::build_hoppers(world);
    let kinds = [&Item::COBBLESTONE, &Item::DIRT, &Item::STICK];
    let reserved = crate::entity::Entity::reserve_ids(32);
    let first_id = reserved + (4 - reserved.rem_euclid(4)) % 4;
    for (i, id) in (0u8..24).zip(first_id..) {
        let x = 1.2 + f64::from(i % 4) * 0.9;
        drop_item(
            world,
            id,
            kinds[usize::from(i) % kinds.len()],
            (x, 68.0 + f64::from(i / 4) * 0.5, 0.5),
        );
    }
}

fn item_sorter_check(world: &Arc<World>, tick: usize, items: &BTreeMap<String, i64>) {
    let _ = world;
    let total: i64 = items.values().sum();
    assert_eq!(
        total,
        64 + 64 + 64 + 32 + 10 + 22 + 24 * 3,
        "items lost or doubled after tick {tick}"
    );
}

/// Mobs without AI dropped into a small pen over a slope of stairs and a water pool: gravity,
/// block and entity collisions, pushing, step-up and fluids, with no random choice.
fn build_noai_crowd(world: &Arc<World>) {
    fill(world, (-3, 62, -3), (6, 62, 6), "stone");
    for y in 63..=64 {
        fill(world, (-3, y, -3), (6, y, -3), "stone");
        fill(world, (-3, y, 6), (6, y, 6), "stone");
        fill(world, (-3, y, -3), (-3, y, 6), "stone");
        fill(world, (6, y, -3), (6, y, 6), "stone");
    }
    for z in -2..=5 {
        put(world, (3, 63, z), "stone_stairs[facing=east]");
    }
    fill(world, (4, 63, -2), (5, 63, 5), "stone");
    put(world, (-2, 63, 4), "water");
    for i in 0..16 {
        let x = f64::from(i % 4) * 0.7 - 1.5;
        let z = f64::from(i / 4) * 0.7 - 1.5;
        let kind = if i % 2 == 0 {
            &EntityType::COW
        } else {
            &EntityType::PIG
        };
        let entity = crate::entity::r#type::from_type(
            kind,
            Vector3::new(x, 66.0 + f64::from(i) * 0.5, z),
            world,
            uuid::Uuid::from_u128(i as u128 + 1),
        );
        entity.get_entity().yaw.store(0.0);
        if let Some(mob) = entity.get_mob() {
            mob.get_mob_entity().set_no_ai(true);
        }
        world.spawn_entity(entity);
    }
}

/// Blocks with odd collision, inside or fluid shapes on a floor that crosses chunk borders.
const TERRAIN_BLOCKS: [&str; 24] = [
    "oak_slab[type=bottom]",
    "stone_stairs[facing=north]",
    "oak_fence",
    "cobblestone_wall",
    "scaffolding[distance=0]",
    "powder_snow",
    "honey_block",
    "soul_sand",
    "cobweb",
    "glass_pane",
    "mud",
    "oak_pressure_plate",
    "stone_pressure_plate",
    "water",
    "snow[layers=3]",
    "hay_block",
    "dirt_path",
    "slime_block",
    "blue_ice",
    "lantern",
    "iron_bars",
    "end_rod",
    "iron_chain",
    "air",
];

/// Armor stands and items thrown at speed and mobs without AI over a field of odd blocks that
/// crosses the chunk borders at x 0 and z 0: block collisions, step-up, inside-block effects
/// (pressure plates, cobwebs, powder snow), fluids and friction.
fn build_terrain(world: &Arc<World>) {
    fill(world, (-12, 62, -12), (11, 62, 11), "stone");
    for y in 63..=65 {
        fill(world, (-12, y, -12), (11, y, -12), "stone");
        fill(world, (-12, y, 11), (11, y, 11), "stone");
        fill(world, (-12, y, -12), (-12, y, 11), "stone");
        fill(world, (11, y, -12), (11, y, 11), "stone");
    }
    let mut n = 0;
    for x in -11i32..=10 {
        for z in -11..=10 {
            if (x + z).rem_euclid(3) == 0 {
                put_strict(world, (x, 63, z), TERRAIN_BLOCKS[n % TERRAIN_BLOCKS.len()]);
                n += 1;
            }
        }
    }
    // Armor stands are living entities that travel without AI or randomness; mobs without AI
    // stand in the odd blocks (inside-block effects, fluids, suffocation checks).
    for i in 0..24u8 {
        let x = f64::from(i % 6) * 3.3 - 9.0;
        let z = f64::from(i / 6) * 4.7 - 8.0;
        let stand = crate::entity::r#type::from_type(
            &EntityType::ARMOR_STAND,
            Vector3::new(x, 66.0, z),
            world,
            uuid::Uuid::from_u128(u128::from(i) + 100),
        );
        stand.get_entity().yaw.store(0.0);
        // Damage (suffocation, freezing) would drop loot at random spots.
        stand
            .get_entity()
            .invulnerable
            .store(true, std::sync::atomic::Ordering::Relaxed);
        stand.get_entity().velocity.store(Vector3::new(
            f64::from(i % 5) * 0.12 - 0.24,
            0.1,
            f64::from(i % 3) * 0.15 - 0.15,
        ));
        assert!(world.spawn_entity(stand), "armor stand {i} spawns");
        let mob = crate::entity::r#type::from_type(
            if i % 2 == 0 {
                &EntityType::COW
            } else {
                &EntityType::PIG
            },
            Vector3::new(x + 1.4, 63.05, z + 0.6),
            world,
            uuid::Uuid::from_u128(u128::from(i) + 200),
        );
        mob.get_entity().yaw.store(0.0);
        mob.get_entity()
            .invulnerable
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(mob) = mob.get_mob() {
            mob.get_mob_entity().set_no_ai(true);
        }
        assert!(world.spawn_entity(mob), "mob {i} spawns");
    }
    let reserved = crate::entity::Entity::reserve_ids(64);
    let first_id = reserved + (4 - reserved.rem_euclid(4)) % 4;
    for (i, next_id) in (0..24u8).zip(first_id..) {
        let x = f64::from(i % 6) * 3.1 - 8.5;
        let z = f64::from(i / 6) * 4.3 - 7.5;
        // UUIDs 300.. stay clear of the stands (100..) and mobs (200..): a duplicate UUID would
        // be refused and change the population between runs.
        let entity = crate::entity::Entity::from_uuid_with_id(
            next_id,
            uuid::Uuid::from_u128(u128::from(i) + 300),
            world.clone(),
            Vector3::new(x, 66.0, z),
            &EntityType::ITEM,
        );
        let item = crate::entity::item::ItemEntity::new_with_velocity(
            entity,
            pumpkin_data::item_stack::ItemStack::new(1, &Item::COBBLESTONE),
            Vector3::new(
                f64::from(i % 5) * 0.11 - 0.2,
                0.25,
                f64::from(i % 7) * 0.07 - 0.2,
            ),
            10,
        );
        item.get_entity().yaw.store(0.0);
        assert!(world.spawn_entity(Arc::new(item)), "item {i} spawns");
    }
}

/// The new scenarios run fewer ticks: they settle within a few hundred.
fn lith_scenario(name: &'static str) -> Scenario {
    let (area, build, check): (Area, fn(&Arc<World>), _) = match name {
        "lith_item_hoppers" => (
            Area::new((-4, 61, -4), (12, 70, 8)),
            build_item_hoppers,
            item_hopper_check as fn(&Arc<World>, usize, &BTreeMap<String, i64>),
        ),
        "lith_item_field" => (
            Area::new((-8, 60, -8), (8, 70, 8)),
            build_item_field,
            item_field_check,
        ),
        "lith_item_sorter" => (
            Area::new((-2, 62, -2), (7, 72, 4)),
            build_item_sorter,
            item_sorter_check,
        ),
        "lith_noai_crowd" => (
            Area::new((-3, 62, -3), (6, 75, 6)),
            build_noai_crowd,
            no_check,
        ),
        "lith_terrain" => (
            Area::new((-12, 62, -12), (11, 75, 11)),
            build_terrain,
            no_check,
        ),
        other => panic!("no scenario {other}"),
    };
    Scenario {
        name,
        area,
        mask: Mask::Ids,
        ticks: 400,
        hashed_ticks: 400,
        build,
        before_tick: no_action,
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
    lith_identity_redstone_clock, lith_identity_region_redstone_clock => scenario("redstone_clock");
    lith_identity_pistons, lith_identity_region_pistons => scenario("pistons");
    lith_identity_tnt_duplicator, lith_identity_region_tnt_duplicator => scenario("tnt_duplicator");
    lith_identity_hopper_sorter, lith_identity_region_hopper_sorter => scenario("hopper_sorter");
    lith_identity_fluids, lith_identity_region_fluids => scenario("fluids");
    lith_identity_item_hoppers, lith_identity_region_item_hoppers => lith_scenario("lith_item_hoppers");
    lith_identity_noai_crowd, lith_identity_region_noai_crowd => lith_scenario("lith_noai_crowd");
    lith_identity_dragon_respawn, lith_identity_region_dragon_respawn => dragon_scenario();
    lith_identity_item_field, lith_identity_region_item_field => lith_scenario("lith_item_field");
    lith_identity_item_sorter, lith_identity_region_item_sorter => lith_scenario("lith_item_sorter");
    lith_identity_terrain, lith_identity_region_terrain => lith_scenario("lith_terrain");
}

/// The keyed distance sort of the brain sensors keeps the order of the comparison sort,
/// equal distances included.
#[tokio::test(flavor = "multi_thread")]
async fn sensor_distance_sort_keeps_the_order() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let folder = tempfile::tempdir()?;
    let world = crate::entity::ai::test_support::world(&folder);
    let mut entities = Vec::new();
    for i in 0..60 {
        // Many equal distances: the stable order decides.
        let x = f64::from(i % 5) - 2.0;
        let z = f64::from((i / 5) % 3) - 1.0;
        let entity = crate::entity::r#type::from_type(
            &EntityType::COW,
            Vector3::new(x, 64.0, z),
            &world,
            uuid::Uuid::new_v4(),
        );
        entities.push(entity);
    }
    let center = Vector3::new(0.25, 64.0, -0.5);
    let ids = |list: &Vec<Arc<dyn crate::entity::EntityBase>>| {
        list.iter()
            .map(|e| e.get_entity().entity_id)
            .collect::<Vec<_>>()
    };
    pumpkin_util::lith::SENSOR_SORT_KEYS.set(false);
    let mut plain = entities.clone();
    crate::entity::ai::brain::sensing::sort_by_distance(&mut plain, center);
    pumpkin_util::lith::SENSOR_SORT_KEYS.set(true);
    let mut keyed = entities;
    crate::entity::ai::brain::sensing::sort_by_distance(&mut keyed, center);
    assert_eq!(ids(&plain), ids(&keyed));
    world.level.shutdown().await;
    Ok(())
}

/// The village distance cache in a running village: villagers with their AI (they claim beds
/// and job sites, which takes and gives back POI tickets) while beds and job sites are placed
/// and broken through `set_block_state` and tickets are taken by hand, in global and region
/// scope. After every tick the cached distance of each section around equals the plain search;
/// debug builds also check every hit the villagers' own lookups make. The AI's randomness rules
/// out a run-against-run comparison, so the cache's answers are checked instead.
async fn village_distance_cache_holds(regions: bool) -> Result<(), Box<dyn std::error::Error>> {
    use pumpkin_world::poi::SectionPos;

    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    pumpkin_util::lith::set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 2);
    if regions {
        enable_one_region(&world);
    }
    fill(&world, (-8, 62, -8), (24, 62, 24), "grass_block");
    for i in 0..6u8 {
        let entity = crate::entity::r#type::from_type(
            &EntityType::VILLAGER,
            Vector3::new(f64::from(i) * 2.0 + 0.5, 63.0, 4.5),
            &world,
            uuid::Uuid::from_u128(u128::from(i) + 100),
        );
        world.spawn_entity(entity);
    }
    world.flush_block_updates();
    let beds = [
        (0, 63, 12),
        (4, 63, 12),
        (8, 63, 12),
        (12, 63, 12),
        (18, 63, 20),
    ];
    let sites = [
        (2, 63, 16, "composter"),
        (6, 63, 16, "lectern"),
        (10, 63, 16, "barrel"),
    ];
    let sections: Vec<SectionPos> = (-2..=2)
        .flat_map(|x| (2..=5).flat_map(move |y| (-2..=2).map(move |z| SectionPos::new(x, y, z))))
        .collect();
    let mut villages = 0;
    for tick in 0..300usize {
        let step = tick / 10;
        match tick % 10 {
            0 => {
                let (x, y, z) = beds[step % beds.len()];
                if step % 2 == 0 {
                    put_strict(&world, (x, y, z), "white_bed[part=head]");
                } else {
                    put_strict(&world, (x, y, z), "air");
                }
            }
            3 => {
                let (x, y, z, block) = sites[step % sites.len()];
                put_strict(&world, (x, y, z), if step % 3 == 2 { "air" } else { block });
            }
            6 => {
                // A taken ticket makes a bed a village centre at once.
                let (x, y, z) = beds[(step + 1) % beds.len()];
                let pos = pumpkin_util::math::position::BlockPos::new(x, y, z);
                world
                    .portal_poi
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .acquire_ticket(&pos);
            }
            _ => {}
        }
        step_in(&server, &world, StepMode::Lockstep, tick);
        let mut poi = world
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &section in &sections {
            let cached = poi.sections_to_village(section);
            let plain = poi.sections_to_village_uncached(section);
            assert_eq!(cached, plain, "regions {regions}, tick {tick}, {section:?}");
            if cached == 0 {
                villages += 1;
            }
            // Asked twice: the second answer is a cache hit.
            assert_eq!(poi.sections_to_village(section), plain);
        }
        assert!(poi.village_distance_cached() > 0);
    }
    assert!(villages > 0, "no village section was ever seen");
    if regions {
        assert_one_region(&world, "lith_village");
    }
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn lith_village_distance_cache_in_a_running_village() -> Result<(), Box<dyn std::error::Error>>
{
    village_distance_cache_holds(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn lith_region_village_distance_cache_in_a_running_village()
-> Result<(), Box<dyn std::error::Error>> {
    village_distance_cache_holds(true).await
}

/// What a report says, for comparing reports.
fn report_facts(report: &crate::world::entity_islands::EntityReach) -> (Vec<i32>, bool, bool) {
    match report {
        crate::world::entity_islands::EntityReach::Audited(reach) => {
            (reach.links.clone(), reach.changes_blocks, reach.global)
        }
        crate::world::entity_islands::EntityReach::Conservative(reach) => (
            reach.links.clone(),
            reach.block_writes.is_some(),
            reach.global,
        ),
    }
}

/// `island_report_memo`: every report made inside a planning pass (memoised contact sections,
/// listener snapshot) says the same as one made without it, at every tick of the item field
/// with two allays (game event listeners, which items that splash link to) and pressure plates.
/// The memo must really answer (hit counters), start over on a new lend count and on another
/// pass, and give up the listener snapshot for a lend count other than the one it was taken at.
#[tokio::test(flavor = "multi_thread")]
async fn island_report_memo_matches_the_plain_reports() -> Result<(), Box<dyn std::error::Error>> {
    use crate::world::entity_islands::{self, EntityReach, PlanningPass};
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    pumpkin_util::lith::set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunks(&world, 2);
    build_item_field(&world);
    for x in [-4.0, -2.0] {
        let allay = crate::entity::r#type::from_type(
            &EntityType::ALLAY,
            Vector3::new(x, 63.0, -3.0),
            &world,
            // Item uuids are their ids: a fresh one for the allay.
            uuid::Uuid::new_v4(),
        );
        if let Some(mob) = allay.get_mob() {
            mob.get_mob_entity().set_no_ai(true);
            // Kept without a player nearby.
            mob.get_mob_entity().set_persistence_required();
        }
        assert!(world.spawn_entity(allay), "allay not spawned");
    }
    world.flush_block_updates();
    let config = pumpkin_config::world::EntityIslandsConfig::default();
    let (mut linked, mut contact) = (0, 0);
    let hits = || {
        (
            entity_islands::MEMO_SECTION_HITS.get(),
            entity_islands::MEMO_LISTENER_HITS.get(),
        )
    };
    let hits_before = hits();
    for tick in 0..120 {
        step_in(&server, &world, StepMode::Lockstep, tick);
        let entities = world.entities.load_full();
        let pass = PlanningPass::new(&world, None, true).ok_or("no planning pass")?;
        // Lend counts alternate between reports: each change starts the memo over, and the
        // listener snapshot only serves the count it was taken at.
        for (n, entity) in entities.iter().enumerate() {
            let lends = u64::from(n % 7 == 6);
            let plain = report_facts(&EntityReach::of(entity.as_ref(), &config));
            let memo = report_facts(&PlanningPass::report(Some(&pass), lends, || {
                EntityReach::of(entity.as_ref(), &config)
            }));
            assert_eq!(
                plain,
                memo,
                "tick {tick}: entity {}",
                entity.get_entity().entity_id
            );
            linked += usize::from(!plain.0.is_empty());
            contact += usize::from(plain.1);
        }
    }
    let hits_after = hits();
    assert!(
        hits_after.0 > hits_before.0,
        "the contact section memo never answered"
    );
    assert!(
        hits_after.1 > hits_before.1,
        "the listener snapshot never answered"
    );
    memo_resets(&world)?;
    let entities = world.entities.load_full();
    let kinds: std::collections::BTreeSet<_> = entities
        .iter()
        .map(|entity| entity.get_entity().entity_type.resource_name)
        .collect();
    assert!(
        linked > 0,
        "no report had links: {} entities {kinds:?}, {} listeners",
        entities.len(),
        world.entity_index.listener_bounds(&entities).len()
    );
    assert!(contact > 0, "no report touched contact blocks");
    server.shutdown().await;
    Ok(())
}

/// The resets of the island report memo on this thread: a new lend count and another pass
/// start it over, and the listener snapshot answers only at the lend count it was taken at.
fn memo_resets(world: &World) -> Result<(), Box<dyn std::error::Error>> {
    use crate::world::entity_islands::{self, PlanningPass};
    use pumpkin_util::math::boundingbox::BoundingBox;
    let area = BoundingBox::new(Vector3::new(-8.0, 60.0, -8.0), Vector3::new(8.0, 70.0, 8.0));
    // The same section asked in every report: the first lookup of a memo fills it.
    let ask = |links: &mut Vec<i32>| {
        let listeners = entity_islands::memo_listener_links(world, &area, links);
        (listeners, entity_islands::memo_sections_len())
    };
    // Chunk 0, 0 at y 64: loaded, so its answer is remembered.
    let touch = || entity_islands::memo_section_for_test(world, 0, 4, 0);
    let first = PlanningPass::new(world, None, true).ok_or("no planning pass")?;
    let second = PlanningPass::new(world, None, true).ok_or("no planning pass")?;
    let mut links = Vec::new();
    // Lend count 0 takes the snapshot and fills the section memo.
    let (answered, _) = PlanningPass::report(Some(&first), 0, || ask(&mut links));
    assert!(
        answered,
        "the snapshot did not answer at its own lend count"
    );
    let _ = PlanningPass::report(Some(&first), 0, touch);
    let kept = PlanningPass::report(Some(&first), 0, entity_islands::memo_sections_len);
    assert!(kept > 0, "the section memo was not filled");
    // A new lend count: the memo starts over, and the snapshot (taken at 0) is not used.
    let (answered, sections) = PlanningPass::report(Some(&first), 1, || ask(&mut links));
    assert!(!answered, "the snapshot answered after a lend");
    assert_eq!(sections, 0, "the section memo survived a lend");
    // Another pass on the same thread starts over too, and takes its own snapshot.
    let _ = PlanningPass::report(Some(&first), 1, touch);
    let (answered, sections) = PlanningPass::report(Some(&second), 1, || ask(&mut links));
    assert!(answered, "a new pass did not take its own snapshot");
    assert_eq!(sections, 0, "the section memo survived into another pass");
    // Outside a report nothing is remembered.
    assert!(!entity_islands::memo_listener_links(
        world, &area, &mut links
    ));
    Ok(())
}

/// Two plain runs of the terrain scenario agree: the identity test above can only find a
/// difference made by the optimisations.
#[tokio::test(flavor = "multi_thread")]
async fn lith_terrain_is_deterministic() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let scenario = lith_scenario("lith_terrain");
    let (first, _) = hashes(&scenario, false, Switches::None).await?;
    let (second, _) = hashes(&scenario, false, Switches::None).await?;
    assert_eq!(first, second);
    Ok(())
}

/// Each movement switch alone gives the plain run, tick by tick, in global and region scope.
#[tokio::test(flavor = "multi_thread")]
async fn lith_terrain_each_movement_switch_alone() -> Result<(), Box<dyn std::error::Error>> {
    use pumpkin_util::lith::{BLOCK_BOX_READS, COLLISION_SCAN_BUFFERS};
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let scenario = lith_scenario("lith_terrain");
    for regions in [false, true] {
        let (plain, _) = hashes(&scenario, regions, Switches::None).await?;
        for switch in [&BLOCK_BOX_READS, &COLLISION_SCAN_BUFFERS] {
            let (alone, _) = hashes(&scenario, regions, Switches::Only(switch.name())).await?;
            assert_eq!(plain, alone, "{} alone (regions {regions})", switch.name());
        }
    }
    Ok(())
}

/// [`crate::world::block_box::BlockBox`] answers like the world, block by block: boxes across
/// chunk borders, at the bottom and top of the world, and over unloaded chunks.
#[tokio::test(flavor = "multi_thread")]
async fn block_box_reads_like_the_world() -> Result<(), Box<dyn std::error::Error>> {
    use rand::{RngExt, SeedableRng};
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    pumpkin_util::lith::set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    load_chunks(&world, 2);
    let mut rng = rand::rngs::StdRng::seed_from_u64(7);
    for _ in 0..3000 {
        let x = rng.random_range(-40..40);
        let y = rng.random_range(-70..330);
        let z = rng.random_range(-40..40);
        put_strict(&world, (x, y.clamp(-64, 319), z), "stone");
    }
    let (bottom, top) = (world.get_bottom_y(), world.get_top_y());
    let mut checked = 0;
    for _ in 0..4000 {
        let min = BlockPos::new(
            rng.random_range(-60..60),
            rng.random_range(bottom - 6..top + 3),
            rng.random_range(-60..60),
        );
        let max = BlockPos::new(
            min.0.x + rng.random_range(0..4),
            min.0.y + rng.random_range(0..6),
            min.0.z + rng.random_range(0..4),
        );
        let block_box = crate::world::block_box::BlockBox::read(&world, min, max)
            .ok_or("a small box is read at once")?;
        for pos in BlockPos::iterate(min, max) {
            assert_eq!(
                block_box.get(&pos),
                world.get_block_state_id(&pos),
                "{pos:?} in {min:?}..{max:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 10_000);
    pumpkin_util::lith::BLOCK_BOX_READS.set(false);
    assert!(
        crate::world::block_box::BlockBox::read(
            &world,
            BlockPos::new(0, 64, 0),
            BlockPos::new(1, 65, 1)
        )
        .is_none()
    );
    server.shutdown().await;
    Ok(())
}

/// The blocks of one collision scan, as text (the boxes have no `PartialEq`), with their
/// position indices.
fn block_collisions(
    world: &World,
    bounds: pumpkin_util::math::boundingbox::BoundingBox,
    entity: &dyn crate::entity::EntityBase,
) -> (String, Vec<(usize, pumpkin_util::math::position::BlockPos)>) {
    let (collisions, positions) = world.get_block_collisions(bounds, entity);
    (format!("{collisions:?}"), positions)
}

/// The movement collision of `entity` with its box at `bounds`, as text: the boxes in order,
/// their position indices, the allowed movement, the supporting block and the stop flags.
fn movement_collision(
    entity: &Arc<dyn crate::entity::EntityBase>,
    bounds: pumpkin_util::math::boundingbox::BoundingBox,
    movement: Vector3<f64>,
) -> String {
    let base = entity.get_entity();
    base.bounding_box.store(bounds);
    base.pos.store(Vector3::new(
        f64::midpoint(bounds.min.x, bounds.max.x),
        bounds.min.y,
        f64::midpoint(bounds.min.z, bounds.max.z),
    ));
    let world = base.world.load();
    let scan = block_collisions(&world, bounds.stretch(movement), entity.as_ref());
    let collision = base.collide_with_entities(movement, entity.as_ref(), &[]);
    format!(
        "{scan:?} {:?} {:?} {} {}",
        collision.movement, collision.supporting, collision.horizontal, collision.vertical
    )
}

/// A stone floor at y 62 with random odd and multi-shape blocks on 40 % of y 63..=66, over
/// x and z -12..12 (across the chunk borders at 0).
fn build_odd_field(world: &Arc<World>, rng: &mut rand::rngs::StdRng) {
    use rand::RngExt;
    let blocks: Vec<&str> = TERRAIN_BLOCKS
        .iter()
        .copied()
        .chain([
            "stone_stairs[facing=east,half=top]",
            "oak_slab[type=top]",
            "anvil",
            "stone",
            "oak_fence[north=true,east=true]",
            "cobblestone_wall[up=true,north=low,south=tall]",
        ])
        .collect();
    for x in -12..12 {
        for z in -12..12 {
            for y in 62..67 {
                if y == 62 || rng.random_range(0..10) < 4 {
                    let spec = if y == 62 {
                        "stone"
                    } else {
                        blocks[rng.random_range(0..blocks.len())]
                    };
                    put_strict(world, (x, y, z), spec);
                }
            }
        }
    }
}

/// Ordered collision boxes, position indices, allowed movement and supporting block are the
/// same with every combination of the movement switches, for random boxes and moves over odd,
/// multi-shape blocks across the chunk borders at x 0 and z 0.
#[tokio::test(flavor = "multi_thread")]
async fn movement_collisions_match_with_each_switch() -> Result<(), Box<dyn std::error::Error>> {
    use pumpkin_util::lith::{BLOCK_BOX_READS, COLLISION_SCAN_BUFFERS, set_all};
    use pumpkin_util::math::boundingbox::BoundingBox;
    use rand::{RngExt, SeedableRng};
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    load_chunks(&world, 2);
    let mut rng = rand::rngs::StdRng::seed_from_u64(11);
    build_odd_field(&world, &mut rng);
    let stand = crate::entity::r#type::from_type(
        &EntityType::ARMOR_STAND,
        Vector3::new(0.5, 70.0, 0.5),
        &world,
        uuid::Uuid::from_u128(900),
    );
    let combos = [(false, false), (true, false), (false, true), (true, true)];
    let (mut multi_shape, mut across_border, mut large) = (0, 0, 0);
    for i in 0..3000 {
        let min = Vector3::new(
            rng.random_range(-11.0..10.0),
            rng.random_range(62.5..66.5),
            rng.random_range(-11.0..10.0),
        );
        // Every tenth box is large enough to need more than one block box.
        let most = if i % 10 == 0 { 5.0 } else { 2.5 };
        let size = Vector3::new(
            rng.random_range(0.2..most),
            rng.random_range(0.2..most),
            rng.random_range(0.2..most),
        );
        let bounds = BoundingBox::new(min, min + size);
        let movement = Vector3::new(
            rng.random_range(-1.5..1.5),
            rng.random_range(-1.5..1.0),
            rng.random_range(-1.5..1.5),
        );
        let stretched = bounds.stretch(movement);
        if stretched.min.x < 0.0 && stretched.max.x > 0.0
            || stretched.min.z < 0.0 && stretched.max.z > 0.0
        {
            across_border += 1;
        }
        let mut results = Vec::new();
        for (box_reads, scan_buffers) in combos {
            set_all(false);
            BLOCK_BOX_READS.set(box_reads);
            COLLISION_SCAN_BUFFERS.set(scan_buffers);
            results.push(movement_collision(&stand, bounds, movement));
        }
        for (result, combo) in results.iter().zip(combos).skip(1) {
            assert_eq!(
                &results[0], result,
                "{combo:?} for {bounds:?} moving {movement:?}"
            );
        }
        let (collisions, positions) = world.get_block_collisions(stretched, stand.as_ref());
        if positions.len() < collisions.len() {
            multi_shape += 1;
        }
        let block_count = BlockPos::iterate(
            BlockPos::floored_v(stretched.min.add_raw(0.0, -0.50001, 0.0)),
            stretched.max_block_pos(),
        )
        .count();
        if block_count > 128 {
            large += 1;
        }
    }
    assert!(multi_shape > 100, "multi-shape scans: {multi_shape}");
    assert!(
        across_border > 300,
        "scans across a chunk border: {across_border}"
    );
    assert!(large > 20, "scans larger than one block box: {large}");
    server.shutdown().await;
    Ok(())
}

/// The cases where [`crate::world::block_box::BlockBox`] does not serve a scan, so the scan
/// reads block by block: a growth capture on the thread (whose blocks only the world reads
/// see), a box of more than 128 blocks, and boxes at the horizontal edge of the world.
#[tokio::test(flavor = "multi_thread")]
async fn block_box_falls_back_to_world_reads() -> Result<(), Box<dyn std::error::Error>> {
    use crate::world::block_box::{BlockBox, BoxReader};
    use pumpkin_util::lith::{BLOCK_BOX_READS, set_all};
    use pumpkin_util::math::boundingbox::BoundingBox;
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    set_all(true);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    load_chunks(&world, 1);
    fill(&world, (-3, 62, -3), (3, 62, 3), "stone");
    put_strict(&world, (0, 63, 0), "stone_stairs[facing=north]");
    put_strict(&world, (2, 63, -2), "cobblestone_wall");
    let stand = crate::entity::r#type::from_type(
        &EntityType::ARMOR_STAND,
        Vector3::new(0.5, 70.0, 0.5),
        &world,
        uuid::Uuid::from_u128(901),
    );
    let reads_like_the_world = |min: BlockPos, max: BlockPos| {
        let reader = BoxReader::new(&world, min, max);
        for pos in BlockPos::iterate(min, max) {
            assert_eq!(
                reader.state_id(&pos),
                world.get_block_state_id(&pos),
                "{pos:?} in {min:?}..{max:?}"
            );
        }
    };
    let on_and_off = |bounds: BoundingBox| {
        set_all(true);
        let on = block_collisions(&world, bounds, stand.as_ref());
        BLOCK_BOX_READS.set(false);
        let off = block_collisions(&world, bounds, stand.as_ref());
        set_all(true);
        assert_eq!(on, off, "{bounds:?}");
        on
    };

    // (a) A growth capture: the captured block is seen by the scan, never placed.
    let captured = BlockPos::new(1, 64, 1);
    let around = BoundingBox::new(Vector3::new(0.2, 63.5, 0.2), Vector3::new(1.8, 65.0, 1.8));
    let (min, max) = (BlockPos::new(-1, 63, -1), BlockPos::new(2, 65, 2));
    assert!(BlockBox::read(&world, min, max).is_some());
    let in_capture = {
        let _capture = crate::world::growth::capture_for_test(&world);
        world.set_block_state(
            &captured,
            pumpkin_data::Block::STONE.default_state.id,
            pumpkin_world::world::BlockFlags::NOTIFY_ALL,
        );
        assert_eq!(
            world.get_block_state_id(&captured),
            pumpkin_data::Block::STONE.default_state.id
        );
        assert!(BlockBox::read(&world, min, max).is_none());
        reads_like_the_world(min, max);
        on_and_off(around)
    };
    assert!(
        in_capture.1.iter().any(|(_, pos)| *pos == captured),
        "the scan sees the captured block: {in_capture:?}"
    );
    assert!(world.get_block_state(&captured).is_air());
    assert_ne!(in_capture, on_and_off(around));

    // (b) More than 128 blocks.
    let (min, max) = (BlockPos::new(-3, 62, -3), BlockPos::new(3, 65, 3));
    assert!(BlockBox::read(&world, min, max).is_none());
    assert!(BlockBox::read(&world, min, BlockPos::new(3, 63, 3)).is_some());
    reads_like_the_world(min, max);
    let big = on_and_off(BoundingBox::new(
        Vector3::new(-2.5, 62.6, -2.5),
        Vector3::new(3.5, 65.0, 3.5),
    ));
    assert!(big.1.len() > 10, "{big:?}");

    // (c) The horizontal edge of the world: -30 000 000 is valid, 30 000 000 is not.
    for (lo, hi, served) in [
        (29_999_998, 29_999_999, true),
        (29_999_999, 30_000_000, false),
        (-30_000_000, -29_999_999, true),
        (-30_000_001, -30_000_000, false),
    ] {
        for (min, max) in [
            (BlockPos::new(lo, 63, 0), BlockPos::new(hi, 65, 1)),
            (BlockPos::new(0, 63, lo), BlockPos::new(1, 65, hi)),
        ] {
            assert_eq!(
                BlockBox::read(&world, min, max).is_some(),
                served,
                "{min:?}..{max:?}"
            );
            reads_like_the_world(min, max);
            on_and_off(BoundingBox::new(
                Vector3::new(f64::from(min.0.x) + 0.1, 63.5, f64::from(min.0.z) + 0.1),
                Vector3::new(f64::from(max.0.x) + 0.9, 65.0, f64::from(max.0.z) + 0.9),
            ));
        }
    }
    server.shutdown().await;
    Ok(())
}

/// The inside-block scan reads the world again once a block reacted: a cow on a wooden pressure
/// plate with TNT at its eyes. The plate powers the TNT, which primes and leaves air, so the cow
/// does not suffocate. A scan that kept the box read before the plate reacted would see the TNT
/// and report suffocation. Same answer with `block_box_reads` off.
#[tokio::test(flavor = "multi_thread")]
async fn inside_block_scan_sees_blocks_a_reaction_changed() -> Result<(), Box<dyn std::error::Error>>
{
    use pumpkin_util::lith::{BLOCK_BOX_READS, set_all};
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    load_chunks(&world, 1);
    let mut answers = Vec::new();
    for (x, box_reads) in [(0, true), (4, false)] {
        set_all(true);
        BLOCK_BOX_READS.set(box_reads);
        put_strict(&world, (x, 63, 0), "stone");
        put_strict(&world, (x, 64, 0), "oak_pressure_plate");
        put_strict(&world, (x, 65, 0), "tnt");
        let (plate, tnt) = (BlockPos::new(x, 64, 0), BlockPos::new(x, 65, 0));
        // The scan box is the plate and the TNT, small enough to be read at once.
        assert_eq!(
            crate::world::block_box::BlockBox::read(&world, plate, tnt).is_some(),
            box_reads
        );
        let cow = crate::entity::r#type::from_type(
            &EntityType::COW,
            Vector3::new(f64::from(x) + 0.5, 64.0, 0.5),
            &world,
            uuid::Uuid::from_u128(910 + u128::from(box_reads)),
        );
        assert!(world.spawn_entity(cow.clone()), "the cow spawns");
        let suffocating = cow.get_entity().tick_block_collisions(cow.as_ref());
        assert!(
            world.get_block_state(&tnt).is_air(),
            "the plate primed the TNT"
        );
        assert_ne!(
            world.get_block_state_id(&plate),
            st("oak_pressure_plate"),
            "the plate is pressed"
        );
        assert!(
            !suffocating,
            "box_reads {box_reads}: the scan read the TNT it primed"
        );
        answers.push(suffocating);
    }
    assert_eq!(answers[0], answers[1]);
    server.shutdown().await;
    Ok(())
}

/// The reused scan buffers start empty, a nested scan gets its own and leaves the outer ones
/// alone, and nothing is left for the next scan.
#[tokio::test(flavor = "multi_thread")]
async fn scan_buffers_start_empty_and_nest() {
    use crate::entity::with_scan_buffers;
    use pumpkin_util::math::boundingbox::BoundingBox;
    let _serial = SWITCHES.lock().await;
    let _restore = AllOn;
    let unit = BoundingBox::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(1.0, 1.0, 1.0));
    for on in [true, false] {
        pumpkin_util::lith::COLLISION_SCAN_BUFFERS.set(on);
        with_scan_buffers(|collisions, positions| {
            assert!(collisions.is_empty() && positions.is_empty());
            collisions.push(unit);
            positions.push((1, BlockPos::new(1, 2, 3)));
            with_scan_buffers(|inner, inner_positions| {
                assert!(inner.is_empty() && inner_positions.is_empty());
                inner.extend([unit, unit, unit]);
                inner_positions.push((3, BlockPos::new(4, 5, 6)));
            });
            assert_eq!(collisions.len(), 1);
            assert_eq!(*positions, [(1, BlockPos::new(1, 2, 3))]);
        });
        with_scan_buffers(|collisions, positions| {
            assert!(collisions.is_empty() && positions.is_empty(), "on {on}");
            // A large scan is not kept for the next one.
            collisions.extend(std::iter::repeat_n(unit, 5000));
        });
        with_scan_buffers(|collisions, positions| {
            assert!(collisions.is_empty() && positions.is_empty(), "on {on}");
        });
    }
}
