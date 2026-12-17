use std::sync::Arc;

use pumpkin_protocol::java::client::play::CPlayerLookAt;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::wrap_degrees;

use crate::command::argument_types::coordinates::vec3::Vec3ArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::entity_anchor::{
    EntityAnchor, EntityAnchorArgumentType, EntityAnchorExt,
};
use crate::command::context::command_context::CommandContext;
use crate::command::context::command_source::CommandSource;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::entity::EntityBase;
use crate::net::ClientPlatform;

/// Which rotation `/rotate` and `/teleport` read from their arguments.
#[derive(Clone, Copy)]
pub enum Facing {
    None,
    Rotation,
    Position,
    Entity { has_anchor: bool },
}

impl Facing {
    pub fn look_at(self, context: &CommandContext) -> Result<Option<LookAt>, CommandSyntaxError> {
        Ok(match self {
            Self::None | Self::Rotation => None,
            Self::Position => Some(LookAt::Position(
                Vec3ArgumentType::get_coordinates(context, "facingLocation")?
                    .resolve(&context.source),
            )),
            Self::Entity { has_anchor } => Some(LookAt::Entity(
                EntityArgumentType::get_entity(context, "facingEntity")?,
                if has_anchor {
                    EntityAnchorArgumentType::get(context, "facingAnchor")?
                } else {
                    EntityAnchor::Feet
                },
            )),
        })
    }
}

/// Vanilla `LookAt`.
pub enum LookAt {
    Position(Vector3<f64>),
    Entity(Arc<dyn EntityBase>, EntityAnchor),
}

impl LookAt {
    fn target(&self) -> Vector3<f64> {
        match self {
            Self::Position(position) => *position,
            Self::Entity(entity, anchor) => anchor.position_at_entity(entity.get_entity()),
        }
    }

    /// The yaw and pitch from a position to the target.
    #[must_use]
    pub fn rotation(&self, from: &Vector3<f64>) -> (f32, f32) {
        rotation_towards(&self.target().sub(from))
    }

    /// Turns the entity without a teleport.
    pub fn perform(&self, source: &CommandSource, entity: &dyn EntityBase) {
        let anchor = source.entity_anchor;
        let base = entity.get_entity();
        let (yaw, pitch) = self.rotation(&anchor.position_at_entity(base));
        base.set_rotation(yaw, pitch);
        let Some(player) = entity.get_player() else {
            return;
        };
        if let ClientPlatform::Bedrock(client) = player.client.as_ref() {
            player.send_bedrock_teleport(client);
            return;
        }
        let id = |anchor| i32::from(matches!(anchor, EntityAnchor::Eyes)).into();
        let Vector3 { x, y, z } = self.target();
        player.try_send_client_packet(&match self {
            Self::Position(_) => CPlayerLookAt::at_position(id(anchor), x, y, z),
            Self::Entity(entity, to_anchor) => CPlayerLookAt::at_entity(
                id(anchor),
                x,
                y,
                z,
                entity.get_entity().entity_id.into(),
                id(*to_anchor),
            ),
        });
    }
}

fn rotation_towards(delta: &Vector3<f64>) -> (f32, f32) {
    let yaw = delta.z.atan2(delta.x).to_degrees() as f32 - 90.0;
    let pitch = -delta.y.atan2(delta.x.hypot(delta.z)).to_degrees();
    (wrap_degrees(yaw), wrap_degrees(pitch as f32))
}

#[cfg(test)]
mod tests {
    use pumpkin_util::math::vector3::Vector3;

    use super::rotation_towards;

    #[test]
    fn the_rotation_points_at_the_target() {
        for (delta, rotation) in [
            ((0.0, 0.0, 1.0), (0.0, 0.0)),
            ((-1.0, 0.0, 0.0), (90.0, 0.0)),
            ((1.0, 1.0, 0.0), (-90.0, -45.0)),
            ((0.0, -1.0, 0.0), (-90.0, 90.0)),
        ] {
            let (yaw, pitch) = rotation_towards(&Vector3::new(delta.0, delta.1, delta.2));
            assert!((yaw - rotation.0).abs() < 1e-4 && (pitch - rotation.1).abs() < 1e-4);
        }
    }
}
