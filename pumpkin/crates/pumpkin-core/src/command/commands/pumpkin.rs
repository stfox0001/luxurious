use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_util::text::click::ClickEvent;
use pumpkin_util::text::hover::HoverEvent;
use pumpkin_util::text::{TextComponent, color::NamedColor};
use pumpkin_util::translation::get_translation_text;
use std::borrow::Cow;

use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};

use crate::command::argument_builder::{ArgumentBuilder, command};
use crate::command::context::command_context::CommandContext;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};

const DESCRIPTION: &str = "Display the version and licence of this server.";
const PERMISSION: &str = "luxurious:command.luxurious";
/// The origin and the authors are named in that file.
const LICENCE: &str = "GPL-3.0, see NOTICE.md";

struct Executor;

const CARGO_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

impl CommandExecutor for Executor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let locale = context.source.output.get_locale();
        let version = get_translation_text(
            "luxurious:commands.luxurious.version",
            locale,
            vec![TextComponent::text(CARGO_PKG_VERSION).0],
        );
        let version_hover =
            get_translation_text("luxurious:commands.luxurious.version.hover", locale, vec![]);
        let mc_version = get_translation_text(
            "luxurious:commands.luxurious.minecraft_version",
            locale,
            vec![
                TextComponent::text(CURRENT_MC_VERSION.to_string()).0,
                TextComponent::text(CURRENT_MC_VERSION.protocol_version().to_string()).0,
            ],
        );
        let mc_version_hover = get_translation_text(
            "luxurious:commands.luxurious.minecraft_version.hover",
            locale,
            vec![],
        );
        let copied = |text: String, hover: String, color| {
            TextComponent::text(text.clone())
                .click_event(ClickEvent::CopyToClipboard {
                    value: Cow::from(text.replace('\n', "")),
                })
                .hover_event(HoverEvent::show_text(TextComponent::text(hover)))
                .color_named(color)
        };
        context.source.send_message(
            TextComponent::text("")
                .add_child(copied(version, version_hover, NamedColor::Green))
                .add_child(copied(mc_version, mc_version_hover, NamedColor::Gold))
                .add_child(TextComponent::text(LICENCE)),
        );
        Ok(1)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Zero),
    ));

    dispatcher.register_with_aliases(
        command("luxurious", DESCRIPTION)
            .requires(PERMISSION)
            .executes(Executor),
        &["version"],
    );
}
