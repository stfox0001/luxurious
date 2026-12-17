#[allow(clippy::wildcard_imports)]
use super::*;
use crate::plugin::api::events::player::player_teleport::TeleportCause;

impl JavaClient {
    pub fn handle_teleport_to_entity(
        &self,
        player: &Arc<Player>,
        packet: &STeleportToEntity,
        server: &Server,
    ) {
        if !player.has_client_loaded() {
            return;
        }
        player.update_last_action_time();

        if player.gamemode.load() != GameMode::Spectator {
            return;
        }

        if let Some(target_player) = server.get_player_by_uuid(packet.target) {
            let target = &target_player.living_entity.entity;
            if player.camera_target_id.load().is_some() {
                player.reset_camera();
            }
            player.teleport_with_cause(
                target.pos.load(),
                Some(target.yaw.load()),
                Some(target.pitch.load()),
                target_player.world(),
                TeleportCause::Spectate,
            );
        }
    }
}
