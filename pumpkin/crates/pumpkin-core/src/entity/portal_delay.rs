//! Vanilla `Entity.getDimensionChangingDelay`: the portal cooldown an entity gets after it
//! travels (and while it keeps standing in a portal on cooldown).

use pumpkin_data::entity::EntityType;

use crate::entity::vehicle::minecart::is_minecart;

/// Vanilla `Entity.getDimensionChangingDelay` default.
pub const DEFAULT_DELAY: u32 = 300;
/// Vanilla `Player.getDimensionChangingDelay`.
pub const PLAYER_DELAY: u32 = 10;
/// Vanilla `VehicleEntity.getDimensionChangingDelay` (boats, rafts and minecarts).
pub const VEHICLE_DELAY: u32 = 10;
/// Vanilla `Projectile.getDimensionChangingDelay`.
pub const PROJECTILE_DELAY: u32 = 2;

/// Vanilla `instanceof VehicleEntity`: every boat, raft and minecart.
#[must_use]
pub fn is_vehicle_entity(entity_type: &EntityType) -> bool {
    entity_type.boat.is_some() || is_minecart(entity_type)
}

/// Vanilla `instanceof Projectile`.
#[must_use]
pub fn is_projectile(entity_type: &EntityType) -> bool {
    [
        &EntityType::ARROW,
        &EntityType::SPECTRAL_ARROW,
        &EntityType::TRIDENT,
        &EntityType::FIREWORK_ROCKET,
        &EntityType::FISHING_BOBBER,
        &EntityType::DRAGON_FIREBALL,
        &EntityType::FIREBALL,
        &EntityType::SMALL_FIREBALL,
        &EntityType::WIND_CHARGE,
        &EntityType::BREEZE_WIND_CHARGE,
        &EntityType::WITHER_SKULL,
        &EntityType::LLAMA_SPIT,
        &EntityType::SHULKER_BULLET,
        &EntityType::SPLASH_POTION,
        &EntityType::LINGERING_POTION,
        &EntityType::SNOWBALL,
        &EntityType::EGG,
        &EntityType::ENDER_PEARL,
        &EntityType::EXPERIENCE_BOTTLE,
    ]
    .iter()
    .any(|projectile| projectile.id == entity_type.id)
}

/// Vanilla `getDimensionChangingDelay` with its overrides. Players, vehicles and projectiles
/// have their own value; any other entity uses its first passenger's value when that is a
/// player, else 300.
#[must_use]
pub fn dimension_changing_delay(entity_type: &EntityType, first_passenger_is_player: bool) -> u32 {
    if entity_type.id == EntityType::PLAYER.id {
        PLAYER_DELAY
    } else if is_vehicle_entity(entity_type) {
        VEHICLE_DELAY
    } else if is_projectile(entity_type) {
        PROJECTILE_DELAY
    } else if first_passenger_is_player {
        PLAYER_DELAY
    } else {
        DEFAULT_DELAY
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    use super::dimension_changing_delay;
    use crate::entity::Entity;

    #[test]
    fn delays_match_vanilla_overrides() {
        for vehicle in [
            &EntityType::MINECART,
            &EntityType::CHEST_MINECART,
            &EntityType::TNT_MINECART,
            &EntityType::HOPPER_MINECART,
            &EntityType::FURNACE_MINECART,
            &EntityType::OAK_BOAT,
            &EntityType::OAK_CHEST_BOAT,
            &EntityType::BAMBOO_RAFT,
            &EntityType::BAMBOO_CHEST_RAFT,
        ] {
            // VehicleEntity overrides the passenger rule: 10 with or without a player.
            assert_eq!(dimension_changing_delay(vehicle, false), 10);
            assert_eq!(dimension_changing_delay(vehicle, true), 10);
        }
        for projectile in [
            &EntityType::ARROW,
            &EntityType::TRIDENT,
            &EntityType::ENDER_PEARL,
            &EntityType::SNOWBALL,
            &EntityType::FIREBALL,
            &EntityType::WIND_CHARGE,
            &EntityType::FIREWORK_ROCKET,
        ] {
            assert_eq!(dimension_changing_delay(projectile, false), 2);
        }
        assert_eq!(dimension_changing_delay(&EntityType::PLAYER, false), 10);
        for other in [
            &EntityType::ITEM,
            &EntityType::TNT,
            &EntityType::FALLING_BLOCK,
            &EntityType::PIG,
            &EntityType::EYE_OF_ENDER,
            &EntityType::EXPERIENCE_ORB,
        ] {
            assert_eq!(dimension_changing_delay(other, false), 300);
        }
        // A pig or strider ridden by a player takes the player's 10.
        assert_eq!(dimension_changing_delay(&EntityType::PIG, true), 10);
        assert_eq!(dimension_changing_delay(&EntityType::STRIDER, true), 10);
    }

    #[tokio::test]
    async fn entity_portal_cooldown_uses_the_vanilla_delay()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let at =
            |entity_type| Entity::new(world.clone(), Vector3::new(0.0, 64.0, 0.0), entity_type);
        assert_eq!(at(&EntityType::MINECART).default_portal_cooldown(), 10);
        assert_eq!(at(&EntityType::OAK_BOAT).default_portal_cooldown(), 10);
        assert_eq!(at(&EntityType::ENDER_PEARL).default_portal_cooldown(), 2);
        assert_eq!(at(&EntityType::ARROW).default_portal_cooldown(), 2);
        assert_eq!(at(&EntityType::ITEM).default_portal_cooldown(), 300);
        assert_eq!(at(&EntityType::TNT).default_portal_cooldown(), 300);
        world.level.shutdown().await;
        Ok(())
    }

    /// Vanilla `handlePortal` passes `canUsePortal(false)`, whose `isAlive` is `health > 0` for
    /// living entities: a dying mob inside a portal does not travel.
    #[tokio::test]
    async fn dying_mob_does_not_use_portal() -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::living::LivingEntity;
        use crate::world::portal::{PortalProcessor, PortalType};
        use pumpkin_util::math::position::BlockPos;
        use std::sync::atomic::Ordering::Relaxed;

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        for (health, travels) in [(20.0, true), (0.0, false)] {
            let zombie = LivingEntity::new(Entity::new(
                world.clone(),
                Vector3::new(0.5, 64.0, 0.5),
                &EntityType::ZOMBIE,
            ));
            zombie.health.store(health);
            *zombie.entity.portal_manager.lock().unwrap() = Some(PortalProcessor::new(
                PortalType::Nether,
                BlockPos::new(0, 64, 0),
                world.clone(),
            ));
            zombie.entity.tick_portal(&zombie);
            assert_eq!(
                zombie.entity.portal_cooldown.load(Relaxed) == 300,
                travels,
                "health {health}"
            );
        }
        world.level.shutdown().await;
        Ok(())
    }

    /// Vanilla `setAsInsidePortal`/`isSamePortal`: the processor belongs to the portal block,
    /// not to the dimension. A nether portal in the End is a nether portal (to the Nether), and
    /// stepping into another portal kind starts a new processor at its position.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_portal_kind_is_the_blocks() -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::ai::test_support;
        use crate::world::portal::PortalType;
        use pumpkin_data::dimension::Dimension;
        use pumpkin_util::math::position::BlockPos;
        use pumpkin_util::math::vector2::Vector2;

        let folder = tempfile::tempdir()?;
        let server = test_support::server_with(&folder, |config| {
            config.allow_nether = true;
            config.allow_end = true;
        })
        .await?;
        let end = server.get_world_from_dimension(&Dimension::THE_END);
        let nether = server.get_world_from_dimension(&Dimension::THE_NETHER);
        let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
        assert_eq!(end.dimension, Dimension::THE_END);
        end.level.loaded_chunks.insert(
            Vector2::new(0, 0),
            pumpkin_world::chunk::ChunkData::empty_sync(0, 0),
        );
        let zombie = Entity::new(end, Vector3::new(0.5, 64.0, 0.5), &EntityType::ZOMBIE);
        let processor = |entity: &Entity| {
            entity
                .portal_manager
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(|processor| {
                    (
                        processor.portal_type,
                        processor.entry_position,
                        processor.destination_world.dimension == Dimension::THE_NETHER,
                    )
                })
        };

        let nether_portal = BlockPos::new(1, 64, 1);
        zombie.try_use_portal(nether, nether_portal, PortalType::Nether);
        assert_eq!(
            processor(&zombie),
            Some((PortalType::Nether, nether_portal, true)),
            "a nether portal in the End"
        );
        let end_portal = BlockPos::new(2, 64, 1);
        zombie.try_use_portal(overworld, end_portal, PortalType::End);
        assert_eq!(
            processor(&zombie),
            Some((PortalType::End, end_portal, false)),
            "another portal kind starts over"
        );
        Ok(())
    }

    /// Vanilla `PortalProcessor.processPortalTeleportation` (`portalTime++ >= transitionTime`)
    /// with `NetherPortalBlock.getPortalTransitionTime`: a player waits the default delay (80)
    /// and travels in the 81st tick inside; with invulnerable abilities (creative, spectator)
    /// the creative delay (0: the first tick); a negative delay counts as 0; other entities
    /// travel in the first tick. A tick outside takes 4 off, and 0 left drops the processor.
    #[tokio::test(flavor = "multi_thread")]
    async fn nether_portal_waits_like_vanilla() -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        use crate::entity::ai::test_support;
        use crate::world::portal::{PortalProcessor, PortalType};
        use pumpkin_data::dimension::Dimension;
        use pumpkin_util::math::position::BlockPos;

        let folder = tempfile::tempdir()?;
        let server = test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let (player, _peer) = test_support::java_sound_recipient(&server, &world, "portal")?;
        let new_processor =
            || PortalProcessor::new(PortalType::Nether, BlockPos::new(0, 64, 0), world.clone());
        let ticks_until_travel = |entity: &dyn EntityBase| {
            let mut processor = new_processor();
            for tick in 1..=200 {
                if processor.process_portal_teleportation(&world, entity, true) {
                    return tick;
                }
                processor.inside_portal_this_tick = true;
            }
            0
        };
        let set_delays = |default: i64, creative: i64| {
            world.level_info.rcu(|info| {
                let mut info = (**info).clone();
                info.game_rules.players_nether_portal_default_delay = default;
                info.game_rules.players_nether_portal_creative_delay = creative;
                info
            });
        };
        let set_invulnerable = |invulnerable: bool| {
            player
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .invulnerable = invulnerable;
        };

        set_invulnerable(false);
        set_delays(80, 0);
        assert_eq!(ticks_until_travel(&*player), 81, "survival");
        set_invulnerable(true);
        assert_eq!(ticks_until_travel(&*player), 1, "creative delay 0");
        set_delays(80, 5);
        assert_eq!(ticks_until_travel(&*player), 6, "creative delay 5");
        set_invulnerable(false);
        set_delays(-3, 5);
        assert_eq!(ticks_until_travel(&*player), 1, "a negative delay is 0");
        let zombie = Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::ZOMBIE,
        );
        set_delays(80, 0);
        assert_eq!(ticks_until_travel(&zombie), 1, "non-players");

        // Not allowed to travel: no time passes. Outside: 4 off per tick, then expired.
        let mut processor = new_processor();
        assert!(!processor.process_portal_teleportation(&world, &*player, false));
        assert_eq!(processor.portal_time, 0);
        for _ in 0..10 {
            processor.inside_portal_this_tick = true;
            assert!(!processor.process_portal_teleportation(&world, &*player, true));
        }
        assert_eq!(processor.portal_time, 10);
        assert!(!processor.process_portal_teleportation(&world, &*player, true));
        assert_eq!(processor.portal_time, 6);
        assert!(!processor.process_portal_teleportation(&world, &*player, true));
        assert!(!processor.process_portal_teleportation(&world, &*player, true));
        assert_eq!(processor.portal_time, 0);
        assert!(processor.has_expired());
        Ok(())
    }
}
