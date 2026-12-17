use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::coordinates::block_pos::{
    BlockPosArgumentType, NOT_LOADED_ERROR_TYPE,
};
use crate::command::argument_types::resource_key::{BIOME_REGISTRY, ResourceKeyArgument};
use crate::command::argument_types::resource_or_tag::{ResourceOrTag, ResourceOrTagArgument};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::net::java::chunk_data::CChunkData;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use std::sync::atomic::Ordering;

const DESCRIPTION: &str = "Changes biomes of an area.";
const PERMISSION: &str = "minecraft:command.fillbiome";

static ERROR_TOOBIG: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_FILLBIOME_TOOBIG,
    translation::java::COMMANDS_FILLBIOME_TOOBIG,
);

static ERROR_NO_CHANGES: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_FILLBIOME_NO_CHANGES,
    translation::java::COMMANDS_FILLBIOME_NO_CHANGES,
);

struct FillBiomeExecutor {
    has_replace: bool,
}

impl CommandExecutor for FillBiomeExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let from = BlockPosArgumentType::get_loaded_block_pos(context, "from")?;
        let to = BlockPosArgumentType::get_loaded_block_pos(context, "to")?;
        let world = context.world().clone();

        // Corners in cells of 4 blocks.
        let cells = |axis: fn(&BlockPos) -> i32| {
            let (a, b) = (axis(&from) >> 2, axis(&to) >> 2);
            (a.min(b), a.max(b))
        };
        let (min_x, max_x) = cells(|pos| pos.0.x);
        let (min_y, max_y) = cells(|pos| pos.0.y);
        let (min_z, max_z) = cells(|pos| pos.0.z);
        let span = |min: i32, max: i32| i64::from(max - min) * 4 + 1;
        let volume = span(min_x, max_x) * span(min_y, max_y) * span(min_z, max_z);
        let limit = world.level_info.load().game_rules.max_block_modifications;
        if volume > limit {
            return Err(ERROR_TOOBIG.create_without_context(
                TextComponent::text(limit.to_string()),
                TextComponent::text(volume.to_string()),
            ));
        }

        let chunks: Vec<Vector2<i32>> = (min_z >> 2..=max_z >> 2)
            .flat_map(|z| (min_x >> 2..=max_x >> 2).map(move |x| Vector2::new(x, z)))
            .collect();
        if chunks.iter().any(|pos| !world.level.is_chunk_loaded(pos)) {
            return Err(NOT_LOADED_ERROR_TYPE.create_without_context());
        }

        let target_biome = ResourceKeyArgument::get_biome(context, "biome")?;

        let replace_biomes = if self.has_replace {
            Some(context.get_argument::<ResourceOrTag>("filter")?.biome_ids())
        } else {
            None
        };

        let target_biome_id = target_biome.id;
        let mut changed_count = 0;
        for chunk_pos in chunks {
            let in_chunk = |chunk: i32, min: i32, max: i32| {
                (chunk << 2).max(min)..=((chunk << 2) + 3).min(max)
            };
            let changed = world.level.read_chunk_sync(&chunk_pos, |chunk| {
                let mut count = 0;
                for y in min_y..=max_y {
                    let y = (y - (world.min_y >> 2)) as usize;
                    for z in in_chunk(chunk_pos.y, min_z, max_z) {
                        for x in in_chunk(chunk_pos.x, min_x, max_x) {
                            let (x, z) = ((x & 3) as usize, (z & 3) as usize);
                            let current = chunk.section.get_noise_biome(y / 4, x, y % 4, z);
                            if current.is_some_and(|current| {
                                current != target_biome_id
                                    && replace_biomes
                                        .as_ref()
                                        .is_none_or(|replace| replace.contains(&current))
                            }) {
                                chunk.section.set_relative_biome(x, y, z, target_biome_id);
                                count += 1;
                            }
                        }
                    }
                }
                (count > 0).then(|| {
                    chunk.dirty.store(true, Ordering::Relaxed);
                    (count, chunk.clone())
                })
            });
            if let Some((count, chunk)) = changed.flatten() {
                changed_count += count;
                world.broadcast_to_chunk_except(chunk_pos, &[], &CChunkData(&chunk));
            }
        }
        if changed_count == 0 {
            return Err(ERROR_NO_CHANGES.create_without_context());
        }

        let msg = TextComponent::translate_cross(
            translation::java::COMMANDS_FILLBIOME_SUCCESS_COUNT,
            translation::java::COMMANDS_FILLBIOME_SUCCESS_COUNT,
            [
                TextComponent::text(changed_count.to_string()),
                TextComponent::text((min_x << 2).to_string()),
                TextComponent::text((min_y << 2).to_string()),
                TextComponent::text((min_z << 2).to_string()),
                TextComponent::text((max_x << 2).to_string()),
                TextComponent::text((max_y << 2).to_string()),
                TextComponent::text((max_z << 2).to_string()),
            ],
        );
        context.source.send_feedback(msg, true);

        Ok(changed_count)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let builder = command("fillbiome", DESCRIPTION).requires(PERMISSION).then(
        argument("from", BlockPosArgumentType).then(
            argument("to", BlockPosArgumentType).then(
                argument("biome", ResourceKeyArgument(BIOME_REGISTRY))
                    .executes(FillBiomeExecutor { has_replace: false })
                    .then(
                        literal("replace").then(
                            argument("filter", ResourceOrTagArgument(BIOME_REGISTRY.clone()))
                                .executes(FillBiomeExecutor { has_replace: true }),
                        ),
                    ),
            ),
        ),
    );

    dispatcher.register(builder);
}
