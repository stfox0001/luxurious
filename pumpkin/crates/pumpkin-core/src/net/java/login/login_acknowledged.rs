#[allow(clippy::wildcard_imports)]
use super::*;
use crate::plugin::api::events::player::player_links_send::{PlayerLinksSendEvent, ServerLink};
use pumpkin_util::version::JavaMinecraftVersion;

impl PendingConnection {
    pub async fn handle_login_acknowledged(
        &mut self,
        server: &Arc<Server>,
    ) -> Option<PacketHandlerResult> {
        debug!("Handling login acknowledgement");
        // Only valid once `CLoginSuccess` went out. Without this the claimed
        // profile from `SLoginStart` reaches the config phase, and from there the
        // play phase, without ever being authenticated.
        if !self.login_success_sent {
            self.kick(TextComponent::text("Unexpected login acknowledgement"))
                .await;
            return Some(PacketHandlerResult::Stop);
        }
        self.connection_state.store(ConnectionState::Config);
        self.send_packet_now(&server.get_branding()).await;

        self.send_server_links(server).await;

        let resource_config = &server.advanced_config.resource_pack.java;
        if resource_config.enabled {
            let uuid = Uuid::new_v3(&uuid::Uuid::NAMESPACE_DNS, resource_config.url.as_bytes());
            let resource_pack = CConfigAddResourcePack::new(
                &uuid,
                &resource_config.url,
                &resource_config.sha1,
                resource_config.force,
                if resource_config.prompt_message.is_empty() {
                    None
                } else {
                    Some(TextComponent::text(resource_config.prompt_message.clone()))
                },
            );

            self.send_packet_now(&resource_pack).await;
        } else {
            self.start_known_packs(server).await;
        }
        debug!("login acknowledged");
        None
    }

    /// Paper `ServerConfigurationPacketListenerImpl.startConfiguration`: after the brand,
    /// `PlayerLinksSendEvent(connection, server links)`, then the links packet when the links the
    /// plugins left are not empty.
    async fn send_server_links(&mut self, server: &Arc<Server>) {
        let mut links = configured_server_links(&server.advanced_config.server_links);
        if let Some(profile) = &self.gameprofile {
            let event =
                PlayerLinksSendEvent::new(profile.name.clone(), profile.id, self.address, links);
            links = server.plugin_manager.fire(server, event).await.links;
        }
        if links.is_empty() {
            return;
        }
        let packet_links: Vec<Link> = links
            .iter()
            .map(|link| Link::new(link.label.clone(), &link.url))
            .collect();
        self.send_packet_now(&CConfigServerLinks::new(&packet_links))
            .await;
    }

    /// Starts the known packs exchange. Clients before 1.20.5 have no known packs, so
    /// the registries follow right away.
    pub async fn start_known_packs(&mut self, server: &Server) {
        if self.encoding_version() >= JavaMinecraftVersion::V_1_20_5 {
            self.send_known_packs(server).await;
        } else {
            let features = server.get_enabled_features();
            self.send_packet_now(&CFeatureFlags::new(&features)).await;
            self.handle_known_packs(server).await;
        }
    }

    pub async fn send_known_packs(&mut self, server: &Server) {
        let features = server.get_enabled_features();
        self.send_packet_now(&CFeatureFlags::new(&features)).await;
        let version_str = CURRENT_MC_VERSION.to_string();
        let loaded_packs = server.datapack_manager.get_loaded_packs();
        let known_packs = server.get_known_packs(&version_str, &loaded_packs);
        self.send_packet_now(&CKnownPacks::new(&known_packs)).await;
    }
}

/// The server's links, from the `server_links` config (vanilla `MinecraftServer.serverLinks`),
/// in the order the config lists them.
fn configured_server_links(config: &pumpkin_config::ServerLinksConfig) -> Vec<ServerLink> {
    if !config.enabled {
        return Vec::new();
    }
    let mut links = Vec::new();
    for (link_type, url) in [
        (LinkType::BugReport, &config.bug_report),
        (LinkType::Support, &config.support),
        (LinkType::Status, &config.status),
        (LinkType::Feedback, &config.feedback),
        (LinkType::Community, &config.community),
        (LinkType::Website, &config.website),
        (LinkType::Forums, &config.forums),
        (LinkType::News, &config.news),
        (LinkType::Announcements, &config.announcements),
    ] {
        if !url.is_empty() {
            links.push(ServerLink {
                label: Label::BuiltIn(link_type),
                url: url.clone(),
            });
        }
    }
    for (key, value) in &config.custom {
        links.push(ServerLink {
            label: Label::TextComponent(TextComponent::text(key.clone()).into()),
            url: value.clone(),
        });
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(links: &[ServerLink]) -> Vec<(Option<i32>, String)> {
        links
            .iter()
            .map(|link| match &link.label {
                Label::BuiltIn(kind) => (Some(*kind as i32), link.url.clone()),
                Label::TextComponent(_) => (None, link.url.clone()),
            })
            .collect()
    }

    #[test]
    fn the_links_of_the_event_are_the_configured_ones() {
        let mut config = pumpkin_config::ServerLinksConfig {
            bug_report: "https://bugs.test".to_string(),
            support: "https://support.test".to_string(),
            news: "https://news.test".to_string(),
            ..Default::default()
        };
        config
            .custom
            .insert("Wiki".to_string(), "https://wiki.test".to_string());
        assert_eq!(
            kinds(&configured_server_links(&config)),
            vec![
                // vanilla KnownLinkType ids: BUG_REPORT 0, SUPPORT 2, NEWS 8
                (Some(0), "https://bugs.test".to_string()),
                (Some(2), "https://support.test".to_string()),
                (Some(8), "https://news.test".to_string()),
                (None, "https://wiki.test".to_string()),
            ]
        );
        // Disabled links: the event still fires, with no links (Paper: ServerLinks.EMPTY).
        config.enabled = false;
        assert!(configured_server_links(&config).is_empty());
    }
}
