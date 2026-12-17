use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_data::{
    BlockDirection,
    game_event::{GameEvent, PositionSourceType},
    particle::Particle,
    tag::{self, Taggable},
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::{codec::var_int::VarInt, java::client::play::CParticle, ser::WritingError};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
use uuid::Uuid;

use super::{World, game_event::GameEventContext};
use crate::entity::{EntityBase, player::advancement::trigger::AdvancementTrigger};
use crate::plugin::api::events::block::BlockReceiveGameEvent;

const PARTICLE_SEND_DISTANCE: f64 = 32.0;

/// Vanilla `VibrationSystem.getGameEventFrequency`, zero for events that are no vibration.
#[must_use]
pub const fn frequency(event: GameEvent) -> u8 {
    match event {
        GameEvent::Step | GameEvent::Swim | GameEvent::Flap | GameEvent::Resonate1 => 1,
        GameEvent::ProjectileLand
        | GameEvent::HitGround
        | GameEvent::Splash
        | GameEvent::Bounce
        | GameEvent::Resonate2 => 2,
        GameEvent::ItemInteractFinish
        | GameEvent::ProjectileShoot
        | GameEvent::InstrumentPlay
        | GameEvent::Resonate3 => 3,
        GameEvent::EntityAction
        | GameEvent::ElytraGlide
        | GameEvent::Unequip
        | GameEvent::Resonate4 => 4,
        GameEvent::EntityDismount | GameEvent::Equip | GameEvent::Resonate5 => 5,
        GameEvent::EntityInteract
        | GameEvent::Shear
        | GameEvent::EntityMount
        | GameEvent::Resonate6 => 6,
        GameEvent::EntityDamage | GameEvent::Resonate7 => 7,
        GameEvent::Drink | GameEvent::Eat | GameEvent::Resonate8 => 8,
        GameEvent::ContainerClose
        | GameEvent::BlockClose
        | GameEvent::BlockDeactivate
        | GameEvent::BlockDetach
        | GameEvent::Resonate9 => 9,
        GameEvent::ContainerOpen
        | GameEvent::BlockOpen
        | GameEvent::BlockActivate
        | GameEvent::BlockAttach
        | GameEvent::PrimeFuse
        | GameEvent::NoteBlockPlay
        | GameEvent::Resonate10 => 10,
        GameEvent::BlockChange | GameEvent::Resonate11 => 11,
        GameEvent::BlockDestroy | GameEvent::FluidPickup | GameEvent::Resonate12 => 12,
        GameEvent::BlockPlace | GameEvent::FluidPlace | GameEvent::Resonate13 => 13,
        GameEvent::EntityPlace
        | GameEvent::LightningStrike
        | GameEvent::Teleport
        | GameEvent::Resonate14 => 14,
        GameEvent::EntityDie | GameEvent::Explode | GameEvent::Resonate15 => 15,
        _ => 0,
    }
}

/// Vanilla `VibrationSystem.getResonanceEventByFrequency`.
#[must_use]
pub fn resonance_event(frequency: u8) -> Option<GameEvent> {
    GameEvent::from_name(&format!("resonate_{frequency}"))
}

/// Vanilla `VibrationSystem.getRedstoneStrengthForDistance`.
#[must_use]
pub fn redstone_strength(distance: f32, listener_radius: i32) -> u8 {
    let scale = 15.0 / f64::from(listener_radius);
    (15 - (scale * f64::from(distance)).floor() as i32).clamp(1, 15) as u8
}

#[derive(Clone)]
pub struct VibrationInfo {
    pub event: GameEvent,
    distance: f32,
    pub pos: Vector3<f64>,
    source: Option<Uuid>,
    projectile_owner: Option<Uuid>,
}

impl VibrationInfo {
    fn new(
        event: GameEvent,
        pos: Vector3<f64>,
        destination: Vector3<f64>,
        source: Option<&dyn EntityBase>,
    ) -> Self {
        Self {
            event,
            distance: (pos - destination).length() as f32,
            pos,
            source: source.map(|source| source.get_entity().entity_uuid),
            projectile_owner: source
                .filter(|source| source.get_projectile_owner().is_some())
                .and_then(EntityBase::get_owner_entity)
                .map(|owner| owner.get_entity().entity_uuid),
        }
    }

    fn read_nbt(nbt: &NbtCompound) -> Option<Self> {
        let event = GameEvent::from_name(nbt.get_string("game_event")?)?;
        let distance = nbt.get_float("distance")?;
        let pos = nbt.get_list("pos")?;
        if pos.len() != 3 || !distance.is_finite() || distance < 0.0 {
            return None;
        }
        let pos = Vector3::new(
            pos[0].extract_double()?,
            pos[1].extract_double()?,
            pos[2].extract_double()?,
        );
        if !pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite() {
            return None;
        }
        Some(Self {
            event,
            distance,
            pos,
            source: nbt.get_uuid("source"),
            projectile_owner: nbt.get_uuid("projectile_owner"),
        })
    }

    fn write_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_string("game_event", format!("minecraft:{}", self.event.name()));
        nbt.put_float("distance", self.distance);
        nbt.put_list(
            "pos",
            vec![
                NbtTag::Double(self.pos.x),
                NbtTag::Double(self.pos.y),
                NbtTag::Double(self.pos.z),
            ],
        );
        if let Some(source) = self.source {
            nbt.put_uuid("source", source);
        }
        if let Some(owner) = self.projectile_owner {
            nbt.put_uuid("projectile_owner", owner);
        }
        nbt
    }
}

/// Vanilla `VibrationSystem.Data` with its `VibrationSelector`.
#[derive(Default)]
pub struct VibrationData {
    pub(crate) current: Option<VibrationInfo>,
    pub(crate) candidate: Option<(VibrationInfo, i64)>,
    delay: i32,
    reload_particle: bool,
}

impl VibrationData {
    #[must_use]
    pub fn read_nbt(nbt: &NbtCompound) -> Self {
        let Some(selector) = nbt.get_compound("selector") else {
            return Self::default();
        };
        let Some(tick) = selector.get_long("tick") else {
            return Self::default();
        };
        let delay = nbt.get_int("event_delay").unwrap_or(0);
        if delay < 0 {
            return Self::default();
        }
        Self {
            current: nbt.get_compound("event").and_then(VibrationInfo::read_nbt),
            candidate: selector
                .get_compound("event")
                .and_then(VibrationInfo::read_nbt)
                .map(|event| (event, tick)),
            delay,
            reload_particle: true,
        }
    }

    #[must_use]
    pub fn write_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        if let Some(event) = &self.current {
            nbt.put_compound("event", event.write_nbt());
        }
        let mut selector = NbtCompound::new();
        selector.put_long(
            "tick",
            self.candidate.as_ref().map_or(-1, |(_, tick)| *tick),
        );
        if let Some((event, _)) = &self.candidate {
            selector.put_compound("event", event.write_nbt());
        }
        nbt.put_compound("selector", selector);
        nbt.put_int("event_delay", self.delay);
        nbt
    }

    /// Moves the candidate's game time by `delta` ticks (FINAL §3.8, S10).
    pub const fn rebase(&mut self, delta: i64) {
        if let Some((_, tick)) = &mut self.candidate {
            crate::server::regions::clock::shift_stamp(tick, delta);
        }
    }

    /// [`Self::write_nbt`] with the candidate's game time as a world-clock value: its holder's
    /// clock is `lag` ticks behind the world clock (S10).
    #[must_use]
    pub fn write_world_nbt(&self, lag: i64) -> NbtCompound {
        let mut nbt = self.write_nbt();
        crate::server::regions::clock::shift_saved_long(
            &mut nbt,
            &["selector"],
            "tick",
            lag,
            |t| t >= 0,
        );
        nbt
    }

    /// Vanilla `VibrationSelector.addCandidate`.
    fn add_candidate(&mut self, vibration: VibrationInfo, time: i64) {
        if self.candidate.as_ref().is_none_or(|(previous, tick)| {
            *tick == time
                && (vibration.distance < previous.distance
                    || vibration.distance <= previous.distance
                        && frequency(vibration.event) > frequency(previous.event))
        }) {
            self.candidate = Some((vibration, time));
        }
    }
}

/// Where a vibration travels to, vanilla `PositionSource`.
pub enum VibrationDestination {
    Block(BlockPos),
    Entity { id: i32, eye_height: f32 },
}

impl VibrationDestination {
    pub(crate) fn particle_payload(&self, delay: i32) -> Result<Vec<u8>, WritingError> {
        let mut payload = Vec::new();
        match self {
            Self::Block(pos) => {
                VarInt(PositionSourceType::Block.to_id()).encode(&mut payload)?;
                payload.extend_from_slice(&pos.as_long().to_be_bytes());
            }
            Self::Entity { id, eye_height } => {
                VarInt(PositionSourceType::Entity.to_id()).encode(&mut payload)?;
                VarInt(*id).encode(&mut payload)?;
                payload.extend_from_slice(&eye_height.to_be_bytes());
            }
        }
        VarInt(delay).encode(&mut payload)?;
        Ok(payload)
    }
}

/// Vanilla `VibrationSystem.User`.
pub trait VibrationUser {
    fn vibration_data(&self) -> &Mutex<VibrationData>;

    fn vibration_radius(&self) -> i32;

    fn vibration_position(&self) -> Vector3<f64>;

    fn vibration_destination(&self) -> VibrationDestination;

    fn listenable_events(&self) -> &'static tag::Tag {
        &tag::GameEvent::MINECRAFT_VIBRATIONS
    }

    fn can_trigger_avoid_vibration(&self) -> bool {
        false
    }

    fn requires_adjacent_chunks_to_be_ticking(&self) -> bool {
        false
    }

    fn can_receive_vibration(
        &self,
        world: &World,
        pos: BlockPos,
        event: GameEvent,
        source: Option<&dyn EntityBase>,
    ) -> bool;

    fn on_receive_vibration(
        &self,
        world: &Arc<World>,
        event: GameEvent,
        pos: BlockPos,
        source: Option<&Arc<dyn EntityBase>>,
        projectile_owner: Option<&Arc<dyn EntityBase>>,
        distance: f32,
    );
}

fn lock(data: &Mutex<VibrationData>) -> std::sync::MutexGuard<'_, VibrationData> {
    data.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Vanilla `VibrationSystem.Listener.handleGameEvent`.
pub fn handle_game_event(
    user: &dyn VibrationUser,
    world: &World,
    event: GameEvent,
    context: &GameEventContext<'_>,
    source_position: Vector3<f64>,
) -> bool {
    if lock(user.vibration_data()).current.is_some() || !is_valid_vibration(user, event, context) {
        return false;
    }
    let destination = user.vibration_position();
    let refused = !user.can_receive_vibration(
        world,
        BlockPos::floored_v(source_position),
        event,
        context.source_entity,
    );
    let cancelled = world
        .weak_self()
        .and_then(|shared| shared.upgrade())
        .and_then(|shared| {
            world.plugin_event(|| {
                let mut received = BlockReceiveGameEvent::new(
                    BlockPos::floored_v(destination),
                    shared.clone(),
                    format!("minecraft:{}", event.name()),
                    context
                        .source_entity
                        .and_then(|source| shared.get_entity_by_id(source.get_entity().entity_id)),
                );
                received.cancelled = refused;
                received
            })
        })
        .map_or(refused, |received| received.cancelled);
    if cancelled || is_occluded(world, source_position, destination) {
        return false;
    }
    force_schedule(user, world, event, context.source_entity, source_position);
    true
}

/// Vanilla `VibrationSystem.Listener.forceScheduleVibration`.
pub fn force_schedule(
    user: &dyn VibrationUser,
    world: &World,
    event: GameEvent,
    source: Option<&dyn EntityBase>,
    origin: Vector3<f64>,
) {
    let vibration = VibrationInfo::new(event, origin, user.vibration_position(), source);
    lock(user.vibration_data()).add_candidate(vibration, world.get_world_age());
}

/// Vanilla `VibrationSystem.User.isValidVibration`, without the affected block state: see
/// `World::emit_block_game_event`.
fn is_valid_vibration(
    user: &dyn VibrationUser,
    event: GameEvent,
    context: &GameEventContext<'_>,
) -> bool {
    if !user.listenable_events().0.contains(&event.name()) {
        return false;
    }
    let Some(source) = context.source_entity else {
        return true;
    };
    if source.is_spectator() {
        return false;
    }
    if source.is_stepping_carefully()
        && tag::GameEvent::MINECRAFT_IGNORE_VIBRATIONS_SNEAKING
            .0
            .contains(&event.name())
    {
        if user.can_trigger_avoid_vibration()
            && let Some(player) = source.get_player()
        {
            player.trigger_advancement(AdvancementTrigger::AvoidVibration);
        }
        return false;
    }
    !source.dampens_vibrations()
}

fn is_occluded(world: &World, origin: Vector3<f64>, destination: Vector3<f64>) -> bool {
    let from = BlockPos::floored_v(origin).to_centered_f64();
    let to = BlockPos::floored_v(destination).to_centered_f64();
    BlockDirection::all().iter().all(|direction| {
        let nudged_source = from + direction.to_offset().to_f64() * f64::from(1.0e-5f32);
        pumpkin_world::clip::traverse_blocks(nudged_source, to, |pos| {
            world
                .get_block(pos)
                .has_tag(&tag::Block::MINECRAFT_OCCLUDES_VIBRATION_SIGNALS)
                .then_some(())
        })
        .is_some()
    })
}

/// Vanilla `VibrationSystem.Ticker.tick`.
pub fn tick(user: &dyn VibrationUser, world: &Arc<World>) {
    let received = {
        let mut data = lock(user.vibration_data());
        if data.current.is_none()
            && data
                .candidate
                .as_ref()
                .is_some_and(|(_, time)| *time < world.get_world_age())
            && let Some((event, _)) = data.candidate.take()
        {
            data.delay = event.distance.floor() as i32;
            send_particle(user, world, event.pos, data.delay);
            data.current = Some(event);
        }
        if data.reload_particle {
            if let Some(event) = &data.current {
                let initial = event.distance.floor() as i32;
                let alpha = 1.0 - f64::from(data.delay) / f64::from(initial);
                let pos = event.pos.lerp(&user.vibration_position(), alpha);
                if send_particle(user, world, pos, data.delay) {
                    data.reload_particle = false;
                }
            } else {
                data.reload_particle = false;
            }
        }
        if data.current.is_none() {
            return;
        }
        data.delay = (data.delay - 1).max(0);
        if data.delay > 0 {
            return;
        }
        data.current.clone()
    };
    let Some(received) = received else {
        return;
    };
    let origin = BlockPos::floored_v(received.pos);
    let destination = BlockPos::floored_v(user.vibration_position());
    if user.requires_adjacent_chunks_to_be_ticking()
        && !are_adjacent_chunks_ticking(world, &destination)
    {
        return;
    }
    let source = received.source.and_then(|id| world.get_entity_by_uuid(id));
    let projectile_owner = received
        .projectile_owner
        .and_then(|id| world.get_entity_by_uuid(id));
    user.on_receive_vibration(
        world,
        received.event,
        origin,
        source.as_ref(),
        projectile_owner.as_ref(),
        f64::from(origin.squared_distance(&destination)).sqrt() as f32,
    );
    lock(user.vibration_data()).current = None;
}

fn are_adjacent_chunks_ticking(world: &World, pos: &BlockPos) -> bool {
    let chunk = pos.chunk_position();
    (-1..=1).all(|x| {
        (-1..=1).all(|z| {
            world
                .level
                .is_chunk_loaded(&Vector2::new(chunk.x + x, chunk.y + z))
        })
    })
}

fn send_particle(user: &dyn VibrationUser, world: &World, pos: Vector3<f64>, delay: i32) -> bool {
    let Ok(payload) = user.vibration_destination().particle_payload(delay) else {
        return false;
    };
    let packet = CParticle::new(
        false,
        false,
        pos,
        Vector3::new(0.0, 0.0, 0.0),
        0.0,
        1,
        VarInt(i32::from(Particle::Vibration.to_id())),
        &payload,
    );
    let mut sent = false;
    for player in world.players.load().iter() {
        if player.position().squared_distance_to_vec(&pos)
            <= PARTICLE_SEND_DISTANCE * PARTICLE_SEND_DISTANCE
        {
            player.try_send_client_packet(&packet);
            sent = true;
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_destination_particle_matches_vanilla_stream_codec() -> Result<(), WritingError> {
        let destination = VibrationDestination::Entity {
            id: 300,
            eye_height: 0.36,
        };
        assert_eq!(
            destination.particle_payload(12)?,
            vec![1, 172, 2, 62, 184, 81, 236, 12]
        );
        Ok(())
    }

    #[test]
    fn the_nearer_then_the_higher_vibration_of_a_tick_wins() {
        let at = |x: f64, event| {
            VibrationInfo::new(event, Vector3::new(x, 0.0, 0.0), Vector3::default(), None)
        };
        let mut data = VibrationData::default();
        data.add_candidate(at(4.0, GameEvent::Step), 5);
        data.add_candidate(at(6.0, GameEvent::Explode), 5);
        data.add_candidate(at(4.0, GameEvent::BlockPlace), 5);
        data.add_candidate(at(1.0, GameEvent::Explode), 6);
        assert!(
            data.candidate
                .is_some_and(|(chosen, tick)| chosen.event == GameEvent::BlockPlace && tick == 5)
        );
    }

    #[test]
    fn strength_falls_with_the_distance() {
        assert_eq!(redstone_strength(0.0, 8), 15);
        assert_eq!(redstone_strength(1.0, 8), 14);
        assert_eq!(redstone_strength(8.0, 8), 1);
        assert_eq!(redstone_strength(1.0, 16), 15);
    }
}
