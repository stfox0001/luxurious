use std::sync::{Arc, PoisonError};
use std::time::UNIX_EPOCH;

use crate::pumpkin::plugin::plugin_data::{
    AddedEntity, ChunkEntities, ChunkPosition, EntityChange as WitEntityChange, EntityChanges,
    FishingHook, FishingHookInfo, Holder, Host, HostWithStore,
};
use crate::uuid::UuidExt;
use crate::{RequireServer, pumpkin::plugin::uuid::Uuid, run_blocking};
use pumpkin_core::entity::EntityBase;
use pumpkin_core::entity::player::{Player, statistics};
use pumpkin_core::entity::projectile::fishing_bobber::{FishHookSettings, FishingBobberEntity};
use pumpkin_core::server::Server;
use pumpkin_core::world::{World, entity_log::EntityChange};
use pumpkin_data::{biome::Biome, structures::StructureKeys};
use pumpkin_nbt::{
    Nbt,
    compound::NbtCompound,
    deserializer::{NbtReadHelperJava, NbtStreamReader},
};
use pumpkin_util::Hand;
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_wasm_host_common::state::PluginHostState;
use pumpkin_world::generation::generator::{
    biome_finder::find_closest_biome_3d, structure_finder::find_nearest_map_structure,
};
use wasmtime::component::{Accessor, HasSelf};

pub(crate) fn find_world(server: &Server, uuid: &Uuid) -> Option<Arc<World>> {
    let uuid = Uuid::from_wit(uuid);
    server
        .worlds
        .load()
        .iter()
        .find(|world| world.uuid == uuid)
        .cloned()
}

pub(crate) fn find_entity(server: &Server, uuid: &Uuid) -> Option<Arc<dyn EntityBase>> {
    let uuid = Uuid::from_wit(uuid);
    if let Some(player) = server.get_player_by_uuid(uuid) {
        return Some(player);
    }
    let worlds = server.worlds.load();
    worlds
        .iter()
        .find_map(|world| world.get_entity_by_uuid(uuid))
        .or_else(|| {
            worlds
                .iter()
                .find_map(|world| world.get_unplaced_entity(|entity| entity.entity_uuid == uuid))
        })
}

/// A player who is joining or leaving is in no world, but plugins can use them in those events.
pub(crate) fn find_player(server: &Server, uuid: &Uuid) -> Option<Arc<Player>> {
    server.get_player_by_uuid(Uuid::from_wit(uuid)).or_else(|| {
        find_entity(server, uuid)?
            .get_player()?
            .advancements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .player
            .upgrade()
    })
}

fn to_bytes(nbt: NbtCompound) -> Vec<u8> {
    Nbt::from(nbt).write_unnamed().to_vec()
}

fn entity_nbt(entity: &dyn EntityBase) -> Vec<u8> {
    let mut nbt = NbtCompound::new();
    entity.write_nbt(&mut nbt);
    to_bytes(nbt)
}

fn added(world: &World, uuid: uuid::Uuid) -> Option<WitEntityChange> {
    let entity = world.get_entity_by_uuid(uuid)?;
    Some(WitEntityChange::Added(AddedEntity {
        uuid: Uuid::to_wit(&uuid),
        id: entity.get_entity().entity_id,
        nbt: entity_nbt(entity.as_ref()),
    }))
}

fn chunk_entities(chunk: Vector2<i32>, entities: &[uuid::Uuid]) -> ChunkEntities {
    ChunkEntities {
        x: chunk.x,
        z: chunk.y,
        entities: entities.iter().map(Uuid::to_wit).collect(),
    }
}

/// What an update does to the persistent data of its holder.
fn change(
    clear: bool,
    removed: Vec<String>,
    entries: Vec<u8>,
) -> wasmtime::Result<impl Fn(&mut NbtCompound)> {
    let entries = if entries.is_empty() {
        NbtCompound::new()
    } else {
        let mut cursor = std::io::Cursor::new(entries);
        Nbt::read_unnamed(&mut NbtReadHelperJava::new(NbtStreamReader(&mut cursor)))
            .map_err(wasmtime::Error::new)?
            .root_tag
    };
    Ok(move |values: &mut NbtCompound| {
        if clear {
            values.child_tags.clear();
        }
        for key in &removed {
            values.child_tags.remove(key.as_str());
        }
        values.child_tags.extend(entries.child_tags.clone());
    })
}

impl Host for PluginHostState {
    fn get_save_folder(&mut self) -> wasmtime::Result<String> {
        let path = self.require_server()?.basic_config.get_world_path();
        let path = std::path::absolute(&path).unwrap_or(path);
        Ok(path.to_string_lossy().into_owned())
    }

    fn get(&mut self, holder: Holder) -> wasmtime::Result<Option<Vec<u8>>> {
        let server = self.require_server()?;
        let values = match holder {
            Holder::Entity(uuid) => find_entity(server, &uuid).map(|entity| {
                entity
                    .get_entity()
                    .bukkit_values
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            }),
            Holder::Chunk(chunk) => find_world(server, &chunk.world)
                .and_then(|world| world.chunk_plugin_data(&Vector2::new(chunk.x, chunk.z))),
            Holder::World(uuid) => find_world(server, &uuid).map(|world| world.world_plugin_data()),
        };
        Ok(values.map(to_bytes))
    }

    fn update(
        &mut self,
        holder: Holder,
        clear: bool,
        removed: Vec<String>,
        entries: Vec<u8>,
    ) -> wasmtime::Result<bool> {
        crate::host_ops::host_ensure!(self, Write, on_holder(&holder));
        let change = change(clear, removed, entries)?;
        let server = self.require_server()?;
        Ok(match holder {
            Holder::Entity(uuid) => find_entity(server, &uuid).is_some_and(|entity| {
                change(
                    &mut entity
                        .get_entity()
                        .bukkit_values
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner),
                );
                true
            }),
            Holder::Chunk(chunk) => find_world(server, &chunk.world).is_some_and(|world| {
                world.change_chunk_plugin_data(&Vector2::new(chunk.x, chunk.z), change)
            }),
            Holder::World(uuid) => find_world(server, &uuid).is_some_and(|world| {
                world.change_world_plugin_data(change);
                true
            }),
        })
    }

    fn get_entity_changes(
        &mut self,
        world: Uuid,
        since: Option<u64>,
    ) -> wasmtime::Result<Option<EntityChanges>> {
        crate::host_ops::host_ensure!(self, Read, on_entity_changes(&world, since));
        let server = self.require_server()?;
        let Some(world) = find_world(server, &world) else {
            return Ok(None);
        };
        let Some((changes, next)) = since.and_then(|since| world.entity_log.read(since)) else {
            let next = world.entity_log.start();
            let entities = world.entities.load_full();
            let changes = entities
                .iter()
                .filter_map(|entity| added(&world, entity.get_entity().entity_uuid));
            return Ok(Some(EntityChanges {
                changes: changes.collect(),
                next,
                restarted: true,
            }));
        };
        let changes = changes.iter().filter_map(|change| match change {
            // An entity that is gone again has its removal further on.
            EntityChange::Added(uuid) => added(&world, *uuid),
            EntityChange::Removed(uuid) => Some(WitEntityChange::Removed(Uuid::to_wit(uuid))),
            EntityChange::Loaded(chunk, entities) => {
                Some(WitEntityChange::Loaded(chunk_entities(*chunk, entities)))
            }
            EntityChange::Unloaded(chunk, entities) => {
                Some(WitEntityChange::Unloaded(chunk_entities(*chunk, entities)))
            }
        });
        Ok(Some(EntityChanges {
            changes: changes.collect(),
            next,
            restarted: false,
        }))
    }

    fn get_named_statistic(
        &mut self,
        player: Uuid,
        kind: String,
        name: String,
    ) -> wasmtime::Result<Option<i32>> {
        let player = find_player(self.require_server()?, &player);
        Ok(player.and_then(|player| {
            let (category, stat) = statistics::find_stat(&kind, &name)?;
            Some(player.get_stat(category, stat))
        }))
    }

    fn set_named_statistic(
        &mut self,
        player: Uuid,
        kind: String,
        name: String,
        value: i32,
    ) -> wasmtime::Result<bool> {
        crate::host_ops::host_ensure!(self, Write, on_player_uuid(&player));
        let player = find_player(self.require_server()?, &player);
        Ok(player.is_some_and(|player| {
            statistics::find_stat(&kind, &name).is_some_and(|(category, stat)| {
                player.set_stat(category, stat, value);
                true
            })
        }))
    }

    fn get_known_recipes(&mut self, player: Uuid) -> wasmtime::Result<Option<Vec<String>>> {
        let player = find_player(self.require_server()?, &player);
        Ok(player.map(|player| {
            player
                .recipe_book
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .known()
                .cloned()
                .collect()
        }))
    }

    fn get_fishing_hook(&mut self, hook: Uuid) -> wasmtime::Result<Option<FishingHookInfo>> {
        let Some(entity) = find_entity(self.require_server()?, &hook) else {
            return Ok(None);
        };
        let Some(hook) = entity.cast_any().downcast_ref::<FishingBobberEntity>() else {
            return Ok(None);
        };
        let settings = hook.settings();
        Ok(Some(FishingHookInfo {
            hook: FishingHook {
                min_wait_time: settings.wait_time.0,
                max_wait_time: settings.wait_time.1,
                min_lure_time: settings.lure_time.0,
                max_lure_time: settings.lure_time.1,
                min_lure_angle: settings.lure_angle.0,
                max_lure_angle: settings.lure_angle.1,
                sky_influenced: settings.sky_influenced,
                rain_influenced: settings.rain_influenced,
                apply_lure: settings.apply_lure,
                wait_time: settings.time_until_lured,
                time_until_bite: settings.time_until_hooked,
                fish_angle: settings.fish_angle,
                hooked_entity: hook
                    .hooked_entity()
                    .map(|hooked| Uuid::to_wit(&hooked.get_entity().entity_uuid)),
            },
            state: hook.state() as u8,
            lure_speed: hook.lure_speed,
            out_of_water_time: hook.out_of_water_time(),
        }))
    }

    fn get_awarded_criteria(
        &mut self,
        player: Uuid,
        advancement: String,
    ) -> wasmtime::Result<Option<Vec<(String, u64)>>> {
        let player = find_player(self.require_server()?, &player);
        let (Some(player), Some(advancement)) =
            (player, crate::advancement::find_advancement(&advancement))
        else {
            return Ok(None);
        };
        let advancements = player
            .advancements
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let awarded = advancements.progress.map.get(advancement).map(|progress| {
            progress
                .criteria
                .iter()
                .filter_map(|(name, criterion)| {
                    let time = criterion.0?.duration_since(UNIX_EPOCH).unwrap_or_default();
                    Some((name.to_string(), time.as_millis() as u64))
                })
                .collect()
        });
        Ok(Some(awarded.unwrap_or_default()))
    }
}

impl HostWithStore<PluginHostState> for HasSelf<PluginHostState> {
    async fn update_unloaded(
        accessor: &Accessor<PluginHostState, Self>,
        entity: Uuid,
        chunk: ChunkPosition,
        clear: bool,
        removed: Vec<String>,
        entries: Vec<u8>,
    ) -> wasmtime::Result<bool> {
        crate::host_ops::host_ensure!(store accessor, Write, on_world_uuid_chunk(&chunk.world, chunk.x, chunk.z));
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        let Some(world) = find_world(&server, &chunk.world) else {
            return Ok(false);
        };
        let change = change(clear, removed, entries)?;
        Ok(world
            .change_unloaded_entity_plugin_data(
                Vector2::new(chunk.x, chunk.z),
                Uuid::from_wit(&entity),
                change,
            )
            .await)
    }

    async fn locate_structure(
        accessor: &Accessor<PluginHostState, Self>,
        world: Uuid,
        structures: Vec<String>,
        origin: (i32, i32, i32),
        radius: i32,
    ) -> wasmtime::Result<Option<(String, i32, i32, i32)>> {
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        run_blocking(accessor, move || {
            let world = find_world(&server, &world)?;
            let wanted: Vec<_> = structures
                .iter()
                .filter_map(|name| {
                    StructureKeys::from_name(name.strip_prefix("minecraft:").unwrap_or(name))
                })
                .collect();
            let origin = BlockPos::new(origin.0, origin.1, origin.2);
            let generator = world.level.world_gen();
            let (pos, key) = find_nearest_map_structure(origin, &wanted, radius, &generator)?;
            let name = format!("minecraft:{}", key.to_name());
            Some((name, pos.0.x, pos.0.y, pos.0.z))
        })
        .await
    }

    async fn locate_biome(
        accessor: &Accessor<PluginHostState, Self>,
        world: Uuid,
        biomes: Vec<String>,
        origin: (i32, i32, i32),
        radius: i32,
        horizontal_step: i32,
        vertical_step: i32,
    ) -> wasmtime::Result<Option<(String, i32, i32, i32)>> {
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        run_blocking(accessor, move || {
            let world = find_world(&server, &world)?;
            let wanted = biomes
                .iter()
                .filter_map(|name| {
                    Biome::from_name(name.strip_prefix("minecraft:").unwrap_or(name))
                })
                .map(|biome| biome.id)
                .collect();
            let (pos, biome) = find_closest_biome_3d(
                &world.level.world_gen(),
                BlockPos::new(origin.0, origin.1, origin.2),
                &wanted,
                radius,
                horizontal_step.max(1),
                vertical_step.max(1),
            )?;
            let name = format!("minecraft:{}", biome.registry_id);
            Some((name, pos.0.x, pos.0.y, pos.0.z))
        })
        .await
    }

    async fn render_biome_preview(
        accessor: &Accessor<PluginHostState, Self>,
        map: i32,
    ) -> wasmtime::Result<()> {
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        run_blocking(accessor, move || {
            if let Some(map) = server.map_manager.get_map(map) {
                let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
                let worlds = server.worlds.load();
                let world = worlds
                    .iter()
                    .find(|world| world.dimension.minecraft_name == map.dimension);
                if let Some(world) = world {
                    map.render_biome_preview(world);
                }
            }
        })
        .await
    }

    async fn set_fishing_hook(
        accessor: &Accessor<PluginHostState, Self>,
        hook: Uuid,
        data: FishingHook,
    ) -> wasmtime::Result<bool> {
        crate::host_ops::host_ensure!(store accessor, Write, on_entity_uuid(&hook));
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        run_blocking(accessor, move || {
            let Some(entity) = find_entity(&server, &hook) else {
                return false;
            };
            let Some(hook) = entity.cast_any().downcast_ref::<FishingBobberEntity>() else {
                return false;
            };
            hook.set_settings(FishHookSettings {
                wait_time: (data.min_wait_time, data.max_wait_time),
                lure_time: (data.min_lure_time, data.max_lure_time),
                lure_angle: (data.min_lure_angle, data.max_lure_angle),
                sky_influenced: data.sky_influenced,
                rain_influenced: data.rain_influenced,
                apply_lure: data.apply_lure,
                time_until_lured: data.wait_time,
                time_until_hooked: data.time_until_bite,
                fish_angle: data.fish_angle,
            });
            let hooked = data
                .hooked_entity
                .and_then(|uuid| find_entity(&server, &uuid));
            let id = |entity: &Option<Arc<dyn EntityBase>>| {
                entity.as_ref().map(|entity| entity.get_entity().entity_id)
            };
            if id(&hooked) != id(&hook.hooked_entity()) {
                hook.set_hooked_entity(hooked.as_ref().map(|entity| entity.get_entity()));
            }
            true
        })
        .await
    }

    async fn pull_hooked_entity(
        accessor: &Accessor<PluginHostState, Self>,
        hook: Uuid,
    ) -> wasmtime::Result<bool> {
        crate::host_ops::host_ensure!(store accessor, Write, on_entity_uuid(&hook));
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        run_blocking(accessor, move || {
            find_entity(&server, &hook).is_some_and(|entity| {
                entity
                    .cast_any()
                    .downcast_ref::<FishingBobberEntity>()
                    .is_some_and(FishingBobberEntity::pull_hooked_entity)
            })
        })
        .await
    }

    async fn retrieve_fishing_hook(
        accessor: &Accessor<PluginHostState, Self>,
        hook: Uuid,
        off_hand: bool,
    ) -> wasmtime::Result<i32> {
        crate::host_ops::host_ensure!(store accessor, Write, on_entity_uuid(&hook));
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        run_blocking(accessor, move || {
            let Some(entity) = find_entity(&server, &hook) else {
                return 0;
            };
            let Some(hook) = entity.cast_any().downcast_ref::<FishingBobberEntity>() else {
                return 0;
            };
            let owner = hook.owner.get(&hook.entity.world.load());
            let Some(player) = owner.as_ref().and_then(|owner| owner.get_player()) else {
                return 0;
            };
            let hand = if off_hand { Hand::Left } else { Hand::Right };
            let rod = player.inventory().get_stack_in_hand(hand);
            hook.retrieve(player, &rod, hand)
        })
        .await
    }

    async fn award_recipes(
        accessor: &Accessor<PluginHostState, Self>,
        player: Uuid,
        recipes: Vec<String>,
    ) -> wasmtime::Result<u32> {
        crate::host_ops::host_ensure!(store accessor, Write, on_player_uuid(&player));
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        let Some(player) = find_player(&server, &player) else {
            return Ok(0);
        };
        run_blocking(accessor, move || player.award_recipes(&recipes) as u32).await
    }

    async fn reset_recipes(
        accessor: &Accessor<PluginHostState, Self>,
        player: Uuid,
        recipes: Vec<String>,
    ) -> wasmtime::Result<u32> {
        crate::host_ops::host_ensure!(store accessor, Write, on_player_uuid(&player));
        let server = accessor.with(|mut host| host.get().require_server().cloned())?;
        let Some(player) = find_player(&server, &player) else {
            return Ok(0);
        };
        run_blocking(accessor, move || player.reset_recipes(&recipes) as u32).await
    }
}
