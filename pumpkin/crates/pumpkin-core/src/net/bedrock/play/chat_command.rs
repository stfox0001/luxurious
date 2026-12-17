#[allow(clippy::wildcard_imports)]
use super::*;

impl BedrockClient {
    pub fn handle_chat_command(
        &self,
        player: &Arc<Player>,
        server: &Arc<Server>,
        packet: &SCommandRequest<'_>,
    ) {
        player.update_last_action_time();
        if player.check_chat_spam(server, crate::entity::player::SpamType::Command) {
            return;
        }
        let command = packet.command.strip_prefix('/').unwrap_or(&packet.command);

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
