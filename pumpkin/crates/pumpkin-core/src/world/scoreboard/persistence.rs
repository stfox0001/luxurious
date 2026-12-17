//! The scoreboard in the format of vanilla's `ScoreboardSaveData`.

use pumpkin_data::{packet::CURRENT_MC_VERSION, scoreboard::ScoreboardDisplaySlot};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::{NumberFormat, codec::var_int::VarInt, java::client::play::RenderType};
use pumpkin_util::text::{
    TextComponent, TextComponentBase, TextContent, color::NamedColor, style::Style,
};
use rustc_hash::FxHashMap;
use tracing::warn;

use super::{
    CollisionRule, NameTagVisibility, Scoreboard, ScoreboardObjective, ScoreboardScore, Team,
};
use crate::world::saved_data::{
    SavedName, read_text, update_bool, update_field, update_int, update_optional_text, update_text,
};

const OBJECTIVES: &str = "Objectives";
const PLAYER_SCORES: &str = "PlayerScores";
const DISPLAY_SLOTS: &str = "DisplaySlots";
const TEAMS: &str = "Teams";

/// Vanilla `ObjectiveCriteria.DUMMY`.
const DUMMY: &str = "dummy";

/// Vanilla `DisplaySlot`.
pub const DISPLAY_SLOT_NAMES: [(&str, ScoreboardDisplaySlot); 19] = [
    ("list", ScoreboardDisplaySlot::List),
    ("sidebar", ScoreboardDisplaySlot::Sidebar),
    ("below_name", ScoreboardDisplaySlot::BelowName),
    ("sidebar.team.black", ScoreboardDisplaySlot::TeamBlack),
    (
        "sidebar.team.dark_blue",
        ScoreboardDisplaySlot::TeamDarkBlue,
    ),
    (
        "sidebar.team.dark_green",
        ScoreboardDisplaySlot::TeamDarkGreen,
    ),
    (
        "sidebar.team.dark_aqua",
        ScoreboardDisplaySlot::TeamDarkAqua,
    ),
    ("sidebar.team.dark_red", ScoreboardDisplaySlot::TeamDarkRed),
    (
        "sidebar.team.dark_purple",
        ScoreboardDisplaySlot::TeamDarkPurple,
    ),
    ("sidebar.team.gold", ScoreboardDisplaySlot::TeamGold),
    ("sidebar.team.gray", ScoreboardDisplaySlot::TeamGray),
    (
        "sidebar.team.dark_gray",
        ScoreboardDisplaySlot::TeamDarkGray,
    ),
    ("sidebar.team.blue", ScoreboardDisplaySlot::TeamBlue),
    ("sidebar.team.green", ScoreboardDisplaySlot::TeamGreen),
    ("sidebar.team.aqua", ScoreboardDisplaySlot::TeamAqua),
    ("sidebar.team.red", ScoreboardDisplaySlot::TeamRed),
    (
        "sidebar.team.light_purple",
        ScoreboardDisplaySlot::TeamLightPurple,
    ),
    ("sidebar.team.yellow", ScoreboardDisplaySlot::TeamYellow),
    ("sidebar.team.white", ScoreboardDisplaySlot::TeamWhite),
];

impl Scoreboard {
    /// Reads the `data` of `scoreboard.dat`.
    #[must_use]
    pub fn from_nbt(data: &NbtCompound) -> Self {
        let mut scoreboard = Self::default();
        for entry in entries(data, OBJECTIVES) {
            let Some(objective) = ScoreboardObjective::from_nbt(entry) else {
                warn!("Skipped an objective without a name in scoreboard.dat");
                continue;
            };
            scoreboard
                .objectives
                .insert(objective.name.clone(), objective);
        }
        for entry in entries(data, PLAYER_SCORES) {
            let Some(score) = ScoreboardScore::from_nbt(entry) else {
                warn!("Skipped a score without a name or objective in scoreboard.dat");
                continue;
            };
            if !scoreboard.objectives.contains_key(&score.objective_name) {
                warn!(
                    "Unknown objective {} for name {}, ignoring",
                    score.objective_name, score.entity_name
                );
                continue;
            }
            scoreboard
                .scores
                .entry(score.objective_name.clone())
                .or_default()
                .insert(score.entity_name.clone(), score);
        }
        for entry in entries(data, TEAMS) {
            let Some(team) = Team::from_nbt(entry) else {
                warn!("Skipped a team without a name in scoreboard.dat");
                continue;
            };
            scoreboard.teams.insert(team.name.clone(), team);
        }
        if let Some(slots) = data.get_compound(DISPLAY_SLOTS) {
            for (name, slot) in DISPLAY_SLOT_NAMES {
                if let Some(objective) = slots.get_string(name)
                    && scoreboard.objectives.contains_key(objective)
                {
                    scoreboard.display_slots.insert(slot, objective.to_string());
                }
            }
        }
        scoreboard
    }

    /// Updates the `data` of `scoreboard.dat`, which holds the scoreboard as last saved.
    pub fn write_nbt(&self, data: &mut NbtCompound) {
        update_entries(
            data,
            OBJECTIVES,
            |entry| ScoreboardObjective::from_nbt(entry).map(|objective| objective.name),
            self.objectives
                .iter()
                .map(|(name, objective)| (name.clone(), objective)),
            ScoreboardObjective::write_nbt,
        );
        update_entries(
            data,
            PLAYER_SCORES,
            |entry| {
                ScoreboardScore::from_nbt(entry)
                    .map(|score| (score.objective_name, score.entity_name))
            },
            self.scores.iter().flat_map(|(objective, scores)| {
                scores
                    .iter()
                    .map(|(entity, score)| ((objective.clone(), entity.clone()), score))
            }),
            ScoreboardScore::write_nbt,
        );
        update_entries(
            data,
            TEAMS,
            |entry| Team::from_nbt(entry).map(|team| team.name),
            self.teams.iter().map(|(name, team)| (name.clone(), team)),
            Team::write_nbt,
        );

        let mut slots = data
            .get_compound(DISPLAY_SLOTS)
            .cloned()
            .unwrap_or_default();
        for (name, slot) in DISPLAY_SLOT_NAMES {
            match self.display_slots.get(&slot) {
                Some(objective) => slots.put_string(name, objective.clone()),
                None => {
                    slots.child_tags.remove(name);
                }
            }
        }
        if slots.is_empty() {
            data.child_tags.remove(DISPLAY_SLOTS);
        } else {
            data.put_compound(DISPLAY_SLOTS, slots);
        }
    }
}

fn entries<'a>(data: &'a NbtCompound, list: &str) -> impl Iterator<Item = &'a NbtCompound> {
    let entries = data.get_list(list).unwrap_or_default();
    entries.iter().filter_map(NbtTag::extract_compound)
}

/// Makes the list hold `current`. An entry that is already saved is updated, which keeps the
/// fields this server does not know, and an entry without a key was not loaded and stays. Like
/// in vanilla, an empty list is left out.
fn update_entries<'a, K: Eq + std::hash::Hash, T: 'a>(
    data: &mut NbtCompound,
    list: &str,
    key: impl Fn(&NbtCompound) -> Option<K>,
    current: impl Iterator<Item = (K, &'a T)>,
    write: impl Fn(&T, &mut NbtCompound),
) {
    let mut saved = FxHashMap::default();
    let mut entries = Vec::new();
    for tag in data.get_list(list).unwrap_or_default() {
        match tag.extract_compound().and_then(&key) {
            Some(key) => {
                saved.insert(key, tag.clone());
            }
            None => entries.push(tag.clone()),
        }
    }
    for (key, value) in current {
        let mut entry = match saved.remove(&key) {
            Some(NbtTag::Compound(entry)) => entry,
            _ => NbtCompound::new(),
        };
        write(value, &mut entry);
        entries.push(NbtTag::Compound(entry));
    }
    if entries.is_empty() {
        data.child_tags.remove(list);
    } else {
        data.put_list(list, entries);
    }
}

impl ScoreboardObjective {
    fn from_nbt(entry: &NbtCompound) -> Option<Self> {
        let name = entry.get_string("Name")?;
        Some(Self {
            name: name.to_string(),
            display_name: read_text(entry.get("DisplayName"))
                .unwrap_or_else(|| TextComponent::text(name.to_string())),
            render_type: RenderType::read(entry.get("RenderType")),
            number_format: read_number_format(entry.get("format")),
            criterion: entry
                .get_string("CriteriaName")
                .unwrap_or(DUMMY)
                .to_string(),
            display_auto_update: entry.get_bool("display_auto_update").unwrap_or(false),
        })
    }

    fn write_nbt(&self, entry: &mut NbtCompound) {
        entry.put_string("Name", self.name.clone());
        update_text(entry, "DisplayName", &self.display_name);
        self.render_type.update(entry, "RenderType");
        update_number_format(entry, self.number_format.as_ref());
        if entry.get_string("CriteriaName").unwrap_or(DUMMY) != self.criterion {
            entry.put_string("CriteriaName", self.criterion.clone());
        }
        update_bool(
            entry,
            "display_auto_update",
            self.display_auto_update,
            false,
        );
    }
}

impl ScoreboardScore {
    fn from_nbt(entry: &NbtCompound) -> Option<Self> {
        Some(Self {
            entity_name: entry.get_string("Name")?.to_string(),
            objective_name: entry.get_string("Objective")?.to_string(),
            value: VarInt(entry.get_int("Score").unwrap_or(0)),
            display_name: read_text(entry.get("display")),
            number_format: read_number_format(entry.get("format")),
            locked: entry.get_bool("Locked").unwrap_or(false),
        })
    }

    fn write_nbt(&self, entry: &mut NbtCompound) {
        entry.put_string("Name", self.entity_name.clone());
        entry.put_string("Objective", self.objective_name.clone());
        update_int(entry, "Score", self.value.0, 0);
        update_optional_text(entry, "display", self.display_name.as_ref());
        update_number_format(entry, self.number_format.as_ref());
        update_bool(entry, "Locked", self.locked, false);
    }
}

impl Team {
    fn from_nbt(entry: &NbtCompound) -> Option<Self> {
        let name = entry.get_string("Name")?;
        let mut options = 0;
        if entry.get_bool("AllowFriendlyFire").unwrap_or(true) {
            options |= Self::ALLOW_FRIENDLY_FIRE;
        }
        if entry.get_bool("SeeFriendlyInvisibles").unwrap_or(true) {
            options |= Self::SEE_FRIENDLY_INVISIBLES;
        }
        Some(Self {
            name: name.to_string(),
            display_name: read_text(entry.get("DisplayName"))
                .unwrap_or_else(|| TextComponent::text(name.to_string())),
            options,
            nametag_visibility: NameTagVisibility::read(entry.get("NameTagVisibility")),
            death_message_visibility: NameTagVisibility::read(entry.get("DeathMessageVisibility")),
            collision_rule: CollisionRule::read(entry.get("CollisionRule")),
            color: read_team_color(entry.get("TeamColor")),
            player_prefix: read_affix(entry.get("MemberNamePrefix")),
            player_suffix: read_affix(entry.get("MemberNameSuffix")),
            players: read_players(entry.get("Players")),
        })
    }

    fn write_nbt(&self, entry: &mut NbtCompound) {
        entry.put_string("Name", self.name.clone());
        update_text(entry, "DisplayName", &self.display_name);
        update_field(entry, "TeamColor", &self.color, read_team_color, |color| {
            color.map(|color| color.name().into())
        });
        let friendly_fire = self.is_allow_friendly_fire();
        update_bool(entry, "AllowFriendlyFire", friendly_fire, true);
        let see_invisibles = self.can_see_friendly_invisibles();
        update_bool(entry, "SeeFriendlyInvisibles", see_invisibles, true);
        update_affix(entry, "MemberNamePrefix", &self.player_prefix);
        update_affix(entry, "MemberNameSuffix", &self.player_suffix);
        self.nametag_visibility.update(entry, "NameTagVisibility");
        self.death_message_visibility
            .update(entry, "DeathMessageVisibility");
        self.collision_rule.update(entry, "CollisionRule");
        update_field(entry, "Players", &self.players, read_players, |players| {
            let players = players.iter().map(|player| player.as_str().into());
            Some(NbtTag::List(players.collect()))
        });
    }
}

fn read_affix(tag: Option<&NbtTag>) -> TextComponent {
    read_text(tag).unwrap_or_else(TextComponent::empty)
}

/// Updates a prefix or suffix. An empty one has no field.
fn update_affix(entry: &mut NbtCompound, field: &str, affix: &TextComponent) {
    update_field(entry, field, affix, read_affix, |affix| {
        let is_empty = *affix == TextComponent::empty();
        (!is_empty).then(|| affix.to_nbt_tag_for_version(&CURRENT_MC_VERSION))
    });
}

fn read_team_color(tag: Option<&NbtTag>) -> Option<NamedColor> {
    tag.and_then(NbtTag::extract_string)
        .and_then(|name| NamedColor::try_from(name).ok())
}

fn read_players(tag: Option<&NbtTag>) -> Vec<String> {
    let players = tag.and_then(NbtTag::extract_list).unwrap_or_default();
    players
        .iter()
        .filter_map(NbtTag::extract_string)
        .map(ToString::to_string)
        .collect()
}

/// Reads what vanilla's `NumberFormatTypes` codec writes.
fn read_number_format(tag: Option<&NbtTag>) -> Option<NumberFormat> {
    let format = tag?.extract_compound()?;
    let name = format.get_string("type")?;
    match name.strip_prefix("minecraft:").unwrap_or(name) {
        "blank" => Some(NumberFormat::Blank),
        "styled" => {
            // The style is inlined, as in a text component.
            let mut text = format.clone();
            text.child_tags.remove("type");
            text.put_string("text", String::new());
            let text = TextComponent::from_nbt(&NbtTag::Compound(text));
            Some(NumberFormat::Styled(*text.0.style))
        }
        "fixed" => read_text(format.get("value")).map(NumberFormat::Fixed),
        _ => None,
    }
}

fn update_number_format(entry: &mut NbtCompound, format: Option<&NumberFormat>) {
    update_field(
        entry,
        "format",
        &format.cloned(),
        read_number_format,
        |format| {
            let (name, mut fields) = match format.as_ref()? {
                NumberFormat::Blank => ("minecraft:blank", NbtCompound::new()),
                NumberFormat::Styled(style) => ("minecraft:styled", style_to_nbt(style)),
                NumberFormat::Fixed(text) => {
                    let mut fields = NbtCompound::new();
                    let text = text.to_nbt_tag_for_version(&CURRENT_MC_VERSION);
                    fields.put("value", text);
                    ("minecraft:fixed", fields)
                }
            };
            fields.put_string("type", name.to_string());
            Some(NbtTag::Compound(fields))
        },
    );
}

fn style_to_nbt(style: &Style) -> NbtCompound {
    let text = TextComponentBase {
        content: Box::new(TextContent::Text { text: "".into() }),
        style: Box::new(style.clone()),
        extra: Vec::new(),
    };
    let mut fields = text.to_nbt_compound_for_version(&CURRENT_MC_VERSION);
    fields.child_tags.remove("text");
    fields
}

impl SavedName for RenderType {
    const DEFAULT: Self = Self::Integer;
    const NAMES: &'static [(&'static str, Self)] =
        &[("integer", Self::Integer), ("hearts", Self::Hearts)];
}

impl SavedName for NameTagVisibility {
    const DEFAULT: Self = Self::Always;
    const NAMES: &'static [(&'static str, Self)] = &[
        (Self::Always.to_str(), Self::Always),
        (Self::Never.to_str(), Self::Never),
        (Self::HideForOtherTeams.to_str(), Self::HideForOtherTeams),
        (Self::HideForOwnTeam.to_str(), Self::HideForOwnTeam),
    ];
}

impl SavedName for CollisionRule {
    const DEFAULT: Self = Self::Always;
    const NAMES: &'static [(&'static str, Self)] = &[
        (Self::Always.to_str(), Self::Always),
        (Self::Never.to_str(), Self::Never),
        (Self::PushOtherTeams.to_str(), Self::PushOtherTeams),
        (Self::PushOwnTeam.to_str(), Self::PushOwnTeam),
    ];
}

#[cfg(test)]
mod tests {
    use pumpkin_command::{snbt::SnbtParser, string_reader::StringReader};

    use super::*;

    /// Encoded by the codec of 26.3, with three entries added that no version has.
    const SAVED: &str = r#"{
        DisplaySlots: {sidebar: "obj", "mod:slot": "obj"},
        Objectives: [{
            CriteriaName: "health", DisplayName: {bold: 1b, text: "H"}, Name: "obj",
            RenderType: "hearts", display_auto_update: 1b, format: {color: "red", type: "minecraft:styled"}
        }],
        PlayerScores: [{
            Locked: 1b, Name: "Alice", Objective: "obj", Score: 42, display: "A",
            format: {type: "minecraft:fixed", value: "x"}, "mod:field": 1
        }],
        Teams: [{
            AllowFriendlyFire: 0b, CollisionRule: "pushOwnTeam", DeathMessageVisibility: "never",
            DisplayName: "Team TM", MemberNamePrefix: "<", Name: "tm",
            NameTagVisibility: "hideForOtherTeams", Players: ["Alice"], TeamColor: "red"
        }],
        "mod:list": [1, 2]
    }"#;

    #[test]
    fn a_vanilla_scoreboard_is_loaded_and_saved_unchanged() {
        let saved = SnbtParser::parse_for_commands(&mut StringReader::new(SAVED)).unwrap();
        let saved = saved.extract_compound().unwrap();
        let mut scoreboard = Scoreboard::from_nbt(saved);

        let objective = &scoreboard.objectives["obj"];
        assert_eq!(objective.criterion, "health");
        assert!(matches!(objective.render_type, RenderType::Hearts));
        assert!(matches!(
            objective.number_format,
            Some(NumberFormat::Styled(_))
        ));
        let score = &scoreboard.scores["obj"]["Alice"];
        assert_eq!((score.value.0, score.locked), (42, true));
        let team = &scoreboard.teams["tm"];
        assert_eq!(team.color, Some(NamedColor::Red));
        assert_eq!(team.death_message_visibility, NameTagVisibility::Never);
        assert_eq!(team.collision_rule, CollisionRule::PushOwnTeam);
        assert_eq!(
            team.nametag_visibility,
            NameTagVisibility::HideForOtherTeams
        );
        assert!(!team.is_allow_friendly_fire() && team.can_see_friendly_invisibles());
        assert_eq!(team.players, ["Alice"]);

        let mut data = saved.clone();
        scoreboard.write_nbt(&mut data);
        assert_eq!(&data, saved);

        scoreboard.teams.clear();
        scoreboard.write_nbt(&mut data);
        assert!(data.get("Teams").is_none());
    }
}
