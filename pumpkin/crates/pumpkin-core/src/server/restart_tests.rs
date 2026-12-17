//! What one server saves and the next one on the same world loads.

use std::sync::{Arc, PoisonError};

use pumpkin_data::{dimension::Dimension, entity::EntityType};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
use pumpkin_world::world_info::data_files::load_saved_data;
use uuid::Uuid;

use super::Server;
use crate::{
    entity::{Entity, EntityBase, decoration::end_crystal::EndCrystalEntity},
    world::{
        map::MapData,
        scoreboard::server_tests::{TestResult, run, server, shutdown},
    },
};

/// The result of each command in each world, `None` if it fails.
fn results(server: &Arc<Server>, commands: &[&str]) -> Vec<(String, Option<i32>)> {
    let worlds = server.worlds.load();
    let results = worlds.iter().flat_map(|world| {
        commands.iter().map(|command| {
            let name = format!("{}: {command}", world.dimension.minecraft_name);
            (name, run(server, world, command).ok())
        })
    });
    results.collect()
}

/// Whether it rains and thunders in the overworld, and for how long.
fn weather(server: &Server) -> (bool, i32, bool, i32) {
    let worlds = server.worlds.load();
    let weather = worlds[0]
        .weather
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    (
        weather.raining,
        weather.rain_time,
        weather.thundering,
        weather.thunder_time,
    )
}

fn uuids(server: &Server) -> Vec<Uuid> {
    let worlds = server.worlds.load();
    worlds.iter().map(|world| world.uuid).collect()
}

#[tokio::test]
async fn the_next_server_goes_on_from_the_last_save() -> TestResult {
    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let worlds = first.worlds.load_full();
    for command in [
        "time set 61000",
        "weather thunder 4321",
        "scoreboard objectives add obj dummy",
        "scoreboard players set Alice obj 42",
        "team add red_team",
        "team join red_team Alice",
        "bossbar add pk:bar \"Bar\"",
        "bossbar set pk:bar value 33",
        "data merge storage a:b {v:7}",
        "worldborder set 500",
    ] {
        assert!(run(&first, &worlds[0], command).is_ok(), "{command}");
    }
    assert!(run(&first, &worlds[1], "worldborder set 300").is_ok());
    worlds[0]
        .level_time
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .world_age = 123_456;
    first.save_all().await?;
    shutdown(&first).await;

    let second = server(&folder).await?;
    let queries = [
        "time query gametime",
        "time query day repetition",
        "scoreboard players get Alice obj",
        "team list red_team",
        "bossbar get pk:bar value",
        "data get storage a:b v",
        "worldborder get",
    ];
    // The nether has no default clock, so it has no day to query.
    let expected = |day, border| {
        [
            Some(123_456),
            day,
            Some(42),
            Some(1),
            Some(33),
            Some(7),
            Some(border),
        ]
    };
    let loaded = results(&second, &queries);
    let values: Vec<_> = loaded.iter().map(|(_, value)| *value).collect();
    assert_eq!(
        values,
        [expected(Some(2), 500), expected(None, 300)].concat(),
        "{loaded:#?}"
    );

    assert_eq!(weather(&second), (true, 4321, true, 4321));
    shutdown(&second).await;
    Ok(())
}

#[tokio::test]
async fn a_world_keeps_its_uuid() -> TestResult {
    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let saved = uuids(&first);
    assert_ne!(saved[0], saved[1]);
    shutdown(&first).await;

    let second = server(&folder).await?;
    assert_eq!(uuids(&second), saved);
    shutdown(&second).await;
    Ok(())
}

#[tokio::test]
async fn a_world_of_a_plugin_keeps_its_uuid_and_a_copy_gets_its_own() -> TestResult {
    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let world = first.create_world("extra".to_string(), Dimension::OVERWORLD);
    assert!(run(&first, &world, "worldborder set 700").is_ok());
    first.save_all().await?;
    shutdown(&first).await;
    let metadata = "dimensions/minecraft/overworld/data/paper/metadata.dat";
    let copy = folder.path().join("copy").join(metadata);
    std::fs::create_dir_all(copy.parent().ok_or("a folder")?)?;
    std::fs::copy(folder.path().join("extra").join(metadata), copy)?;

    let second = server(&folder).await?;
    let loaded = second.create_world("extra".to_string(), Dimension::OVERWORLD);
    assert_eq!(loaded.uuid, world.uuid);
    assert_eq!(run(&second, &loaded, "worldborder get").ok(), Some(700));
    let copy = second.create_world("copy".to_string(), Dimension::OVERWORLD);
    assert_ne!(copy.uuid, world.uuid);
    shutdown(&second).await;
    Ok(())
}

/// Some programs lock a file while they read it.
#[cfg(windows)]
#[tokio::test]
async fn a_file_that_is_locked_at_the_start_is_not_replaced() -> TestResult {
    use std::os::windows::fs::OpenOptionsExt;

    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let saved = uuids(&first);
    let worlds = first.worlds.load_full();
    assert!(run(&first, &worlds[0], "worldborder set 500").is_ok());
    first.save_all().await?;
    shutdown(&first).await;

    let data_dir = folder.path().join("dimensions/minecraft/overworld/data");
    let mut locked = Vec::new();
    for file in ["minecraft/world_border.dat", "paper/metadata.dat"] {
        let mut options = std::fs::OpenOptions::new();
        locked.push(options.read(true).share_mode(0).open(data_dir.join(file))?);
    }
    let second = server(&folder).await?;
    drop(locked);
    second.save_all().await?;
    shutdown(&second).await;

    let third = server(&folder).await?;
    assert_eq!(uuids(&third), saved);
    let worlds = third.worlds.load_full();
    assert_eq!(run(&third, &worlds[0], "worldborder get").ok(), Some(500));
    shutdown(&third).await;
    Ok(())
}

#[tokio::test]
async fn the_next_server_has_the_maps_and_goes_on_with_their_ids() -> TestResult {
    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let new_map = |x: f64| MapData::create_fresh("minecraft:overworld", x, 0.0, 0, true, false);
    let ids = [
        first.create_map(new_map(0.0)),
        first.create_map(new_map(500.0)),
    ];
    assert_eq!(ids, [0, 1]);
    let map = first.map_manager.get_map(1).ok_or("a map")?;
    map.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .set_color(3, 5, 200);
    first.save_all().await?;
    shutdown(&first).await;

    let maps = folder.path().join("data/minecraft/maps");
    assert_eq!(
        load_saved_data(&maps.join("last_id.dat"))?.get_int("map"),
        Some(1)
    );
    // A world that vanilla saved has the id only in this file, and one of an older Pumpkin
    // version only in level.dat.
    for lost in ["last_id.dat", "../../../level.dat"] {
        std::fs::remove_file(maps.join(lost))?;
        let next = server(&folder).await?;
        let map = next.map_manager.get_map(1).ok_or("the saved map")?;
        let map = map.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!((map.center_x, map.center_z), (512, 0));
        assert_eq!(map.colors[5 * 128 + 3], 200);
        let id = next.create_map(new_map(0.0));
        assert!(id > 1, "{lost}: {id}");
        next.save_all().await?;
        shutdown(&next).await;
    }
    Ok(())
}

#[tokio::test]
async fn a_dragon_fight_goes_on_after_a_restart() -> TestResult {
    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let end = first.create_world("end".to_string(), Dimension::THE_END);
    let dragon = Uuid::from_u128(5);
    let gateways = {
        let fight = end.dragon_fight.as_ref().ok_or("a fight")?;
        let mut fight = fight.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(fight.needs_state_scanning);
        fight.needs_state_scanning = false;
        fight.previously_killed = true;
        fight.dragon_uuid = Some(dragon);
        fight.gateways.pop();
        fight.gateways.clone()
    };
    first.save_all().await?;
    shutdown(&first).await;

    let second = server(&folder).await?;
    let end = second.create_world("end".to_string(), Dimension::THE_END);
    let fight = end.dragon_fight.as_ref().ok_or("a fight")?;
    let fight = fight.lock().unwrap_or_else(PoisonError::into_inner).clone();
    // A scan would bring back the crystals and the first kill's egg and experience.
    assert!(!fight.needs_state_scanning);
    assert!(fight.previously_killed && !fight.dragon_killed);
    assert_eq!(fight.dragon_uuid, Some(dragon));
    assert_eq!(fight.gateways, gateways);
    shutdown(&second).await;
    Ok(())
}

/// The folder is read while the first server still runs, as after a crash.
#[tokio::test]
async fn save_all_writes_the_entities_of_loaded_chunks() -> TestResult {
    let folder = tempfile::tempdir()?;
    let first = server(&folder).await?;
    let world = first.worlds.load()[0].clone();
    let pos = Vector2::new(0, 0);
    let chunk = world.level.get_entity_chunk(pos).await;
    assert!(world.activate_entity_chunk(&chunk).is_some());
    let spawn = |x: f64| {
        let position = Vector3::new(x, 64.0, 0.5);
        let entity = Entity::new(world.clone(), position, &EntityType::END_CRYSTAL);
        let crystal = Arc::new(EndCrystalEntity::new(entity));
        crystal.set_beam_target(Some(BlockPos::new(0, 128, 0)));
        world.entities.rcu(|entities| {
            let mut entities = Vec::clone(entities);
            entities.push(crystal.clone());
            entities
        });
        crystal
    };
    let (kept, removed) = (spawn(0.5), spawn(8.5));
    first.save_all().await?;
    removed.get_entity().remove();
    first.save_all().await?;

    let files = folder
        .path()
        .join("dimensions/minecraft/overworld/entities");
    let copy = tempfile::tempdir()?;
    let copied = copy.path().join("dimensions/minecraft/overworld/entities");
    std::fs::create_dir_all(&copied)?;
    for file in std::fs::read_dir(files)? {
        let file = file?;
        std::fs::copy(file.path(), copied.join(file.file_name()))?;
    }
    let second = server(&copy).await?;
    let world = second.worlds.load()[0].clone();
    let chunk = world.level.get_entity_chunk(pos).await;
    let entities = world.activate_entity_chunk(&chunk).ok_or("entities")?;
    let uuids: Vec<_> = entities
        .iter()
        .map(|e| e.get_entity().entity_uuid)
        .collect();
    assert_eq!(uuids, [kept.get_entity().entity_uuid]);
    let crystal = entities[0].cast_any().downcast_ref::<EndCrystalEntity>();
    let crystal = crystal.ok_or("a crystal")?;
    assert_eq!(crystal.beam_target(), Some(BlockPos::new(0, 128, 0)));
    assert!(!crystal.show_bottom());
    // Until the next save, the chunk must not be written without the entities it had.
    assert_eq!(
        chunk
            .data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len(),
        1
    );
    shutdown(&second).await;
    shutdown(&first).await;
    Ok(())
}

/// Nothing removes a record from a chunk that is not live when the entity leaves it or dies.
#[tokio::test]
async fn save_all_writes_no_entity_into_a_chunk_that_is_not_live() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.worlds.load()[0].clone();
    let live = world.level.get_entity_chunk(Vector2::new(0, 0)).await;
    assert!(world.activate_entity_chunk(&live).is_some());
    let other = world.level.get_entity_chunk(Vector2::new(3, 0)).await;
    let records = || {
        [&live, &other].map(|chunk| {
            let data = chunk.data.lock();
            data.unwrap_or_else(PoisonError::into_inner).len()
        })
    };

    let entity = Entity::new(
        world.clone(),
        Vector3::new(0.5, 64.0, 0.5),
        &EntityType::END_CRYSTAL,
    );
    let crystal = Arc::new(EndCrystalEntity::new(entity));
    world.entities.store(Arc::new(vec![crystal.clone()]));
    server.save_all().await?;
    assert_eq!(records(), [1, 0]);

    let entity = crystal.get_entity();
    entity.set_pos(Vector3::new(56.5, 64.0, 0.5));
    server.save_all().await?;
    // A crash loses only the way there.
    assert_eq!(records(), [1, 0]);

    entity.remove();
    server.save_all().await?;
    assert_eq!(records(), [0, 0]);
    shutdown(&server).await;
    Ok(())
}
