use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::vector3::Axis;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::coordinates::rotation::RotationArgumentType;
use crate::command::argument_types::coordinates::vec3::Vec3ArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::entity_anchor::EntityAnchorArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::look_at::Facing;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};

const DESCRIPTION: &str = "Changes the rotation of an entity.";
const PERMISSION: &str = "minecraft:command.rotate";

struct RotateExecutor(Facing);

impl CommandExecutor for RotateExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let target = EntityArgumentType::get_entity(context, "target")?;
        let source = &context.source;
        if let Some(look_at) = self.0.look_at(context)? {
            look_at.perform(source, target.as_ref());
        } else {
            let coordinates = RotationArgumentType::get(context, "rotation")?;
            let rotation = coordinates.rotation(source);
            let relatives = [Axis::Y, Axis::X].map(|axis| coordinates.is_relative(axis));
            if let Some(player) = target.get_player() {
                player.rotate(rotation.y, rotation.x, relatives);
            } else {
                target.get_entity().set_rotation(rotation.y, rotation.x);
            }
        }
        source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_ROTATE_SUCCESS,
                translation::java::COMMANDS_ROTATE_SUCCESS,
                [target.get_display_name()],
            ),
            true,
        );
        Ok(1)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("rotate", DESCRIPTION).requires(PERMISSION).then(
            argument("target", EntityArgumentType::Entity)
                .then(
                    argument("rotation", RotationArgumentType)
                        .executes(RotateExecutor(Facing::Rotation)),
                )
                .then(
                    literal("facing")
                        .then(
                            literal("entity").then(
                                argument("facingEntity", EntityArgumentType::Entity)
                                    .executes(RotateExecutor(Facing::Entity { has_anchor: false }))
                                    .then(
                                        argument("facingAnchor", EntityAnchorArgumentType)
                                            .executes(RotateExecutor(Facing::Entity {
                                                has_anchor: true,
                                            })),
                                    ),
                            ),
                        )
                        .then(
                            argument("facingLocation", Vec3ArgumentType::Default)
                                .executes(RotateExecutor(Facing::Position)),
                        ),
                ),
        ),
    );
}
