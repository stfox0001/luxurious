use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use super::CALLBACK_CONTEXT;
use super::world::{find_world_exact, named_nbt_to_unnamed, unnamed_nbt_to_named};
use crate::proto::patchbukkit::common::{EmptyRequest, Uuid as ProtoUuid};
use crate::proto::patchbukkit::plugindata::{
    AddedEntity, AwardedCriteria, ChangeCriterionRequest, ChangeRecipesRequest,
    ChangeRecipesResponse, ChunkEntities, ChunkHolder, DataHolder, EntityChange,
    EntityChangesRequest, EntityChangesResponse, FishingHook, LocateRequest, LocateResponse,
    NamedStatistic, NbtResponse, PlayerAdvancement, Recipes, RetrieveHookRequest,
    RetrieveHookResponse, SaveFolderResponse, StatisticResponse, SuccessResponse,
    UpdatePluginDataRequest, WorldEntityChanges, data_holder::Holder, entity_change::Change,
};
use crate::wit::pumpkin::plugin::plugin_data::{self as wit, EntityChange as WitEntityChange};
use crate::wit::{WitUuid, from_wit_uuid, to_wit_uuid};

fn wit_uuid(uuid: &ProtoUuid) -> Option<WitUuid> {
    uuid::Uuid::parse_str(&uuid.value).ok().map(to_wit_uuid)
}

fn proto_uuid(uuid: WitUuid) -> ProtoUuid {
    ProtoUuid {
        value: from_wit_uuid(uuid).to_string(),
    }
}

fn wit_chunk(chunk: ChunkHolder) -> Option<wit::ChunkPosition> {
    Some(wit::ChunkPosition {
        world: wit_uuid(&chunk.world_uuid?)?,
        x: chunk.x,
        z: chunk.z,
    })
}

fn wit_holder(holder: DataHolder) -> Option<wit::Holder> {
    Some(match holder.holder? {
        Holder::Entity(uuid) => wit::Holder::Entity(wit_uuid(&uuid)?),
        Holder::World(uuid) => wit::Holder::World(wit_uuid(&uuid)?),
        Holder::Chunk(chunk) => {
            let world = uuid::Uuid::parse_str(&chunk.world_uuid?.value).ok()?;
            let loaded = find_world_exact(world)?;
            if !loaded.is_chunk_loaded(chunk.x, chunk.z) {
                let _ = loaded.get_chunk_at_async(chunk.x, chunk.z);
            }
            wit::Holder::Chunk(wit::ChunkPosition {
                world: to_wit_uuid(world),
                x: chunk.x,
                z: chunk.z,
            })
        }
    })
}

fn nbt_response(nbt: Option<Vec<u8>>) -> NbtResponse {
    NbtResponse {
        found: nbt.is_some(),
        nbt: nbt.map_or_else(Vec::new, |nbt| unnamed_nbt_to_named(&nbt)),
    }
}

pub fn ffi_native_bridge_get_plugin_data_impl(request: DataHolder) -> Option<NbtResponse> {
    Some(nbt_response(wit::get(wit_holder(request)?)))
}

pub fn ffi_native_bridge_update_plugin_data_impl(
    request: UpdatePluginDataRequest,
) -> Option<SuccessResponse> {
    let holder = wit_holder(request.holder?)?;
    let entries = named_nbt_to_unnamed(&request.entries);
    let success = match (holder, request.unloaded_with) {
        (wit::Holder::Entity(entity), Some(chunk)) => wit::update_unloaded(
            entity,
            wit_chunk(chunk)?,
            request.clear,
            &request.removed,
            &entries,
        ),
        (holder, _) => wit::update(holder, request.clear, &request.removed, &entries),
    };
    Some(SuccessResponse { success })
}

fn chunk_entities(chunk: wit::ChunkEntities) -> ChunkEntities {
    ChunkEntities {
        x: chunk.x,
        z: chunk.z,
        entities: chunk.entities.into_iter().map(proto_uuid).collect(),
    }
}

fn entity_change(change: WitEntityChange) -> EntityChange {
    EntityChange {
        change: Some(match change {
            WitEntityChange::Added(entity) => Change::Added(AddedEntity {
                uuid: Some(proto_uuid(entity.uuid)),
                id: entity.id,
                nbt: unnamed_nbt_to_named(&entity.nbt),
            }),
            WitEntityChange::Removed(uuid) => Change::Removed(proto_uuid(uuid)),
            WitEntityChange::Loaded(chunk) => Change::Loaded(chunk_entities(chunk)),
            WitEntityChange::Unloaded(chunk) => Change::Unloaded(chunk_entities(chunk)),
        }),
    }
}

/// What happened in the worlds since the last call. The first time all their entities are new.
pub fn ffi_native_bridge_get_entity_changes_impl(
    request: EntityChangesRequest,
) -> Option<EntityChangesResponse> {
    static POSITIONS: Mutex<Option<HashMap<uuid::Uuid, u64>>> = Mutex::new(None);
    let mut positions = POSITIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let positions = positions.get_or_insert_default();
    let mut worlds = Vec::new();
    for world in request.worlds {
        let Some(uuid) = wit_uuid(&world) else {
            continue;
        };
        let world_uuid = from_wit_uuid(uuid);
        let since = positions.get(&world_uuid).copied();
        let Some(changes) = wit::get_entity_changes(uuid, since) else {
            continue;
        };
        positions.insert(world_uuid, changes.next);
        if !changes.changes.is_empty() {
            worlds.push(WorldEntityChanges {
                world_uuid: Some(world),
                changes: changes.changes.into_iter().map(entity_change).collect(),
            });
        }
    }
    Some(EntityChangesResponse { worlds })
}

pub fn ffi_native_bridge_get_named_statistic_impl(
    request: NamedStatistic,
) -> Option<StatisticResponse> {
    let player = wit_uuid(request.player.as_ref()?)?;
    let value = wit::get_named_statistic(player, &request.kind, &request.name);
    Some(StatisticResponse {
        found: value.is_some(),
        value: value.unwrap_or_default(),
    })
}

pub fn ffi_native_bridge_set_named_statistic_impl(
    request: NamedStatistic,
) -> Option<SuccessResponse> {
    let player = wit_uuid(request.player.as_ref()?)?;
    let success = wit::set_named_statistic(player, &request.kind, &request.name, request.value);
    Some(SuccessResponse { success })
}

pub fn ffi_native_bridge_get_known_recipes_impl(request: ProtoUuid) -> Option<Recipes> {
    wit::get_known_recipes(wit_uuid(&request)?).map(|recipes| Recipes { recipes })
}

pub fn ffi_native_bridge_change_known_recipes_impl(
    request: ChangeRecipesRequest,
) -> Option<ChangeRecipesResponse> {
    let player = wit_uuid(request.player.as_ref()?)?;
    let changed = if request.remove {
        wit::reset_recipes(player, &request.recipes)
    } else {
        wit::award_recipes(player, &request.recipes)
    };
    Some(ChangeRecipesResponse {
        changed: changed as i32,
    })
}

pub fn ffi_native_bridge_get_awarded_criteria_impl(
    request: PlayerAdvancement,
) -> Option<AwardedCriteria> {
    let player = wit_uuid(request.player.as_ref()?)?;
    let criteria = wit::get_awarded_criteria(player, &request.advancement);
    Some(AwardedCriteria {
        found: criteria.is_some(),
        criteria: criteria.into_iter().flatten().collect(),
    })
}

pub fn ffi_native_bridge_change_criterion_impl(
    request: ChangeCriterionRequest,
) -> Option<SuccessResponse> {
    let player = wit_uuid(request.player.as_ref()?)?;
    let player = CALLBACK_CONTEXT.get()?.server.get_player_by_uuid(player)?;
    let success = if request.revoke {
        player.revoke_advancement_criterion(&request.advancement, &request.criterion)
    } else {
        player.award_advancement_criterion(&request.advancement, &request.criterion)
    };
    Some(SuccessResponse { success })
}

fn located((id, x, y, z): (String, i32, i32, i32)) -> LocateResponse {
    LocateResponse { id, x, y, z }
}

pub fn ffi_native_bridge_locate_structure_impl(request: LocateRequest) -> Option<LocateResponse> {
    let world = wit_uuid(request.world.as_ref()?)?;
    let origin = (request.x, request.y, request.z);
    wit::locate_structure(world, &request.ids, origin, request.radius).map(located)
}

pub fn ffi_native_bridge_locate_biome_impl(request: LocateRequest) -> Option<LocateResponse> {
    wit::locate_biome(
        wit_uuid(request.world.as_ref()?)?,
        &request.ids,
        (request.x, request.y, request.z),
        request.radius,
        request.horizontal_step,
        request.vertical_step,
    )
    .map(located)
}

pub fn ffi_native_bridge_get_fishing_hook_impl(request: ProtoUuid) -> Option<FishingHook> {
    let info = wit::get_fishing_hook(wit_uuid(&request)?)?;
    let hook = info.hook;
    Some(FishingHook {
        uuid: Some(request),
        min_wait_time: hook.min_wait_time,
        max_wait_time: hook.max_wait_time,
        min_lure_time: hook.min_lure_time,
        max_lure_time: hook.max_lure_time,
        min_lure_angle: hook.min_lure_angle,
        max_lure_angle: hook.max_lure_angle,
        sky_influenced: hook.sky_influenced,
        rain_influenced: hook.rain_influenced,
        apply_lure: hook.apply_lure,
        wait_time: hook.wait_time,
        time_until_bite: hook.time_until_bite,
        fish_angle: hook.fish_angle,
        hooked_entity: hook.hooked_entity.map(proto_uuid),
        state: i32::from(info.state),
        lure_speed: info.lure_speed,
        out_of_water_time: info.out_of_water_time,
    })
}

pub fn ffi_native_bridge_set_fishing_hook_impl(request: FishingHook) -> Option<SuccessResponse> {
    let success = wit::set_fishing_hook(
        wit_uuid(request.uuid.as_ref()?)?,
        wit::FishingHook {
            min_wait_time: request.min_wait_time,
            max_wait_time: request.max_wait_time,
            min_lure_time: request.min_lure_time,
            max_lure_time: request.max_lure_time,
            min_lure_angle: request.min_lure_angle,
            max_lure_angle: request.max_lure_angle,
            sky_influenced: request.sky_influenced,
            rain_influenced: request.rain_influenced,
            apply_lure: request.apply_lure,
            wait_time: request.wait_time,
            time_until_bite: request.time_until_bite,
            fish_angle: request.fish_angle,
            hooked_entity: request.hooked_entity.as_ref().and_then(wit_uuid),
        },
    );
    Some(SuccessResponse { success })
}

pub fn ffi_native_bridge_pull_hooked_entity_impl(request: ProtoUuid) -> Option<SuccessResponse> {
    Some(SuccessResponse {
        success: wit::pull_hooked_entity(wit_uuid(&request)?),
    })
}

pub fn ffi_native_bridge_retrieve_fishing_hook_impl(
    request: RetrieveHookRequest,
) -> Option<RetrieveHookResponse> {
    let hook = wit_uuid(request.uuid.as_ref()?)?;
    Some(RetrieveHookResponse {
        damage: wit::retrieve_fishing_hook(hook, request.off_hand),
    })
}

pub fn ffi_native_bridge_get_save_folder_impl(
    _request: EmptyRequest,
) -> Option<SaveFolderResponse> {
    Some(SaveFolderResponse {
        path: wit::get_save_folder(),
    })
}
