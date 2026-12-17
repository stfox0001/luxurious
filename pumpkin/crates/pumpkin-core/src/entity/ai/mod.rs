pub mod behavior;
pub mod brain;
pub mod control;
pub mod goal;
pub mod pathfinder;
pub mod random_pos;
pub mod sensing;
pub mod target_match;
pub mod target_predicate;
pub mod util;

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Arc, Weak};

    use arc_swap::ArcSwap;
    use pumpkin_config::{AdvancedConfiguration, BasicConfiguration, world::LevelConfig};
    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::world_seed::Seed;
    use pumpkin_world::{
        level::Level,
        world_info::{
            DimensionSpawn, LevelData, WorldInfoError, WorldInfoWriter, anvil::AnvilLevelInfo,
        },
    };

    use crate::{
        block::registry::default_registry, data::VanillaData, server::Server, world::World,
    };

    /// Writes the `level.dat` of a world whose spawns are set, as in a world that was played
    /// before. A new world searches its spawns (vanilla `setInitialSpawn`), which generates
    /// terrain and animals (of a random seed) where the tests put their blocks and entities.
    pub fn existing_world(folder: &tempfile::TempDir) -> Result<(), WorldInfoError> {
        let mut data = LevelData::default(Seed(0));
        data.spawn_y = 64;
        for dimension in [Dimension::THE_NETHER, Dimension::THE_END] {
            data.dimension_spawns.insert(
                dimension.minecraft_name.to_owned(),
                DimensionSpawn {
                    pos: [0, 64, 0],
                    yaw: 0.0,
                    pitch: 0.0,
                },
            );
        }
        AnvilLevelInfo.write_world_info(&data, folder.path())
    }

    pub async fn server(
        folder: &tempfile::TempDir,
    ) -> Result<Arc<Server>, pumpkin_world::world_info::WorldInfoError> {
        server_with(folder, |_| {}).await
    }

    /// [`server`] with `configure` applied to its basic configuration.
    pub async fn server_with(
        folder: &tempfile::TempDir,
        configure: impl FnOnce(&mut BasicConfiguration),
    ) -> Result<Arc<Server>, pumpkin_world::world_info::WorldInfoError> {
        existing_world(folder)?;
        let mut basic_config = BasicConfiguration {
            default_level_name: folder.path().to_string_lossy().into_owned(),
            allow_nether: false,
            allow_end: false,
            allow_chat_reports: false,
            ..Default::default()
        };
        configure(&mut basic_config);
        let mut advanced_config = AdvancedConfiguration::default();
        // Pinned: this test means the global tick, not the default regions mode.
        advanced_config.world.regions.mode = pumpkin_config::world::RegionMode::Global;
        advanced_config.update_checker.enabled = false;
        advanced_config.networking.java.online_mode = false;
        advanced_config.networking.bedrock.enabled = false;
        advanced_config.networking.bedrock.authentication.enabled = false;
        Server::new(
            basic_config,
            advanced_config,
            VanillaData::default(),
            Vec::new(),
        )
        .await
    }

    pub fn java_sound_recipient(
        server: &Arc<Server>,
        world: &Arc<World>,
        name: &str,
    ) -> Result<
        (Arc<crate::entity::player::Player>, tokio::io::DuplexStream),
        Box<dyn std::error::Error>,
    > {
        use crate::entity::player::Player;
        use crate::net::{
            ClientPlatform, GameProfile, PacketRateLimiter, PlayerConfig,
            java::{JavaClient, pending::PendingConnection},
        };
        use pumpkin_protocol::ConnectionState;
        use pumpkin_util::GameMode;

        let (transport, peer) = tokio::io::duplex(65536);
        let (read, write) = tokio::io::split(transport);
        let pending = PendingConnection::from_transport(
            Box::new(read),
            Box::new(write),
            "127.0.0.1:25565".parse()?,
            0,
            PacketRateLimiter::new(false, 0.0, 0.0),
            Arc::downgrade(server),
        );
        let profile = GameProfile {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            properties: ArcSwap::from_pointee(vec![]),
            profile_actions: None,
        };
        let mut client =
            JavaClient::from_pending(pending, profile.clone(), PlayerConfig::default());
        client.connection_state.store(ConnectionState::Play);
        client.start_outgoing_packet_task();
        let player = Arc::new(Player::new(
            Arc::new(ClientPlatform::Java(client)),
            profile,
            PlayerConfig::default(),
            world,
            GameMode::Survival,
        ));
        player
            .client
            .java()
            .ok_or("Expected Java client")?
            .set_player(&player);
        world.add_player(&player)?;

        Ok((player, peer))
    }

    pub fn world(folder: &tempfile::TempDir) -> Arc<World> {
        world_in_dimension(folder, Dimension::OVERWORLD.clone())
    }

    pub fn world_in_dimension(folder: &tempfile::TempDir, dimension: Dimension) -> Arc<World> {
        Arc::new(World::load(
            Level::from_root_folder(
                &LevelConfig::default(),
                folder.path().to_path_buf(),
                0,
                dimension.clone(),
            ),
            Arc::new(ArcSwap::from_pointee(LevelData::default(Seed(0)))),
            dimension,
            default_registry(),
            Weak::new(),
        ))
    }
}
