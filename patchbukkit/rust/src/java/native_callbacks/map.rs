use crate::{
    java::native_callbacks::{
        CALLBACK_CONTEXT,
        world::{named_nbt_to_unnamed, unnamed_nbt_to_named},
    },
    proto::patchbukkit::{
        common::{EmptyRequest, Uuid as ProtoUuid},
        server::{MapNbt, MapRequest, MapViewer, MapViewersResponse, SetMapSettingsRequest},
    },
    wit::from_wit_uuid,
};

pub fn ffi_native_bridge_get_map_impl(request: MapRequest) -> Option<MapNbt> {
    let nbt = CALLBACK_CONTEXT.get()?.server.get_map(request.id)?;
    Some(MapNbt {
        nbt: unnamed_nbt_to_named(&nbt),
    })
}

pub fn ffi_native_bridge_render_biome_preview_impl(request: MapRequest) -> Option<()> {
    crate::wit::pumpkin::plugin::plugin_data::render_biome_preview(request.id);
    Some(())
}

pub fn ffi_native_bridge_create_map_impl(request: MapNbt) -> Option<MapRequest> {
    let nbt = named_nbt_to_unnamed(&request.nbt);
    let id = CALLBACK_CONTEXT.get()?.server.create_map(&nbt)?;
    Some(MapRequest { id })
}

pub fn ffi_native_bridge_set_map_settings_impl(request: SetMapSettingsRequest) -> Option<()> {
    CALLBACK_CONTEXT.get()?.server.set_map_settings(
        request.id,
        &named_nbt_to_unnamed(&request.nbt),
        request.rendered_by_plugin,
    );
    Some(())
}

pub fn ffi_native_bridge_take_map_viewers_impl(
    _request: EmptyRequest,
) -> Option<MapViewersResponse> {
    let viewers = CALLBACK_CONTEXT.get()?.server.take_map_viewers();
    Some(MapViewersResponse {
        viewers: viewers
            .into_iter()
            .map(|(id, player)| MapViewer {
                id,
                player: Some(ProtoUuid {
                    value: from_wit_uuid(player).to_string(),
                }),
            })
            .collect(),
    })
}
