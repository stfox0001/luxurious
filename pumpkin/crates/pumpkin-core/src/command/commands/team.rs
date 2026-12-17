use pumpkin_inventory::packet_lock::{PacketGuard, PacketMutex};

use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::component::ComponentArgumentType;
use crate::command::argument_types::core::bool::BoolArgumentType;
use crate::command::argument_types::core::string::StringArgumentType;
use crate::command::argument_types::score_holder::ScoreHolderArgumentType;
use crate::command::argument_types::team::TeamArgumentType;
use crate::command::argument_types::team_color::TeamColorArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::{Response, ResponseTracker};
use crate::command::text_resolver::{default_separator, join_texts};
use crate::world::scoreboard::{CollisionRule, NameTagVisibility, Scoreboard, Team};
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;

const DESCRIPTION: &str = "Manages teams.";
const PERMISSION: &str = "minecraft:command.team";

const ARG_TEAM: &str = "team";
const ARG_DISPLAY_NAME: &str = "displayName";
const ARG_MEMBERS: &str = "members";
const ARG_VALUE: &str = "value";
const ARG_PREFIX: &str = "prefix";
const ARG_SUFFIX: &str = "suffix";
const ARG_ALLOWED: &str = "allowed";

const VISIBILITIES: [NameTagVisibility; 4] = [
    NameTagVisibility::Never,
    NameTagVisibility::HideForOtherTeams,
    NameTagVisibility::HideForOwnTeam,
    NameTagVisibility::Always,
];
const COLLISION_RULES: [CollisionRule; 4] = [
    CollisionRule::Never,
    CollisionRule::PushOwnTeam,
    CollisionRule::PushOtherTeams,
    CollisionRule::Always,
];

const TEAM_NOT_FOUND_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::TEAM_NOTFOUND,
    translation::java::TEAM_NOTFOUND,
);

type Execute = fn(&CommandContext) -> CommandExecutorResult;

const fn plain_error(key: &'static str) -> CommandErrorType<0> {
    CommandErrorType::new(key, key)
}

fn lock(scoreboard: &PacketMutex<Scoreboard>) -> PacketGuard<'_, Scoreboard> {
    scoreboard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn message(key: &'static str, arguments: Vec<TextComponent>) -> TextComponent {
    TextComponent::translate_cross(key, key, arguments)
}

fn number(count: usize) -> TextComponent {
    TextComponent::text(count.to_string())
}

fn find_team(context: &CommandContext) -> Result<Team, CommandSyntaxError> {
    let name = TeamArgumentType::get(context, ARG_TEAM)?;
    lock(&context.server().scoreboard)
        .get_team(name)
        .cloned()
        .ok_or_else(|| {
            TEAM_NOT_FOUND_ERROR.create_without_context(TextComponent::text(name.to_owned()))
        })
}

fn create_team(
    context: &CommandContext,
    display_name: Option<TextComponent>,
) -> CommandExecutorResult {
    let name = StringArgumentType::get(context, ARG_TEAM)?;
    let (feedback, count) = {
        let server = context.server();
        let mut scoreboard = lock(&server.scoreboard);
        if scoreboard.get_team(name).is_some() {
            return Err(
                const { &plain_error(translation::java::COMMANDS_TEAM_ADD_DUPLICATE) }
                    .create_without_context(),
            );
        }
        let mut team = Team::new(name.to_owned());
        if let Some(display_name) = display_name {
            team.display_name = display_name;
        }
        let feedback = team.formatted_display_name();
        scoreboard.add_team(server.as_ref(), team);
        (feedback, scoreboard.get_teams().len())
    };
    context.source.send_feedback(
        message(translation::java::COMMANDS_TEAM_ADD_SUCCESS, vec![feedback]),
        true,
    );
    Ok(count as i32)
}

fn add(context: &CommandContext) -> CommandExecutorResult {
    create_team(context, None)
}

fn add_named(context: &CommandContext) -> CommandExecutorResult {
    let display_name = ComponentArgumentType::get(context, ARG_DISPLAY_NAME)?;
    create_team(context, Some(display_name))
}

fn remove(context: &CommandContext) -> CommandExecutorResult {
    let team = find_team(context)?;
    let count = {
        let server = context.server();
        let mut scoreboard = lock(&server.scoreboard);
        scoreboard.remove_team(server.as_ref(), &team.name);
        scoreboard.get_teams().len()
    };
    context.source.send_feedback(
        message(
            translation::java::COMMANDS_TEAM_REMOVE_SUCCESS,
            vec![team.formatted_display_name()],
        ),
        true,
    );
    Ok(count as i32)
}

fn empty(context: &CommandContext) -> CommandExecutorResult {
    let team = find_team(context)?;
    if team.players.is_empty() {
        return Err(
            const { &plain_error(translation::java::COMMANDS_TEAM_EMPTY_UNCHANGED) }
                .create_without_context(),
        );
    }
    {
        let server = context.server();
        let mut scoreboard = lock(&server.scoreboard);
        for member in &team.players {
            scoreboard.remove_player_from_team(server.as_ref(), &team.name, member);
        }
    }
    context.source.send_feedback(
        message(
            translation::java::COMMANDS_TEAM_EMPTY_SUCCESS,
            vec![number(team.players.len()), team.formatted_display_name()],
        ),
        true,
    );
    Ok(team.players.len() as i32)
}

fn join(context: &CommandContext, members: Vec<(String, TextComponent)>) -> CommandExecutorResult {
    let team = find_team(context)?;
    let mut tracker = ResponseTracker::new();
    {
        let server = context.server();
        let mut scoreboard = lock(&server.scoreboard);
        for (name, display_name) in members {
            scoreboard.add_player_to_team(server.as_ref(), &team.name, name);
            tracker.track(display_name, 1);
        }
    }
    let feedback = match tracker.non_zero() {
        Response::Single(member) => message(
            translation::java::COMMANDS_TEAM_JOIN_SUCCESS_SINGLE,
            vec![member.clone(), team.formatted_display_name()],
        ),
        response => message(
            translation::java::COMMANDS_TEAM_JOIN_SUCCESS_MULTIPLE,
            vec![number(response.count()), team.formatted_display_name()],
        ),
    };
    context.source.send_feedback(feedback, true);
    Ok(tracker.total())
}

fn members(context: &CommandContext) -> Result<Vec<(String, TextComponent)>, CommandSyntaxError> {
    let holders = ScoreHolderArgumentType::get_score_holders(context, ARG_MEMBERS)?;
    Ok(holders
        .into_iter()
        .map(|holder| (holder.name, holder.display_name))
        .collect())
}

fn join_self(context: &CommandContext) -> CommandExecutorResult {
    let entity = context.source.entity_or_err()?;
    join(
        context,
        vec![(entity.get_scoreboard_name(), entity.get_display_name())],
    )
}

fn join_members(context: &CommandContext) -> CommandExecutorResult {
    join(context, members(context)?)
}

fn leave(context: &CommandContext) -> CommandExecutorResult {
    let members = members(context)?;
    let mut tracker = ResponseTracker::new();
    {
        let server = context.server();
        let mut scoreboard = lock(&server.scoreboard);
        for (name, display_name) in members {
            let team = scoreboard
                .get_entity_team(&name)
                .map(|team| team.name.clone());
            if let Some(team) = &team {
                scoreboard.remove_player_from_team(server.as_ref(), team, &name);
            }
            tracker.track(display_name, i32::from(team.is_some()));
        }
    }
    let feedback = match tracker.non_zero() {
        Response::Single(member) => message(
            translation::java::COMMANDS_TEAM_LEAVE_SUCCESS_SINGLE,
            vec![member.clone()],
        ),
        response => message(
            translation::java::COMMANDS_TEAM_LEAVE_SUCCESS_MULTIPLE,
            vec![number(response.count())],
        ),
    };
    context.source.send_feedback(feedback, true);
    Ok(tracker.total())
}

#[expect(clippy::unnecessary_wraps)]
fn list_teams(context: &CommandContext) -> CommandExecutorResult {
    let names: Vec<_> = lock(&context.server().scoreboard)
        .get_teams()
        .values()
        .map(Team::formatted_display_name)
        .collect();
    let count = names.len();
    let feedback = if names.is_empty() {
        message(
            translation::java::COMMANDS_TEAM_LIST_TEAMS_EMPTY,
            Vec::new(),
        )
    } else {
        message(
            translation::java::COMMANDS_TEAM_LIST_TEAMS_SUCCESS,
            vec![number(count), join_texts(names, &default_separator())],
        )
    };
    context.source.send_feedback(feedback, false);
    Ok(count as i32)
}

fn list_members(context: &CommandContext) -> CommandExecutorResult {
    let team = find_team(context)?;
    let name = team.formatted_display_name();
    let mut members = team.players;
    members.sort_unstable();
    let count = members.len();
    let feedback = if members.is_empty() {
        message(
            translation::java::COMMANDS_TEAM_LIST_MEMBERS_EMPTY,
            vec![name],
        )
    } else {
        let members = members
            .into_iter()
            .map(|member| TextComponent::text(member).color_named(NamedColor::Green));
        message(
            translation::java::COMMANDS_TEAM_LIST_MEMBERS_SUCCESS,
            vec![
                name,
                number(count),
                join_texts(members, &default_separator()),
            ],
        )
    };
    context.source.send_feedback(feedback, false);
    Ok(count as i32)
}

/// Changes an option of a team, or fails with `unchanged` if it already has the value.
fn set_option(
    context: &CommandContext,
    unchanged: &'static CommandErrorType<0>,
    success: &'static str,
    value: Option<TextComponent>,
    change: impl FnOnce(&mut Team) -> bool,
) -> CommandExecutorResult {
    let mut team = find_team(context)?;
    if !change(&mut team) {
        return Err(unchanged.create_without_context());
    }
    let mut arguments = vec![team.formatted_display_name()];
    arguments.extend(value);
    lock(&context.server().scoreboard).update_team(context.server().as_ref(), team);
    context
        .source
        .send_feedback(message(success, arguments), true);
    Ok(0)
}

fn replace<T: PartialEq>(current: &mut T, new: T) -> bool {
    let is_changed = *current != new;
    *current = new;
    is_changed
}

fn set_flag(team: &mut Team, flag: i8, value: bool) -> bool {
    let options = if value {
        team.options | flag
    } else {
        team.options & !flag
    };
    replace(&mut team.options, options)
}

fn set_display_name(context: &CommandContext) -> CommandExecutorResult {
    let display_name = ComponentArgumentType::get(context, ARG_DISPLAY_NAME)?;
    set_option(
        context,
        const { &plain_error(translation::java::COMMANDS_TEAM_OPTION_NAME_UNCHANGED) },
        translation::java::COMMANDS_TEAM_OPTION_NAME_SUCCESS,
        None,
        |team| replace(&mut team.display_name, display_name),
    )
}

fn set_color(context: &CommandContext) -> CommandExecutorResult {
    let color = TeamColorArgumentType::get(context, ARG_VALUE)?;
    set_option(
        context,
        const { &plain_error(translation::java::COMMANDS_TEAM_OPTION_COLOR_UNCHANGED) },
        translation::java::COMMANDS_TEAM_OPTION_COLOR_SUCCESS,
        Some(TextComponent::text(color.name())),
        |team| replace(&mut team.color, Some(color)),
    )
}

fn reset_color(context: &CommandContext) -> CommandExecutorResult {
    set_option(
        context,
        const { &plain_error(translation::java::COMMANDS_TEAM_OPTION_COLOR_UNCHANGED) },
        translation::java::COMMANDS_TEAM_OPTION_COLOR_CLEAR_SUCCESS,
        None,
        |team| team.color.take().is_some(),
    )
}

fn set_friendly_fire(context: &CommandContext) -> CommandExecutorResult {
    let is_allowed = BoolArgumentType::get(context, ARG_ALLOWED)?;
    let (unchanged, success) = if is_allowed {
        (
            const { &plain_error(translation::java::COMMANDS_TEAM_OPTION_FRIENDLYFIRE_ALREADYENABLED) },
            translation::java::COMMANDS_TEAM_OPTION_FRIENDLYFIRE_ENABLED,
        )
    } else {
        (
            const { &plain_error(translation::java::COMMANDS_TEAM_OPTION_FRIENDLYFIRE_ALREADYDISABLED) },
            translation::java::COMMANDS_TEAM_OPTION_FRIENDLYFIRE_DISABLED,
        )
    };
    set_option(context, unchanged, success, None, |team| {
        set_flag(team, Team::ALLOW_FRIENDLY_FIRE, is_allowed)
    })
}

fn set_see_friendly_invisibles(context: &CommandContext) -> CommandExecutorResult {
    let is_allowed = BoolArgumentType::get(context, ARG_ALLOWED)?;
    let (unchanged, success) = if is_allowed {
        (
            const {
                &plain_error(
                    translation::java::COMMANDS_TEAM_OPTION_SEEFRIENDLYINVISIBLES_ALREADYENABLED,
                )
            },
            translation::java::COMMANDS_TEAM_OPTION_SEEFRIENDLYINVISIBLES_ENABLED,
        )
    } else {
        (
            const {
                &plain_error(
                    translation::java::COMMANDS_TEAM_OPTION_SEEFRIENDLYINVISIBLES_ALREADYDISABLED,
                )
            },
            translation::java::COMMANDS_TEAM_OPTION_SEEFRIENDLYINVISIBLES_DISABLED,
        )
    };
    set_option(context, unchanged, success, None, |team| {
        set_flag(team, Team::SEE_FRIENDLY_INVISIBLES, is_allowed)
    })
}

fn set_prefix(context: &CommandContext) -> CommandExecutorResult {
    let prefix = ComponentArgumentType::get(context, ARG_PREFIX)?;
    let mut team = find_team(context)?;
    team.player_prefix = prefix.clone();
    set_affix(
        context,
        team,
        translation::java::COMMANDS_TEAM_OPTION_PREFIX_SUCCESS,
        prefix,
    );
    Ok(1)
}

fn set_suffix(context: &CommandContext) -> CommandExecutorResult {
    let suffix = ComponentArgumentType::get(context, ARG_SUFFIX)?;
    let mut team = find_team(context)?;
    team.player_suffix = suffix.clone();
    set_affix(
        context,
        team,
        translation::java::COMMANDS_TEAM_OPTION_SUFFIX_SUCCESS,
        suffix,
    );
    Ok(1)
}

fn set_affix(context: &CommandContext, team: Team, key: &'static str, affix: TextComponent) {
    lock(&context.server().scoreboard).update_team(context.server().as_ref(), team);
    context
        .source
        .send_feedback(message(key, vec![affix]), false);
}

#[derive(Clone, Copy)]
enum RuleExecutor {
    NameTag(NameTagVisibility),
    DeathMessage(NameTagVisibility),
    Collision(CollisionRule),
}

impl CommandExecutor for RuleExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        match *self {
            Self::NameTag(visibility) => set_option(
                context,
                const {
                    &plain_error(
                        translation::java::COMMANDS_TEAM_OPTION_NAMETAGVISIBILITY_UNCHANGED,
                    )
                },
                translation::java::COMMANDS_TEAM_OPTION_NAMETAGVISIBILITY_SUCCESS,
                Some(message(visibility.translation_key(), Vec::new())),
                |team| replace(&mut team.nametag_visibility, visibility),
            ),
            Self::DeathMessage(visibility) => {
                set_option(
                    context,
                    const {
                        &plain_error(translation::java::COMMANDS_TEAM_OPTION_DEATHMESSAGEVISIBILITY_UNCHANGED)
                    },
                    translation::java::COMMANDS_TEAM_OPTION_DEATHMESSAGEVISIBILITY_SUCCESS,
                    Some(message(visibility.translation_key(), Vec::new())),
                    |team| replace(&mut team.death_message_visibility, visibility),
                )
            }
            Self::Collision(rule) => set_option(
                context,
                const { &plain_error(translation::java::COMMANDS_TEAM_OPTION_COLLISIONRULE_UNCHANGED) },
                translation::java::COMMANDS_TEAM_OPTION_COLLISIONRULE_SUCCESS,
                Some(message(rule.translation_key(), Vec::new())),
                |team| replace(&mut team.collision_rule, rule),
            ),
        }
    }
}

fn modify_branch() -> LiteralArgumentBuilder {
    let mut name_tag = literal("nametagVisibility");
    let mut death_message = literal("deathMessageVisibility");
    for visibility in VISIBILITIES {
        let name = visibility.to_str();
        name_tag = name_tag.then(literal(name).executes(RuleExecutor::NameTag(visibility)));
        death_message =
            death_message.then(literal(name).executes(RuleExecutor::DeathMessage(visibility)));
    }
    let mut collision = literal("collisionRule");
    for rule in COLLISION_RULES {
        collision = collision.then(literal(rule.to_str()).executes(RuleExecutor::Collision(rule)));
    }
    literal("modify").then(
        argument(ARG_TEAM, TeamArgumentType)
            .then(
                literal("displayName").then(
                    argument(ARG_DISPLAY_NAME, ComponentArgumentType)
                        .executes(set_display_name as Execute),
                ),
            )
            .then(
                literal("color")
                    .then(literal("reset").executes(reset_color as Execute))
                    .then(
                        argument(ARG_VALUE, TeamColorArgumentType).executes(set_color as Execute),
                    ),
            )
            .then(literal("friendlyFire").then(
                argument(ARG_ALLOWED, BoolArgumentType).executes(set_friendly_fire as Execute),
            ))
            .then(
                literal("seeFriendlyInvisibles").then(
                    argument(ARG_ALLOWED, BoolArgumentType)
                        .executes(set_see_friendly_invisibles as Execute),
                ),
            )
            .then(name_tag)
            .then(death_message)
            .then(collision)
            .then(
                literal("prefix").then(
                    argument(ARG_PREFIX, ComponentArgumentType).executes(set_prefix as Execute),
                ),
            )
            .then(
                literal("suffix").then(
                    argument(ARG_SUFFIX, ComponentArgumentType).executes(set_suffix as Execute),
                ),
            ),
    )
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("team", DESCRIPTION)
            .requires(PERMISSION)
            .then(
                literal("list")
                    .executes(list_teams as Execute)
                    .then(argument(ARG_TEAM, TeamArgumentType).executes(list_members as Execute)),
            )
            .then(
                literal("add").then(
                    argument(ARG_TEAM, StringArgumentType::SingleWord)
                        .executes(add as Execute)
                        .then(
                            argument(ARG_DISPLAY_NAME, ComponentArgumentType)
                                .executes(add_named as Execute),
                        ),
                ),
            )
            .then(
                literal("remove")
                    .then(argument(ARG_TEAM, TeamArgumentType).executes(remove as Execute)),
            )
            .then(
                literal("empty")
                    .then(argument(ARG_TEAM, TeamArgumentType).executes(empty as Execute)),
            )
            .then(
                literal("join").then(
                    argument(ARG_TEAM, TeamArgumentType)
                        .executes(join_self as Execute)
                        .then(
                            argument(ARG_MEMBERS, ScoreHolderArgumentType::Multiple)
                                .executes(join_members as Execute),
                        ),
                ),
            )
            .then(literal("leave").then(
                argument(ARG_MEMBERS, ScoreHolderArgumentType::Multiple).executes(leave as Execute),
            ))
            .then(modify_branch()),
    );
}
