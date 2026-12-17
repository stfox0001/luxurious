use crate::entity::player::Player;
use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

/// An event that occurs when a creature spawns.
#[cancellable]
#[derive(Event, Clone)]
pub struct CreatureSpawnEvent {
    /// The ID of the spawned creature.
    pub entity_id: i32,

    /// The registry name of the entity type.
    pub entity_type: String,

    /// The position where the creature spawned.
    pub position: Vector3<f64>,

    /// The world in which the creature spawned.
    pub world: Arc<World>,

    /// The reason why the creature spawned, see [`CreatureSpawnReason`].
    pub spawn_reason: String,

    /// The player who caused the spawn, `None` for other sources such as a dispenser.
    pub player: Option<Arc<Player>>,
}

/// Why a creature spawned, sent to plugins as [`CreatureSpawnReason::as_str`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CreatureSpawnReason {
    /// A player used a spawn egg, including making a baby from a mob.
    SpawnerEgg,
    /// A dispenser dispensed a spawn egg.
    DispenseEgg,
    Bucket,
    Natural,
    OcelotBaby,
    Default,
    Command,
    Lightning,
    ShoulderEntity,
    PotionEffect,
    Breeding,
    VillageInvasion,
    VillageDefense,
    Duplication,
    Sheared,
    Trap,
    Jockey,
    Metamorphosis,
    SlimeSplit,
    PiglinZombified,
    Spell,
    Frozen,
    Drowned,
    Infection,
    Reinforcements,
    Cured,
    Mount,
    Egg,
    EnderPearl,
    Raid,
    Enchantment,
    Spawner,
    TrialSpawner,
    BuildSnowman,
    BuildCoppergolem,
    BuildIrongolem,
    BuildWither,
    Rehydration,
    Beehive,
    SilverfishBlock,
    Reanimate,
    NetherPortal,
    OminousItemSpawner,
}

impl CreatureSpawnReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SpawnerEgg => "spawner_egg",
            Self::DispenseEgg => "dispense_egg",
            Self::Bucket => "bucket",
            Self::Natural => "natural",
            Self::OcelotBaby => "ocelot_baby",
            Self::Default => "default",
            Self::Command => "command",
            Self::Lightning => "lightning",
            Self::ShoulderEntity => "shoulder_entity",
            Self::PotionEffect => "potion_effect",
            Self::Breeding => "breeding",
            Self::VillageInvasion => "village_invasion",
            Self::VillageDefense => "village_defense",
            Self::Duplication => "duplication",
            Self::Sheared => "sheared",
            Self::Trap => "trap",
            Self::Jockey => "jockey",
            Self::Metamorphosis => "metamorphosis",
            Self::SlimeSplit => "slime_split",
            Self::PiglinZombified => "piglin_zombified",
            Self::Spell => "spell",
            Self::Frozen => "frozen",
            Self::Drowned => "drowned",
            Self::Infection => "infection",
            Self::Reinforcements => "reinforcements",
            Self::Cured => "cured",
            Self::Mount => "mount",
            Self::Egg => "egg",
            Self::EnderPearl => "ender_pearl",
            Self::Raid => "raid",
            Self::Enchantment => "enchantment",
            Self::Spawner => "spawner",
            Self::TrialSpawner => "trial_spawner",
            Self::BuildSnowman => "build_snowman",
            Self::BuildCoppergolem => "build_coppergolem",
            Self::BuildIrongolem => "build_irongolem",
            Self::BuildWither => "build_wither",
            Self::Rehydration => "rehydration",
            Self::Beehive => "beehive",
            Self::SilverfishBlock => "silverfish_block",
            Self::Reanimate => "reanimate",
            Self::NetherPortal => "nether_portal",
            Self::OminousItemSpawner => "ominous_item_spawner",
        }
    }
}

impl CreatureSpawnEvent {
    #[must_use]
    pub fn new(
        entity_id: i32,
        entity_type: String,
        position: Vector3<f64>,
        world: Arc<World>,
        spawn_reason: CreatureSpawnReason,
        player: Option<Arc<Player>>,
    ) -> Self {
        Self {
            entity_id,
            entity_type,
            position,
            world,
            spawn_reason: spawn_reason.as_str().to_string(),
            player,
            cancelled: false,
        }
    }
}
