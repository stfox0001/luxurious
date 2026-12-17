#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_swing_arm(
        &self,
        server: &Arc<Server>,
        player: &Arc<Player>,
        swing_arm: &SSwingArm,
    ) {
        // Paper: `Player.isImmobile`.
        if !player.living_entity.is_alive() || player.is_sleeping() {
            return;
        }
        player.update_last_action_time();
        let Ok(hand) = Hand::from_packet_id(swing_arm.hand.0) else {
            self.try_kick(&TextComponent::text("Invalid hand"));
            return;
        };

        if server.plugin_manager.has_handlers::<PlayerInteractEvent>()
            && let Some(event) = Self::left_click_of_swing(player)
        {
            // Paper swings the arm even if a plugin cancels the click.
            server.plugin_manager.fire_blocking(server, event);
        }

        let mut anim_event = crate::plugin::api::events::player::player_animation::PlayerAnimationEvent::new(
            player.clone(),
            match hand {
                Hand::Left => crate::plugin::api::events::player::player_animation::PlayerAnimationType::ArmSwingOff,
                Hand::Right => crate::plugin::api::events::player::player_animation::PlayerAnimationType::ArmSwingMain,
            },
        );
        anim_event = server.plugin_manager.fire_blocking(server, anim_event);
        if anim_event.cancelled {
            return;
        }

        player.swing_hand(hand, false);
    }

    /// The left click that a swing stands for if the client sends no other packet for it: a click
    /// into the air or, in adventure mode, on a block. `None` if the swing goes with an attack or
    /// with digging. Paper: `ServerGamePacketListenerImpl.handlePunch`.
    fn left_click_of_swing(player: &Arc<Player>) -> Option<PlayerInteractEvent> {
        let world = player.world();
        let gamemode = player.gamemode.load();
        let entity_range = player.entity_interaction_range();
        let range = player.block_interaction_range().max(entity_range);
        let (yaw, pitch) = player.rotation();
        let start = player.eye_position();
        let end = start.add(&(Vector3::rotation_vector(f64::from(pitch), f64::from(yaw)) * range));
        let block_hit = world.clip(&pumpkin_world::clip::ClipContext::new(
            start,
            end,
            pumpkin_world::clip::ClipBlock::Outline,
            pumpkin_world::clip::ClipFluid::None,
        ));

        let entity_end = if block_hit.is_miss {
            end
        } else {
            block_hit.location
        };
        let entity_distance = world
            .ray_trace_entities(start, entity_end)
            .into_iter()
            .find(|(entity, ..)| {
                let base = entity.get_entity();
                base.entity_id != player.get_entity().entity_id
                    && player.can_see(&base.entity_uuid)
                    && !entity.is_spectator()
                    && entity.can_hit()
                    && !player.is_passenger_of_same_vehicle(entity.as_ref())
            })
            .map(|(_, _, distance)| distance);

        // The client does not attack entities out of reach.
        let is_air = entity_distance.map_or(block_hit.is_miss, |distance| {
            gamemode != GameMode::Creative && distance > entity_range
        });
        if is_air {
            return Some(PlayerInteractEvent::new(
                player,
                InteractAction::LeftClickAir,
                &Block::AIR,
                None,
                BlockDirection::South,
                Hand::Right,
            ));
        }
        (entity_distance.is_none() && gamemode == GameMode::Adventure).then(|| {
            PlayerInteractEvent::new(
                player,
                InteractAction::LeftClickBlock,
                world.get_block(&block_hit.block_pos),
                Some(block_hit.block_pos),
                block_hit.direction,
                Hand::Right,
            )
        })
    }
}
