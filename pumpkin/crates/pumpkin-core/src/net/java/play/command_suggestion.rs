#[allow(clippy::wildcard_imports)]
use super::*;
use crate::plugin::api::events::player::async_tab_complete::AsyncTabCompleteEvent;
use pumpkin_protocol::java::client::play::CommandSuggestion;

impl JavaClient {
    pub fn handle_command_suggestion(
        &self,
        player: &Arc<Player>,
        packet: &SCommandSuggestion<'_>,
        server: &Arc<Server>,
    ) {
        if !server
            .plugin_manager
            .has_handlers::<AsyncTabCompleteEvent>()
        {
            if let Some(answer) = server_suggestions(player, server, packet.id, packet.command) {
                player.try_send_client_packet(&answer);
            }
            return;
        }
        let event = AsyncTabCompleteEvent {
            player: player.clone(),
            buffer: packet.command.to_string(),
            completions: Vec::new(),
            tooltips: Vec::new(),
            handled: false,
            cancelled: false,
        };
        let (id, server) = (packet.id, server.clone());
        self.spawn_task(async move {
            let event = server.plugin_manager.fire(&server, event).await;
            if event.cancelled {
                return;
            }
            if event.handled {
                send_suggestions_of_plugin(&event, id);
            } else if let Some(answer) =
                server_suggestions(&event.player, &server, id, &event.buffer)
            {
                event.player.try_send_client_packet(&answer);
            }
        });
    }
}

fn server_suggestions(
    player: &Arc<Player>,
    server: &Arc<Server>,
    id: VarInt,
    command: &str,
) -> Option<CCommandSuggestions> {
    let cmd = command.get(1..)?;
    let (last_word_start, _) = cmd.char_indices().rfind(|(_, c)| c.is_whitespace())?;

    let suggestions = server
        .command_dispatcher
        .load()
        .suggest(cmd, &player.get_command_source(server));

    Some(CCommandSuggestions::new(
        id,
        ((last_word_start + 2) as i32).into(),
        ((cmd.len() - last_word_start - 1) as i32).into(),
        suggestions.into(),
    ))
}

fn send_suggestions_of_plugin(event: &AsyncTabCompleteEvent, id: VarInt) {
    let start = event.buffer.rfind(' ').map_or(0, |space| space + 1);
    let word = &event.buffer[start..];
    let suggestions = order_suggestions(&event.completions, &event.tooltips, word);
    if suggestions.is_empty() {
        return;
    }
    event
        .player
        .try_send_client_packet(&CCommandSuggestions::new(
            id,
            (event.buffer[..start].encode_utf16().count() as i32).into(),
            (word.encode_utf16().count() as i32).into(),
            suggestions.into(),
        ));
}

/// Brigadier's `SuggestionsBuilder`: each text once, without what is already there, sorted.
fn order_suggestions(texts: &[String], tooltips: &[String], word: &str) -> Vec<CommandSuggestion> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut result: Vec<_> = texts
        .iter()
        .enumerate()
        .filter(|(_, text)| *text != word && seen.insert(text.as_str()))
        .map(|(index, text)| {
            let tooltip = tooltips
                .get(index)
                .and_then(|tooltip| serde_json::from_str(tooltip).ok());
            CommandSuggestion::new(text.clone(), tooltip)
        })
        .collect();
    result.sort_by(
        |a, b| match (a.suggestion.parse::<i32>(), b.suggestion.parse::<i32>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            _ => a
                .suggestion
                .to_lowercase()
                .cmp(&b.suggestion.to_lowercase()),
        },
    );
    result
}

#[cfg(test)]
mod tests {
    use super::order_suggestions;

    #[test]
    fn suggestions_of_plugins_are_ordered_like_brigadier_does() {
        let texts = ["b", "A", "10", "9", "b", "word"].map(String::from);
        let ordered: Vec<_> = order_suggestions(&texts, &[], "word")
            .into_iter()
            .map(|suggestion| suggestion.suggestion)
            .collect();
        assert_eq!(ordered, ["9", "10", "A", "b"]);
    }
}
