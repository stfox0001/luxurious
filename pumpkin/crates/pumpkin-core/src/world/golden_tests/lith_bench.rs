//! Profile of the game logic (Lithium-style step): mobs, a crowded pen, item entities, hoppers
//! and idle block entities, each on a fresh test server, timed per server tick, then a per-type
//! split of the entity and block entity time.
//!
//! Run it with optimisations, it is ignored by default:
//! `cargo test --release -p pumpkin-core lith_profile -- --ignored --nocapture`
//! `PUMPKIN_LITH_BENCH=mobs,crowd,items,hoppers,bes,all` picks the workloads (default: all of them).

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use pumpkin_data::{dimension::Dimension, entity::EntityType, item::Item};
use pumpkin_util::math::vector3::Vector3;

use super::{fill, load_chunks, put, quiet_rules, set_items, step};
use crate::world::World;

/// Builds one workload in a fresh world.
type Build = fn(&Arc<World>);

const WARMUP: usize = 60;
const MEASURED: usize = 300;

fn spawn(world: &Arc<World>, kind: &'static EntityType, x: f64, z: f64) {
    let entity = crate::entity::r#type::from_type(
        kind,
        Vector3::new(x, 64.0, z),
        world,
        uuid::Uuid::new_v4(),
    );
    world.spawn_entity(entity);
}

fn spawn_item(world: &Arc<World>, item: &'static Item, x: f64, z: f64) {
    let entity =
        crate::entity::Entity::new(world.clone(), Vector3::new(x, 64.2, z), &EntityType::ITEM);
    world.spawn_entity(Arc::new(crate::entity::item::ItemEntity::new(
        entity,
        pumpkin_data::item_stack::ItemStack::new(1, item),
    )));
}

/// A stone floor at y 63 and a two-high wall around `(-half..half)`.
fn pen(world: &Arc<World>, half: i32) {
    fill(world, (-half - 1, 63, -half - 1), (half, 63, half), "stone");
    for y in 64..=65 {
        fill(
            world,
            (-half - 1, y, -half - 1),
            (half, y, -half - 1),
            "stone",
        );
        fill(world, (-half - 1, y, half), (half, y, half), "stone");
        fill(
            world,
            (-half - 1, y, -half - 1),
            (-half - 1, y, half),
            "stone",
        );
        fill(world, (half, y, -half - 1), (half, y, half), "stone");
    }
}

fn build_mobs(world: &Arc<World>) {
    pen(world, 30);
    let kinds = [
        &EntityType::COW,
        &EntityType::SHEEP,
        &EntityType::PIG,
        &EntityType::CHICKEN,
        &EntityType::VILLAGER,
    ];
    let mut n = 0;
    for x in (-28..28).step_by(2) {
        for z in (-28..28).step_by(2) {
            spawn(
                world,
                kinds[n % kinds.len()],
                f64::from(x) + 0.5,
                f64::from(z) + 0.5,
            );
            n += 1;
        }
    }
}

fn build_crowd(world: &Arc<World>) {
    pen(world, 3);
    for i in 0..200 {
        let x = f64::from(i % 6) - 2.5;
        let z = f64::from((i / 6) % 6) - 2.5;
        spawn(world, &EntityType::COW, x, z);
    }
}

/// Item entities in [`build_killroom`].
const KILLROOM_ITEMS: usize = 900;

/// A mob farm's kill room: 48 cows packed in a 4x4 pen among 900 item entities of ten kinds
/// (pushing and cramming checks that see many entities that cannot be pushed). The items are
/// tools that do not stack, so none merge away, and they start at rest.
fn build_killroom(world: &Arc<World>) {
    pen(world, 2);
    let items = [
        &Item::IRON_SWORD,
        &Item::STONE_SWORD,
        &Item::WOODEN_SWORD,
        &Item::GOLDEN_SWORD,
        &Item::IRON_PICKAXE,
        &Item::IRON_AXE,
        &Item::IRON_SHOVEL,
        &Item::IRON_HOE,
        &Item::BOW,
        &Item::SHEARS,
    ];
    for i in 0..KILLROOM_ITEMS {
        let entity = crate::entity::Entity::new(
            world.clone(),
            Vector3::new(
                f64::from((i % 30) as u8) * 0.13 - 1.95,
                64.2,
                f64::from((i / 30) as u8) * 0.13 - 1.95,
            ),
            &EntityType::ITEM,
        );
        let item = Arc::new(crate::entity::item::ItemEntity::new(
            entity,
            pumpkin_data::item_stack::ItemStack::new(1, items[i % items.len()]),
        ));
        item.get_entity().yaw.store(0.0);
        item.get_entity()
            .velocity
            .store(Vector3::new(0.0, 0.0, 0.0));
        world.spawn_entity(item);
    }
    for i in 0..48 {
        let x = f64::from(i % 4) - 1.5;
        let z = f64::from((i / 4) % 4) - 1.5;
        spawn(world, &EntityType::COW, x, z);
    }
}

fn build_items(world: &Arc<World>) {
    pen(world, 30);
    let items = [
        &Item::COBBLESTONE,
        &Item::DIRT,
        &Item::STONE,
        &Item::OAK_PLANKS,
        &Item::STICK,
        &Item::IRON_INGOT,
        &Item::GOLD_INGOT,
        &Item::DIAMOND,
        &Item::REDSTONE,
        &Item::BONE,
    ];
    let mut n = 0;
    // 1.5 blocks apart: equal neighbours stay out of merge reach at the start.
    for x in 0..38 {
        for z in 0..38 {
            let item = items[n % items.len()];
            spawn_item(
                world,
                item,
                f64::from(x) * 1.5 - 28.0,
                f64::from(z) * 1.5 - 28.0,
            );
            n += 1;
        }
    }
}

fn build_hoppers(world: &Arc<World>) {
    fill(world, (-34, 62, -34), (34, 62, 34), "stone");
    // 1024 idle hoppers, 2 apart: nothing above, nothing below (the chains replace 40 of them,
    // 1144 hoppers in all).
    for x in 0..32 {
        for z in 0..32 {
            put(world, (x * 2 - 32, 66, z * 2 - 32), "hopper[facing=down]");
        }
    }
    // 40 chains: chest -> 4 hoppers -> chest.
    for c in 0..40 {
        let z = c - 20;
        put(world, (5, 67, z), "chest[facing=south]");
        set_items(
            world,
            (5, 67, z),
            &[(0, 64, "cobblestone"), (1, 64, "dirt"), (2, 64, "stone")],
        );
        put(world, (5, 66, z), "hopper[facing=east]");
        for x in 6..=8 {
            put(world, (x, 66, z), "hopper[facing=east]");
        }
        put(world, (9, 66, z), "chest[facing=south]");
    }
}

/// 5000 hoppers, mostly idle: 50 rows of 50 collection hoppers (nothing above them) over 50
/// chains of 50 hoppers that end in a chest. Five rows get items from a chest above their first
/// collection hopper and stay busy for the whole run.
fn build_idle_hoppers(world: &Arc<World>) {
    fill(world, (-30, 60, -30), (30, 60, 30), "stone");
    for z in -25..25 {
        for x in -25..25 {
            put(world, (x, 62, z), "hopper[facing=down]");
            put(world, (x, 61, z), "hopper[facing=east]");
        }
        put(world, (25, 61, z), "chest[facing=south]");
        if z % 10 == 0 {
            put(world, (-25, 63, z), "chest[facing=south]");
            set_items(
                world,
                (-25, 63, z),
                &[(0, 64, "cobblestone"), (1, 64, "dirt"), (2, 64, "stone")],
            );
        }
    }
}

fn build_block_entities(world: &Arc<World>) {
    fill(world, (-34, 62, -34), (34, 62, 34), "stone");
    for x in 0..20 {
        for z in 0..15 {
            put(world, (x * 3 - 30, 64, z * 4 - 30), "furnace");
            put(world, (x * 3 - 30, 64, z * 4 - 28), "chest");
        }
    }
}

/// Zombies hunting villagers under a roof: targeting, pathfinding, melee.
fn build_hostile(world: &Arc<World>) {
    pen(world, 30);
    fill(world, (-31, 69, -31), (30, 69, 30), "stone");
    let mut n = 0;
    for x in (-28..28).step_by(4) {
        for z in (-28..28).step_by(4) {
            let kind = if n % 3 == 0 {
                &EntityType::VILLAGER
            } else if n % 3 == 1 {
                &EntityType::ZOMBIE
            } else {
                &EntityType::SKELETON
            };
            spawn(world, kind, f64::from(x) + 0.5, f64::from(z) + 0.5);
            n += 1;
        }
    }
}

/// An item farm floor: items fall on a layer of hoppers that feed chests.
fn build_farm(world: &Arc<World>) {
    fill(world, (-20, 61, -20), (20, 61, 20), "stone");
    for x in -16..16 {
        for z in -16..16 {
            put(world, (x, 63, z), "hopper[facing=down]");
            if (x + z) % 4 == 0 {
                put(world, (x, 62, z), "chest");
            }
        }
    }
    let items = [
        &Item::BONE,
        &Item::ROTTEN_FLESH,
        &Item::ARROW,
        &Item::STRING,
    ];
    let mut n = 0;
    for x in 0..40 {
        for z in 0..20 {
            spawn_item(
                world,
                items[n % items.len()],
                f64::from(x) * 0.8 - 16.0,
                f64::from(z) * 1.6 - 16.0,
            );
            n += 1;
        }
    }
    for i in 0..60 {
        spawn(
            world,
            &EntityType::COW,
            f64::from(i % 10) * 3.0 - 15.0,
            f64::from(i / 10) * 5.0 - 15.0,
        );
    }
}

/// Six of most land mob types, roofed: finds the types whose tick costs far more than others.
fn build_zoo(world: &Arc<World>) {
    pen(world, 30);
    fill(world, (-31, 69, -31), (30, 69, 30), "stone");
    let kinds: [&'static EntityType; 57] = [
        &EntityType::ALLAY,
        &EntityType::ARMADILLO,
        &EntityType::BAT,
        &EntityType::BEE,
        &EntityType::BLAZE,
        &EntityType::BOGGED,
        &EntityType::BREEZE,
        &EntityType::CAMEL,
        &EntityType::CAT,
        &EntityType::CAVE_SPIDER,
        &EntityType::CHICKEN,
        &EntityType::COPPER_GOLEM,
        &EntityType::COW,
        &EntityType::CREEPER,
        &EntityType::DONKEY,
        &EntityType::ENDERMAN,
        &EntityType::ENDERMITE,
        &EntityType::EVOKER,
        &EntityType::FOX,
        &EntityType::FROG,
        &EntityType::GOAT,
        &EntityType::HOGLIN,
        &EntityType::HORSE,
        &EntityType::HUSK,
        &EntityType::IRON_GOLEM,
        &EntityType::LLAMA,
        &EntityType::MOOSHROOM,
        &EntityType::MULE,
        &EntityType::OCELOT,
        &EntityType::PANDA,
        &EntityType::PARROT,
        &EntityType::PIG,
        &EntityType::PIGLIN,
        &EntityType::PIGLIN_BRUTE,
        &EntityType::PILLAGER,
        &EntityType::POLAR_BEAR,
        &EntityType::RABBIT,
        &EntityType::RAVAGER,
        &EntityType::SHEEP,
        &EntityType::SILVERFISH,
        &EntityType::SKELETON,
        &EntityType::SLIME,
        &EntityType::SNIFFER,
        &EntityType::SNOW_GOLEM,
        &EntityType::SPIDER,
        &EntityType::STRAY,
        &EntityType::STRIDER,
        &EntityType::TURTLE,
        &EntityType::VINDICATOR,
        &EntityType::WANDERING_TRADER,
        &EntityType::WITCH,
        &EntityType::WITHER_SKELETON,
        &EntityType::WOLF,
        &EntityType::ZOGLIN,
        &EntityType::ZOMBIE,
        &EntityType::ZOMBIE_VILLAGER,
        &EntityType::ZOMBIFIED_PIGLIN,
    ];
    let mut n = 0;
    for kind in kinds {
        for _ in 0..6 {
            let x = f64::from(n % 28) * 2.0 - 27.5;
            let z = f64::from(n / 28) * 2.0 - 27.5;
            spawn(world, kind, x, z);
            n += 1;
        }
    }
}

/// The mob pen next to a machine that flips 64 blocks between stone and air every tick.
fn build_churn(world: &Arc<World>) {
    build_mobs(world);
}

fn churn_tick(world: &Arc<World>, tick: usize) {
    let spec = if tick.is_multiple_of(2) {
        "stone"
    } else {
        "air"
    };
    for i in 0..64 {
        super::put_strict(world, (-40 + i % 8, 70, -40 + i / 8), spec);
    }
}

fn build_all(world: &Arc<World>) {
    build_mobs(world);
    build_hoppers(world);
    build_block_entities(world);
}

fn percentile(sorted: &[f64], q: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * q).round() as usize]
}

/// Ticks every entity once in list order and times each type (the serial path).
fn split_entities(
    world: &Arc<World>,
    server: &crate::server::Server,
) -> BTreeMap<String, (usize, f64)> {
    let mut by_type: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    let entities = world.entities.load_full();
    for entity in entities.iter() {
        let base = entity.get_entity();
        if base.is_removed() {
            continue;
        }
        let t = Instant::now();
        crate::world::tick_entity(entity.as_ref(), server);
        let entry = by_type
            .entry(base.entity_type.resource_name.to_owned())
            .or_default();
        entry.0 += 1;
        entry.1 += t.elapsed().as_secs_f64() * 1000.0;
    }
    by_type
}

fn split_block_entities(world: &Arc<World>) -> BTreeMap<String, (usize, f64)> {
    let mut by_type: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    let mut all = Vec::new();
    for chunk in &world.block_entities {
        all.extend(chunk.ordered());
    }
    all.sort_unstable_by_key(|(order, _)| *order);
    for (_, be) in all {
        let t = Instant::now();
        be.tick(world);
        world.flush_output_signal_queue();
        let entry = by_type
            .entry(be.resource_location().to_owned())
            .or_default();
        entry.0 += 1;
        entry.1 += t.elapsed().as_secs_f64() * 1000.0;
    }
    by_type
}

#[expect(clippy::print_stderr, reason = "the benchmark reports its timings")]
async fn profile(name: &str, build: fn(&Arc<World>)) -> Result<(), Box<dyn std::error::Error>> {
    let before: fn(&Arc<World>, usize) = if name == "churn" {
        churn_tick
    } else {
        |_, _| {}
    };
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    // `PUMPKIN_LITH_PROBES=0` times the ticks without the probe spans (for on/off comparisons).
    crate::world::probe::set_enabled(std::env::var("PUMPKIN_LITH_PROBES").as_deref() != Ok("0"));
    load_chunks(&world, 3);
    build(&world);
    world.flush_block_updates();
    let item_count = || {
        world
            .entities
            .load()
            .iter()
            .filter(|entity| entity.get_entity().entity_type == &EntityType::ITEM)
            .count()
    };
    for tick in 0..WARMUP {
        before(&world, tick);
        step(&server);
    }
    crate::world::probe::take();
    let mut ms = Vec::with_capacity(MEASURED);
    for tick in 0..MEASURED {
        // The timer covers the workload's own block changes too (`churn`): their navigation
        // notifications are part of what is measured.
        let t = Instant::now();
        before(&world, tick);
        step(&server);
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    if name == "killroom" {
        // The workload must keep its items through the measurement (none merged or despawned).
        assert_eq!(item_count(), KILLROOM_ITEMS, "killroom lost items");
    }
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    ms.sort_by(f64::total_cmp);
    eprintln!(
        "[lith] {name}: entities {} block entities {}; tick ms mean {mean:.3} p50 {:.3} p95 {:.3} max {:.3}",
        world.entities.load().len(),
        world
            .block_entities
            .iter()
            .map(|c| c.ordered().count())
            .sum::<usize>(),
        percentile(&ms, 0.5),
        percentile(&ms, 0.95),
        percentile(&ms, 1.0),
    );
    let phases = crate::world::probe::take();
    let line = phases
        .iter()
        .fold(String::new(), |mut line, (phase, total)| {
            let _ = std::fmt::Write::write_fmt(
                &mut line,
                format_args!(" {phase} {:.3}", total / MEASURED as f64),
            );
            line
        });
    eprintln!("[lith] {name}: phases ms/tick:{line}");
    // Per-type split, summed over 20 serial passes.
    let mut entity_split: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    let mut be_split: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    for _ in 0..20 {
        for (k, (n, t)) in split_entities(&world, &server) {
            let e = entity_split.entry(k).or_default();
            e.0 = n;
            e.1 += t / 20.0;
        }
        for (k, (n, t)) in split_block_entities(&world) {
            let e = be_split.entry(k).or_default();
            e.0 = n;
            e.1 += t / 20.0;
        }
    }
    for (k, (n, t)) in entity_split {
        eprintln!(
            "[lith] {name}:   entity {k}: {n} x, {t:.3} ms/pass, {:.2} us each",
            t * 1000.0 / n.max(1) as f64
        );
    }
    for (k, (n, t)) in be_split {
        eprintln!(
            "[lith] {name}:   block entity {k}: {n} x, {t:.3} ms/pass, {:.2} us each",
            t * 1000.0 / n.max(1) as f64
        );
    }
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark, run with --release --ignored --nocapture"]
async fn lith_profile() -> Result<(), Box<dyn std::error::Error>> {
    /// Gives back the switches and the probe settings as they were, also on a failure.
    struct Restore(Vec<bool>, bool, bool, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            for (switch, &on) in pumpkin_util::lith::ALL.iter().zip(&self.0) {
                switch.set(on);
            }
            crate::world::probe::set_enabled(self.1);
            crate::world::probe::set_check_plans(self.2);
            crate::world::probe::set_spans(self.3);
        }
    }
    // The switches are process-wide: never next to an identity test.
    let _serial = crate::world::probe::LITH_SWITCHES.lock().await;
    let _restore = Restore(
        pumpkin_util::lith::ALL
            .iter()
            .map(|switch| switch.on())
            .collect(),
        crate::world::probe::set_enabled(true),
        // Plans are not made twice for comparison while timing.
        crate::world::probe::set_check_plans(false),
        // `PUMPKIN_LITH_SPANS=0`: phase marks only, no spans (clean wall times of parallel phases).
        crate::world::probe::set_spans(
            std::env::var("PUMPKIN_LITH_SPANS").map_or(true, |v| v != "0"),
        ),
    );
    let pick = std::env::var("PUMPKIN_LITH_BENCH").unwrap_or_default();
    // `PUMPKIN_LITH_OFF=all` or a comma list of switch names runs the plain paths.
    let off = std::env::var("PUMPKIN_LITH_OFF").unwrap_or_default();
    for name in off.split(',').filter(|name| !name.is_empty()) {
        if name == "all" {
            pumpkin_util::lith::set_all(false);
        } else {
            assert!(pumpkin_util::lith::set(name, false), "no switch {name}");
        }
    }
    // `PUMPKIN_LITH_PROBES=0` times the ticks without the phase probes (their lock costs time).
    crate::world::probe::set_enabled(std::env::var("PUMPKIN_LITH_PROBES").as_deref() != Ok("0"));
    let wants = |name: &str| pick.is_empty() || pick.split(',').any(|p| p == name);
    let workloads: [(&str, Build); 12] = [
        ("killroom", build_killroom),
        ("churn", build_churn),
        ("zoo", build_zoo),
        ("hostile", build_hostile),
        ("farm", build_farm),
        ("mobs", build_mobs),
        ("crowd", build_crowd),
        ("items", build_items),
        ("hoppers", build_hoppers),
        ("idle_hoppers", build_idle_hoppers),
        ("bes", build_block_entities),
        ("all", build_all),
    ];
    for (name, build) in workloads {
        if wants(name) {
            profile(name, build).await?;
        }
    }
    Ok(())
}
