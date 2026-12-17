use crate::entity::player::Player;
use crate::server::Server;
use crate::world::bossbar::{Bossbar, BossbarColor, BossbarDivisions, BossbarFlags};
use crate::world::saved_data::{
    SavedName, read_text, update_bool, update_field, update_int, update_text,
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::text::TextComponent;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use thiserror::Error;
use tracing::warn;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum BossbarUpdateError {
    #[error("Invalid resource location")]
    InvalidResourceLocation(String),
    #[error("No changes")]
    NoChanges(&'static str, Option<&'static str>),
}

/// The entry of each flag in `custom_boss_events.dat`.
const FLAGS: [(&str, BossbarFlags); 3] = [
    ("DarkenScreen", BossbarFlags::DARKEN_SKY),
    ("PlayBossMusic", BossbarFlags::DRAGON_BAR),
    ("CreateWorldFog", BossbarFlags::CREATE_FOG),
];

/// Representing the stored custom boss bars from `custom_boss_events.dat`
#[derive(Clone)]
pub struct CustomBossbar {
    pub namespace: String,
    pub bossbar_data: Bossbar,
    pub max: i32,
    pub value: i32,
    pub visible: bool,
    pub players: Vec<Uuid>,
}

impl CustomBossbar {
    #[deny(clippy::new_without_default)]
    #[must_use]
    pub const fn new(namespace: String, bossbar_data: Bossbar) -> Self {
        Self {
            namespace,
            bossbar_data,
            max: 100,
            value: 0,
            visible: true,
            players: vec![],
        }
    }

    /// Reads what vanilla's `CustomBossEvent.Packed` codec writes.
    fn from_nbt(namespace: String, entry: &NbtCompound) -> Self {
        let title =
            read_text(entry.get("Name")).unwrap_or_else(|| TextComponent::text(namespace.clone()));
        let mut bossbar_data = Bossbar::new(title);
        bossbar_data.color = BossbarColor::read(entry.get("Color"));
        bossbar_data.division = BossbarDivisions::read(entry.get("Overlay"));
        for (field, flag) in FLAGS {
            let is_set = entry.get_bool(field).unwrap_or(false);
            bossbar_data.flags.set(flag, is_set);
        }
        let mut bossbar = Self::new(namespace, bossbar_data);
        bossbar.visible = entry.get_bool("Visible").unwrap_or(false);
        bossbar.value = entry.get_int("Value").unwrap_or(0);
        bossbar.max = entry.get_int("Max").unwrap_or(100);
        bossbar.bossbar_data.health = progress(bossbar.value, bossbar.max);
        bossbar.players = read_players(entry.get("Players"));
        bossbar
    }

    fn write_nbt(&self, entry: &mut NbtCompound) {
        update_text(entry, "Name", &self.bossbar_data.title);
        update_bool(entry, "Visible", self.visible, false);
        update_int(entry, "Value", self.value, 0);
        update_int(entry, "Max", self.max, 100);
        self.bossbar_data.color.update(entry, "Color");
        self.bossbar_data.division.update(entry, "Overlay");
        for (field, flag) in FLAGS {
            let is_set = self.bossbar_data.flags.contains(flag);
            update_bool(entry, field, is_set, false);
        }
        update_field(entry, "Players", &self.players, read_players, |players| {
            Some(NbtTag::List(
                players.iter().copied().map(NbtTag::uuid).collect(),
            ))
        });
    }
}

fn read_players(tag: Option<&NbtTag>) -> Vec<Uuid> {
    let players = tag.and_then(NbtTag::extract_list).unwrap_or_default();
    players.iter().filter_map(NbtTag::extract_uuid).collect()
}

/// How full a bar is. A `max` of 0 counts as an empty bar.
fn progress(value: i32, max: i32) -> f32 {
    if max == 0 {
        return 0.0;
    }
    (f64::from(value) / f64::from(max)).clamp(0.0, 1.0) as f32
}

impl SavedName for BossbarColor {
    const DEFAULT: Self = Self::White;
    const NAMES: &'static [(&'static str, Self)] = &[
        ("pink", Self::Pink),
        ("blue", Self::Blue),
        ("red", Self::Red),
        ("green", Self::Green),
        ("yellow", Self::Yellow),
        ("purple", Self::Purple),
        ("white", Self::White),
    ];
}

impl SavedName for BossbarDivisions {
    const DEFAULT: Self = Self::NoDivision;
    const NAMES: &'static [(&'static str, Self)] = &[
        ("progress", Self::NoDivision),
        ("notched_6", Self::Notches6),
        ("notched_10", Self::Notches10),
        ("notched_12", Self::Notches12),
        ("notched_20", Self::Notches20),
    ];
}

pub struct CustomBossbars {
    pub custom_bossbars: FxHashMap<String, CustomBossbar>,
}

impl Default for CustomBossbars {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomBossbars {
    #[must_use]
    pub fn new() -> Self {
        Self {
            custom_bossbars: FxHashMap::default(),
        }
    }

    /// Reads the `data` of `custom_boss_events.dat`.
    #[must_use]
    pub fn from_nbt(data: &NbtCompound) -> Self {
        let mut bossbars = Self::new();
        for (id, tag) in &data.child_tags {
            let Some(entry) = tag.extract_compound() else {
                warn!("Skipped the invalid boss bar {id} in custom_boss_events.dat");
                continue;
            };
            let bossbar = CustomBossbar::from_nbt(id.to_string(), entry);
            bossbars.replace_bossbar(id.to_string(), bossbar);
        }
        bossbars
    }

    /// Updates the `data` of `custom_boss_events.dat`, which holds the bars as last saved.
    pub fn write_nbt(&self, data: &mut NbtCompound) {
        // What is not a compound was not loaded, so it is not a removed bar either.
        data.child_tags.retain(|id, tag| {
            tag.extract_compound().is_none() || self.custom_bossbars.contains_key(id.as_ref())
        });
        for (id, bossbar) in &self.custom_bossbars {
            let mut entry = data.get_compound(id).cloned().unwrap_or_default();
            bossbar.write_nbt(&mut entry);
            data.put_compound(id, entry);
        }
    }

    #[must_use]
    pub fn get_player_bars(&self, uuid: &Uuid) -> Option<Vec<&Bossbar>> {
        let mut player_bars: Vec<&Bossbar> = Vec::new();
        for bossbar in &self.custom_bossbars {
            if bossbar.1.visible && bossbar.1.players.contains(uuid) {
                player_bars.push(&bossbar.1.bossbar_data);
            }
        }
        if !player_bars.is_empty() {
            return Some(player_bars);
        }
        None
    }

    pub fn create_bossbar(&mut self, namespace: String, bossbar_data: Bossbar) {
        self.custom_bossbars.insert(
            namespace.clone(),
            CustomBossbar::new(namespace, bossbar_data),
        );
    }

    pub fn replace_bossbar(&mut self, resource_location: String, bossbar_data: CustomBossbar) {
        self.custom_bossbars.insert(resource_location, bossbar_data);
    }

    #[must_use]
    pub fn get_all_bossbars(&self) -> Vec<CustomBossbar> {
        let mut bossbars: Vec<CustomBossbar> = Vec::new();
        for bossbar in self.custom_bossbars.clone() {
            bossbars.push(bossbar.1);
        }
        bossbars
    }

    #[must_use]
    pub fn get_bossbars_len(&self) -> usize {
        self.custom_bossbars.len()
    }

    #[must_use]
    pub fn get_bossbar(&self, resource_location: &str) -> Option<CustomBossbar> {
        let bossbar = self.custom_bossbars.get(resource_location);
        if let Some(bossbar) = bossbar {
            return Some(bossbar.clone());
        }
        None
    }

    pub fn remove_bossbar(
        &mut self,
        server: &Server,
        resource_location: String,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get(&resource_location).cloned();
        if let Some(bossbar) = bossbar {
            self.custom_bossbars.remove(&resource_location);

            let players: Vec<Arc<Player>> = server.get_all_players();

            let online_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));

            if bossbar.visible {
                for player in online_players {
                    player.remove_bossbar(bossbar.bossbar_data.uuid);
                }
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location,
        ))
    }

    #[must_use]
    pub fn has_bossbar(&self, resource_location: &str) -> bool {
        self.custom_bossbars.contains_key(resource_location)
    }

    pub fn update_value(
        &mut self,
        server: &Server,
        resource_location: String,
        value: i32,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(&resource_location);
        if let Some(bossbar) = bossbar {
            if bossbar.value == value {
                return Err(BossbarUpdateError::NoChanges("value", None));
            }

            let health = progress(value, bossbar.max);

            bossbar.value = value;
            bossbar.bossbar_data.health = health;

            if !bossbar.visible {
                return Ok(());
            }

            let players: Vec<Arc<Player>> = server.get_all_players();
            let matching_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));
            for player in matching_players {
                player
                    .update_bossbar_health(&bossbar.bossbar_data.uuid, bossbar.bossbar_data.health);
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location,
        ))
    }

    pub fn update_max(
        &mut self,
        server: &Server,
        resource_location: String,
        max_value: i32,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(&resource_location);
        if let Some(bossbar) = bossbar {
            if bossbar.max == max_value {
                return Err(BossbarUpdateError::NoChanges("max", None));
            }

            let health = progress(bossbar.value, max_value);

            bossbar.max = max_value;
            bossbar.bossbar_data.health = health;

            if !bossbar.visible {
                return Ok(());
            }

            let players: Vec<Arc<Player>> = server.get_all_players();
            let matching_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));
            for player in matching_players {
                player
                    .update_bossbar_health(&bossbar.bossbar_data.uuid, bossbar.bossbar_data.health);
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location,
        ))
    }

    pub fn update_health(
        &mut self,
        server: &Server,
        resource_location: String,
        max_value: i32,
        value: i32,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(&resource_location);
        if let Some(bossbar) = bossbar {
            if bossbar.value == value && bossbar.max == max_value {
                return Err(BossbarUpdateError::NoChanges("value", None));
            }

            let health = progress(value, max_value);

            bossbar.value = value;
            bossbar.max = max_value;
            bossbar.bossbar_data.health = health;

            if !bossbar.visible {
                return Ok(());
            }

            let players: Vec<Arc<Player>> = server.get_all_players();
            let matching_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));
            for player in matching_players {
                player
                    .update_bossbar_health(&bossbar.bossbar_data.uuid, bossbar.bossbar_data.health);
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location,
        ))
    }

    pub fn update_visibility(
        &mut self,
        server: &Server,
        resource_location: String,
        new_visibility: bool,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(&resource_location);
        if let Some(bossbar) = bossbar {
            if bossbar.visible == new_visibility && new_visibility {
                return Err(BossbarUpdateError::NoChanges("visibility", Some("visible")));
            }

            if bossbar.visible == new_visibility && !new_visibility {
                return Err(BossbarUpdateError::NoChanges("visibility", Some("hidden")));
            }

            bossbar.visible = new_visibility;

            let players: Vec<Arc<Player>> = server.get_all_players();
            let online_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));

            for player in online_players {
                if bossbar.visible {
                    player.send_bossbar(&bossbar.bossbar_data);
                } else {
                    player.remove_bossbar(bossbar.bossbar_data.uuid);
                }
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location,
        ))
    }

    pub fn update_name(
        &mut self,
        server: &Server,
        resource_location: &str,
        new_title: &TextComponent,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(resource_location);
        if let Some(bossbar) = bossbar {
            bossbar.bossbar_data.title = new_title.clone();

            let players: Vec<Arc<Player>> = server.get_all_players();
            let online_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));

            if bossbar.visible {
                for player in online_players {
                    player.update_bossbar_title(&bossbar.bossbar_data.uuid, new_title.clone());
                }
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location.to_string(),
        ))
    }

    pub fn update_color(
        &mut self,
        server: &Server,
        resource_location: &str,
        new_color: BossbarColor,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(resource_location);
        if let Some(bossbar) = bossbar {
            bossbar.bossbar_data.color = new_color;

            let players: Vec<Arc<Player>> = server.get_all_players();
            let online_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));

            if bossbar.visible {
                for player in online_players {
                    player.update_bossbar_style(
                        &bossbar.bossbar_data.uuid,
                        new_color,
                        bossbar.bossbar_data.division,
                    );
                }
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location.to_string(),
        ))
    }

    pub fn update_style(
        &mut self,
        server: &Server,
        resource_location: &str,
        new_style: BossbarDivisions,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(resource_location);
        if let Some(bossbar) = bossbar {
            bossbar.bossbar_data.division = new_style;

            let players: Vec<Arc<Player>> = server.get_all_players();
            let online_players = players
                .iter()
                .filter(|player| bossbar.players.contains(&player.gameprofile.id));

            if bossbar.visible {
                for player in online_players {
                    player.update_bossbar_style(
                        &bossbar.bossbar_data.uuid,
                        bossbar.bossbar_data.color,
                        new_style,
                    );
                }
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location.to_string(),
        ))
    }

    pub fn set_players(
        &mut self,
        server: &Server,
        resource_location: String,
        new_players: Vec<Uuid>,
    ) -> Result<(), BossbarUpdateError> {
        let bossbar = self.custom_bossbars.get_mut(&resource_location);
        if let Some(bossbar) = bossbar {
            // Get the difference between the old and new player list and remove bossbars from old players.
            let removed_players: Vec<Uuid> = bossbar
                .players
                .iter()
                .filter(|item| !new_players.contains(item))
                .copied()
                .collect();

            let added_players: Vec<Uuid> = new_players
                .iter()
                .filter(|item| !bossbar.players.contains(item))
                .copied()
                .collect();

            if removed_players.is_empty() && added_players.is_empty() {
                return Err(BossbarUpdateError::NoChanges("players", None));
            }

            if bossbar.visible {
                for uuid in removed_players {
                    let Some(player) = server.get_player_by_uuid(uuid) else {
                        continue;
                    };

                    player.remove_bossbar(bossbar.bossbar_data.uuid);
                }
            }

            bossbar.players = new_players;

            if !bossbar.visible {
                return Ok(());
            }

            for uuid in added_players {
                let Some(player) = server.get_player_by_uuid(uuid) else {
                    continue;
                };

                player.send_bossbar(&bossbar.bossbar_data);
            }

            return Ok(());
        }
        Err(BossbarUpdateError::InvalidResourceLocation(
            resource_location,
        ))
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_command::{snbt::SnbtParser, string_reader::StringReader};

    use super::*;

    /// Encoded by the codec of 26.3, with two entries added that no version has.
    const SAVED: &str = r#"{
        "pk:bar": {
            Color: "red", Max: 200, Name: "Bar", Overlay: "notched_6", PlayBossMusic: 1b,
            Players: [[I; 1, 2, 3, 4]], Value: 50, Visible: 1b, "mod:field": 1
        },
        "mod:version": 3
    }"#;

    #[test]
    fn vanilla_boss_bars_are_loaded_and_saved_unchanged() {
        let saved = SnbtParser::parse_for_commands(&mut StringReader::new(SAVED)).unwrap();
        let saved = saved.extract_compound().unwrap();
        let mut bossbars = CustomBossbars::from_nbt(saved);

        assert_eq!(bossbars.custom_bossbars.len(), 1);
        let player = Uuid::from_u128(0x0000_0001_0000_0002_0000_0003_0000_0004);
        let shown = bossbars.get_player_bars(&player).unwrap();
        assert_eq!(shown[0].health, 0.25);
        assert_eq!(shown[0].flags, BossbarFlags::DRAGON_BAR);

        let mut data = saved.clone();
        bossbars.write_nbt(&mut data);
        assert_eq!(&data, saved);

        bossbars.custom_bossbars.clear();
        bossbars.write_nbt(&mut data);
        assert_eq!(data.child_tags.len(), 1);
    }
}
