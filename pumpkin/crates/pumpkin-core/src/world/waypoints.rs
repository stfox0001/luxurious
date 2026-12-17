use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pumpkin_data::attributes::Attributes;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::{
    CWaypoint, WaypointIcon, WaypointOperation, WaypointTarget,
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::color::NamedColor;
use pumpkin_util::version::JavaMinecraftVersion;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use super::World;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};

const REALLY_FAR_DISTANCE: f64 = 332.0;
const MIN_ANGLE_CHANGE: f32 = 0.008_726_646;
const BLACK_TEAM_COLOR: i32 = 0x30_30_30;

/// How an entity looks on the locator bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocatorBarIcon {
    /// The default style without one.
    pub style: Option<String>,
    pub color: Option<i32>,
}

impl LocatorBarIcon {
    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        Self {
            style: nbt
                .get_string("style")
                .filter(|style| *style != WaypointIcon::DEFAULT_STYLE)
                .map(ToString::to_string),
            color: nbt.get_int("color"),
        }
    }

    /// `None` if there is nothing to save.
    #[must_use]
    pub fn to_nbt(&self) -> Option<NbtCompound> {
        if *self == Self::default() {
            return None;
        }
        let mut nbt = NbtCompound::new();
        let style = self.style.as_deref().unwrap_or(WaypointIcon::DEFAULT_STYLE);
        nbt.put_string("style", style.to_owned());
        if let Some(color) = self.color {
            nbt.put_int("color", color);
        }
        Some(nbt)
    }
}

/// Vanilla `ServerWaypointManager`: which entities the locator bars of the players show.
#[derive(Default)]
pub struct WaypointManager {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Other living entities than players that transmit.
    mobs: FxHashSet<i32>,
    /// For each receiving player the entities it knows of.
    connections: FxHashMap<Uuid, FxHashMap<Uuid, Connection>>,
}

struct Connection {
    target: WaypointTarget,
    icon: LocatorBarIcon,
}

struct Source {
    uuid: Uuid,
    entity_id: i32,
    position: Vector3<f64>,
    block_pos: BlockPos,
    range: f64,
    icon: LocatorBarIcon,
}

impl Source {
    fn new(entity: &dyn EntityBase) -> Option<Self> {
        let range = transmit_range(entity);
        let base = entity.get_entity();
        if range <= 0.0 || entity.is_spectator() || base.is_removed() {
            return None;
        }
        let mut icon = entity
            .get_living_entity()?
            .locator_bar_icon
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if icon.color.is_none() {
            icon.color = entity
                .get_team()
                .and_then(|team| team.color)
                .map(team_color);
        }
        Some(Self {
            uuid: base.entity_uuid,
            entity_id: base.entity_id,
            position: base.pos.load(),
            block_pos: base.block_pos.load(),
            range,
            icon,
        })
    }

    /// What the receiver should know, given what it knows.
    fn target(
        &self,
        receiver: &Receiver,
        known: Option<&WaypointTarget>,
    ) -> Option<WaypointTarget> {
        if receiver.is_ignored_by(self) {
            return None;
        }
        let distance = self
            .position
            .squared_distance_to_vec(&receiver.position)
            .sqrt();
        let chunk = self.block_pos.chunk_position();
        let is_chunk_visible = receiver.sees_chunk(chunk);
        let stays_position = matches!(known, Some(WaypointTarget::Position(last))
            if last.manhattan_distance(self.block_pos) <= 1);
        if stays_position || (distance <= REALLY_FAR_DISTANCE && is_chunk_visible) {
            return Some(WaypointTarget::Position(self.block_pos));
        }
        let stays_chunk = matches!(known, Some(WaypointTarget::Chunk(last))
            if (last.x - chunk.x).abs().max((last.y - chunk.y).abs()) <= 1
                && !receiver.sees_chunk(*last));
        if stays_chunk || distance <= REALLY_FAR_DISTANCE {
            return Some(WaypointTarget::Chunk(chunk));
        }
        let delta = receiver.position.sub(&self.position);
        let angle = delta.x.atan2(-delta.z) as f32;
        Some(match known {
            Some(WaypointTarget::Azimuth(last)) if (angle - last).abs() <= MIN_ANGLE_CHANGE => {
                WaypointTarget::Azimuth(*last)
            }
            _ => WaypointTarget::Azimuth(angle),
        })
    }
}

struct Receiver<'a> {
    player: &'a Player,
    position: Vector3<f64>,
    range: f64,
    is_spectator: bool,
    vehicles: Vec<i32>,
}

impl<'a> Receiver<'a> {
    fn new(player: &'a Player) -> Option<Self> {
        if player.client.java_version() < JavaMinecraftVersion::V_1_21_6 {
            return None;
        }
        let range = player
            .living_entity
            .get_attribute_value(&Attributes::WAYPOINT_RECEIVE_RANGE);
        let mut vehicles = Vec::new();
        let mut vehicle = player.get_entity().get_vehicle();
        while let Some(entity) = vehicle {
            vehicles.push(entity.get_entity().entity_id);
            vehicle = entity.get_entity().get_vehicle();
        }
        (range > 0.0).then(|| Self {
            player,
            position: player.position(),
            range,
            is_spectator: player.is_spectator(),
            vehicles,
        })
    }

    /// Vanilla `doesSourceIgnoreReceiver`.
    fn is_ignored_by(&self, source: &Source) -> bool {
        if !self.player.can_see(&source.uuid) {
            return true;
        }
        if self.is_spectator {
            return false;
        }
        let range = source.range.min(self.range);
        self.vehicles.contains(&source.entity_id)
            || source.position.squared_distance_to_vec(&self.position) >= range * range
    }

    fn sees_chunk(&self, chunk: Vector2<i32>) -> bool {
        self.player
            .chunk_sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_chunk_sent(&chunk)
    }

    fn send(&self, operation: WaypointOperation, uuid: Uuid, connection: &Connection) {
        self.player.try_send_client_packet(&CWaypoint {
            operation,
            identifier: uuid,
            icon: WaypointIcon {
                style: connection.icon.style.as_deref(),
                color: connection.icon.color,
            },
            target: connection.target.clone(),
        });
    }

    fn update(&self, sources: &[Source], connections: &mut FxHashMap<Uuid, Connection>) {
        let mut missing: FxHashSet<Uuid> = connections.keys().copied().collect();
        for source in sources {
            if source.uuid == self.player.gameprofile.id {
                continue;
            }
            let known = connections.get(&source.uuid);
            let Some(target) = source.target(self, known.map(|known| &known.target)) else {
                continue;
            };
            missing.remove(&source.uuid);
            let operation = match known {
                Some(known) if known.icon == source.icon => {
                    if known.target == target {
                        continue;
                    }
                    if std::mem::discriminant(&known.target) == std::mem::discriminant(&target) {
                        WaypointOperation::Update
                    } else {
                        WaypointOperation::Track
                    }
                }
                _ => WaypointOperation::Track,
            };
            let connection = Connection {
                target,
                icon: source.icon.clone(),
            };
            self.send(operation, source.uuid, &connection);
            connections.insert(source.uuid, connection);
        }
        for uuid in missing {
            connections.remove(&uuid);
            self.player.try_send_client_packet(&CWaypoint::remove(uuid));
        }
    }
}

const fn team_color(color: NamedColor) -> i32 {
    if matches!(color, NamedColor::Black) {
        return BLACK_TEAM_COLOR;
    }
    let rgb = color.to_rgb();
    i32::from_be_bytes([0, rgb.red, rgb.green, rgb.blue])
}

/// Sneaking players do not transmit.
fn transmit_range(entity: &dyn EntityBase) -> f64 {
    if entity.get_player().is_some() && entity.get_entity().is_sneaking() {
        return 0.0;
    }
    entity.get_living_entity().map_or(0.0, |living| {
        living.get_attribute_value(&Attributes::WAYPOINT_TRANSMIT_RANGE)
    })
}

impl WaypointManager {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// To call for living entities other than players whose transmit range changed.
    pub fn update_mob(&self, entity: &Entity, range: f64) {
        let mut state = self.state();
        if range > 0.0 {
            state.mobs.insert(entity.entity_id);
        } else {
            state.mobs.remove(&entity.entity_id);
        }
    }

    /// The transmitting entities of the world.
    pub fn transmitters(&self, world: &World) -> Vec<Arc<dyn EntityBase>> {
        let mobs = self.state().mobs.clone();
        let players = world.players.load();
        players
            .iter()
            .map(|player| player.clone() as Arc<dyn EntityBase>)
            .chain(mobs.into_iter().filter_map(|id| world.get_entity_by_id(id)))
            .filter(|entity| transmit_range(entity.as_ref()) > 0.0)
            .collect()
    }

    /// To call before the player gets another world, whose manager starts anew.
    pub fn remove_player(&self, world: &World, player: &Player) {
        let uuid = player.gameprofile.id;
        let mut state = self.state();
        for source in state.connections.remove(&uuid).unwrap_or_default().keys() {
            player.try_send_client_packet(&CWaypoint::remove(*source));
        }
        for receiver in world.players.load().iter() {
            if let Some(connections) = state.connections.get_mut(&receiver.gameprofile.id)
                && connections.remove(&uuid).is_some()
            {
                receiver.try_send_client_packet(&CWaypoint::remove(uuid));
            }
        }
    }

    pub fn tick(&self, world: &World) {
        let players = world.players.load();
        let mut state = self.state();
        if state.connections.is_empty() && state.mobs.is_empty() && players.len() < 2 {
            return;
        }
        let mut sources = Vec::new();
        if world.level_info.load().game_rules.locator_bar {
            sources.extend(players.iter().filter_map(|p| Source::new(p.as_ref())));
            state.mobs.retain(|id| {
                let Some(entity) = world.get_entity_by_id(*id) else {
                    return false;
                };
                sources.extend(Source::new(entity.as_ref()));
                true
            });
        }
        for player in players.iter() {
            let uuid = player.gameprofile.id;
            let Some(receiver) = Receiver::new(player) else {
                for source in state.connections.remove(&uuid).unwrap_or_default().keys() {
                    player.try_send_client_packet(&CWaypoint::remove(*source));
                }
                continue;
            };
            let mut connections = state.connections.remove(&uuid).unwrap_or_default();
            receiver.update(&sources, &mut connections);
            if !connections.is_empty() {
                state.connections.insert(uuid, connections);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LocatorBarIcon;

    #[test]
    fn only_changed_icons_are_saved() {
        assert_eq!(LocatorBarIcon::default().to_nbt(), None);
        for icon in [
            LocatorBarIcon {
                style: Some("minecraft:bowtie".to_owned()),
                color: None,
            },
            LocatorBarIcon {
                style: None,
                color: Some(0xFF_00_00),
            },
        ] {
            let nbt = icon.to_nbt().unwrap();
            assert_eq!(LocatorBarIcon::from_nbt(&nbt), icon);
        }
    }
}
