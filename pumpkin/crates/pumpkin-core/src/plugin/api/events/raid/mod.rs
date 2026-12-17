pub mod raid_finish;
pub mod raid_spawn_wave;
pub mod raid_stop;
pub mod raid_trigger;

pub use raid_finish::*;
pub use raid_spawn_wave::*;
pub use raid_stop::*;
pub use raid_trigger::*;

use crate::world::raid::RaidStatus;
use pumpkin_util::math::position::BlockPos;
use uuid::Uuid;

/// What a plugin reads from Bukkit's `Raid` (`CraftRaid`), taken when the event fires.
#[derive(Clone, Debug, PartialEq)]
pub struct RaidSnapshot {
    /// `Raid.getId()`: -1 for a raid that is not in the world's raids yet.
    pub id: i32,
    /// `Raid.getLocation()`: the raid center.
    pub center: BlockPos,
    pub started: bool,
    pub active_ticks: u64,
    pub raid_omen_level: i32,
    pub status: RaidStatus,
    pub groups_spawned: i32,
    /// `Raid.getTotalWaves()` (vanilla `numGroups`).
    pub num_groups: i32,
    /// `Raid.getTotalHealth()`: the health of the living raiders.
    pub living_health: f32,
    pub heroes: Vec<Uuid>,
    pub raiders: Vec<Uuid>,
}
