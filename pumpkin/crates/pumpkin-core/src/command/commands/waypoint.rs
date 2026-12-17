use std::sync::{Arc, PoisonError};

use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::click::ClickEvent;
use pumpkin_util::text::color::RGBColor;
use pumpkin_util::text::hover::HoverEvent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::hex_color::HexColorArgumentType;
use crate::command::argument_types::identifier::IdentifierArgumentType;
use crate::command::argument_types::team_color::TeamColorArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::entity::EntityBase;
use crate::world::waypoints::LocatorBarIcon;

const DESCRIPTION: &str = "List or modify waypoints.";
const PERMISSION: &str = "minecraft:command.waypoint";

static ERROR_NOT_A_WAYPOINT: CommandErrorType<0> = CommandErrorType::new(
    translation::java::ARGUMENT_WAYPOINT_INVALID,
    translation::java::ARGUMENT_WAYPOINT_INVALID,
);

const fn rgb_color(color: i32) -> RGBColor {
    let [_, red, green, blue] = color.to_be_bytes();
    RGBColor::new(red, green, blue)
}

const fn color_value(color: RGBColor) -> i32 {
    i32::from_be_bytes([0, color.red, color.green, color.blue])
}

struct ListExecutor;

impl ListExecutor {
    fn name(entity: &Arc<dyn EntityBase>, dimension: &str) -> TextComponent {
        let pos = entity.get_entity().block_pos.load().0;
        let color = entity
            .get_living_entity()
            .and_then(|living| {
                living
                    .locator_bar_icon
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .color
            })
            .unwrap_or(-1);
        entity
            .get_display_name()
            .click_event(ClickEvent::SuggestCommand {
                command: format!(
                    "/execute in {dimension} run tp @s {} {} {}",
                    pos.x, pos.y, pos.z
                )
                .into(),
            })
            .hover_event(HoverEvent::show_text(TextComponent::translate(
                translation::java::CHAT_COORDINATES_TOOLTIP,
                [],
            )))
            .color_rgb(rgb_color(color))
    }
}

impl CommandExecutor for ListExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let world = context.source.world();
        let dimension = world.dimension.minecraft_name;
        let waypoints = world.waypoints.transmitters(world);
        let (key, arguments) = if waypoints.is_empty() {
            (
                translation::java::COMMANDS_WAYPOINT_LIST_EMPTY,
                vec![TextComponent::text(dimension)],
            )
        } else {
            let mut names = TextComponent::text("");
            for (index, waypoint) in waypoints.iter().enumerate() {
                if index > 0 {
                    names = names.add_child(TextComponent::text(", "));
                }
                names = names.add_child(Self::name(waypoint, dimension));
            }
            (
                translation::java::COMMANDS_WAYPOINT_LIST_SUCCESS,
                vec![
                    TextComponent::text(waypoints.len().to_string()),
                    TextComponent::text(dimension),
                    names,
                ],
            )
        };
        context
            .source
            .send_feedback(TextComponent::translate_cross(key, key, arguments), false);
        Ok(waypoints.len() as i32)
    }
}

/// Changes the icon of the waypoint argument, the manager sends it with its next tick.
fn modify(
    context: &CommandContext,
    change: impl FnOnce(&mut LocatorBarIcon),
    key: &'static str,
    arguments: Vec<TextComponent>,
) -> Result<i32, CommandSyntaxError> {
    let entity = EntityArgumentType::get_entity(context, "waypoint")?;
    let living = entity
        .get_living_entity()
        .ok_or_else(|| ERROR_NOT_A_WAYPOINT.create_without_context())?;
    change(
        &mut living
            .locator_bar_icon
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    context
        .source
        .send_feedback(TextComponent::translate_cross(key, key, arguments), false);
    Ok(0)
}

enum ColorAction {
    Named,
    Hex,
    Reset,
}

struct ColorExecutor(ColorAction);

impl CommandExecutor for ColorExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let (color, name) = match self.0 {
            ColorAction::Named => {
                let color = TeamColorArgumentType::get(context, "color")?;
                (
                    color.to_rgb(),
                    TextComponent::text(color.name()).color_named(color),
                )
            }
            ColorAction::Hex => {
                let color = HexColorArgumentType::get(context, "color")?;
                let name = format!("{:06X}", color_value(color));
                (color, TextComponent::text(name).color_rgb(color))
            }
            ColorAction::Reset => {
                return modify(
                    context,
                    |icon| icon.color = None,
                    translation::java::COMMANDS_WAYPOINT_MODIFY_COLOR_RESET,
                    vec![],
                );
            }
        };
        modify(
            context,
            |icon| icon.color = Some(color_value(color)),
            translation::java::COMMANDS_WAYPOINT_MODIFY_COLOR,
            vec![name],
        )
    }
}

enum StyleAction {
    Set,
    Reset,
}

struct StyleExecutor(StyleAction);

impl CommandExecutor for StyleExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let style = match self.0 {
            StyleAction::Set => Some(IdentifierArgumentType::get(context, "style")?.to_string()),
            StyleAction::Reset => None,
        };
        modify(
            context,
            |icon| icon.style = style,
            translation::java::COMMANDS_WAYPOINT_MODIFY_STYLE,
            vec![],
        )
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let color_node = literal("color")
        .then(argument("color", TeamColorArgumentType).executes(ColorExecutor(ColorAction::Named)))
        .then(literal("hex").then(
            argument("color", HexColorArgumentType).executes(ColorExecutor(ColorAction::Hex)),
        ))
        .then(literal("reset").executes(ColorExecutor(ColorAction::Reset)));

    let style_node = literal("style")
        .then(literal("reset").executes(StyleExecutor(StyleAction::Reset)))
        .then(literal("set").then(
            argument("style", IdentifierArgumentType).executes(StyleExecutor(StyleAction::Set)),
        ));

    let modify_node = literal("modify").then(
        argument("waypoint", EntityArgumentType::Entity)
            .then(color_node)
            .then(style_node),
    );

    dispatcher.register(
        command("waypoint", DESCRIPTION)
            .requires(PERMISSION)
            .then(literal("list").executes(ListExecutor))
            .then(modify_node),
    );
}
