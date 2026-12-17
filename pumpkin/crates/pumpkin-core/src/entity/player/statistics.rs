pub use pumpkin_data::statistic::{CustomStatistic, StatisticCategory};
use pumpkin_data::{Block, BlockId, entity::EntityType, item::Item};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use rustc_hash::FxHashMap;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

use super::DATA_VERSION;

static CUSTOM_STATISTICS: LazyLock<HashMap<String, i32>> = LazyLock::new(|| {
    (0..)
        .map_while(CustomStatistic::from_i32)
        .map(|stat| (snake_case(&format!("{stat:?}")), stat as i32))
        .collect()
});

fn snake_case(name: &str) -> String {
    let mut result = String::with_capacity(name.len() + 4);
    for character in name.chars() {
        if character.is_ascii_uppercase() && !result.is_empty() {
            result.push('_');
        }
        result.push(character.to_ascii_lowercase());
    }
    result
}

/// The id of a statistic from its name without `minecraft:`, e.g. `stone` of `mined`.
fn stat_id(category: StatisticCategory, name: &str) -> Option<i32> {
    match category {
        StatisticCategory::Mined => {
            Block::from_registry_key(name).map(|block| i32::from(block.id.as_u16()))
        }
        StatisticCategory::Crafted
        | StatisticCategory::Used
        | StatisticCategory::Broken
        | StatisticCategory::PickedUp
        | StatisticCategory::Dropped => Item::from_registry_key(name).map(|item| item.id.into()),
        StatisticCategory::Killed | StatisticCategory::KilledBy => {
            EntityType::from_name(name).map(|entity_type| entity_type.id.into())
        }
        StatisticCategory::Custom => CUSTOM_STATISTICS.get(name).copied(),
    }
}

/// The statistic with the given keys, e.g. `minecraft:mined` and `minecraft:stone`.
#[must_use]
pub fn find_stat(kind: &str, name: &str) -> Option<(StatisticCategory, i32)> {
    let category = StatisticCategory::from_registry_key(kind)?;
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    stat_id(category, name).map(|stat| (category, stat))
}

/// The name of a statistic without `minecraft:`.
#[must_use]
pub fn stat_name(category: StatisticCategory, stat: i32) -> Option<String> {
    let id = u16::try_from(stat).ok()?;
    match category {
        StatisticCategory::Mined => BlockId::new(id).map(|id| Block::from_id(id).name.into()),
        StatisticCategory::Crafted
        | StatisticCategory::Used
        | StatisticCategory::Broken
        | StatisticCategory::PickedUp
        | StatisticCategory::Dropped => Item::from_id(id).map(|item| item.registry_key.into()),
        StatisticCategory::Killed | StatisticCategory::KilledBy => {
            EntityType::from_raw(id).map(|entity_type| entity_type.resource_name.into())
        }
        StatisticCategory::Custom => {
            CustomStatistic::from_i32(stat).map(|stat| snake_case(&format!("{stat:?}")))
        }
    }
}

/// The scoreboard criterion that follows a statistic, as vanilla `Stat.buildName` names it.
#[must_use]
pub fn scoreboard_criterion(category: StatisticCategory, stat: i32) -> Option<String> {
    let category_name = snake_case(&format!("{category:?}"));
    stat_name(category, stat).map(|name| format!("minecraft.{category_name}:minecraft.{name}"))
}

#[derive(Default)]
pub struct Statistics {
    /// (Category ID, Statistic ID) -> Value
    pub stats: FxHashMap<(i32, i32), i32>,
    /// Entries of the player's file that this server has no statistic for.
    unknown: Map<String, Value>,
}

impl Statistics {
    /// Returns the new value.
    pub fn increment(&mut self, category: StatisticCategory, stat: i32, amount: i32) -> i32 {
        let entry = self.stats.entry((category as i32, stat)).or_insert(0);
        *entry = entry.saturating_add(amount);
        *entry
    }

    pub fn increment_custom(&mut self, stat: CustomStatistic, amount: i32) {
        self.increment(StatisticCategory::Custom, stat as i32, amount);
    }

    pub fn set(&mut self, category: StatisticCategory, stat: i32, value: i32) {
        self.stats.insert((category as i32, stat), value);
    }

    #[must_use]
    pub fn get(&self, category: StatisticCategory, stat: i32) -> i32 {
        *self.stats.get(&(category as i32, stat)).unwrap_or(&0)
    }

    /// Takes over the statistics earlier versions of Pumpkin kept in the player data.
    pub fn read_nbt(&mut self, nbt: &NbtCompound) {
        if let Some(stats_compound) = nbt.get_compound("Statistics") {
            for (key, tag) in &stats_compound.child_tags {
                let parts: Vec<&str> = key.split(':').collect();
                if let (NbtTag::Int(value), [cat_str, stat_str]) = (tag, parts.as_slice())
                    && let (Ok(category), Ok(stat)) =
                        (cat_str.parse::<i32>(), stat_str.parse::<i32>())
                {
                    self.stats.insert((category, stat), *value);
                }
            }
        }
    }

    /// The content of the player's statistics file in Minecraft's form.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut content = self.unknown.clone();
        for ((category, stat), value) in &self.stats {
            let Some(category) = StatisticCategory::from_i32(*category) else {
                continue;
            };
            let Some(name) = stat_name(category, *stat) else {
                continue;
            };
            let category_name = format!("minecraft:{}", snake_case(&format!("{category:?}")));
            if let Value::Object(entries) = content
                .entry(category_name)
                .or_insert_with(|| Value::Object(Map::new()))
            {
                entries.insert(format!("minecraft:{name}"), (*value).into());
            }
        }
        json!({ "stats": content, "DataVersion": DATA_VERSION })
    }

    /// Replaces the statistics with those of a file. Returns whether everything was understood.
    pub fn read_json(&mut self, mut content: Map<String, Value>) -> bool {
        self.stats.clear();
        self.unknown.clear();
        let Some(categories) = content.remove("stats") else {
            return content.is_empty() || content.contains_key("DataVersion");
        };
        let Value::Object(categories) = categories else {
            return false;
        };
        let mut complete = true;
        for (category_name, entries) in categories {
            let Value::Object(entries) = entries else {
                complete = false;
                continue;
            };
            let category = StatisticCategory::from_registry_key(&category_name);
            let mut unknown = Map::new();
            for (name, value) in entries {
                let Some(number) = value.as_i64() else {
                    complete = false;
                    continue;
                };
                let id = category.and_then(|category| {
                    let name = name.strip_prefix("minecraft:").unwrap_or(&name);
                    stat_id(category, name).map(|id| (category as i32, id))
                });
                if let Some(id) = id {
                    let number = number.clamp(i32::MIN.into(), i32::MAX.into());
                    self.stats.insert(id, number as i32);
                } else {
                    unknown.insert(name, value);
                }
            }
            if !unknown.is_empty() {
                self.unknown.insert(category_name, Value::Object(unknown));
            }
        }
        complete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minecraft_file_round_trip() {
        let file = json!({
            "stats": {
                "minecraft:mined": { "minecraft:stone": 233, "pack:ore": 2 },
                "minecraft:killed_by": { "minecraft:zombie": 1 },
                "minecraft:custom": { "minecraft:walk_one_cm": 25 },
                "pack:other": { "minecraft:stone": 4 }
            },
            "DataVersion": DATA_VERSION
        });
        let Value::Object(content) = file.clone() else {
            panic!("not an object");
        };
        let mut statistics = Statistics::default();
        assert!(statistics.read_json(content));
        assert_eq!(
            statistics.get(StatisticCategory::Mined, Block::STONE.id.as_u16().into()),
            233
        );
        assert_eq!(
            statistics.get(StatisticCategory::Custom, CustomStatistic::WalkOneCm as i32),
            25
        );
        assert_eq!(statistics.to_json(), file);
    }

    #[test]
    fn every_statistic_has_a_name() {
        let names: Vec<String> =
            serde_json::from_str(include_str!("../../../../../assets/custom_stats.json")).unwrap();
        for (id, name) in names.iter().enumerate() {
            assert_eq!(
                stat_name(StatisticCategory::Custom, id as i32).as_deref(),
                Some(name.as_str())
            );
        }
    }
}
