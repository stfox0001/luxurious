use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_data::translation;
use pumpkin_protocol::PositionFlag;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::{Axis, Vector3};
use pumpkin_util::math::wrap_degrees;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::coordinates::rotation::RotationArgumentType;
use crate::command::argument_types::coordinates::vec3::Vec3ArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::entity_anchor::{EntityAnchorArgumentType, EntityAnchorExt};
use crate::command::context::command_context::CommandContext;
use crate::command::context::command_source::CommandSource;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::look_at::{Facing, LookAt};
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::ResponseTracker;
use crate::entity::EntityBase;
use crate::plugin::api::events::player::player_teleport::TeleportCause;
use crate::world::World;

const DESCRIPTION: &str = "Teleports entities, including players.";
const PERMISSION: &str = "minecraft:command.teleport";

const ERROR_INVALID_POSITION: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_TELEPORT_INVALIDPOSITION,
    translation::java::COMMANDS_TELEPORT_INVALIDPOSITION,
);

/// What of the movement stays relative to the teleported entity, for x, y and z.
#[derive(Clone, Copy, Default)]
struct Relatives {
    position: [bool; 3],
    yaw: bool,
    pitch: bool,
}

impl Relatives {
    fn flags(self, is_same_world: bool) -> Vec<PositionFlag> {
        let [x, y, z] = self.position;
        [
            (x && is_same_world, PositionFlag::X),
            (y && is_same_world, PositionFlag::Y),
            (z && is_same_world, PositionFlag::Z),
            (self.yaw, PositionFlag::YRot),
            (self.pitch, PositionFlag::XRot),
            (x, PositionFlag::DeltaX),
            (y, PositionFlag::DeltaY),
            (z, PositionFlag::DeltaZ),
        ]
        .into_iter()
        .filter_map(|(is_relative, flag)| is_relative.then_some(flag))
        .collect()
    }
}

struct Destination {
    world: Arc<World>,
    position: Vector3<f64>,
    /// Yaw and pitch; the entity keeps its own without them.
    rotation: Option<(f32, f32)>,
    look_at: Option<LookAt>,
    relatives: Relatives,
}

impl Destination {
    fn check(&self) -> Result<(), CommandSyntaxError> {
        if World::is_valid(BlockPos(self.position.floor_to_i32())) {
            Ok(())
        } else {
            Err(ERROR_INVALID_POSITION.create_without_context())
        }
    }

    /// Vanilla `performTeleport`.
    fn teleport(&self, source: &CommandSource, target: &Arc<dyn EntityBase>) {
        let entity = target.get_entity();
        let is_same_world = Arc::ptr_eq(&entity.world.load(), &self.world);
        let own = (entity.yaw.load(), entity.pitch.load());
        let (yaw, pitch) = self.rotation.unwrap_or(own);
        let turn = |value: f32, own: f32, is_relative: bool| {
            if is_relative {
                own + wrap_degrees(value - own)
            } else {
                wrap_degrees(value)
            }
        };
        let mut yaw = turn(yaw, own.0, self.relatives.yaw);
        let mut pitch = turn(pitch, own.1, self.relatives.pitch).clamp(-90.0, 90.0);
        if !is_same_world && let Some(look_at) = &self.look_at {
            let eyes = source
                .entity_anchor
                .transform_position(self.position, entity);
            (yaw, pitch) = look_at.rotation(&eyes);
        }

        let velocity = entity.velocity.load();
        let is_teleported = target.get_player().map_or_else(
            || {
                target.teleport_with_cause(
                    self.position,
                    Some(yaw),
                    Some(pitch),
                    self.world.clone(),
                    TeleportCause::Command,
                )
            },
            |player| {
                if player.camera_target_id.load().is_some() {
                    player.reset_camera();
                }
                player.teleport_relatively(
                    self.position,
                    yaw,
                    pitch,
                    &self.world,
                    self.relatives.flags(is_same_world),
                )
            },
        );
        if !is_teleported {
            return;
        }
        if is_same_world && let Some(look_at) = &self.look_at {
            look_at.perform(source, target.as_ref());
        }
        let [x, y, z] = self.relatives.position;
        let keep = |value: f64, is_kept: bool| if is_kept { value } else { 0.0 };
        let is_gliding = entity.is_fall_flying();
        entity.velocity.store(Vector3::new(
            keep(velocity.x, x),
            keep(velocity.y, y && is_gliding),
            keep(velocity.z, z),
        ));
        if !is_gliding {
            entity.on_ground.store(true, Ordering::SeqCst);
        }
        if let Some(mob) = target.get_mob() {
            mob.get_mob_entity().steered().navigator().stop();
        }
    }
}

fn targets(
    context: &CommandContext,
    is_self: bool,
) -> Result<Vec<Arc<dyn EntityBase>>, CommandSyntaxError> {
    if is_self {
        Ok(vec![context.source.entity_or_err()?])
    } else {
        EntityArgumentType::get_entities(context, "targets")
    }
}

fn perform(
    context: &CommandContext,
    targets: &[Arc<dyn EntityBase>],
    destination: &Destination,
    keys: [&'static str; 2],
    destination_name: Vec<TextComponent>,
) -> CommandExecutorResult {
    destination.check()?;
    let mut tracker = ResponseTracker::new();
    for target in targets {
        destination.teleport(&context.source, target);
        tracker.track(target.as_ref(), 1);
    }
    Ok(tracker.send_feedback(&context.source, true, keys, |who| {
        let mut arguments = vec![who];
        arguments.extend(destination_name);
        arguments
    }))
}

struct ToEntityExecutor {
    is_self: bool,
}

impl CommandExecutor for ToEntityExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = targets(context, self.is_self)?;
        let destination = EntityArgumentType::get_entity(context, "destination")?;
        let entity = destination.get_entity();
        perform(
            context,
            &targets,
            &Destination {
                world: entity.world.load_full(),
                position: entity.pos.load(),
                rotation: Some((entity.yaw.load(), entity.pitch.load())),
                look_at: None,
                relatives: Relatives::default(),
            },
            [
                translation::java::COMMANDS_TELEPORT_SUCCESS_ENTITY_SINGLE,
                translation::java::COMMANDS_TELEPORT_SUCCESS_ENTITY_MULTIPLE,
            ],
            vec![destination.get_display_name()],
        )
    }
}

struct ToPositionExecutor {
    is_self: bool,
    facing: Facing,
}

impl CommandExecutor for ToPositionExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = targets(context, self.is_self)?;
        let source = &context.source;
        let coordinates = Vec3ArgumentType::get_coordinates(context, "location")?;
        let position = coordinates.resolve(source);
        let mut relatives = Relatives {
            position: [Axis::X, Axis::Y, Axis::Z].map(|axis| coordinates.is_relative(axis)),
            yaw: true,
            pitch: true,
        };
        let rotation = if matches!(self.facing, Facing::Rotation) {
            let coordinates = RotationArgumentType::get(context, "rotation")?;
            relatives.yaw = coordinates.is_relative(Axis::Y);
            relatives.pitch = coordinates.is_relative(Axis::X);
            let rotation = coordinates.rotation(source);
            Some((rotation.y, rotation.x))
        } else {
            None
        };
        perform(
            context,
            &targets,
            &Destination {
                world: source.world().clone(),
                position,
                rotation,
                look_at: self.facing.look_at(context)?,
                relatives,
            },
            [
                translation::java::COMMANDS_TELEPORT_SUCCESS_LOCATION_SINGLE,
                translation::java::COMMANDS_TELEPORT_SUCCESS_LOCATION_MULTIPLE,
            ],
            [position.x, position.y, position.z]
                .map(|value| TextComponent::text(format!("{value:.6}")))
                .into(),
        )
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let to_position = |facing| ToPositionExecutor {
        is_self: false,
        facing,
    };
    let cmd = command("teleport", DESCRIPTION)
        .requires(PERMISSION)
        .then(
            argument("location", Vec3ArgumentType::Default).executes(ToPositionExecutor {
                is_self: true,
                facing: Facing::None,
            }),
        )
        .then(
            argument("destination", EntityArgumentType::Entity)
                .executes(ToEntityExecutor { is_self: true }),
        )
        .then(
            argument("targets", EntityArgumentType::Entities)
                .then(
                    argument("location", Vec3ArgumentType::Default)
                        .executes(to_position(Facing::None))
                        .then(
                            argument("rotation", RotationArgumentType)
                                .executes(to_position(Facing::Rotation)),
                        )
                        .then(
                            literal("facing")
                                .then(
                                    literal("entity").then(
                                        argument("facingEntity", EntityArgumentType::Entity)
                                            .executes(to_position(Facing::Entity {
                                                has_anchor: false,
                                            }))
                                            .then(
                                                argument("facingAnchor", EntityAnchorArgumentType)
                                                    .executes(to_position(Facing::Entity {
                                                        has_anchor: true,
                                                    })),
                                            ),
                                    ),
                                )
                                .then(
                                    argument("facingLocation", Vec3ArgumentType::Default)
                                        .executes(to_position(Facing::Position)),
                                ),
                        ),
                )
                .then(
                    argument("destination", EntityArgumentType::Entity)
                        .executes(ToEntityExecutor { is_self: false }),
                ),
        );

    dispatcher.register_with_aliases(cmd, &["tp"]);
}
