use crate::world::World;
use pumpkin_macros::Event;
use pumpkin_world::generation::structure::transform::StructureTransformBatch;
use std::sync::Arc;

/// Paper `CraftStructureTransformer.transformCraftState` / `transformEntity`.
///
/// For the plugin that answered an [`super::AsyncStructureGenerateEvent`] with `transform_token`: what the pieces of
/// that start placed in the chunk, in placement order. The handler rewrites the block states,
/// block entities and entities (`allowed = false` removes one); Pumpkin then places them.
///
/// Fired once per start and chunk, after the pieces were placed in the generation copy of the
/// chunk and before anything of it is visible. Not cancellable.
#[derive(Event, Clone)]
pub struct StructureTransformEvent {
    pub world: Arc<World>,
    /// Paper's `!Bukkit.isPrimaryThread()`, like the generate event.
    pub is_async: bool,
    /// The writes; `batch.token` is the plugin's token.
    pub batch: StructureTransformBatch,
}

impl StructureTransformEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, is_async: bool, batch: StructureTransformBatch) -> Self {
        Self {
            world,
            is_async,
            batch,
        }
    }
}
