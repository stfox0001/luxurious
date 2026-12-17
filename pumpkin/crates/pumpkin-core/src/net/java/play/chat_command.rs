#[allow(clippy::wildcard_imports)]
use super::*;
use crate::net::java::building_tools;

impl JavaClient {
    pub fn handle_chat_command(&self, player: &Arc<Player>, server: &Arc<Server>, command: &str) {
        player.update_last_action_time();
        if player.check_chat_spam(server, crate::entity::player::SpamType::Command) {
            return;
        }
        // Before the event, so plugins that forbid a command see the name that will run.
        let tools = &server.advanced_config.networking.java.building_tools;
        let mut command = if tools.old_command_names {
            building_tools::with_current_names(command)
        } else {
            std::borrow::Cow::Borrowed(command)
        };
        if tools.paste_without_updates
            && self
                .schematic_paste
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_part_of_paste(&command, std::time::Instant::now())
            && let Some(quiet) = building_tools::without_updates(&command)
        {
            command = quiet.into();
        }
        // Keep a leading slash: a client typing `//wand` (WorldEdit style) sends `/wand`, and the
        // dispatcher decides itself whether that slash belongs to the command name or is a prefix.
        // FINAL §3.13: a command (with its preprocess event) is one core root; its selectors
        // and writes borrow lazily. The packet batch's element is left meanwhile.
        server.plugin_manager.run_as_core_root(server, || {
            send_cancellable_blocking! {{
                server;
                PlayerCommandPreprocessEvent {
                    player: player.clone(),
                    command: command.to_string(),
                    cancelled: false
                };

                'after: {
                    let command = event.command;
                    let dispatcher = server.command_dispatcher.load();
                    dispatcher.handle_command(
                        &player.get_command_source(server),
                        &command,
                    );

                    // No line for password commands (see `is_sensitive_command`).
                    if server.advanced_config.commands.log_console
                        && !crate::net::is_sensitive_command(&command)
                    {
                        info!(
                            "Player ({}): executed command /{}",
                            player.gameprofile.name,
                            command
                        );
                    }
                }
            }}
        });
    }
}
