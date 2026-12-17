use pumpkin_data::translation;
use pumpkin_nbt::snbt::java_float;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::wrap_degrees;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::coordinates::block_pos::BlockPosArgumentType;
use crate::command::argument_types::coordinates::rotation::RotationArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::ResponseTracker;

const DESCRIPTION: &str = "Sets the spawn point for a player.";
const PERMISSION: &str = "minecraft:command.spawnpoint";

enum SpawnpointMode {
    SelfDefault,
    TargetsDefault,
    TargetsPos,
    TargetsPosRotation,
}

struct SpawnpointExecutor(SpawnpointMode);

impl CommandExecutor for SpawnpointExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = match self.0 {
            SpawnpointMode::SelfDefault => {
                let player = context.source.as_player_or_err()?;
                vec![player]
            }
            _ => EntityArgumentType::get_players(context, "targets")?,
        };

        let (pos, (pitch, yaw)) = match self.0 {
            SpawnpointMode::SelfDefault | SpawnpointMode::TargetsDefault => {
                let block_pos = BlockPos::floored_v(context.source.position);
                (block_pos, (0.0, 0.0))
            }
            SpawnpointMode::TargetsPos => {
                let block_pos = BlockPosArgumentType::get_spawnable_pos(context, "pos")?;
                (block_pos, (0.0, 0.0))
            }
            SpawnpointMode::TargetsPosRotation => {
                let block_pos = BlockPosArgumentType::get_spawnable_pos(context, "pos")?;
                let rot = RotationArgumentType::get(context, "rotation")?.rotation(&context.source);
                (block_pos, (rot.x, rot.y))
            }
        };

        let world = context.source.world();
        let (yaw, pitch) = (wrap_degrees(yaw), pitch.clamp(-90.0, 90.0));
        let mut tracker = ResponseTracker::new();
        for target in &targets {
            if target.set_respawn_point(world.dimension.clone(), pos, yaw, pitch, true, "COMMAND") {
                tracker.track(target.as_ref(), 1);
            }
        }

        Ok(tracker.send_feedback(
            &context.source,
            true,
            [
                translation::java::COMMANDS_SPAWNPOINT_SUCCESS_SINGLE,
                translation::java::COMMANDS_SPAWNPOINT_SUCCESS_MULTIPLE,
            ],
            |who| {
                vec![
                    TextComponent::text(pos.0.x.to_string()),
                    TextComponent::text(pos.0.y.to_string()),
                    TextComponent::text(pos.0.z.to_string()),
                    TextComponent::text(java_float(yaw)),
                    TextComponent::text(java_float(pitch)),
                    TextComponent::text(world.dimension.minecraft_name),
                    who,
                ]
            },
        ))
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("spawnpoint", DESCRIPTION)
            .requires(PERMISSION)
            .executes(SpawnpointExecutor(SpawnpointMode::SelfDefault))
            .then(
                argument("targets", EntityArgumentType::Players)
                    .executes(SpawnpointExecutor(SpawnpointMode::TargetsDefault))
                    .then(
                        argument("pos", BlockPosArgumentType)
                            .executes(SpawnpointExecutor(SpawnpointMode::TargetsPos))
                            .then(
                                argument("rotation", RotationArgumentType).executes(
                                    SpawnpointExecutor(SpawnpointMode::TargetsPosRotation),
                                ),
                            ),
                    ),
            ),
    );
}
