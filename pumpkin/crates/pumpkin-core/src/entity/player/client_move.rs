use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_data::translation;
use pumpkin_protocol::bedrock::client::CMovePlayer;
use pumpkin_protocol::java::client::play::{
    CEntityPositionSync, CHeadRot, CPlayerPosition, CUpdateEntityPos, CUpdateEntityPosRot,
    CUpdateEntityRot,
};
use pumpkin_protocol::java::server::play::SPlayerInput;
use pumpkin_util::GameMode;
use pumpkin_util::math::{vector3::Vector3, wrap_degrees};
use pumpkin_util::text::TextComponent;

use crate::entity::EntityBase;
use crate::net::{ClientPlatform, DisconnectReason};
use crate::plugin::player::player_input::PlayerInputEvent;
use crate::plugin::player::player_jump::PlayerJumpEvent;
use crate::plugin::player::player_move::PlayerMoveEvent;
use crate::plugin::player::player_toggle_flight_event::PlayerToggleFlightEvent;
use crate::plugin::player::player_toggle_sneak_event::PlayerToggleSneakEvent;
use crate::plugin::player::player_toggle_sprint_event::PlayerToggleSprintEvent;
use crate::server::Server;
use crate::world::chunker;

use super::Player;
use super::move_check::{self, MoveCheck};
use super::statistics::StatisticCategory;

/// One client move this tick, from Java `ServerboundMovePlayerPacket` or Bedrock `PlayerAuthInput`.
#[derive(Clone, Copy)]
pub struct ClientMove {
    pub position: Option<Vector3<f64>>,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    pub head_yaw: Option<f32>,
    pub on_ground: bool,
    pub horizontal_collision: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientMoveOutcome {
    Applied,
    Rejected,
    Ignored,
}

impl Player {
    const fn clamp_horizontal(pos: f64) -> f64 {
        pos.clamp(-3.0E7, 3.0E7)
    }

    const fn clamp_vertical(pos: f64) -> f64 {
        pos.clamp(-2.0E7, 2.0E7)
    }

    fn packed_rot(degrees: f32) -> u8 {
        (degrees * 256.0 / 360.0).rem_euclid(256.0) as u8
    }

    /// Vanilla `ServerGamePacketListenerImpl.handlePlayerInput`
    pub fn apply_client_input(&self, server: &Arc<Server>, input: i8) {
        let Some(player) = self.world().get_player_by_uuid(self.gameprofile.id) else {
            return;
        };
        if self.last_input.load(Ordering::Relaxed) != input {
            self.world().plugin_event(|| PlayerInputEvent {
                player: player.clone(),
                input: u32::from(input as u8),
            });
        }

        self.last_input.store(input, Ordering::Relaxed);

        let sneak = input & SPlayerInput::SNEAK != 0;
        if sneak
            && self.gamemode.load() == GameMode::Spectator
            && self.camera_target_id.load().is_some()
        {
            self.reset_camera();
        }

        let entity = self.get_entity();
        if entity.is_sneaking() != sneak {
            send_cancellable_blocking! {{
                server;
                PlayerToggleSneakEvent::new(player, sneak);
                'after: {
                    entity.set_sneaking(event.is_sneaking);
                    if event.is_sneaking {
                        dismount_if_riding(entity);
                    }
                }
            }}
        } else if sneak {
            dismount_if_riding(entity);
        }
    }

    /// Vanilla `ServerboundPlayerCommandPacket` start/stop sprinting
    pub fn apply_sprint_input(&self, server: &Arc<Server>, sprinting: bool) {
        if self.get_entity().is_sprinting() == sprinting {
            return;
        }
        let Some(player) = self.world().get_player_by_uuid(self.gameprofile.id) else {
            return;
        };
        send_cancellable_blocking! {{
            server;
            PlayerToggleSprintEvent::new(player, sprinting);
            'after: {
                self.set_sprinting(event.is_sprinting);
                self.update_player_pose();
            }
        }}
    }

    /// Vanilla `ServerboundPlayerAbilitiesPacket` flying bit
    pub fn apply_flight_input(&self, server: &Arc<Server>, flying: bool) {
        let (is_flying, allow_flying) = {
            let abilities = self
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (abilities.flying, abilities.allow_flying)
        };
        let new_flying = flying && allow_flying;
        if is_flying == new_flying {
            return;
        }
        let Some(player) = self.world().get_player_by_uuid(self.gameprofile.id) else {
            return;
        };
        send_cancellable_blocking! {{
            server;
            PlayerToggleFlightEvent::new(player, new_flying);
            'after: {
                if event.is_flying {
                    self.living_entity.entity.fall_distance.store(0.0);
                }
                self.abilities.lock().unwrap_or_else(std::sync::PoisonError::into_inner).flying = event.is_flying;
                self.send_abilities_update();
            }
            'cancelled: {
                self.send_abilities_update();
            }
        }}
    }

    /// Snap the client back. Vanilla `ServerGamePacketListenerImpl.teleport` used when a move is refused.
    pub fn reject_client_move(&self) {
        let entity = self.get_entity();
        let position = entity.pos.load();
        let teleport_id = self.teleport_id_count.fetch_add(1, Ordering::Relaxed) + 1;
        if !matches!(
            self.client.as_ref(),
            ClientPlatform::Java(c)
                if c.encoding_version() < pumpkin_util::version::JavaMinecraftVersion::V_1_9
        ) {
            *self
                .awaiting_teleport
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((teleport_id.into(), position));
        }
        self.lock_move_check()
            .teleported(position, entity.yaw.load(), entity.pitch.load());
        match self.client.as_ref() {
            ClientPlatform::Java(_) => {
                self.try_send_client_packet(&CPlayerPosition::new(
                    teleport_id.into(),
                    position,
                    Vector3::new(0.0, 0.0, 0.0),
                    entity.yaw.load(),
                    entity.pitch.load(),
                    Vec::new(),
                ));
            }
            ClientPlatform::Bedrock(client) => {
                self.send_bedrock_teleport(client);
            }
            ClientPlatform::SimulatedPlayer(_) => {
                *self
                    .awaiting_teleport
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }
        }
    }

    /// Vanilla `handlePlayerPositionChange`. Does not write `Entity.velocity`; that stays server
    /// owned (`deltaMovement`). Client motion this tick is `Entity.movement`.
    pub fn apply_client_move(
        &self,
        server: &Arc<Server>,
        requested: ClientMove,
    ) -> ClientMoveOutcome {
        if !self.has_client_loaded() {
            return ClientMoveOutcome::Ignored;
        }
        self.apply_loaded_client_move(server, requested)
    }

    /// The position a 26.3 client sends with its teleport confirm: vanilla
    /// `handleAcceptTeleportPacket` -> `handlePlayerPositionChange`, which does not wait for the
    /// client to have loaded.
    pub(crate) fn apply_accepted_teleport_move(
        &self,
        server: &Arc<Server>,
        requested: ClientMove,
    ) -> ClientMoveOutcome {
        self.apply_loaded_client_move(server, requested)
    }

    #[allow(clippy::too_many_lines)]
    fn apply_loaded_client_move(
        &self,
        server: &Arc<Server>,
        requested: ClientMove,
    ) -> ClientMoveOutcome {
        if requested
            .position
            .is_some_and(|p| p.x.is_nan() || p.y.is_nan() || p.z.is_nan())
            || requested.yaw.is_some_and(|yaw| !yaw.is_finite())
            || requested.pitch.is_some_and(|pitch| !pitch.is_finite())
            || requested.head_yaw.is_some_and(|yaw| !yaw.is_finite())
        {
            self.kick_invalid_movement();
            return ClientMoveOutcome::Rejected;
        }

        // Vanilla `absSnapRotationTo` while awaiting a teleport: look only.
        if self
            .awaiting_teleport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            self.lock_move_check().awaiting_teleport();
            self.apply_and_broadcast_look(requested);
            return ClientMoveOutcome::Ignored;
        }

        let entity = self.get_entity();
        let last_pos = entity.pos.load();
        let mut target = requested.position.map(|pos| {
            Vector3::new(
                Self::clamp_horizontal(pos.x),
                Self::clamp_vertical(pos.y),
                Self::clamp_horizontal(pos.z),
            )
        });

        if self.is_movement_locked.load(Ordering::Relaxed) {
            self.apply_and_broadcast_look(requested);
            self.reject_client_move();
            return ClientMoveOutcome::Rejected;
        }

        let java = matches!(self.client.as_ref(), ClientPlatform::Java(_));
        if entity.has_vehicle() {
            // Vanilla passenger: rotation only, keep the vehicle's position.
            if java {
                self.lock_move_check().awaiting_teleport();
            }
            entity.on_ground.store(false, Ordering::Relaxed);
            entity.horizontal_collision.store(false, Ordering::Relaxed);
            self.apply_and_broadcast_look(requested);
            entity.movement.store(Vector3::default());
            return ClientMoveOutcome::Applied;
        }

        if java {
            // Vanilla runs this for every move packet, a look-only one targets where it is.
            let pos = target.unwrap_or(last_pos);
            if self.sleeping_since.load().is_some() {
                // Vanilla: a sleeping player does not move; more than a block snaps it back.
                let check = self.lock_move_check();
                let moved =
                    MoveCheck::moved_distance_sq(pos, check.first_good, last_pos, check.last_good);
                drop(check);
                if moved > 1.0 {
                    self.apply_look(requested);
                    self.reject_client_move();
                    return ClientMoveOutcome::Rejected;
                }
                return ClientMoveOutcome::Ignored;
            }
            if !self.check_java_move(server, requested, pos) {
                return ClientMoveOutcome::Rejected;
            }
            // Paper, before `PlayerMoveEvent`: where plugins see the player from now on.
            let (yaw, pitch) = (entity.yaw.load(), entity.pitch.load());
            self.lock_move_check().accepted_move(
                (last_pos, yaw, pitch),
                (
                    pos,
                    wrap_degrees(requested.yaw.unwrap_or(yaw)),
                    wrap_degrees(requested.pitch.unwrap_or(pitch)),
                ),
                self.ignores_move_packets(),
            );
        } else if self.sleeping_since.load().is_some()
            && let Some(pos) = target
            && (pos - last_pos).length_squared() > 1.0
        {
            self.reject_client_move();
            return ClientMoveOutcome::Rejected;
        }

        if let Some(pos) = target
            && pos != last_pos
            && server.plugin_manager.has_handlers::<PlayerMoveEvent>()
        {
            let Some(player) = self.world().get_player_by_uuid(self.gameprofile.id) else {
                return ClientMoveOutcome::Ignored;
            };
            let mut cancelled = false;
            send_cancellable_blocking! {{
                server;
                PlayerMoveEvent::new(player, last_pos, pos);
                'after: {
                    target = Some(event.to);
                }
                'cancelled: {
                    cancelled = true;
                }
            }}
            if cancelled {
                self.reject_client_move();
                return ClientMoveOutcome::Rejected;
            }
        }

        let pos = target.unwrap_or(last_pos);
        let was_on_ground = entity.on_ground.load(Ordering::Relaxed);
        entity.set_pos(pos);
        if java {
            // Vanilla: the accepted position is the last good one.
            self.lock_move_check().last_good = pos;
        }

        let delta = Vector3::new(pos.x - last_pos.x, pos.y - last_pos.y, pos.z - last_pos.z);
        let distance = last_pos.squared_distance_to_vec(&pos).sqrt();
        let cm = (distance * 100.0) as i32;
        if cm > 0 {
            let stat = self.get_movement_statistic();
            self.increment_stat(StatisticCategory::Custom, stat as i32, cm);
        }

        // Vanilla `onGround && !isOnGround && movedUpwards` -> `jumpFromGround` (Java: in
        // `check_java_move`, before the server repeats the move).
        if !java && was_on_ground && !requested.on_ground && delta.y > 0.0 {
            self.jump();
        }

        entity
            .on_ground
            .store(requested.on_ground, Ordering::Relaxed);
        entity
            .horizontal_collision
            .store(requested.horizontal_collision, Ordering::Relaxed);
        if requested.on_ground && entity.is_fall_flying() && self.glide_stop_allowed() {
            entity.set_fall_flying(false);
        }

        if let ClientPlatform::Java(client) = self.client.as_ref() {
            let allow_flight = server
                .management_hub
                .settings
                .allow_flight
                .load(Ordering::Relaxed);
            let may_fly = self
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .allow_flying;
            let floating = !self.is_spectator()
                && !allow_flight
                && !may_fly
                && !self
                    .living_entity
                    .has_effect(&pumpkin_data::effect::StatusEffect::LEVITATION)
                && !entity.is_fall_flying()
                && !self.living_entity.is_auto_spin_attack()
                && self
                    .world()
                    .no_blocks_around(self, entity.bounding_box.load());
            client.client_is_floating.store(floating, Ordering::Relaxed);
        }

        let pos_changed = delta.length_squared() > 0.0;
        let rot_changed = self.look_changed(requested);
        self.apply_look(requested);

        if pos_changed || rot_changed {
            self.broadcast_client_move(
                last_pos,
                pos,
                requested.on_ground,
                pos_changed,
                rot_changed,
            );
        }

        self.do_check_fall_damage(delta, requested.on_ground, requested.horizontal_collision);
        if delta.y > 0.0 {
            self.living_entity.entity.fall_distance.store(0.0);
        }
        if requested.on_ground
            || self.living_entity.has_landed_in_liquid()
            || self.on_climbable()
            || self.is_spectator()
            || entity.is_fall_flying()
            || self.living_entity.is_auto_spin_attack()
        {
            self.living_entity.try_reset_current_impulse_context();
        }

        if pos_changed && let Some(player) = self.world().get_player_by_uuid(self.gameprofile.id) {
            chunker::update_position(&player);
        }
        if delta.length_squared() > 1.0E-5 {
            self.update_last_action_time();
        }
        entity.emit_client_movement(self, delta);
        self.progress_motion(delta);

        ClientMoveOutcome::Applied
    }

    /// Vanilla `wonGame || isImmobile()` (dead or dying, sleeping): move packets are dropped.
    /// A teleport confirm still goes through `apply_client_move`.
    pub(crate) fn ignores_move_packets(&self) -> bool {
        self.living_entity.is_dead_or_dying() || self.sleeping_since.load().is_some()
    }

    /// The speed of the movement checks: flying speed * 20, else walking speed * 10.
    pub(crate) fn move_check_speed(&self) -> f64 {
        let abilities = self
            .abilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f64::from(if abilities.flying {
            abilities.fly_speed * 20.0
        } else {
            abilities.walk_speed * 10.0
        })
    }

    pub(crate) fn lock_move_check(&self) -> std::sync::MutexGuard<'_, MoveCheck> {
        self.move_check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Paper's `handlePlayerPositionChange` checks of a Java move to `target`: "moved too
    /// quickly", then the server repeats the move ("moved wrongly") and looks for blocks the
    /// player would move into. A refused move sends the client back and returns `false`.
    #[expect(clippy::too_many_lines)]
    fn check_java_move(
        &self,
        server: &Arc<Server>,
        requested: ClientMove,
        target: Vector3<f64>,
    ) -> bool {
        let entity = self.get_entity();
        let start = entity.pos.load();
        let mut check = self.lock_move_check();
        if check.tick_count == 0 {
            check.reset_position(start);
        }
        let first_good = check.first_good;
        let moved_dist = MoveCheck::moved_distance_sq(target, first_good, start, check.last_good);
        let fall_flying = entity.is_fall_flying();
        let check_enabled = {
            let world = self.world();
            let level_info = world.level_info.load();
            let rules = &level_info.game_rules;
            // `shouldCheckPlayerMovement`. A dimension change is a respawn plus an awaited
            // teleport here, which returned before (`isChangingDimension`).
            rules.player_movement_check && (!fall_flying || rules.elytra_movement_check)
        };
        let speed = self.move_check_speed();
        let meters_per_tick = if fall_flying {
            move_check::FALL_FLYING_METERS_PER_TICK
        } else {
            move_check::PLAYER_METERS_PER_TICK
        };
        let turned_or_moved = self.look_changed(requested) || moved_dist > 0.0;
        let now_ticks = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_millis() / 50).unwrap_or(i64::MAX)
            });
        let too_quickly = check.player_moved_too_quickly(
            moved_dist,
            entity.velocity.load().length_squared(),
            turned_or_moved,
            speed,
            meters_per_tick,
            server.tick_rate_manager.runs_normally(),
            check_enabled,
            now_ticks,
        );
        let last_good = check.last_good;
        drop(check);
        if too_quickly {
            let distance = target - first_good;
            tracing::warn!(
                "{} moved too quickly! {},{},{}",
                self.gameprofile.name,
                distance.x,
                distance.y,
                distance.z
            );
            self.reject_client_move();
            return false;
        }

        // Vanilla `onGround && !isOnGround && movedUpwards` -> `jumpFromGround`, before the
        // server repeats the move, so also for a move it then refuses. Paper fires
        // `PlayerJumpEvent` first; cancelled, the player is sent to its `from` and the move ends.
        if entity.on_ground.load(Ordering::Relaxed)
            && !requested.on_ground
            && target.y - last_good.y > 0.0
        {
            if !self.fire_jump_event(server, requested, target) {
                return false;
            }
            self.jump();
        }

        // The server repeats the move from where the player is.
        let old_box = entity.bounding_box.load();
        let reached = entity.simulate_player_move(self, target - last_good);
        // Paper: a teleport during the jump (a `PlayerJumpEvent` handler) ends the move here, after
        // `player.move` from the teleport's destination and `onGround = isOnGround`; no snap back.
        if self
            .awaiting_teleport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            // The move started from the destination.
            let wanted = entity.pos.load() + (target - last_good);
            entity.set_pos(reached);
            #[expect(clippy::float_cmp)]
            let horizontal = wanted.x != reached.x || wanted.z != reached.z;
            entity
                .horizontal_collision
                .store(horizontal, Ordering::SeqCst);
            entity
                .on_ground
                .store(requested.on_ground, Ordering::Relaxed);
            return false;
        }
        let did_collide = reached != target;
        let moved_wrongly = move_check::moved_wrongly_distance_sq(target, reached)
            > move_check::MOVED_WRONGLY_THRESHOLD
            && !self.is_creative()
            && !self.is_spectator()
            && !self.living_entity.is_in_post_impulse_grace_time();
        if moved_wrongly {
            tracing::warn!("{} moved wrongly!", self.gameprofile.name);
        }
        let no_physics = entity.no_physics.load(Ordering::Relaxed);
        let mut allow = no_physics || !moved_wrongly;
        if !no_physics && allow {
            let new_box = old_box.shift(target - start);
            if did_collide || old_box.min != new_box.min || old_box.max != new_box.max {
                // Paper has moved the player to the target by now (`absSnapTo`).
                let border_is_new = {
                    let world = self.world();
                    let border = world
                        .worldborder
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    move_check::border_is_new(&border, target, &old_box, &new_box)
                };
                allow = !border_is_new && {
                    let shapes = entity.collision_shapes(&new_box, self, target.y);
                    !move_check::has_new_collision(
                        shapes.iter().map(Vec::as_slice),
                        &old_box,
                        &new_box,
                    )
                };
            }
        }
        if !allow {
            // Vanilla `internalTeleport(start, target rotation)`.
            self.apply_and_broadcast_look(requested);
            self.reject_client_move();
            self.do_check_fall_damage(
                Vector3::default(),
                requested.on_ground,
                requested.horizontal_collision,
            );
            return false;
        }
        true
    }

    /// Paper `PlayerJumpEvent`. Returns `false` if it was cancelled; the player was then sent
    /// to the event's `from` (Paper `internalTeleport(from, Vec3.ZERO, from rotation)`).
    fn fire_jump_event(
        &self,
        server: &Arc<Server>,
        requested: ClientMove,
        target: Vector3<f64>,
    ) -> bool {
        if !server.plugin_manager.has_handlers::<PlayerJumpEvent>() {
            return true;
        }
        let Some(player) = self.world().get_player_by_uuid(self.gameprofile.id) else {
            return true;
        };
        let entity = self.get_entity();
        let from = self.lock_move_check().reported();
        // Paper `targetYRot`/`targetXRot`: wrapped.
        let to = (
            target,
            wrap_degrees(requested.yaw.unwrap_or_else(|| entity.yaw.load())),
            wrap_degrees(requested.pitch.unwrap_or_else(|| entity.pitch.load())),
        );
        let mut sent_back = None;
        send_cancellable_blocking! {{
            server;
            PlayerJumpEvent::new(player, from, to);
            'cancelled: {
                sent_back = Some((event.from, event.from_yaw, event.from_pitch));
            }
        }}
        let Some((position, yaw, pitch)) = sent_back else {
            return true;
        };
        entity.set_pos(position);
        entity.set_rotation(yaw, pitch);
        entity.velocity.store(Vector3::default());
        self.reject_client_move();
        false
    }

    fn look_changed(&self, requested: ClientMove) -> bool {
        let entity = self.get_entity();
        requested
            .yaw
            .is_some_and(|yaw| (wrap_degrees(yaw) % 360.0 - entity.yaw.load()).abs() > f32::EPSILON)
            || requested.pitch.is_some_and(|pitch| {
                (wrap_degrees(pitch).clamp(-90.0, 90.0) - entity.pitch.load()).abs() > f32::EPSILON
            })
            || requested.head_yaw.is_some_and(|head_yaw| {
                (wrap_degrees(head_yaw) % 360.0 - entity.head_yaw.load()).abs() > f32::EPSILON
            })
    }

    /// Look without position: teleport pending, movement locked or riding.
    pub(super) fn apply_and_broadcast_look(&self, requested: ClientMove) {
        let rot_changed = self.look_changed(requested);
        self.apply_look(requested);
        if rot_changed {
            let entity = self.get_entity();
            let pos = entity.pos.load();
            let on_ground = entity.on_ground.load(Ordering::Relaxed);
            self.broadcast_client_move(pos, pos, on_ground, false, true);
        }
    }

    fn apply_look(&self, requested: ClientMove) {
        let entity = self.get_entity();
        match (requested.yaw, requested.pitch) {
            (Some(yaw), Some(pitch)) => {
                entity.set_rotation(wrap_degrees(yaw) % 360.0, wrap_degrees(pitch));
            }
            (Some(yaw), None) => {
                entity.set_rotation(wrap_degrees(yaw) % 360.0, entity.pitch.load());
            }
            (None, Some(pitch)) => {
                entity.set_rotation(entity.yaw.load(), wrap_degrees(pitch));
            }
            (None, None) => {}
        }
        if let Some(head_yaw) = requested.head_yaw {
            entity.head_yaw.store(wrap_degrees(head_yaw) % 360.0);
        }
    }

    fn kick_invalid_movement(&self) {
        self.client.try_kick(
            DisconnectReason::Kicked,
            &TextComponent::translate_cross(
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_PLAYER_MOVEMENT,
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_PLAYER_MOVEMENT,
                [],
            ),
        );
    }

    fn broadcast_client_move(
        &self,
        last_pos: Vector3<f64>,
        pos: Vector3<f64>,
        on_ground: bool,
        pos_changed: bool,
        rot_changed: bool,
    ) {
        let entity = self.get_entity();
        let world = entity.world.load_full();
        let entity_id = entity.entity_id;
        let yaw = Self::packed_rot(entity.yaw.load());
        let pitch = Self::packed_rot(entity.pitch.load());
        let head = Self::packed_rot(entity.head_yaw.load());
        let delta = pos - last_pos;

        if pos_changed && delta.length_squared() >= 64.0 {
            world.send_to_tracking_players_editioned(
                entity,
                &CEntityPositionSync::new(
                    entity_id.into(),
                    pos,
                    Vector3::new(0.0, 0.0, 0.0),
                    entity.yaw.load(),
                    entity.pitch.load(),
                    on_ground,
                ),
                &self.bedrock_move_packet(CMovePlayer::MODE_TELEPORT, on_ground, 0),
            );
            // Bedrock ignores head yaw on teleport -> a normal move re-asserts it
            world.send_to_tracking_players_bedrock(
                entity,
                &self.bedrock_move_packet(CMovePlayer::MODE_NORMAL, on_ground, 0),
            );
        } else if pos_changed && rot_changed {
            world.send_to_tracking_players_editioned(
                entity,
                &CUpdateEntityPosRot::new(
                    entity_id.into(),
                    packed_delta(last_pos, pos),
                    yaw,
                    pitch,
                    on_ground,
                ),
                &self.bedrock_move_packet(CMovePlayer::MODE_NORMAL, on_ground, 0),
            );
        } else if pos_changed {
            world.send_to_tracking_players_editioned(
                entity,
                &CUpdateEntityPos::new(entity_id.into(), packed_delta(last_pos, pos), on_ground),
                &self.bedrock_move_packet(CMovePlayer::MODE_NORMAL, on_ground, 0),
            );
        } else if rot_changed {
            world.send_to_tracking_players_editioned(
                entity,
                &CUpdateEntityRot::new(entity_id.into(), yaw, pitch, on_ground),
                &self.bedrock_move_packet(CMovePlayer::MODE_NORMAL, on_ground, 0),
            );
        }

        if rot_changed {
            world.send_to_tracking_players(entity, &CHeadRot::new(entity_id.into(), head));
        }
    }
}

fn packed_delta(last_pos: Vector3<f64>, pos: Vector3<f64>) -> Vector3<i16> {
    Vector3::new(
        pos.x.mul_add(4096.0, -(last_pos.x * 4096.0)) as i16,
        pos.y.mul_add(4096.0, -(last_pos.y * 4096.0)) as i16,
        pos.z.mul_add(4096.0, -(last_pos.z * 4096.0)) as i16,
    )
}

fn dismount_if_riding(entity: &crate::entity::Entity) {
    if let Some(vehicle) = entity.get_vehicle() {
        vehicle.get_entity().remove_passenger(entity.entity_id);
    }
}
