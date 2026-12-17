use crate::entity::player::Player;
use crate::world::World;
use pumpkin_data::BlockStateId;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// The type of structure growing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeType {
    Oak,
    FancyOak,
    Spruce,
    MegaSpruce,
    MegaPine,
    Birch,
    Jungle,
    MegaJungle,
    Acacia,
    DarkOak,
    PaleOak,
    Mangrove,
    TallMangrove,
    Cherry,
    Poplar,
    Azalea,
    BrownMushroom,
    RedMushroom,
    Custom,
}

/// An event that occurs when a structure (like a tree or mushroom) grows.
#[cancellable]
#[derive(Event, Clone)]
pub struct StructureGrowEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The origin block position where growth started.
    pub block_pos: BlockPos,

    /// The type of structure growing.
    pub species: TreeType,

    /// Whether bone meal was used.
    pub bone_meal: bool,

    /// The player who used the bone meal.
    pub player: Option<Arc<Player>>,

    /// The blocks that will be placed. Blocks taken out of the list are not placed.
    pub blocks: Vec<(BlockPos, BlockStateId)>,
}

impl StructureGrowEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        species: TreeType,
        bone_meal: bool,
        player: Option<Arc<Player>>,
        blocks: Vec<(BlockPos, BlockStateId)>,
    ) -> Self {
        Self {
            world,
            block_pos,
            species,
            bone_meal,
            player,
            blocks,
            cancelled: false,
        }
    }
}
