use std::io::Write;

use crate::ser::NetworkWriteExt;
use crate::{ClientPacket, VarInt, WritingError};
use pumpkin_data::packet::clientbound::play::WAYPOINT;
use pumpkin_macros::java_packet;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::version::JavaMinecraftVersion;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum WaypointOperation {
    Track = 0,
    Untrack = 1,
    Update = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WaypointTarget {
    Empty,
    Position(BlockPos),
    Chunk(Vector2<i32>),
    /// In radians.
    Azimuth(f32),
}

#[derive(Clone, Debug, Default)]
pub struct WaypointIcon<'a> {
    /// The id of the style, the default one if missing.
    pub style: Option<&'a str>,
    /// The client takes a color by the identifier if missing.
    pub color: Option<i32>,
}

impl WaypointIcon<'_> {
    pub const DEFAULT_STYLE: &'static str = "minecraft:default";
}

/// What the locator bar of the client shows.
#[java_packet(WAYPOINT)]
pub struct CWaypoint<'a> {
    pub operation: WaypointOperation,
    pub identifier: Uuid,
    pub icon: WaypointIcon<'a>,
    pub target: WaypointTarget,
}

impl CWaypoint<'_> {
    #[must_use]
    pub fn remove(identifier: Uuid) -> Self {
        Self {
            operation: WaypointOperation::Untrack,
            identifier,
            icon: WaypointIcon::default(),
            target: WaypointTarget::Empty,
        }
    }
}

impl ClientPacket for CWaypoint<'_> {
    fn write_packet_data(
        &self,
        mut write: impl Write,
        _version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        write.write_var_int(&VarInt(self.operation as i32))?;
        // A UUID, not a name.
        write.write_bool(true)?;
        write.write_uuid(&self.identifier)?;

        write.write_string(self.icon.style.unwrap_or(WaypointIcon::DEFAULT_STYLE))?;
        write.write_bool(self.icon.color.is_some())?;
        if let Some(color) = self.icon.color {
            let [_, rgb @ ..] = color.to_be_bytes();
            write.write_slice(&rgb)?;
        }

        match &self.target {
            WaypointTarget::Empty => write.write_var_int(&VarInt(0)),
            WaypointTarget::Position(pos) => {
                write.write_var_int(&VarInt(1))?;
                write.write_var_int(&VarInt(pos.0.x))?;
                write.write_var_int(&VarInt(pos.0.y))?;
                write.write_var_int(&VarInt(pos.0.z))
            }
            WaypointTarget::Chunk(pos) => {
                write.write_var_int(&VarInt(2))?;
                write.write_var_int(&VarInt(pos.x))?;
                write.write_var_int(&VarInt(pos.y))
            }
            WaypointTarget::Azimuth(angle) => {
                write.write_var_int(&VarInt(3))?;
                write.write_f32_be(*angle)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_and_chunk_are_written_like_vanilla() {
        let packet = CWaypoint {
            operation: WaypointOperation::Update,
            identifier: Uuid::nil(),
            icon: WaypointIcon {
                style: Some("a:b"),
                color: Some(0x01_02_03),
            },
            target: WaypointTarget::Chunk(Vector2::new(5, 6)),
        };
        let mut data = Vec::new();
        packet
            .write_packet_data(&mut data, &JavaMinecraftVersion::V_1_21_11)
            .unwrap();
        let mut expected = vec![2, 1];
        expected.extend([0; 16]);
        expected.extend([3, b'a', b':', b'b', 1, 1, 2, 3, 2, 5, 6]);
        assert_eq!(data, expected);
    }
}
