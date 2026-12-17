#[allow(clippy::wildcard_imports)]
use super::*;
use pumpkin_util::version::JavaMinecraftVersion;

impl PendingConnection {
    /// Checks the client's decrypted verify token against the one sent with the request.
    async fn verify_encryption_token(
        &mut self,
        server: &Server,
        token: &[u8],
    ) -> Result<(), EncryptionError> {
        let Some(expected) = self.verify_token.take() else {
            return Err(EncryptionError::NoPendingVerifyToken);
        };

        let decrypted = server.decrypt(token).await?;
        if decrypted.as_slice() == expected.as_slice() {
            Ok(())
        } else {
            Err(EncryptionError::VerifyTokenMismatch)
        }
    }

    /// Decrypts the shared secret, enables encryption and authenticates the client.
    pub async fn handle_encryption_response(
        &mut self,
        server: &Arc<Server>,
        encryption_response: SEncryptionResponse,
    ) -> Option<PacketHandlerResult> {
        debug!("Handling encryption");
        if let Err(error) = self
            .verify_encryption_token(server, &encryption_response.verify_token)
            .await
        {
            debug!(
                "Rejecting encryption response from '{}': {error}",
                self.address
            );
            self.kick(TextComponent::text("Failed to verify encryption token"))
                .await;
            return Some(PacketHandlerResult::Stop);
        }

        let Ok(shared_secret) = server.decrypt(&encryption_response.shared_secret).await else {
            self.kick(TextComponent::text("Failed to decrypt shared secret"))
                .await;
            return Some(PacketHandlerResult::Stop);
        };

        if let Err(error) = self.set_encryption(&shared_secret).await {
            self.kick(TextComponent::text(error.to_string())).await;
            return Some(PacketHandlerResult::Stop);
        }

        let server_id = server.digest_secret(&shared_secret);
        self.authenticate_and_finish(server, &server_id).await
    }

    /// Whether this client has the login of 26.4, see [`super::key_exchange`].
    pub(super) fn has_option_login(&self) -> bool {
        self.wire_translated
            .load(std::sync::atomic::Ordering::Acquire)
            && self.protocol >= key_exchange::FIRST_PROTOCOL
    }

    /// Starts options of the connection for every packet to the client after this one.
    async fn apply_options(&mut self, options: u8) {
        self.unconfirmed_options.push_back(options);
        self.send_login_packet(key_exchange::APPLY_OPTIONS_ID, &[options])
            .await;
    }

    /// The packets of the 26.4 login no plugin gets to see. `None` for every other packet.
    pub async fn handle_option_login(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
    ) -> Option<Option<PacketHandlerResult>> {
        if !matches!(
            self.connection_state.load(),
            ConnectionState::Login | ConnectionState::Transfer
        ) || !self.has_option_login()
        {
            return None;
        }
        let refused = match packet.id {
            key_exchange::OPTIONS_APPLIED_ID => match self.unconfirmed_options.pop_front() {
                Some(key_exchange::OPTION_COMPRESSION) => {
                    let threshold = server
                        .advanced_config
                        .networking
                        .java
                        .compression
                        .info
                        .threshold;
                    self.network_reader.set_compression(threshold as usize);
                    return Some(None);
                }
                Some(key_exchange::OPTION_ENCRYPTION) => {
                    if let Some(stream) = self.key_to_server.take()
                        && self
                            .network_reader
                            .set_encryption_with_iv(&stream.key, &stream.iv)
                            .is_ok()
                    {
                        return Some(None);
                    }
                    "Failed to start the encryption"
                }
                _ => "Unexpected connection options",
            },
            key_exchange::CLIENT_KEY_ID => {
                let name = self
                    .gameprofile
                    .as_ref()
                    .map_or_else(String::new, |profile| profile.name.clone());
                let keys = self
                    .key_exchange
                    .take()
                    .and_then(|exchange| exchange.finish(&packet.payload, &name, self.protocol));
                if let Some(keys) = keys {
                    self.key_to_server = Some(keys.to_server);
                    self.apply_options(key_exchange::OPTION_ENCRYPTION).await;
                    if self
                        .network_writer
                        .set_encryption_with_iv(&keys.to_client.key, &keys.to_client.iv)
                        .is_ok()
                    {
                        return Some(self.authenticate_and_finish(server, &keys.server_id).await);
                    }
                }
                "Failed to verify the key exchange"
            }
            _ => return None,
        };
        self.kick(TextComponent::text(refused)).await;
        Some(Some(PacketHandlerResult::Stop))
    }

    /// Asks Mojang about the player in online mode, then lets the login go on.
    async fn authenticate_and_finish(
        &mut self,
        server: &Arc<Server>,
        server_id: &str,
    ) -> Option<PacketHandlerResult> {
        let profile_name = {
            let Some(profile) = self.gameprofile.as_ref() else {
                self.kick(TextComponent::text("No `GameProfile`")).await;
                return Some(PacketHandlerResult::Stop);
            };
            profile.name.clone()
        };

        if server.advanced_config.networking.java.online_mode {
            match self.authenticate(server, server_id, &profile_name).await {
                Ok(new_profile) => self.gameprofile = Some(new_profile),
                Err(error) => {
                    self.kick(match error {
                        AuthError::FailedResponse => TextComponent::translate_cross(
                            translation::java::MULTIPLAYER_DISCONNECT_AUTHSERVERS_DOWN,
                            translation::bedrock::DISCONNECT_LOGINFAILEDINFO_SERVERSUNAVAILABLE,
                            [],
                        ),
                        AuthError::UnverifiedUsername => TextComponent::translate_cross(
                            translation::java::MULTIPLAYER_DISCONNECT_UNVERIFIED_USERNAME,
                            translation::bedrock::DISCONNECT_LOGINFAILEDINFO_INVALIDSESSION,
                            [],
                        ),
                        e => TextComponent::text(e.to_string()),
                    })
                    .await;
                    return Some(PacketHandlerResult::Stop);
                }
            }
        }

        let Some(profile) = self.gameprofile.clone() else {
            return Some(PacketHandlerResult::Stop);
        };

        if let Some(online_player) = &server.get_player_by_uuid(profile.id) {
            debug!(
                "Player (IP '{}', username '{}') tried to log in with the same UUID ('{}') as an online player (username '{}')",
                &self.address, &profile.name, &profile.id, &online_player.gameprofile.name
            );
            self.kick(TextComponent::translate_cross(
                translation::java::MULTIPLAYER_DISCONNECT_DUPLICATE_LOGIN,
                translation::bedrock::DISCONNECTIONSCREEN_LOGGEDINOTHERLOCATION,
                [],
            ))
            .await;
            return Some(PacketHandlerResult::Stop);
        }

        if let Some(online_player) = &server.get_player_by_name(&profile.name) {
            debug!(
                "A player (IP '{}', attempted username '{}') tried to log in with the same username as an online player (UUID '{}', username '{}')",
                &self.address, &profile.name, &profile.id, &online_player.gameprofile.name
            );
            self.kick(TextComponent::translate_cross(
                translation::java::MULTIPLAYER_DISCONNECT_DUPLICATE_LOGIN,
                translation::bedrock::DISCONNECTIONSCREEN_LOGGEDINOTHERLOCATION,
                [],
            ))
            .await;
            return Some(PacketHandlerResult::Stop);
        }

        self.finish_login(server, &profile, false).await
    }

    /// Tells the client to enable compression and applies it to the connection.
    pub(super) async fn enable_compression(&mut self, server: &Server) {
        if self.encoding_version() < JavaMinecraftVersion::V_1_8 {
            return;
        }
        let compression = server
            .advanced_config
            .networking
            .java
            .compression
            .info
            .clone();
        if self.has_option_login() {
            let mut body = Vec::new();
            // Writing to a `Vec` cannot fail.
            let _ = body.write_var_int(&VarInt(compression.threshold as i32));
            self.send_login_packet(key_exchange::SETUP_COMPRESSION_ID, &body)
                .await;
            self.apply_options(key_exchange::OPTION_COMPRESSION).await;
            self.network_writer
                .set_compression((compression.threshold as usize, compression.level));
            return;
        }
        self.send_packet_now(&CSetCompression::new(
            pumpkin_protocol::codec::var_int::VarInt(compression.threshold as i32),
        ))
        .await;
        self.set_compression(&compression);
    }

    /// Fires the pre login event and sends the login success packet.
    /// `evict`: a session of the same UUID still online is kicked and waited for (offline
    /// without encryption, `BungeeCord`, Velocity, Vine), as vanilla does on a duplicate login;
    /// only after the plugins' pre-login check and the ban, whitelist and IP checks
    /// ([`crate::net::can_not_join`]), as in vanilla's `verifyLoginAndFinishConnectionSetup`,
    /// so a login that is refused never disconnects the player who is online (s12t fix).
    pub(super) async fn finish_login(
        &mut self,
        server: &Arc<Server>,
        profile: &GameProfile,
        evict: bool,
    ) -> Option<PacketHandlerResult> {
        let mut pre_login_event =
            crate::plugin::api::events::player::async_player_pre_login::AsyncPlayerPreLoginEvent {
                player_name: profile.name.clone(),
                player_uuid: profile.id,
                ip_address: self.address,
                kick_message: TextComponent::text("Disconnected"),
                cancelled: false,
            };
        pre_login_event = server.plugin_manager.fire(server, pre_login_event).await;
        if pre_login_event.cancelled {
            self.kick(pre_login_event.kick_message).await;
            return Some(PacketHandlerResult::Stop);
        }
        if evict {
            if let Some(reason) = crate::net::can_not_join(profile, &self.address, server).await {
                self.kick(reason).await;
                return Some(PacketHandlerResult::Stop);
            }
            if !Self::evict_previous_session(server, profile).await {
                self.kick(TextComponent::text(
                    "Your previous session is still closing, please try again",
                ))
                .await;
                return Some(PacketHandlerResult::Stop);
            }
        }

        let props = profile.properties.load();
        let packet = CLoginSuccess::new(
            &profile.id,
            &profile.name,
            &props,
            false,
            uuid::Uuid::new_v4(),
        );
        self.send_packet_now(&packet).await;
        self.login_success_sent = true;
        // Clients before 1.20.2 have no configuration state and enter play right away.
        if self.encoding_version() < JavaMinecraftVersion::V_1_20_2 {
            self.connection_state.store(ConnectionState::Play);
            if let Some(reason) = crate::net::can_not_join(profile, &self.address, server).await {
                self.kick(reason).await;
                return Some(PacketHandlerResult::Stop);
            }
            return Some(PacketHandlerResult::ReadyToPlay(
                profile.clone(),
                self.config.clone().unwrap_or_default(),
            ));
        }
        None
    }

    /// Verifies the client with the session server and validates its profile.
    async fn authenticate(
        &self,
        server: &Server,
        server_id: &str,
        username: &str,
    ) -> Result<GameProfile, AuthError> {
        let ip = self.address.ip();
        let mut profile = authentication::authenticate(
            username,
            server_id,
            &ip,
            &server.advanced_config.networking.java.authentication,
        )
        .await?;

        if let Some(actions) = &profile.profile_actions {
            if server
                .advanced_config
                .networking
                .java
                .authentication
                .player_profile
                .allow_banned_players
            {
                for allowed in &server
                    .advanced_config
                    .networking
                    .java
                    .authentication
                    .player_profile
                    .allowed_actions
                {
                    if !actions.contains(allowed) {
                        return Err(AuthError::DisallowedAction);
                    }
                }
                if !actions.is_empty() {
                    return Err(AuthError::Banned);
                }
            } else if !actions.is_empty() {
                return Err(AuthError::Banned);
            }
        }
        authentication::retain_valid_textures(
            &mut profile,
            &server
                .advanced_config
                .networking
                .java
                .authentication
                .textures,
        );
        Ok(profile)
    }
}
