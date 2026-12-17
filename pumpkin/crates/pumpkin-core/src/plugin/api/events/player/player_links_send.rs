use pumpkin_macros::Event;
use pumpkin_protocol::Label;
use std::net::SocketAddr;
use uuid::Uuid;

/// One server link, vanilla `ServerLinks.Entry`: a known type or a custom name, and its url.
#[derive(Clone, Debug)]
pub struct ServerLink {
    pub label: Label,
    pub url: String,
}

/// Paper `PlayerLinksSendEvent`: the server links are about to be sent to a joining player.
///
/// Fired once per join while the player is configured
/// (`ServerConfigurationPacketListenerImpl.startConfiguration`), before the server links packet.
/// There is no `Player` yet, only the connection. `links` is what is sent; nothing is sent when
/// it is empty. Not cancellable.
#[derive(Event, Clone)]
pub struct PlayerLinksSendEvent {
    /// The profile name of the connection.
    pub player_name: String,
    /// The profile id of the connection.
    pub player_uuid: Uuid,
    /// The remote address of the connection.
    pub ip_address: SocketAddr,
    /// The links to send, initially the server's links.
    pub links: Vec<ServerLink>,
}

impl PlayerLinksSendEvent {
    #[must_use]
    pub const fn new(
        player_name: String,
        player_uuid: Uuid,
        ip_address: SocketAddr,
        links: Vec<ServerLink>,
    ) -> Self {
        Self {
            player_name,
            player_uuid,
            ip_address,
            links,
        }
    }
}
