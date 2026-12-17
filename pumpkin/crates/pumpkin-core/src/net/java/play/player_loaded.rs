#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_player_loaded(player: &Player) {
        player.announce_client_loaded(false);
        player.set_client_loaded(true);
    }
}
