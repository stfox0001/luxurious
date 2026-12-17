use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::world::World;

use super::PlayerEvent;

/// What made a player teleport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeleportCause {
    EnderPearl,
    Command,
    Plugin,
    NetherPortal,
    EndPortal,
    Spectate,
    EndGateway,
    ConsumableEffect,
    Dismount,
    Unknown,
}

/// An event that occurs when a player teleports.
///
/// If the event is cancelled, the teleportation will not happen.
///
/// This event contains information about the player, the position from which the player teleported, and the position to which the player teleported.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerTeleportEvent {
    /// The player who teleported.
    pub player: Arc<Player>,

    /// The position from which the player teleported.
    pub from: Vector3<f64>,

    /// The position to which the player teleported.
    pub to: Vector3<f64>,

    /// The world to which the player teleported.
    pub to_world: Arc<World>,

    /// The yaw of the player after the teleport.
    pub yaw: f32,

    /// The pitch of the player after the teleport.
    pub pitch: f32,

    /// What made the player teleport.
    pub cause: TeleportCause,

    /// The end gateway the player travels through, in its world: Paper then fires
    /// `PlayerTeleportEndGatewayEvent` (ServerPlayer.java:1552-1557), whatever the cause.
    pub end_gateway: Option<BlockPos>,
}

impl PlayerTeleportEvent {
    /// Creates a new instance of `PlayerTeleportEvent`.
    ///
    /// # Arguments
    /// - `player`: A reference to the player who teleported.
    /// - `from`: The position from which the player teleported.
    /// - `to`: The position to which the player teleported.
    /// - `to_world`: The world to which the player teleported.
    /// - `yaw`: The yaw of the player after the teleport.
    /// - `pitch`: The pitch of the player after the teleport.
    /// - `cause`: What made the player teleport.
    ///
    /// # Returns
    /// A new instance of `PlayerTeleportEvent`.
    pub const fn new(
        player: Arc<Player>,
        from: Vector3<f64>,
        to: Vector3<f64>,
        to_world: Arc<World>,
        yaw: f32,
        pitch: f32,
        cause: TeleportCause,
    ) -> Self {
        Self {
            player,
            from,
            to,
            to_world,
            yaw,
            pitch,
            cause,
            end_gateway: None,
            cancelled: false,
        }
    }
}

impl PlayerEvent for PlayerTeleportEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
