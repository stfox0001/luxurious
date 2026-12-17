#[allow(clippy::wildcard_imports)]
use super::*;
use crate::entity::player::ClientMove;
use std::sync::atomic::AtomicBool;

/// Whether this is the second packet of a client tick that moves the player. A packet that only
/// turns the player does not count, before or after the one that moves.
fn is_second_move(moved_this_tick: &AtomicBool, moves: bool) -> bool {
    moves && moved_this_tick.swap(true, Ordering::Relaxed)
}

impl JavaClient {
    /// The start of vanilla `handleMovePlayer` for a packet with a position: invalid values,
    /// then a second position in one client tick, kick with `invalid_player_movement`.
    fn accept_position(
        &self,
        player: &Player,
        position: Vector3<f64>,
        yaw: f32,
        pitch: f32,
    ) -> bool {
        // Vanilla `containsInvalidValues`: NaN coordinates, non-finite angles. Infinite
        // coordinates are clamped later, like vanilla.
        let invalid = position.x.is_nan()
            || position.y.is_nan()
            || position.z.is_nan()
            || !yaw.is_finite()
            || !pitch.is_finite();
        // Before 26.3 the client confirms a teleport and sends its position in a move packet
        // right after it, so vanilla of those versions had no such check.
        // Printer mods turn the player several times a tick with full move packets. One that
        // stays where the player already is cannot cheat, so it is no reason to kick.
        let moves = player.position() != position;
        let tick_end = self.version.load() >= pumpkin_util::version::JavaMinecraftVersion::V_26_3;
        if invalid || (tick_end && is_second_move(&self.received_position_this_tick, moves)) {
            self.try_kick(&TextComponent::translate_cross(
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_PLAYER_MOVEMENT,
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_PLAYER_MOVEMENT,
                [],
            ));
            return false;
        }
        true
    }

    pub fn handle_position(
        &self,
        player: &Arc<Player>,
        server: &Arc<Server>,
        packet: &SPlayerPosition,
    ) {
        if !self.accept_position(player, packet.position, 0.0, 0.0) {
            return;
        }
        if !player.has_client_loaded() {
            return;
        }
        // A movement packet was received this tick — tracked for SClientTickEnd zeroing.
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);
        // Vanilla `handleMovePlayer`: no move of an immobile player (dead or dying, sleeping).
        if player.ignores_move_packets() {
            return;
        }
        player.apply_client_move(
            server,
            ClientMove {
                position: Some(packet.position),
                yaw: None,
                pitch: None,
                head_yaw: None,
                on_ground: packet.collision & FLAG_ON_GROUND != 0,
                horizontal_collision: packet.collision & FLAG_HORIZONTAL_COLLISION != 0,
            },
        );
    }

    pub fn handle_position_rotation(
        &self,
        player: &Arc<Player>,
        server: &Arc<Server>,
        packet: &SPlayerPositionRotation,
    ) {
        if !self.accept_position(player, packet.position, packet.yaw, packet.pitch) {
            return;
        }
        if !player.has_client_loaded() {
            return;
        }
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);
        // Vanilla `handleMovePlayer`: no move of an immobile player (dead or dying, sleeping).
        if player.ignores_move_packets() {
            return;
        }
        player.apply_client_move(
            server,
            ClientMove {
                position: Some(packet.position),
                yaw: Some(packet.yaw),
                pitch: Some(packet.pitch),
                head_yaw: Some(packet.yaw),
                on_ground: packet.collision & FLAG_ON_GROUND != 0,
                horizontal_collision: packet.collision & FLAG_HORIZONTAL_COLLISION != 0,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_do_not_count_as_moves() {
        let moved = AtomicBool::new(false);
        // Turns of a printer before and after the one move of the tick.
        for moves in [false, false, true, false] {
            assert!(!is_second_move(&moved, moves));
        }
        assert!(is_second_move(&moved, true));
    }
}
