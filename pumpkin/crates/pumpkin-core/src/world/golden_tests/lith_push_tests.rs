//! Entity pushing and entity box queries (`entity_box_query`, `unpushable_skip`,
//! `push_check_reuse` in `pumpkin_util::lith`): a cramming farm and a yard of boats and
//! minecarts run with these optimisations off and on, in global and region scope, and must give
//! the same hash after every tick; the index answers random box queries the same both ways.

use std::sync::Arc;

use pumpkin_data::{dimension::Dimension, entity::EntityType, item::Item};
use pumpkin_util::math::{boundingbox::BoundingBox, vector3::Vector3};

use super::{
    Area, Mask, Scenario, StepMode, assert_one_region, enable_one_region, fill, hash_world,
    load_chunks, no_action, no_check, put, quiet_rules, step_in,
};
use crate::entity::EntityBase;
use crate::world::World;
use crate::world::scoreboard::{CollisionRule, NoTarget, Team};
use pumpkin_data::game_rules::{GameRule, GameRuleValue};

/// The switches are process-wide: one comparison at a time.
use crate::world::probe::LITH_SWITCHES as SWITCHES;

const PUSH_SWITCHES: [&pumpkin_util::lith::Switch; 3] = [
    &pumpkin_util::lith::ENTITY_BOX_QUERY,
    &pumpkin_util::lith::UNPUSHABLE_SKIP,
    &pumpkin_util::lith::PUSH_CHECK_REUSE,
];

/// Turns every optimisation back on when a comparison ends or fails.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        pumpkin_util::lith::set_all(true);
    }
}

fn set_push_switches(on: [bool; 3]) {
    for (switch, on) in PUSH_SWITCHES.into_iter().zip(on) {
        switch.set(on);
    }
}

/// A mob without AI at a fixed UUID, so both runs build the same world.
fn mob(world: &Arc<World>, n: u128, kind: &'static EntityType, (x, y, z): (f64, f64, f64)) {
    let entity = crate::entity::r#type::from_type(
        kind,
        Vector3::new(x, y, z),
        world,
        uuid::Uuid::from_u128(0x1000 + n),
    );
    entity.get_entity().yaw.store(0.0);
    if let Some(mob) = entity.get_mob() {
        mob.get_mob_entity().set_no_ai(true);
    }
    world.spawn_entity(entity);
}

fn vehicle(
    world: &Arc<World>,
    n: u128,
    kind: &'static EntityType,
    (x, y, z): (f64, f64, f64),
) -> Arc<dyn EntityBase> {
    let entity = crate::entity::r#type::from_type(
        kind,
        Vector3::new(x, y, z),
        world,
        uuid::Uuid::from_u128(0x2000 + n),
    );
    entity.get_entity().yaw.store(0.0);
    world.spawn_entity(entity.clone());
    entity
}

/// Entities that can never be pushed among the mobs of the cramming farm (`unpushable_skip`
/// leaves them out): items, experience orbs and a block display in the shaft and the pen.
fn spawn_unpushables(world: &Arc<World>) {
    for i in 0..8u32 {
        let (x, z) = if i % 2 == 0 {
            (0.5, 0.5)
        } else {
            (3.6 + f64::from(i % 3) * 0.4, -0.8)
        };
        let pos = Vector3::new(x, 63.5 + f64::from(i) * 0.3, z);
        // An item on the ground moves every fourth tick by `tickCount + id`: the same id
        // modulo 4 in both runs (ids come from a process-wide counter).
        let base = crate::entity::Entity::reserve_ids(8);
        let entity = crate::entity::Entity::from_uuid_with_id(
            (base + 3) & !3,
            uuid::Uuid::from_u128(0x3000 + u128::from(i)),
            world.clone(),
            pos,
            &EntityType::ITEM,
        );
        let item = Arc::new(crate::entity::item::ItemEntity::new(
            entity,
            pumpkin_data::item_stack::ItemStack::new(
                1,
                // Eight kinds: items that could merge would pick the merge order by entity ids,
                // which differ between the two runs.
                [
                    &Item::BONE,
                    &Item::STRING,
                    &Item::ARROW,
                    &Item::FEATHER,
                    &Item::LEATHER,
                    &Item::BEEF,
                    &Item::GUNPOWDER,
                    &Item::ROTTEN_FLESH,
                ][i as usize],
            ),
        ));
        let orb = crate::entity::r#type::from_type(
            &EntityType::EXPERIENCE_ORB,
            pos,
            world,
            uuid::Uuid::from_u128(0x3100 + u128::from(i)),
        );
        // Both roll a random yaw and velocity: fixed here so both runs build the same world.
        for entity in [item as Arc<dyn EntityBase>, orb] {
            entity.get_entity().yaw.store(0.0);
            entity
                .get_entity()
                .velocity
                .store(Vector3::new(0.0, 0.0, 0.0));
            world.spawn_entity(entity);
        }
    }
    let display = crate::entity::r#type::from_type(
        &EntityType::BLOCK_DISPLAY,
        Vector3::new(0.5, 64.0, 0.5),
        world,
        uuid::Uuid::from_u128(0x3200),
    );
    world.spawn_entity(display);
}

/// A cramming farm: 40 mobs in a 1x1 shaft (more than `maxEntityCramming` 24, they take
/// cramming damage and die; no drops), 18 mobs in a 2x2 pen with an iron golem (pushes with a
/// `doPush` of its own), and a ladder column with mobs on it (climbing mobs cannot be pushed).
fn build_cramming_farm(world: &Arc<World>) {
    assert!(world.set_game_rule(&GameRule::MobDrops, GameRuleValue::Bool(false)));
    fill(world, (-4, 62, -4), (8, 62, 6), "stone");
    // The shaft at (0, 63..66, 0).
    for y in 63..=66 {
        for (x, z) in [
            (-1, -1),
            (-1, 0),
            (-1, 1),
            (0, -1),
            (0, 1),
            (1, -1),
            (1, 0),
            (1, 1),
        ] {
            put(world, (x, y, z), "stone");
        }
    }
    let kinds = [&EntityType::PIG, &EntityType::COW, &EntityType::SHEEP];
    for i in 0..40u32 {
        let offset = f64::from(i % 5) * 0.03;
        mob(
            world,
            u128::from(i),
            kinds[i as usize % kinds.len()],
            (0.35 + offset, 63.0 + f64::from(i / 5) * 0.2, 0.4 + offset),
        );
    }
    // The pen at (3..4, 63, -1..0) with walls around it.
    for y in 63..=64 {
        fill(world, (2, y, -2), (5, y, -2), "stone");
        fill(world, (2, y, 1), (5, y, 1), "stone");
        fill(world, (2, y, -2), (2, y, 1), "stone");
        fill(world, (5, y, -2), (5, y, 1), "stone");
    }
    for i in 0..18u32 {
        mob(
            world,
            100 + u128::from(i),
            kinds[i as usize % kinds.len()],
            (
                3.3 + f64::from(i % 3) * 0.45,
                63.0,
                -1.6 + f64::from(i / 3) * 0.3,
            ),
        );
    }
    mob(world, 200, &EntityType::IRON_GOLEM, (4.0, 63.0, -0.5));
    spawn_unpushables(world);
    // A ladder column against a wall at x 7, with mobs standing in it and next to it.
    fill(world, (7, 63, 3), (7, 66, 3), "stone");
    for y in 63..=66 {
        put(world, (6, y, 3), "ladder[facing=west]");
    }
    for i in 0..6u32 {
        mob(
            world,
            300 + u128::from(i),
            kinds[i as usize % kinds.len()],
            (6.3 + f64::from(i % 2) * 0.4, 63.0 + f64::from(i / 2), 3.5),
        );
    }
}

/// Boats and minecarts: carts on a rail line bumping into each other and into mobs, one with a
/// mob riding it; boats on the ground and in water next to mobs; two teams whose collision
/// rules stop some of the pushes (`pushOwnTeam`, `never`).
fn build_vehicle_yard(world: &Arc<World>) {
    fill(world, (-6, 62, -6), (10, 62, 8), "stone");
    for x in -4..=8 {
        put(world, (x, 63, 0), "rail[shape=east_west]");
    }
    let carts: Vec<_> = [-3.5, -2.9, 1.5, 2.2, 6.0]
        .into_iter()
        .enumerate()
        .map(|(i, x)| vehicle(world, i as u128, &EntityType::MINECART, (x, 63.0, 0.5)))
        .collect();
    carts[0]
        .get_entity()
        .velocity
        .store(Vector3::new(0.4, 0.0, 0.0));
    carts[4]
        .get_entity()
        .velocity
        .store(Vector3::new(-0.3, 0.0, 0.0));
    for (i, x) in [0.2, 0.6, 4.5, 4.9].into_iter().enumerate() {
        mob(
            world,
            400 + i as u128,
            &EntityType::PIG,
            (x, 63.0, 0.5 + 0.1 * i as f64),
        );
    }
    let rider = crate::entity::r#type::from_type(
        &EntityType::PIG,
        Vector3::new(2.2, 63.1, 0.5),
        world,
        uuid::Uuid::from_u128(0x1500),
    );
    if let Some(mob) = rider.get_mob() {
        mob.get_mob_entity().set_no_ai(true);
    }
    world.spawn_entity(rider.clone());
    carts[3]
        .get_entity()
        .add_passenger_forced(carts[3].clone(), rider);
    // A water pool at (2..6, 63, 3..6) with boats and swimming mobs, boats on the ground.
    fill(world, (1, 63, 2), (7, 63, 2), "stone");
    fill(world, (1, 63, 7), (7, 63, 7), "stone");
    fill(world, (1, 63, 3), (1, 63, 6), "stone");
    fill(world, (7, 63, 3), (7, 63, 6), "stone");
    fill(world, (2, 63, 3), (6, 63, 6), "water");
    for (i, (x, z)) in [(3.0, 4.0), (3.8, 4.3), (5.5, 5.5)].into_iter().enumerate() {
        vehicle(world, 10 + i as u128, &EntityType::OAK_BOAT, (x, 63.2, z));
    }
    for (i, (x, z)) in [(-3.0, 4.0), (-2.2, 4.4), (-2.6, 5.0)]
        .into_iter()
        .enumerate()
    {
        vehicle(world, 20 + i as u128, &EntityType::BIRCH_BOAT, (x, 63.0, z));
    }
    for (i, (x, z)) in [(3.4, 4.2), (4.5, 5.2), (-2.6, 4.6), (-2.0, 4.0)]
        .into_iter()
        .enumerate()
    {
        mob(
            world,
            500 + i as u128,
            &EntityType::COW,
            (x, if x > 0.0 { 63.2 } else { 63.0 }, z),
        );
    }
    // A crowd split into teams.
    let mut red = Team::new("red".to_string());
    red.collision_rule = CollisionRule::PushOwnTeam;
    let mut ghost = Team::new("ghost".to_string());
    ghost.collision_rule = CollisionRule::Never;
    for i in 0..12u32 {
        let n = 600 + u128::from(i);
        mob(
            world,
            n,
            &EntityType::SHEEP,
            (
                -4.0 + f64::from(i % 4) * 0.5,
                63.0,
                -4.0 + f64::from(i / 4) * 0.5,
            ),
        );
        let name = uuid::Uuid::from_u128(0x1000 + n).to_string();
        match i % 3 {
            0 => red.players.push(name),
            1 => ghost.players.push(name),
            _ => {}
        }
    }
    let mut scoreboard = world
        .scoreboard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    scoreboard.add_team(&NoTarget, red);
    scoreboard.add_team(&NoTarget, ghost);
}

fn push_scenario(name: &'static str) -> Scenario {
    let (area, build): (Area, fn(&Arc<World>)) = match name {
        "lith_cramming_farm" => (Area::new((-4, 62, -4), (8, 70, 6)), build_cramming_farm),
        "lith_vehicle_yard" => (Area::new((-6, 62, -6), (10, 66, 8)), build_vehicle_yard),
        other => panic!("no scenario {other}"),
    };
    Scenario {
        name,
        area,
        mask: Mask::Ids,
        ticks: 300,
        hashed_ticks: 300,
        build,
        before_tick: no_action,
        check: no_check,
    }
}

/// The per-tick hashes of one run, and how many living entities were left at the end.
async fn hashes(
    scenario: &Scenario,
    regions: bool,
    switches: [bool; 3],
) -> Result<(Vec<u32>, usize), Box<dyn std::error::Error>> {
    set_push_switches(switches);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let fixed_roll = crate::entity::living::FixedCrammingRoll::new(&world);
    quiet_rules(&world);
    load_chunks(&world, 2);
    if regions {
        enable_one_region(&world);
    }
    (scenario.build)(&world);
    world.flush_block_updates();
    let mut out = Vec::with_capacity(scenario.hashed_ticks);
    for tick in 0..scenario.ticks {
        step_in(&server, &world, StepMode::Lockstep, tick);
        let (hash, _) = hash_world(&world, scenario.area, scenario.mask);
        out.push(hash.combined());
    }
    if regions {
        assert_one_region(&world, scenario.name);
    }
    let left = world
        .entities
        .load()
        .iter()
        .filter(|entity| entity.get_living_entity().is_some())
        .count();
    drop(fixed_roll);
    server.shutdown().await;
    Ok((out, left))
}

async fn compare(scenario: &Scenario, regions: bool) -> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = Restore;
    let (plain, plain_left) = hashes(scenario, regions, [false; 3]).await?;
    let distinct: std::collections::HashSet<_> = plain.iter().collect();
    assert!(
        distinct.len() >= 10,
        "{}: the scenario looks idle ({} distinct states)",
        scenario.name,
        distinct.len()
    );
    // Each switch alone, then all three.
    for switches in [
        [true, false, false],
        [false, true, false],
        [false, false, true],
        [true; 3],
    ] {
        let (optimised, optimised_left) = hashes(scenario, regions, switches).await?;
        for (tick, (a, b)) in plain.iter().zip(&optimised).enumerate() {
            assert_eq!(
                a, b,
                "{} (regions {regions}, switches {switches:?}): optimised run differs after tick \
                 {tick}",
                scenario.name
            );
        }
        assert_eq!(plain_left, optimised_left, "switches {switches:?}");
    }
    if scenario.name == "lith_cramming_farm" {
        // 65 mobs; the shaft is over the limit, so cramming must have killed some of its 40.
        // (Items and orbs are not counted.)
        assert!(
            plain_left < 65,
            "{}: no mob died of cramming ({plain_left} left)",
            scenario.name
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn lith_identity_cramming_farm() -> Result<(), Box<dyn std::error::Error>> {
    compare(&push_scenario("lith_cramming_farm"), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn lith_identity_region_cramming_farm() -> Result<(), Box<dyn std::error::Error>> {
    compare(&push_scenario("lith_cramming_farm"), true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn lith_identity_vehicle_yard() -> Result<(), Box<dyn std::error::Error>> {
    compare(&push_scenario("lith_vehicle_yard"), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn lith_identity_region_vehicle_yard() -> Result<(), Box<dyn std::error::Error>> {
    compare(&push_scenario("lith_vehicle_yard"), true).await
}

/// Areas the cell grid cannot cover (`CellRange::of` gives none): every entity is tested.
fn unbounded_queries_match_the_plain_index(world: &World) {
    let ids = |list: Vec<Arc<dyn EntityBase>>| {
        list.iter()
            .map(|entity| entity.get_entity().entity_id)
            .collect::<Vec<_>>()
    };
    let (inf, nan) = (f64::INFINITY, f64::NAN);
    for (min, max) in [
        ((-inf, -inf, -inf), (inf, inf, inf)),
        ((-inf, 60.0, -2.0), (0.0, 70.0, 2.0)),
        ((nan, 60.0, -2.0), (2.0, 70.0, 2.0)),
        ((nan, nan, nan), (nan, nan, nan)),
    ] {
        let area = BoundingBox::new(
            Vector3::new(min.0, min.1, min.2),
            Vector3::new(max.0, max.1, max.2),
        );
        pumpkin_util::lith::ENTITY_BOX_QUERY.set(false);
        let plain_all = ids(world.get_all_at_box(&area));
        let plain_pushable = ids(world.get_pushable_kinds_at_box(&area));
        pumpkin_util::lith::ENTITY_BOX_QUERY.set(true);
        assert_eq!(plain_all, ids(world.get_all_at_box(&area)), "{area:?}");
        assert_eq!(
            plain_pushable,
            ids(world.get_pushable_kinds_at_box(&area)),
            "{area:?}"
        );
    }
}

/// Random entities (mobs, items, boats, a wide interaction box) moving between random spots and
/// random query boxes: the index gives the same entities in the same order with
/// `entity_box_query` on and off, and the pushable query is the plain query without the kinds
/// that can never be pushed.
#[tokio::test(flavor = "multi_thread")]
async fn entity_box_queries_match_the_plain_index() -> Result<(), Box<dyn std::error::Error>> {
    use rand::{RngExt, SeedableRng};
    let _serial = SWITCHES.lock().await;
    let _restore = Restore;
    let folder = tempfile::tempdir()?;
    let world = crate::entity::ai::test_support::world(&folder);
    let mut rng = rand::rngs::StdRng::seed_from_u64(0x5eed);
    let kinds = [
        &EntityType::COW,
        &EntityType::ITEM,
        &EntityType::OAK_BOAT,
        &EntityType::MINECART,
        &EntityType::EXPERIENCE_ORB,
        &EntityType::ARROW,
        &EntityType::ZOMBIE,
    ];
    let mut entities: Vec<Arc<dyn EntityBase>> = Vec::new();
    for i in 0..300 {
        let pos = Vector3::new(
            rng.random_range(-12.0..12.0),
            rng.random_range(60.0..70.0),
            rng.random_range(-12.0..12.0),
        );
        entities.push(crate::entity::r#type::from_type(
            kinds[i % kinds.len()],
            pos,
            &world,
            uuid::Uuid::from_u128(i as u128 + 1),
        ));
    }
    let wide = crate::entity::interaction::InteractionEntity::new(crate::entity::Entity::new(
        world.clone(),
        Vector3::new(0.0, 64.0, 0.0),
        &EntityType::INTERACTION,
    ));
    wide.set_width(300.0);
    entities.insert(150, wide);
    world.entities.store(Arc::new(entities.clone()));
    let ids = |list: Vec<Arc<dyn EntityBase>>| {
        list.iter()
            .map(|entity| entity.get_entity().entity_id)
            .collect::<Vec<_>>()
    };
    let mut queries = 0;
    for round in 0..40 {
        // Move a third of the entities, some across cells, some within one.
        for entity in entities.iter().skip(round % 3).step_by(3) {
            let pos = entity.get_entity().pos.load();
            let step = if round % 2 == 0 { 0.3 } else { 5.0 };
            entity.get_entity().set_pos(Vector3::new(
                pos.x + rng.random_range(-step..step),
                pos.y,
                pos.z + rng.random_range(-step..step),
            ));
        }
        for _ in 0..50 {
            let min = Vector3::new(
                rng.random_range(-14.0..14.0),
                rng.random_range(58.0..72.0),
                rng.random_range(-14.0..14.0),
            );
            let size = if rng.random_bool(0.7) { 2.0 } else { 20.0 };
            let max = Vector3::new(
                min.x + rng.random_range(0.0..size),
                min.y + rng.random_range(0.0..size),
                min.z + rng.random_range(0.0..size),
            );
            let area = BoundingBox::new(min, max);
            pumpkin_util::lith::ENTITY_BOX_QUERY.set(false);
            let plain = ids(world.get_entities_at_box(&area));
            let plain_all = ids(world.get_all_at_box(&area));
            let plain_pushable = ids(world.get_pushable_kinds_at_box(&area));
            pumpkin_util::lith::ENTITY_BOX_QUERY.set(true);
            assert_eq!(plain, ids(world.get_entities_at_box(&area)), "{area:?}");
            assert_eq!(plain_all, ids(world.get_all_at_box(&area)), "{area:?}");
            assert_eq!(
                plain_pushable,
                ids(world.get_pushable_kinds_at_box(&area)),
                "{area:?}"
            );
            let expected: Vec<i32> = world
                .get_all_at_box(&area)
                .iter()
                .filter(|entity| entity.get_living_entity().is_some() || entity.is_pushable())
                .map(|entity| entity.get_entity().entity_id)
                .collect();
            assert_eq!(plain_pushable, expected, "{area:?}");
            queries += usize::from(!plain.is_empty());
        }
    }
    assert!(queries > 500, "too few queries found anything ({queries})");
    unbounded_queries_match_the_plain_index(&world);
    world.level.shutdown().await;
    Ok(())
}

/// Kills the pusher and the last cow of [`vehicle_event_between_two_cows`] when a minecart
/// fires its collision event.
struct KillOnCollision(
    Vec<Arc<dyn EntityBase>>,
    Arc<std::sync::atomic::AtomicUsize>,
);

impl
    crate::plugin::EventRwHandler<
        crate::plugin::api::events::vehicle::vehicle_entity_collision::VehicleEntityCollisionEvent,
    > for KillOnCollision
{
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<crate::server::Server>,
        _event: &'a mut crate::plugin::api::events::vehicle::vehicle_entity_collision::VehicleEntityCollisionEvent,
    ) -> crate::plugin::BoxFuture<'a, ()> {
        Box::pin(async move {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            for entity in &self.0 {
                if let Some(living) = entity.get_living_entity() {
                    living.health.store(0.0);
                }
            }
        })
    }
}

/// One pushing pass of a cow over a cow, a minecart and a cow, with a plugin that kills the
/// pusher and the last cow in the minecart's collision event: the velocities after the pass.
async fn vehicle_event_between_two_cows(
    reuse: bool,
) -> Result<(Vec<Vector3<f64>>, usize), Box<dyn std::error::Error>> {
    pumpkin_util::lith::PUSH_CHECK_REUSE.set(reuse);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    load_chunks(&world, 1);
    let at = |kind, n: u128, x: f64, z: f64| {
        let entity = crate::entity::r#type::from_type(
            kind,
            Vector3::new(x, 64.0, z),
            &world,
            uuid::Uuid::from_u128(0x4000 + n),
        );
        entity.get_entity().yaw.store(0.0);
        entity
            .get_entity()
            .velocity
            .store(Vector3::new(0.0, 0.0, 0.0));
        entity
    };
    let pusher = at(&EntityType::COW, 0, 0.5, 0.5);
    let first = at(&EntityType::COW, 1, 0.8, 0.5);
    let cart = at(&EntityType::MINECART, 2, 0.5, 0.8);
    let last = at(&EntityType::COW, 3, 0.2, 0.3);
    let all = vec![pusher.clone(), first, cart, last.clone()];
    world.entities.store(Arc::new(all.clone()));
    let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    server.plugin_manager.register_blocking(
        Arc::new(KillOnCollision(vec![pusher.clone(), last], fired.clone())),
        crate::plugin::EventPriority::Normal,
        None,
    );
    pusher
        .get_living_entity()
        .ok_or("a cow is living")?
        .push_entities(pusher.as_ref());
    let velocities = all
        .iter()
        .map(|entity| entity.get_entity().velocity.load())
        .collect();
    server.shutdown().await;
    Ok((velocities, fired.load(std::sync::atomic::Ordering::Relaxed)))
}

/// `push_check_reuse` asks `isPushable` again after a boat or minecart push, whose collision
/// event can run plugin code that changes the pusher or later candidates.
#[tokio::test(flavor = "multi_thread")]
async fn push_check_reuse_asks_again_after_a_vehicle_event()
-> Result<(), Box<dyn std::error::Error>> {
    let _serial = SWITCHES.lock().await;
    let _restore = Restore;
    let (plain, plain_fired) = vehicle_event_between_two_cows(false).await?;
    let (reused, reused_fired) = vehicle_event_between_two_cows(true).await?;
    assert!(plain_fired > 0, "the minecart fired no collision event");
    assert_eq!(plain_fired, reused_fired);
    let still = Vector3::new(0.0, 0.0, 0.0);
    assert_ne!(plain[1], still, "the first cow was not pushed");
    assert_eq!(plain[3], still, "the dead last cow was pushed");
    assert_eq!(plain, reused);
    Ok(())
}

/// `push_check_reuse` is taken only by mobs whose `doPush` does nothing: every mob that overrides
/// `do_push` must also override `do_push_has_effects` (checked over the source files).
#[test]
fn every_do_push_override_reports_its_effects() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("source folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut overriding = 0;
    for path in files {
        let text = std::fs::read_to_string(&path).expect("source file");
        let pushes = text.matches("fn do_push(").count();
        if pushes == 0 {
            continue;
        }
        overriding += pushes;
        assert_eq!(
            pushes,
            text.matches("fn do_push_has_effects(").count(),
            "{}: `do_push` without `do_push_has_effects`",
            path.display()
        );
    }
    // The trait default, the iron golem and the sulfur cube.
    assert!(overriding >= 3, "found only {overriding} `do_push`");
}
