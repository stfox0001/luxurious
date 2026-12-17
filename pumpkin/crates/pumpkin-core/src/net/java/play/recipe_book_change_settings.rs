#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_recipe_book_change_settings(
        &self,
        server: &Arc<Server>,
        player: &Arc<Player>,
        packet: &SRecipeBookChangeSettings,
    ) {
        // Vanilla `RecipeBookType` names, in protocol order.
        let book_type = match packet.book_type.0 {
            0 => "CRAFTING".to_string(),
            1 => "FURNACE".to_string(),
            2 => "BLAST_FURNACE".to_string(),
            3 => "SMOKER".to_string(),
            other => other.to_string(),
        };
        let event = crate::plugin::api::events::player::player_recipe_book_settings_change::PlayerRecipeBookSettingsChangeEvent::new(
            player.clone(),
            book_type,
            packet.is_open,
            packet.is_filtering,
        );
        server.plugin_manager.fire_blocking(server, event);
        if let Ok(book) = usize::try_from(packet.book_type.0) {
            player
                .recipe_book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_settings(book, packet.is_open, packet.is_filtering);
        }
    }
}
