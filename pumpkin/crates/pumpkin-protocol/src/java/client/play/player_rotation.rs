use pumpkin_data::packet::clientbound::play::PLAYER_ROTATION;
use pumpkin_macros::java_packet;

use crate::{ClientPacket, ser::NetworkWriteExt};
use pumpkin_util::version::JavaMinecraftVersion;

#[java_packet(PLAYER_ROTATION)]
pub struct CPlayerRotation {
    pub yaw: f32,
    pub pitch: f32,
}

impl CPlayerRotation {
    #[must_use]
    pub const fn new(yaw: f32, pitch: f32) -> Self {
        Self { yaw, pitch }
    }
}

impl ClientPacket for CPlayerRotation {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        write.write_f32_be(self.yaw)?;
        if *version >= JavaMinecraftVersion::V_1_21_9 {
            write.write_bool(false)?;
        }
        write.write_f32_be(self.pitch)?;
        if *version >= JavaMinecraftVersion::V_1_21_9 {
            write.write_bool(false)?;
        }
        Ok(())
    }
}

/// [`CPlayerRotation`] with values that may be relative to the rotation the client has.
#[java_packet(PLAYER_ROTATION)]
pub struct CRotatePlayer {
    pub yaw: f32,
    pub is_yaw_relative: bool,
    pub pitch: f32,
    pub is_pitch_relative: bool,
}

impl ClientPacket for CRotatePlayer {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        _version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        write.write_f32_be(self.yaw)?;
        write.write_bool(self.is_yaw_relative)?;
        write.write_f32_be(self.pitch)?;
        write.write_bool(self.is_pitch_relative)
    }
}
