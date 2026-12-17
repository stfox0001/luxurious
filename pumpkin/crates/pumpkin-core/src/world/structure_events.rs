//! Paper's structure events, fired from world generation through
//! [`pumpkin_world::world::WorldPortalExt`] and from `/place structure`.

use std::sync::Arc;

use pumpkin_data::structures::StructureKeys;
use pumpkin_util::math::block_box::BlockBox;
use pumpkin_util::math::position::BlockPos;

use super::World;
use crate::plugin::api::events::world::async_structure_generate::{
    AsyncStructureGenerateEvent, StructureGenerateCause,
};
use crate::plugin::api::events::world::async_structure_spawn::AsyncStructureSpawnEvent;
use crate::plugin::api::events::world::structure_transform::StructureTransformEvent;
use pumpkin_world::generation::structure::transform::{
    StructureTransformBatch, StructureTransformRequest,
};

/// The structure's registry key, as Paper's `CraftStructure.minecraftToBukkit` names it.
#[must_use]
pub fn structure_id(structure: StructureKeys) -> String {
    format!("minecraft:{}", structure.to_name())
}

const fn corner(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

impl World {
    /// Paper `ChunkGenerator.tryGenerateStructure`: `AsyncStructureSpawnEvent(world, structure,
    /// start.getBoundingBox(), chunkX, chunkZ)`. False = cancelled, the start is not placed.
    /// Runs on a generation thread, which holds no world lock.
    pub fn fire_structure_spawn(
        self: &Arc<Self>,
        structure: StructureKeys,
        bounding_box: &BlockBox,
        chunk_x: i32,
        chunk_z: i32,
    ) -> bool {
        !self.cancelled_by_plugin(|| {
            AsyncStructureSpawnEvent::new(
                self.clone(),
                structure_id(structure),
                corner(bounding_box.min.x, bounding_box.min.y, bounding_box.min.z),
                corner(bounding_box.max.x, bounding_box.max.y, bounding_box.max.z),
                chunk_x,
                chunk_z,
            )
        })
    }

    /// Paper `CraftStructureTransformer`: `AsyncStructureGenerateEvent(world,
    /// !isPrimaryThread, cause, structure, area, chunkX, chunkZ)` before the pieces of a start
    /// are placed in `area` of the chunk. Some = a plugin keeps block or entity transformers for
    /// this placement, see [`Self::fire_structure_transform`].
    pub fn fire_structure_generate(
        self: &Arc<Self>,
        is_async: bool,
        cause: StructureGenerateCause,
        structure: StructureKeys,
        area: &BlockBox,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Option<StructureTransformRequest> {
        let event = self.plugin_event(|| {
            AsyncStructureGenerateEvent::new(
                self.clone(),
                is_async,
                cause,
                structure_id(structure),
                corner(area.min.x, area.min.y, area.min.z),
                corner(area.max.x, area.max.y, area.max.z),
                chunk_x,
                chunk_z,
            )
        })?;
        (event.transform_token != 0 && (event.transform_blocks || event.transform_entities))
            .then_some(StructureTransformRequest {
                token: event.transform_token,
                blocks: event.transform_blocks,
                entities: event.transform_entities,
            })
    }

    /// Paper `CraftStructureTransformer.transformCraftState` / `transformEntity` over what one
    /// start placed in a chunk: the plugin of `batch.token` rewrites `batch`. Fired on the thread
    /// that places the pieces, which holds no world lock.
    pub fn fire_structure_transform(
        self: &Arc<Self>,
        is_async: bool,
        batch: &mut StructureTransformBatch,
    ) {
        // The batch moves into the event only when it is fired; without a handler it stays.
        if let Some(event) = self.plugin_event(|| {
            StructureTransformEvent::new(self.clone(), is_async, std::mem::take(batch))
        }) {
            *batch = event.batch;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structure_ids_are_registry_keys() {
        assert_eq!(
            structure_id(StructureKeys::VillagePlains),
            "minecraft:village_plains"
        );
        assert_eq!(
            structure_id(StructureKeys::Shipwreck),
            "minecraft:shipwreck"
        );
    }
}
