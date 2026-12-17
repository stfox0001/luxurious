use pumpkin_data::statistic::StatisticCategory;
use pumpkin_data::translation;
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};
use crate::entity::player::statistics::{find_stat, scoreboard_criterion};

const ERROR_INVALID_CRITERIA: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_CRITERIA_INVALID,
    translation::java::ARGUMENT_CRITERIA_INVALID,
);

const CUSTOM_CRITERIA: [&str; 11] = [
    "dummy",
    "trigger",
    "deathCount",
    "playerKillCount",
    "totalKillCount",
    "health",
    "food",
    "air",
    "armor",
    "xp",
    "level",
];

const TEAM_CRITERIA: [&str; 2] = ["teamkill.", "killedByTeam."];

/// The name of a criterion that an objective can follow.
pub struct ObjectiveCriteriaArgumentType;

impl ObjectiveCriteriaArgumentType {
    pub fn get<'a>(context: &'a CommandContext, name: &str) -> Result<&'a str, CommandSyntaxError> {
        Ok(context.get_argument::<String>(name)?.as_str())
    }
}

/// Vanilla `ObjectiveCriteria.byName`. The result is the full name.
fn find_criterion(name: &str) -> Option<String> {
    let is_team_criterion = || {
        TEAM_CRITERIA.iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|color| NamedColor::try_from(color).is_ok())
        })
    };
    if CUSTOM_CRITERIA.contains(&name) || is_team_criterion() {
        return Some(name.to_owned());
    }
    let (kind, value) = name.split_once(':')?;
    let with_namespace = |id: &str| {
        id.split_once('.').map_or_else(
            || format!("minecraft:{id}"),
            |(namespace, path)| format!("{namespace}:{path}"),
        )
    };
    let (category, stat) = find_stat(&with_namespace(kind), &with_namespace(value))?;
    scoreboard_criterion(category, stat)
}

impl ArgumentType<CommandSource> for ObjectiveCriteriaArgumentType {
    type Item = String;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let start = reader.cursor();
        reader.read_until_space();
        let name = reader.string()[start..reader.cursor()].to_owned();
        find_criterion(&name).ok_or_else(|| {
            reader.set_cursor(start);
            ERROR_INVALID_CRITERIA.create(reader, TextComponent::text(name))
        })
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::ObjectiveCriteria
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        let team_criteria = TEAM_CRITERIA.iter().flat_map(|prefix| {
            NamedColor::ALL
                .iter()
                .map(move |color| format!("{prefix}{}", color.name()))
        });
        // The ids of every registry have no gaps.
        let statistics = (0..)
            .map_while(StatisticCategory::from_i32)
            .flat_map(|category| (0..).map_while(move |stat| scoreboard_criterion(category, stat)));
        builder
            .filter_and_suggest(&CUSTOM_CRITERIA)
            .filter_and_suggest_iter(team_criteria.chain(statistics))
            .build()
    }

    fn examples(&self) -> Vec<String> {
        examples!("foo", "foo.bar.baz", "minecraft:foo")
    }
}

#[cfg(test)]
mod tests {
    use super::find_criterion;

    #[test]
    fn criteria_are_custom_team_or_statistics() {
        for name in [
            "dummy",
            "playerKillCount",
            "teamkill.dark_red",
            "killedByTeam.white",
            "minecraft.mined:minecraft.stone",
            "minecraft.custom:minecraft.jump",
            "minecraft.killed_by:minecraft.zombie",
        ] {
            assert_eq!(find_criterion(name).as_deref(), Some(name));
        }
        assert_eq!(
            find_criterion("used:stick").as_deref(),
            Some("minecraft.used:minecraft.stick")
        );
        for name in [
            "",
            "Dummy",
            "teamkill.",
            "teamkill.x",
            "minecraft.mined:minecraft.nothing",
        ] {
            assert_eq!(find_criterion(name), None, "{name}");
        }
    }
}
