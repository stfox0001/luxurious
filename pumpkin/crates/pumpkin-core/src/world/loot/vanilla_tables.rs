//! The vanilla tables with functions that change components. The generated tables leave these
//! functions out. Blocks are not here, as they give their components to the drops on their own.

macro_rules! tables {
    ($($name:literal),* $(,)?) => {
        pub(super) const TABLES: &[(&str, &str)] = &[$((
            $name,
            include_str!(concat!(
                "../../../../../assets/datapack/data/minecraft/loot_table/",
                $name,
                ".json"
            )),
        )),*];
    };
}

tables! {
    "chests/abandoned_camp_common_chest",
    "chests/abandoned_camp_secret_chest",
    "chests/abandoned_mineshaft",
    "chests/ancient_city",
    "chests/bastion_bridge",
    "chests/bastion_hoglin_stable",
    "chests/bastion_other",
    "chests/bastion_treasure",
    "chests/buried_treasure",
    "chests/desert_pyramid",
    "chests/end_city_treasure",
    "chests/jungle_temple",
    "chests/pillager_outpost",
    "chests/ruined_portal",
    "chests/shipwreck_map",
    "chests/shipwreck_supply",
    "chests/simple_dungeon",
    "chests/stronghold_corridor",
    "chests/stronghold_crossing",
    "chests/stronghold_library",
    "chests/trial_chambers/corridor",
    "chests/trial_chambers/intersection",
    "chests/trial_chambers/intersection_barrel",
    "chests/trial_chambers/reward_common",
    "chests/trial_chambers/reward_ominous_common",
    "chests/trial_chambers/reward_ominous_rare",
    "chests/trial_chambers/reward_rare",
    "chests/trial_chambers/supply",
    "chests/underwater_ruin_big",
    "chests/underwater_ruin_small",
    "chests/woodland_mansion",
    "dispensers/trial_chambers/chamber",
    "entities/bogged",
    "entities/parched",
    "entities/pillager",
    "entities/stray",
    "equipment/trial_chamber",
    "equipment/trial_chamber_melee",
    "equipment/trial_chamber_ranged",
    "gameplay/fishing/junk",
    "gameplay/fishing/treasure",
    "gameplay/hero_of_the_village/fletcher_gift",
    "gameplay/piglin_bartering",
    "spawners/ominous/trial_chamber/consumables",
    "spawners/trial_chamber/consumables",
    "spawners/trial_chamber/items_to_drop_when_ominous",
}
