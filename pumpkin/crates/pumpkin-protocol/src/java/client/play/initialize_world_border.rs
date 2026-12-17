use pumpkin_data::packet::clientbound::play::INITIALIZE_BORDER;
use pumpkin_macros::java_packet;

use crate::ClientPacket;
use crate::ser::NetworkWriteExt;
use crate::{VarInt, codec::var_long::VarLong};
use pumpkin_util::version::JavaMinecraftVersion;

/// Fully initializes the world border for the client.
///
/// This packet is sent when a player joins the world or changes dimensions.
/// It synchronizes the current position, size, and all warning parameters
/// to ensure the client-side visual barrier matches the server's authority.
#[java_packet(INITIALIZE_BORDER)]
pub struct CInitializeWorldBorder {
    /// The X coordinate of the center of the world border.
    pub x: f64,
    /// The Z coordinate of the center of the world border.
    pub z: f64,
    /// The diameter the border is moving from.
    pub old_diameter: f64,
    /// The diameter the border is moving toward.
    pub new_diameter: f64,
    /// The time in ticks it will take to reach `new_diameter`.
    pub speed: VarLong,
    /// The maximum distance a player can be teleported by a portal
    /// before the border prevents the teleport.
    pub portal_teleport_boundary: VarInt,
    /// Distance in blocks from the border where the screen starts to tint red.
    pub warning_blocks: VarInt,
    /// Time in ticks that a player must be on a collision course with
    /// the border before the warning tint appears.
    pub warning_time: VarInt,
}

impl CInitializeWorldBorder {
    #[expect(clippy::too_many_arguments)]
    #[must_use]
    pub const fn new(
        x: f64,
        z: f64,
        old_diameter: f64,
        new_diameter: f64,
        speed: VarLong,
        portal_teleport_boundary: VarInt,
        warning_blocks: VarInt,
        warning_time: VarInt,
    ) -> Self {
        Self {
            x,
            z,
            old_diameter,
            new_diameter,
            speed,
            portal_teleport_boundary,
            warning_blocks,
            warning_time,
        }
    }
}

/// Clients before 1.21.11 count in milliseconds.
pub(super) fn border_lerp_time(ticks: VarLong, version: JavaMinecraftVersion) -> VarLong {
    if version >= JavaMinecraftVersion::V_1_21_11 {
        ticks
    } else {
        VarLong(ticks.0.saturating_mul(50))
    }
}

/// Clients before 1.21.11 count in seconds.
pub(super) fn border_warning_time(ticks: VarInt, version: JavaMinecraftVersion) -> VarInt {
    if version >= JavaMinecraftVersion::V_1_21_11 {
        ticks
    } else {
        VarInt(ticks.0 / 20)
    }
}

impl ClientPacket for CInitializeWorldBorder {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        write.write_f64_be(self.x)?;
        write.write_f64_be(self.z)?;
        write.write_f64_be(self.old_diameter)?;
        write.write_f64_be(self.new_diameter)?;
        write.write_var_long(&border_lerp_time(self.speed, *version))?;
        write.write_var_int(&self.portal_teleport_boundary)?;
        write.write_var_int(&self.warning_blocks)?;
        write.write_var_int(&border_warning_time(self.warning_time, *version))?;
        Ok(())
    }
}
