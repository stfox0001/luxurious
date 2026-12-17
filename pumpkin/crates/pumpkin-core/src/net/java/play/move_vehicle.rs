#[allow(clippy::wildcard_imports)]
use super::*;
use pumpkin_protocol::java::client::play::CMoveVehicle;

impl JavaClient {
    #[expect(
        clippy::too_many_lines,
        reason = "the steps of vanilla handleMoveVehicle in order"
    )]
    pub fn handle_move_vehicle(
        &self,
        player: &Arc<Player>,
        packet: &SMoveVehicle,
        server: &Server,
    ) {
        // A movement packet was received this tick — tracked for SClientTickEnd zeroing.
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);

        // Vanilla `containsInvalidValues`: NaN coordinates, non-finite angles.
        if !(!packet.x.is_nan()
            && !packet.y.is_nan()
            && !packet.z.is_nan()
            && packet.yaw.is_finite()
            && packet.pitch.is_finite())
        {
            self.try_kick(&TextComponent::translate_cross(
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_VEHICLE_MOVEMENT,
                translation::java::MULTIPLAYER_DISCONNECT_INVALID_VEHICLE_MOVEMENT,
                [],
            ));
            return;
        }

        if player
            .awaiting_teleport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            // Vanilla `updateAwaitingTeleport`.
            player.lock_move_check().awaiting_teleport();
            return;
        }

        let entity = player.get_entity();
        let Some(vehicle) = entity.get_root_vehicle() else {
            player.entered_lava_pos.store(None);
            return;
        };

        if vehicle
            .get_controlling_passenger()
            .map(|p| p.get_entity().entity_id)
            != Some(entity.entity_id)
            || self.last_vehicle_id.load() != Some(vehicle.get_entity().entity_id)
        {
            return;
        }

        let last_pos = entity.pos.load();
        let pos = Vector3::new(
            packet.x.clamp(-3.0E7, 3.0E7),
            packet.y.clamp(-2.0E7, 2.0E7),
            packet.z.clamp(-3.0E7, 3.0E7),
        );
        let vehicle_entity = vehicle.get_entity();
        let old_pos = vehicle_entity.pos.load();
        if !Self::check_vehicle_move(player, vehicle.as_ref(), pos, packet.yaw, packet.pitch) {
            return;
        }
        let old_y = old_pos.y;
        vehicle_entity.set_pos(pos);
        // Vanilla `handlePlayerKnownMovement`: the driver moves as its vehicle did.
        entity.movement.store(pos - old_pos);
        // Vanilla `Mth.wrapDegrees` of the packet rotation.
        vehicle_entity.set_rotation(
            pumpkin_util::math::wrap_degrees(packet.yaw),
            pumpkin_util::math::wrap_degrees(packet.pitch),
        );
        vehicle_entity
            .on_ground
            .store(packet.on_ground, Ordering::Relaxed);
        vehicle_entity.emit_client_movement(vehicle.as_ref(), pos - old_pos);
        vehicle.check_fall_damage(vehicle.as_ref(), pos.y - old_y, packet.on_ground);

        let world = player.world();
        self.update_vehicle_floating(server, &world, vehicle.as_ref());

        let vehicle_pos = pos.to_block_pos();
        let check_below = BlockPos::new(vehicle_pos.0.x, vehicle_pos.0.y - 1, vehicle_pos.0.z);
        let in_lava = world.get_block(&vehicle_pos) == &pumpkin_data::Block::LAVA
            || world.get_block(&check_below) == &pumpkin_data::Block::LAVA;

        if in_lava {
            let start_pos = player.entered_lava_pos.load().unwrap_or(pos);
            if player.entered_lava_pos.load().is_none() {
                player.entered_lava_pos.store(Some(pos));
            }
            let dx = pos.x - start_pos.x;
            let dz = pos.z - start_pos.z;
            let distance_horizontal = dx.hypot(dz);
            player.trigger_advancement(
                crate::entity::player::advancement::trigger::AdvancementTrigger::RideEntityInLava {
                    distance_horizontal,
                    dimension: world.dimension.minecraft_name.to_string(),
                    vehicle_type: Some(format!(
                        "minecraft:{}",
                        vehicle_entity.entity_type.resource_name
                    )),
                },
            );
        } else {
            player.entered_lava_pos.store(None);
        }

        player.lock_move_check().vehicle_last_good = pos;
        crate::entity::position_riders(vehicle.as_ref());
        let new_pos = entity.pos.load();
        let distance = last_pos.squared_distance_to_vec(&new_pos).sqrt();
        let cm = (distance * 100.0).round() as i32;
        if cm > 0 {
            let stat = player.get_movement_statistic();
            player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Custom,
                stat as i32,
                cm,
            );
        }
        chunker::update_position(player);
    }

    /// Paper's `handleMoveVehicle` checks: "moved too quickly", then the server repeats the move
    /// ("moved wrongly") and looks for blocks the vehicle would move into. A refused move sends
    /// the vehicle's position back (`ClientboundMoveVehiclePacket.fromEntity`) and returns `false`.
    fn check_vehicle_move(
        player: &Player,
        vehicle: &dyn crate::entity::EntityBase,
        target: Vector3<f64>,
        yaw: f32,
        pitch: f32,
    ) -> bool {
        use crate::entity::player::move_check::{self, MoveCheck};
        let vehicle_entity = vehicle.get_entity();
        let old_pos = vehicle_entity.pos.load();
        let mut check = player.lock_move_check();
        let moved_dist = MoveCheck::moved_distance_sq(
            target,
            check.vehicle_first_good,
            old_pos,
            check.vehicle_last_good,
        );
        let speed = player.move_check_speed() * 2.0;
        let now_ticks = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_millis() / 50).unwrap_or(i64::MAX)
            });
        let too_quickly = check.vehicle_moved_too_quickly(
            moved_dist,
            vehicle_entity.velocity.load().length_squared(),
            speed,
            now_ticks,
        );
        let last_good = check.vehicle_last_good;
        drop(check);
        let send_back = |pos: Vector3<f64>| {
            let (vehicle_yaw, vehicle_pitch) =
                (vehicle_entity.yaw.load(), vehicle_entity.pitch.load());
            player.try_send_client_packet(&CMoveVehicle::new(
                pos.x,
                pos.y,
                pos.z,
                vehicle_yaw,
                vehicle_pitch,
            ));
        };
        if too_quickly {
            let distance = target - old_pos;
            warn!(
                "{} (vehicle of {}) moved too quickly! {},{},{}",
                vehicle_entity.entity_type.resource_name,
                player.gameprofile.name,
                distance.x,
                distance.y,
                distance.z
            );
            send_back(old_pos);
            return false;
        }

        let old_box = vehicle_entity.bounding_box.load();
        let reached = vehicle_entity.simulate_player_move(vehicle, target - last_good);
        let did_collide = reached != target;
        let wrong = move_check::moved_wrongly_distance_sq(target, reached);
        let mut teleport_back = wrong > move_check::MOVED_WRONGLY_THRESHOLD;
        if teleport_back {
            warn!(
                "{} (vehicle of {}) moved wrongly! {}",
                vehicle_entity.entity_type.resource_name,
                player.gameprofile.name,
                wrong.sqrt()
            );
        } else {
            // Paper reads the box where `vehicle.move` stopped, not at the target.
            let new_box = old_box.shift(reached - old_pos);
            if did_collide || old_box.min != new_box.min || old_box.max != new_box.max {
                // The vehicle stands where its move stopped.
                let border_is_new = {
                    let world = vehicle_entity.world.load();
                    let border = world
                        .worldborder
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    move_check::border_is_new(&border, reached, &old_box, &new_box)
                };
                teleport_back = border_is_new || {
                    let shapes = vehicle_entity.collision_shapes(&new_box, vehicle, reached.y);
                    move_check::has_new_collision(
                        shapes.iter().map(Vec::as_slice),
                        &old_box,
                        &new_box,
                    )
                };
            }
        }
        if teleport_back {
            // Vanilla `absSnapTo(old, target rotation)`, then the packet.
            vehicle_entity.set_rotation(
                pumpkin_util::math::wrap_degrees(yaw),
                pumpkin_util::math::wrap_degrees(pitch),
            );
            send_back(old_pos);
            return false;
        }
        true
    }

    fn update_vehicle_floating(
        &self,
        server: &Server,
        world: &World,
        vehicle: &dyn crate::entity::EntityBase,
    ) {
        let allow_flight = server
            .management_hub
            .settings
            .allow_flight
            .load(Ordering::Relaxed);
        let vehicle_entity = vehicle.get_entity();
        let floating = !allow_flight
            && !vehicle.is_flying_vehicle()
            && !vehicle_entity.has_no_gravity()
            && world.no_blocks_around(vehicle, vehicle_entity.bounding_box.load());
        self.client_vehicle_is_floating
            .store(floating, Ordering::Relaxed);
    }
}
