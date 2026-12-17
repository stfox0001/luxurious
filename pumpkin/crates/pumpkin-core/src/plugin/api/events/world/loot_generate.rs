use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when loot is generated.
#[cancellable]
#[derive(Event, Clone)]
pub struct LootGenerateEvent {
    /// Loot table identifier.
    pub loot_table: String,
    /// The world of the container that is filled.
    pub world: Option<Arc<World>>,
    /// The position of the container block that is filled.
    pub block_pos: Option<BlockPos>,
    /// The entity the loot is generated for (vanilla `THIS_ENTITY`, the player opening the container).
    pub entity_id: Option<i32>,
}

impl LootGenerateEvent {
    #[must_use]
    pub const fn new(loot_table: String) -> Self {
        Self {
            loot_table,
            world: None,
            block_pos: None,
            entity_id: None,
            cancelled: false,
        }
    }

    /// Sets the container block that is filled and the entity it is filled for.
    #[must_use]
    pub fn for_container(
        mut self,
        world: Arc<World>,
        pos: BlockPos,
        entity_id: Option<i32>,
    ) -> Self {
        self.world = Some(world);
        self.block_pos = Some(pos);
        self.entity_id = entity_id;
        self
    }
}
