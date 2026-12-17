//! Paper `Entity.teleport(TeleportTransition)` for an entity (not a player) that travels by portal.
//!
//! `EntityTeleportEvent` (`EntityTeleportEndGatewayEvent` for an end gateway), then
//! `EntityPortalExitEvent` (Entity.java:4042-4108); and the end gateway path of
//! `EndGatewayBlock.entityInside` / `Entity.handlePortal`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use pumpkin_data::entity::EntityType;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::block::entities::end_gateway::EndGatewayBlockEntity;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::events::entity::entity_portal_exit::EntityPortalExitEvent;
use crate::plugin::api::events::entity::entity_teleport::EntityTeleportEvent;
use crate::world::World;
use crate::world::portal::{PortalProcessor, PortalType};

/// The end gateway `entity` is travelling through.
///
/// That is, if its portal processor is one and the block entity is still there: Paper's
/// `portalProcess.isSamePortal(END_GATEWAY) &&
/// level.getBlockEntity(portalProcess.getEntryPosition()) instanceof TheEndGatewayBlockEntity`
/// (Entity.java:4055-4057, ServerPlayer.java:1552-1554), which picks the gateway event classes.
#[must_use]
pub fn end_gateway_in_use(entity: &Entity) -> Option<BlockPos> {
    let entry = {
        let manager = entity.portal_manager.try_lock().ok()?;
        let processor = manager.as_ref()?;
        (processor.portal_type == PortalType::EndGateway).then_some(processor.entry_position)?
    };
    let block_entity = entity.world.load().get_block_entity(&entry)?;
    block_entity
        .as_any()
        .downcast_ref::<EndGatewayBlockEntity>()
        .map(|_| entry)
}

/// Vanilla `Entity.setAsInsidePortal(endGateway, pos)`.
pub fn set_as_inside_end_gateway(entity: &Entity, pos: BlockPos, world: &Arc<World>) {
    if entity.portal_cooldown.load(Ordering::Relaxed) > 0 {
        entity
            .portal_cooldown
            .store(entity.default_portal_cooldown(), Ordering::Relaxed);
        return;
    }
    let mut manager = entity
        .portal_manager
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match manager.as_mut() {
        Some(processor) if processor.portal_type == PortalType::EndGateway => {
            if !processor.inside_portal_this_tick {
                processor.entry_position = pos;
                processor.inside_portal_this_tick = true;
            }
        }
        _ => {
            *manager = Some(PortalProcessor::new(
                PortalType::EndGateway,
                pos,
                world.clone(),
            ));
        }
    }
}

/// Vanilla `Entity.handlePortal` once an end gateway processor is due.
///
/// `EndGatewayBlock.getPortalDestination` (EndGatewayBlock.java:105-128), then
/// `teleportToPortalDestination`, i.e. `ServerPlayer.teleport` for a player and `Entity.teleport`
/// (with the passengers) for anything else. Called outside entity and world locks.
pub fn travel_through_end_gateway(caller: &dyn EntityBase, entry: BlockPos) {
    let base = caller.get_entity();
    let world = base.world.load_full();
    let Some(block_entity) = world.get_block_entity(&entry) else {
        return;
    };
    let Some(gateway) = block_entity
        .as_any()
        .downcast_ref::<EndGatewayBlockEntity>()
    else {
        return;
    };
    let Some(destination) = gateway.get_portal_position(&world, entry) else {
        return;
    };
    // `Level.isAllowedToEnterPortal`; the gateway leads into its own level, so no `canTeleport`.
    if !world.allows_portal_to(&world) {
        return;
    }
    // An ender pearl gets `Vec3.ZERO` and 0/0 with no relatives; anything else keeps its velocity
    // and rotation (`Relative.union(DELTA, ROTATION)` with zero deltas).
    let pearl = base.entity_type == &EntityType::ENDER_PEARL;
    let (from_yaw, from_pitch) = (base.yaw.load(), base.pitch.load());
    let (yaw, pitch) = if pearl {
        (0.0, 0.0)
    } else {
        (from_yaw, from_pitch)
    };
    if let Some(player) = caller.get_player() {
        // ServerPlayer.teleport: `PlayerTeleportEndGatewayEvent`, never `EntityPortalExitEvent`.
        player.teleport_by_end_gateway(destination, yaw, pitch, &world, false);
        return;
    }
    let Some(arrival) = ask_portal_teleport(
        caller,
        destination,
        Some(yaw),
        Some(pitch),
        world,
        pearl.then(Vector3::default),
    ) else {
        return;
    };
    // The pearl's transition has no relatives at all.
    let relative = arrival.relative && !pearl;
    // `if (!transition.asPassenger()) this.stopRiding();`
    if let Some(vehicle) = base.get_vehicle() {
        vehicle
            .get_entity()
            .remove_passenger_before_teleport(base.entity_id);
    }
    // Entity.teleportSameDimension (Entity.java:4113-4118): the passengers first, each with
    // `calculatePassengerTransition` of the transition the listeners left, then the vehicle.
    teleport_passengers_by_end_gateway(base, &arrival, relative);
    base.velocity.store(arrival.velocity);
    caller.teleport(arrival.position, arrival.yaw, arrival.pitch, arrival.world);
}

/// `Entity.teleportSameDimension`'s passenger loop for an end gateway: every passenger gets
/// `passenger.teleport(calculatePassengerTransition(transition, passenger))` (Entity.java:4113-4116,
/// 4181-4196), a transition `asPassenger`, so nobody is dismounted and no cooldown is set.
/// `relative`: the transition still has `Relative.union(DELTA, ROTATION)`. Called before
/// `vehicle` moves, so the offsets and what listeners see are those at the entry.
fn teleport_passengers_by_end_gateway(vehicle: &Entity, transition: &Arrival, relative: bool) {
    let passengers = vehicle
        .passengers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let vehicle_pos = vehicle.pos.load();
    let (vehicle_yaw, vehicle_pitch) = (vehicle.yaw.load(), vehicle.pitch.load());
    for passenger in passengers {
        let rider = passenger.get_entity();
        if rider.is_removed() {
            continue;
        }
        let position = transition.position + (rider.pos.load() - vehicle_pos);
        let (rider_yaw, rider_pitch) = (rider.yaw.load(), rider.pitch.load());
        // A relative rotation of 0 keeps the rider's own; otherwise the vehicle's new rotation
        // plus the rider's offset to it.
        let (yaw, pitch) = if relative {
            (rider_yaw, rider_pitch)
        } else {
            (
                transition.yaw.unwrap_or(vehicle_yaw) + (rider_yaw - vehicle_yaw),
                transition.pitch.unwrap_or(vehicle_pitch) + (rider_pitch - vehicle_pitch),
            )
        };
        if let Some(player) = passenger.get_player() {
            player.teleport_by_end_gateway(position, yaw, pitch, &transition.world, true);
            continue;
        }
        let Some(arrival) = ask_portal_teleport(
            passenger.as_ref(),
            position,
            Some(yaw),
            Some(pitch),
            transition.world.clone(),
            (!relative).then_some(transition.velocity),
        ) else {
            continue;
        };
        let relative = relative && arrival.relative;
        teleport_passengers_by_end_gateway(rider, &arrival, relative);
        rider.velocity.store(arrival.velocity);
        passenger.teleport(arrival.position, arrival.yaw, arrival.pitch, arrival.world);
    }
}

/// Where the entity arrives and with which velocity.
pub struct Arrival {
    pub world: Arc<World>,
    pub position: Vector3<f64>,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    pub velocity: Vector3<f64>,
    /// No listener changed the transition, so it keeps its relatives.
    pub relative: bool,
}

/// Whether `entity` has a portal processor (Paper's `this.portalProcess != null`, which decides
/// whether `EntityPortalExitEvent` fires). A busy lock counts as one.
fn has_portal_process(entity: &Entity) -> bool {
    entity
        .portal_manager
        .try_lock()
        .map_or(true, |manager| manager.is_some())
}

/// Asks plugins like Paper, then teleports `entity` (not a player) to the destination they left.
/// `after` is the velocity the portal gives (`None`: it keeps the current one).
///
/// Returns where it was teleported (the transition the passengers follow in Paper:
/// `calculatePassengerTransition(transition, passenger)` uses the changed transition), or
/// `None` if it was not. Called outside entity and world locks.
pub fn teleport_through_portal(
    entity: &dyn EntityBase,
    position: Vector3<f64>,
    yaw: Option<f32>,
    pitch: Option<f32>,
    world: Arc<World>,
    after: Option<Vector3<f64>>,
) -> Option<Arrival> {
    let arrival = ask_portal_teleport(entity, position, yaw, pitch, world, after)?;
    let base = entity.get_entity();
    if let Some(vehicle) = base.get_vehicle() {
        vehicle
            .get_entity()
            .remove_passenger_before_teleport(base.entity_id);
    }
    // Before the teleport: a copy in another world is made from the saved data.
    base.velocity.store(arrival.velocity);
    entity.teleport(
        arrival.position,
        arrival.yaw,
        arrival.pitch,
        arrival.world.clone(),
    );
    Some(arrival)
}

/// The event part of Paper `Entity.teleport(TeleportTransition)` (Entity.java:4042-4095):
/// `EntityTeleportEvent` (the gateway one when its processor is a gateway), then, with a portal
/// processor, `EntityPortalExitEvent`; `None` if cancelled or the entity was removed meanwhile.
fn ask_portal_teleport(
    entity: &dyn EntityBase,
    position: Vector3<f64>,
    yaw: Option<f32>,
    pitch: Option<f32>,
    world: Arc<World>,
    after: Option<Vector3<f64>>,
) -> Option<Arrival> {
    let base = entity.get_entity();
    let from_world = base.world.load_full();
    let before = base.velocity.load();
    let (from_yaw, from_pitch) = (base.yaw.load(), base.pitch.load());
    let to_rotation = (yaw.unwrap_or(from_yaw), pitch.unwrap_or(from_pitch));
    // Vanilla portal transitions keep the velocity turned by the trip's rotation
    // (`Relative.DELTA`, `calculateAbsolute`); `after` replaces it (an ender pearl's zero).
    let mut arrival = Arrival {
        world,
        position,
        yaw,
        pitch,
        velocity: after.unwrap_or_else(|| {
            crate::world::portal::rotate_portal_velocity(
                before,
                from_yaw,
                from_pitch,
                to_rotation.0,
                to_rotation.1,
            )
        }),
        relative: true,
    };
    if let Some(event) = from_world.plugin_event(|| {
        let mut event = EntityTeleportEvent::new(base.entity_id, base.pos.load(), position);
        event.end_gateway = end_gateway_in_use(base);
        event.to_rotation = Some(to_rotation);
        event
    }) {
        if event.cancelled {
            return None;
        }
        // Paper: any change of `to` (rotation included) makes the transition absolute with
        // `Vec3.ZERO` (Entity.java:4064-4068).
        let rotation = event.to_rotation.unwrap_or(to_rotation);
        if event.to_position != position || rotation != to_rotation {
            arrival.position = event.to_position;
            arrival.yaw = Some(rotation.0);
            arrival.pitch = Some(rotation.1);
            arrival.velocity = Vector3::default();
            arrival.relative = false;
        }
    }

    let to_yaw = arrival.yaw.unwrap_or(from_yaw);
    let to_pitch = arrival.pitch.unwrap_or(from_pitch);
    if has_portal_process(base)
        && let Some(exit) = from_world.plugin_event(|| EntityPortalExitEvent {
            entity_id: base.entity_id,
            from_world: from_world.clone(),
            from_position: base.pos.load(),
            from_yaw,
            from_pitch,
            to_world: arrival.world.clone(),
            to_position: arrival.position,
            to_yaw,
            to_pitch,
            before,
            after: arrival.velocity,
            cancelled: false,
        })
    {
        let unchanged = !exit.cancelled
            && Arc::ptr_eq(&exit.to_world, &arrival.world)
            && exit.to_position == arrival.position
            && exit.to_yaw == to_yaw
            && exit.to_pitch == to_pitch
            && exit.after == arrival.velocity;
        if !unchanged {
            arrival = if exit.cancelled {
                // Paper: `event.getFrom()` in the world the portal leads to, with `getBefore()`.
                Arrival {
                    world: arrival.world,
                    position: exit.from_position,
                    yaw: Some(exit.from_yaw),
                    pitch: Some(exit.from_pitch),
                    velocity: exit.before,
                    relative: false,
                }
            } else {
                Arrival {
                    world: exit.to_world,
                    position: exit.to_position,
                    yaw: Some(exit.to_yaw),
                    pitch: Some(exit.to_pitch),
                    velocity: exit.after,
                    relative: false,
                }
            };
        }
    }
    // Paper: `if (this.isRemoved()) return null;` after the events.
    if base.is_removed() {
        return None;
    }
    Some(arrival)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    use super::teleport_through_portal;
    use crate::entity::{Entity, EntityBase};
    use crate::plugin::api::events::EventPriority;
    use crate::plugin::api::events::entity::entity_portal_exit::EntityPortalExitEvent;
    use crate::plugin::{BoxFuture, EventRwHandler};
    use crate::server::Server;
    use crate::world::portal::{PortalProcessor, PortalType};

    #[derive(Clone, Copy)]
    enum Answer {
        Nothing,
        Cancel,
        CancelWithFrom,
        Redirect,
    }

    struct Recorder {
        seen: Mutex<Vec<EntityPortalExitEvent>>,
        answer: Answer,
    }

    impl EventRwHandler<EntityPortalExitEvent> for Recorder {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut EntityPortalExitEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(event.clone());
                match self.answer {
                    Answer::Nothing => {}
                    Answer::Cancel => event.cancelled = true,
                    Answer::CancelWithFrom => {
                        event.from_position = Vector3::new(-3.5, 80.0, 4.5);
                        event.from_yaw = 45.0;
                        event.cancelled = true;
                    }
                    Answer::Redirect => {
                        event.to_position = Vector3::new(20.5, 70.0, 20.5);
                        event.after = Vector3::new(0.0, 1.0, 0.0);
                    }
                }
            })
        }
    }

    async fn run(answer: Answer) -> (EntityPortalExitEvent, Vector3<f64>, Vector3<f64>) {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let recorder = Arc::new(Recorder {
            seen: Mutex::new(Vec::new()),
            answer,
        });
        server
            .plugin_manager
            .register_blocking::<EntityPortalExitEvent, _>(
                recorder.clone(),
                EventPriority::Normal,
                None,
            );
        let pig: Arc<dyn EntityBase> = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::PIG,
        ));
        pig.get_entity().set_rotation(30.0, 10.0);
        pig.get_entity()
            .velocity
            .store(Vector3::new(0.25, 0.0, -0.5));
        // Paper fires EntityPortalExitEvent only with a portal processor.
        *pig.get_entity()
            .portal_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(PortalProcessor::new(
            PortalType::Nether,
            pumpkin_util::math::position::BlockPos::new(0, 64, 0),
            world.clone(),
        ));
        let arrival = teleport_through_portal(
            pig.as_ref(),
            Vector3::new(8.5, 65.0, 8.5),
            Some(90.0),
            None,
            world.clone(),
            None,
        )
        .expect("teleported");
        // The passengers follow this arrival, so it must be where the entity went.
        assert_eq!(arrival.position, pig.get_entity().pos.load());
        assert!(Arc::ptr_eq(&arrival.world, &world));
        let seen =
            std::mem::take(&mut *recorder.seen.lock().unwrap_or_else(PoisonError::into_inner));
        let [event] = seen.as_slice() else {
            panic!("one EntityPortalExitEvent expected");
        };
        let event = event.clone();
        let result = (
            event,
            pig.get_entity().pos.load(),
            pig.get_entity().velocity.load(),
        );
        server.shutdown().await;
        result
    }

    /// Paper: `EntityPortalExitEvent(entity, entity.getLocation(), to, before, after)`; `after`
    /// is the `calculateAbsolute` velocity: the velocity before, turned by the trip's rotation
    /// (yaw 30 -> 90 here).
    #[tokio::test(flavor = "multi_thread")]
    async fn portal_exit_event_carries_both_places_and_velocities() {
        let (event, pos, velocity) = run(Answer::Nothing).await;
        assert_eq!(event.from_position, Vector3::new(0.5, 64.0, 0.5));
        assert_eq!((event.from_yaw, event.from_pitch), (30.0, 10.0));
        assert_eq!(event.to_position, Vector3::new(8.5, 65.0, 8.5));
        assert_eq!((event.to_yaw, event.to_pitch), (90.0, 10.0));
        assert_eq!(event.before, Vector3::new(0.25, 0.0, -0.5));
        let turned =
            crate::world::portal::rotate_portal_velocity(event.before, 30.0, 10.0, 90.0, 10.0);
        assert_ne!(turned, event.before);
        assert_eq!(event.after, turned);
        assert_eq!(pos, Vector3::new(8.5, 65.0, 8.5));
        assert_eq!(velocity, turned);
    }

    /// Paper: a cancelled event still teleports, to `getFrom()` in the destination world with
    /// the velocity before.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_portal_exit_goes_to_from_with_the_velocity_before() {
        let (_, pos, velocity) = run(Answer::Cancel).await;
        assert_eq!(pos, Vector3::new(0.5, 64.0, 0.5));
        assert_eq!(velocity, Vector3::new(0.25, 0.0, -0.5));
    }

    /// Paper: `to = event.getFrom().clone()`, so a `setFrom` made by a cancelling listener is
    /// where the entity goes.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_portal_exit_uses_the_from_the_listener_left() {
        let (_, pos, velocity) = run(Answer::CancelWithFrom).await;
        assert_eq!(pos, Vector3::new(-3.5, 80.0, 4.5));
        assert_eq!(velocity, Vector3::new(0.25, 0.0, -0.5));
    }

    /// `setTo` and `setAfter` are applied.
    #[tokio::test(flavor = "multi_thread")]
    async fn portal_exit_destination_and_after_are_written_back() {
        let (_, pos, velocity) = run(Answer::Redirect).await;
        assert_eq!(pos, Vector3::new(20.5, 70.0, 20.5));
        assert_eq!(velocity, Vector3::new(0.0, 1.0, 0.0));
    }
}

/// The end gateway path: `EndGatewayBlock.entityInside`, then `Entity.handlePortal` with
/// `EntityTeleportEndGatewayEvent` / `PlayerTeleportEndGatewayEvent` and `EntityPortalExitEvent`.
#[cfg(test)]
mod gateway_tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex, PoisonError};

    use pumpkin_data::{Block, dimension::Dimension, entity::EntityType};
    use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
    use pumpkin_world::{chunk::ChunkData, world::BlockFlags};

    use super::set_as_inside_end_gateway;
    use crate::block::blocks::end_gateway::EndGatewayBlock;
    use crate::block::entities::end_gateway::EndGatewayBlockEntity;
    use crate::block::{BlockBehaviour, OnEntityCollisionArgs};
    use crate::entity::{Entity, EntityBase};
    use crate::plugin::api::events::EventPriority;
    use crate::plugin::api::events::entity::entity_portal_enter::EntityPortalEnterEvent;
    use crate::plugin::api::events::entity::entity_portal_exit::EntityPortalExitEvent;
    use crate::plugin::api::events::entity::entity_teleport::EntityTeleportEvent;
    use crate::plugin::api::events::player::player_teleport::{PlayerTeleportEvent, TeleportCause};
    use crate::plugin::{BoxFuture, EventRwHandler};
    use crate::server::Server;
    use crate::world::World;
    use crate::world::portal::PortalType;

    const GATEWAY: BlockPos = BlockPos::new(2, 70, 2);
    const EXIT: BlockPos = BlockPos::new(10, 80, 12);
    /// `Vec3.atBottomCenterOf(exitPortal)` of an exact gateway.
    const ARRIVAL: Vector3<f64> = Vector3::new(10.5, 80.0, 12.5);

    #[derive(Debug, PartialEq)]
    enum Seen {
        Enter {
            id: i32,
            at: BlockPos,
            kind: &'static str,
        },
        Teleport {
            id: i32,
            gateway: Option<BlockPos>,
            to: Vector3<f64>,
        },
        Exit {
            id: i32,
            to: Vector3<f64>,
            yaw: f32,
            pitch: f32,
            before: Vector3<f64>,
            after: Vector3<f64>,
        },
        Player {
            cause: TeleportCause,
            gateway: Option<BlockPos>,
            to: Vector3<f64>,
            yaw: f32,
            pitch: f32,
        },
    }

    #[derive(Default)]
    struct Log {
        seen: Mutex<Vec<Seen>>,
        cancel_enter: bool,
        cancel_teleport: bool,
        /// Sets `getTo()`'s yaw/pitch in `EntityTeleportEvent`.
        turn_to: Option<(f32, f32)>,
    }

    impl Log {
        fn push(&self, seen: Seen) {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(seen);
        }

        fn take(&self) -> Vec<Seen> {
            std::mem::take(&mut *self.seen.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl EventRwHandler<EntityPortalEnterEvent> for Log {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut EntityPortalEnterEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.push(Seen::Enter {
                    id: event.entity_id,
                    at: event.location,
                    kind: event.portal_type,
                });
                event.cancelled = self.cancel_enter;
            })
        }
    }

    impl EventRwHandler<EntityTeleportEvent> for Log {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut EntityTeleportEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.push(Seen::Teleport {
                    id: event.entity_id,
                    gateway: event.end_gateway,
                    to: event.to_position,
                });
                event.cancelled = self.cancel_teleport;
                if self.turn_to.is_some() {
                    event.to_rotation = self.turn_to;
                }
            })
        }
    }

    impl EventRwHandler<EntityPortalExitEvent> for Log {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut EntityPortalExitEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.push(Seen::Exit {
                    id: event.entity_id,
                    to: event.to_position,
                    yaw: event.to_yaw,
                    pitch: event.to_pitch,
                    before: event.before,
                    after: event.after,
                });
            })
        }
    }

    impl EventRwHandler<PlayerTeleportEvent> for Log {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut PlayerTeleportEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.push(Seen::Player {
                    cause: event.cause,
                    gateway: event.end_gateway,
                    to: event.to,
                    yaw: event.yaw,
                    pitch: event.pitch,
                });
            })
        }
    }

    async fn setup(log: Log) -> (tempfile::TempDir, Arc<Server>, Arc<World>, Arc<Log>) {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        world
            .level
            .loaded_chunks
            .insert(Vector2::new(0, 0), ChunkData::empty_sync(0, 0));
        world.set_block_state(
            &GATEWAY,
            Block::END_GATEWAY.default_state.id,
            BlockFlags::empty(),
        );
        let gateway = EndGatewayBlockEntity::new(GATEWAY);
        gateway.set_exit_position(EXIT, true);
        world.add_block_entity(Arc::new(gateway));
        let log = Arc::new(log);
        let manager = &server.plugin_manager;
        manager.register_blocking::<EntityPortalEnterEvent, _>(
            log.clone(),
            EventPriority::Normal,
            None,
        );
        manager.register_blocking::<EntityTeleportEvent, _>(
            log.clone(),
            EventPriority::Normal,
            None,
        );
        manager.register_blocking::<EntityPortalExitEvent, _>(
            log.clone(),
            EventPriority::Normal,
            None,
        );
        manager.register_blocking::<PlayerTeleportEvent, _>(
            log.clone(),
            EventPriority::Normal,
            None,
        );
        (folder, server, world, log)
    }

    fn mob(world: &Arc<World>, entity_type: &'static EntityType) -> Arc<dyn EntityBase> {
        let mob: Arc<dyn EntityBase> = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(2.5, 70.0, 2.5),
            entity_type,
        ));
        mob.get_entity().set_rotation(30.0, 10.0);
        mob.get_entity()
            .velocity
            .store(Vector3::new(0.25, 0.0, -0.5));
        mob
    }

    fn gateway(world: &World) -> Arc<dyn crate::block::entities::BlockEntity> {
        world.get_block_entity(&GATEWAY).expect("gateway")
    }

    fn cooling_down(world: &World) -> bool {
        gateway(world)
            .as_any()
            .downcast_ref::<EndGatewayBlockEntity>()
            .is_some_and(EndGatewayBlockEntity::is_cooling_down)
    }

    fn collide(server: &Server, world: &Arc<World>, entity: &dyn EntityBase) {
        EndGatewayBlock.on_entity_collision(OnEntityCollisionArgs {
            server,
            world,
            block: &Block::END_GATEWAY,
            state: Block::END_GATEWAY.default_state,
            position: &GATEWAY,
            entity,
        });
    }

    fn processor_type(entity: &Entity) -> Option<PortalType> {
        entity
            .portal_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|processor| processor.portal_type)
    }

    /// `EndGatewayBlock.entityInside`: `EntityPortalEnterEvent(END_GATEWAY)`, then
    /// `setAsInsidePortal` and the gateway's cooldown; nothing teleports yet. A cooling gateway
    /// fires nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn entering_a_gateway_fires_portal_enter_and_cools_it_down() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let pig = mob(&world, &EntityType::PIG);
        collide(&server, &world, pig.as_ref());
        assert_eq!(
            log.take(),
            [Seen::Enter {
                id: pig.get_entity().entity_id,
                at: GATEWAY,
                kind: "END_GATEWAY",
            }]
        );
        assert_eq!(
            processor_type(pig.get_entity()),
            Some(PortalType::EndGateway)
        );
        assert!(cooling_down(&world));
        assert_eq!(pig.get_entity().pos.load(), Vector3::new(2.5, 70.0, 2.5));
        collide(&server, &world, pig.as_ref());
        assert_eq!(log.take(), []);
        server.shutdown().await;
    }

    /// A cancelled `EntityPortalEnterEvent` returns before `setAsInsidePortal` and the cooldown.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_portal_enter_leaves_the_gateway_alone() {
        let (_folder, server, world, log) = setup(Log {
            cancel_enter: true,
            ..Log::default()
        })
        .await;
        let pig = mob(&world, &EntityType::PIG);
        collide(&server, &world, pig.as_ref());
        assert_eq!(log.take().len(), 1);
        assert_eq!(processor_type(pig.get_entity()), None);
        assert!(!cooling_down(&world));
        server.shutdown().await;
    }

    /// `setAsInsidePortal` on portal cooldown only renews it; the gateway still cools down.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_entity_on_portal_cooldown_renews_it_and_the_gateway_still_cools() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let pig = mob(&world, &EntityType::PIG);
        pig.get_entity().portal_cooldown.store(5, Ordering::Relaxed);
        collide(&server, &world, pig.as_ref());
        assert_eq!(log.take().len(), 1);
        assert_eq!(processor_type(pig.get_entity()), None);
        assert_eq!(
            pig.get_entity().portal_cooldown.load(Ordering::Relaxed),
            300
        );
        assert!(cooling_down(&world));
        server.shutdown().await;
    }

    /// `Entity.handlePortal` -> `Entity.teleport`: `EntityTeleportEndGatewayEvent` (here with the
    /// gateway), then `EntityPortalExitEvent`; the velocity and rotation are kept (Relative.DELTA,
    /// ROTATION), and the same entity arrives (no copy).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_mob_in_a_gateway_fires_gateway_teleport_then_portal_exit() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let pig = mob(&world, &EntityType::PIG);
        set_as_inside_end_gateway(pig.get_entity(), GATEWAY, &world);
        assert!(pig.get_entity().tick_portal(pig.as_ref()).is_none());
        let id = pig.get_entity().entity_id;
        let velocity = Vector3::new(0.25, 0.0, -0.5);
        assert_eq!(
            log.take(),
            [
                Seen::Teleport {
                    id,
                    gateway: Some(GATEWAY),
                    to: ARRIVAL,
                },
                Seen::Exit {
                    id,
                    to: ARRIVAL,
                    yaw: 30.0,
                    pitch: 10.0,
                    before: velocity,
                    after: velocity,
                },
            ]
        );
        assert_eq!(pig.get_entity().pos.load(), ARRIVAL);
        assert_eq!(pig.get_entity().velocity.load(), velocity);
        assert_eq!(
            pig.get_entity().portal_cooldown.load(Ordering::Relaxed),
            300
        );
        server.shutdown().await;
    }

    /// `EndGatewayBlock.getPortalDestination` gives an ender pearl `Vec3.ZERO` and 0/0 without
    /// relatives.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ender_pearl_leaves_a_gateway_still_and_facing_zero() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let pearl = mob(&world, &EntityType::ENDER_PEARL);
        set_as_inside_end_gateway(pearl.get_entity(), GATEWAY, &world);
        pearl.get_entity().tick_portal(pearl.as_ref());
        let seen = log.take();
        assert_eq!(
            seen.last(),
            Some(&Seen::Exit {
                id: pearl.get_entity().entity_id,
                to: ARRIVAL,
                yaw: 0.0,
                pitch: 0.0,
                before: Vector3::new(0.25, 0.0, -0.5),
                after: Vector3::default(),
            })
        );
        assert_eq!(pearl.get_entity().velocity.load(), Vector3::default());
        assert_eq!(pearl.get_entity().yaw.load(), 0.0);
        server.shutdown().await;
    }

    /// A cancelled `EntityTeleportEndGatewayEvent` returns null: no `EntityPortalExitEvent`, no move.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_gateway_teleport_stops_the_mob() {
        let (_folder, server, world, log) = setup(Log {
            cancel_teleport: true,
            ..Log::default()
        })
        .await;
        let pig = mob(&world, &EntityType::PIG);
        set_as_inside_end_gateway(pig.get_entity(), GATEWAY, &world);
        pig.get_entity().tick_portal(pig.as_ref());
        assert!(matches!(log.take().as_slice(), [Seen::Teleport { .. }]));
        assert_eq!(pig.get_entity().pos.load(), Vector3::new(2.5, 70.0, 2.5));
        server.shutdown().await;
    }

    /// `Entity.teleportSameDimension`: after the vehicle's events, each passenger is teleported with
    /// a plain `EntityTeleportEvent` (it has no gateway processor of its own) to the arrival plus
    /// its offset to the vehicle before the vehicle moves (Entity.java:4113-4118, 4181-4196); the
    /// transition is `asPassenger`, so it stays mounted and gets no portal cooldown.
    #[tokio::test(flavor = "multi_thread")]
    async fn passengers_follow_with_plain_teleport_events() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let pig = mob(&world, &EntityType::PIG);
        let rider = mob(&world, &EntityType::PIG);
        world.add_entity_silent(pig.clone());
        world.add_entity_silent(rider.clone());
        assert!(
            pig.get_entity()
                .add_passenger_forced(pig.clone(), rider.clone())
        );
        rider.get_entity().set_pos(Vector3::new(2.5, 71.0, 2.5));
        rider.get_entity().set_rotation(-60.0, 5.0);
        log.take();
        set_as_inside_end_gateway(pig.get_entity(), GATEWAY, &world);
        pig.get_entity().tick_portal(pig.as_ref());
        let seen = log.take();
        let (pig_id, rider_id) = (pig.get_entity().entity_id, rider.get_entity().entity_id);
        let rider_to = ARRIVAL + Vector3::new(0.0, 1.0, 0.0);
        assert!(
            matches!(
                seen.as_slice(),
                [
                    Seen::Teleport { id: a, gateway: Some(GATEWAY), .. },
                    Seen::Exit { id: b, .. },
                    Seen::Teleport { id: c, gateway: None, to },
                ] if *a == pig_id && *b == pig_id && *c == rider_id && *to == rider_to
            ),
            "{seen:?}"
        );
        let vehicle = rider.get_entity().get_vehicle().expect("still riding");
        assert_eq!(vehicle.get_entity().entity_id, pig_id);
        assert_eq!(rider.get_entity().pos.load(), rider_to);
        assert_eq!(rider.get_entity().yaw.load(), -60.0, "relative rotation");
        assert_eq!(
            rider.get_entity().portal_cooldown.load(Ordering::Relaxed),
            0
        );
        assert_eq!(pig.get_entity().pos.load(), ARRIVAL);
        server.shutdown().await;
    }

    /// A player riding through a gateway: `PlayerTeleportEvent(END_GATEWAY)` as a passenger, no
    /// `removeVehicle` (ServerPlayer.java ~1566).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_player_riding_through_a_gateway_stays_mounted() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let pig = mob(&world, &EntityType::PIG);
        world.add_entity_silent(pig.clone());
        let (player, _peer) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &world, "RiderTest")
                .expect("player");
        let rider: Arc<dyn EntityBase> = player.clone();
        player.get_entity().set_rotation(15.0, 20.0);
        assert!(
            pig.get_entity()
                .add_passenger_forced(pig.clone(), rider.clone())
        );
        // Mounting puts the player on its seat; its offset to the pig goes with it.
        let offset = player.get_entity().pos.load() - pig.get_entity().pos.load();
        log.take();
        set_as_inside_end_gateway(pig.get_entity(), GATEWAY, &world);
        pig.get_entity().tick_portal(pig.as_ref());
        let seen = log.take();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(
            seen[2],
            Seen::Player {
                cause: TeleportCause::EndGateway,
                gateway: None,
                to: ARRIVAL + offset,
                yaw: 15.0,
                pitch: 20.0,
            }
        );
        assert!(player.get_entity().get_vehicle().is_some(), "still riding");
        server.shutdown().await;
    }

    /// Paper `canUsePortal(false)` (Entity.java:3529, 4277): a passenger or a dead entity with a
    /// gateway processor does not travel; Paper also skips `handlePortal` for a dead non-player
    /// (`postTick`, 933-937).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_or_riding_entity_does_not_travel_through_a_gateway() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let dead = crate::entity::r#type::from_type(
            &EntityType::PIG,
            Vector3::new(2.5, 70.0, 2.5),
            &world,
            uuid::Uuid::new_v4(),
        );
        world.add_entity_silent(dead.clone());
        set_as_inside_end_gateway(dead.get_entity(), GATEWAY, &world);
        dead.get_living_entity().expect("living").health.store(0.0);
        dead.get_entity().tick_portal(dead.as_ref());
        assert_eq!(log.take(), []);
        assert_eq!(dead.get_entity().pos.load(), Vector3::new(2.5, 70.0, 2.5));

        let vehicle = mob(&world, &EntityType::PIG);
        let rider = mob(&world, &EntityType::PIG);
        world.add_entity_silent(vehicle.clone());
        world.add_entity_silent(rider.clone());
        set_as_inside_end_gateway(rider.get_entity(), GATEWAY, &world);
        assert!(
            vehicle
                .get_entity()
                .add_passenger_forced(vehicle.clone(), rider.clone())
        );
        let seat = rider.get_entity().pos.load();
        log.take();
        rider.get_entity().tick_portal(rider.as_ref());
        assert_eq!(log.take(), []);
        assert!(rider.get_entity().get_vehicle().is_some());
        assert_eq!(rider.get_entity().pos.load(), seat);
        server.shutdown().await;
    }

    /// Paper Entity.java:4064-4068: a listener that only turns `getTo()` still makes the
    /// transition absolute with `Vec3.ZERO`; `EntityPortalExitEvent` then has `after` zero.
    #[tokio::test(flavor = "multi_thread")]
    async fn turning_the_gateway_destination_zeroes_the_velocity() {
        let (_folder, server, world, log) = setup(Log {
            turn_to: Some((90.0, -5.0)),
            ..Log::default()
        })
        .await;
        let pig = mob(&world, &EntityType::PIG);
        set_as_inside_end_gateway(pig.get_entity(), GATEWAY, &world);
        pig.get_entity().tick_portal(pig.as_ref());
        let seen = log.take();
        assert_eq!(
            seen.last(),
            Some(&Seen::Exit {
                id: pig.get_entity().entity_id,
                to: ARRIVAL,
                yaw: 90.0,
                pitch: -5.0,
                before: Vector3::new(0.25, 0.0, -0.5),
                after: Vector3::default(),
            }),
            "{seen:?}"
        );
        assert_eq!(pig.get_entity().pos.load(), ARRIVAL);
        assert_eq!(pig.get_entity().velocity.load(), Vector3::default());
        assert_eq!(pig.get_entity().yaw.load(), 90.0);
        server.shutdown().await;
    }

    /// `ServerPlayer.teleport`: `PlayerTeleportEndGatewayEvent` (cause `END_GATEWAY`, with the
    /// gateway), never `EntityPortalExitEvent`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_player_in_a_gateway_fires_player_gateway_teleport_only() {
        let (_folder, server, world, log) = setup(Log::default()).await;
        let (player, _peer) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &world, "GatewayTest")
                .expect("player");
        let entity = player.get_entity();
        entity.set_pos(Vector3::new(2.5, 70.0, 2.5));
        entity.set_rotation(30.0, 10.0);
        collide(&server, &world, player.as_ref());
        log.take();
        entity.tick_portal(player.as_ref());
        assert_eq!(
            log.take(),
            [Seen::Player {
                cause: TeleportCause::EndGateway,
                gateway: Some(GATEWAY),
                to: ARRIVAL,
                yaw: 30.0,
                pitch: 10.0,
            }]
        );
        assert_eq!(entity.portal_cooldown.load(Ordering::Relaxed), 10);
        server.shutdown().await;
    }
}
