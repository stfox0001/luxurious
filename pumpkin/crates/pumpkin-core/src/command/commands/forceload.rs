use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::coordinates::block_pos::OUT_OF_WORLD_ERROR_TYPE;
use crate::command::argument_types::coordinates::column_pos::ColumnPosArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::{Response, ResponseTracker};
use crate::world::World;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use std::sync::{Arc, PoisonError};

const DESCRIPTION: &str = "Constantly load chunks in the world.";
const PERMISSION: &str = "minecraft:command.forceload";
const MAX_CHUNKS: i64 = 256;
const WORLD_LIMIT: std::ops::Range<i32> = -30_000_000..30_000_000;

type Execute = fn(&CommandContext) -> CommandExecutorResult;

static ERROR_ALL_ADDED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_FORCELOAD_ADDED_FAILURE,
    translation::java::COMMANDS_FORCELOAD_ADDED_FAILURE,
);
static ERROR_NONE_REMOVED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_FORCELOAD_REMOVED_FAILURE,
    translation::java::COMMANDS_FORCELOAD_REMOVED_FAILURE,
);
static ERROR_NOT_FORCED: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_FORCELOAD_QUERY_FAILURE,
    translation::java::COMMANDS_FORCELOAD_QUERY_FAILURE,
);
static ERROR_TOO_MANY: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_FORCELOAD_TOOBIG,
    translation::java::COMMANDS_FORCELOAD_TOOBIG,
);

fn chunk_name(pos: Vector2<i32>) -> String {
    format!("[{}, {}]", pos.x, pos.y)
}

fn dimension_name(world: &World) -> TextComponent {
    TextComponent::text(world.dimension.minecraft_name)
}

/// Adds or removes the chunks, and returns for each whether that changed anything.
fn set_forced(world: &Arc<World>, chunks: &[Vector2<i32>], add: bool) -> Vec<bool> {
    let changed = {
        let mut forced = world
            .forced_chunks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut loading = world
            .level
            .chunk_loading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let changed = chunks
            .iter()
            .map(|pos| {
                let changed = if add {
                    forced.insert(*pos)
                } else {
                    forced.remove(pos)
                };
                if changed && add {
                    loading.add_force_ticket(*pos);
                } else if changed {
                    loading.remove_force_ticket(*pos);
                }
                changed
            })
            .collect();
        loading.send_change();
        changed
    };
    world.update_active_chunks();
    changed
}

struct ChangeExecutor {
    add: bool,
    has_to: bool,
}

impl CommandExecutor for ChangeExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let from = ColumnPosArgumentType::get_column_pos(context, "from")?.0;
        let to = if self.has_to {
            ColumnPosArgumentType::get_column_pos(context, "to")?.0
        } else {
            from
        };
        if [from.x, from.y, to.x, to.y]
            .iter()
            .any(|coordinate| !WORLD_LIMIT.contains(coordinate))
        {
            return Err(OUT_OF_WORLD_ERROR_TYPE.create_without_context());
        }
        let min = Vector2::new(from.x.min(to.x) >> 4, from.y.min(to.y) >> 4);
        let max = Vector2::new(from.x.max(to.x) >> 4, from.y.max(to.y) >> 4);
        let count = i64::from(max.x - min.x + 1) * i64::from(max.y - min.y + 1);
        if count > MAX_CHUNKS {
            return Err(ERROR_TOO_MANY.create_without_context(
                TextComponent::text(MAX_CHUNKS.to_string()),
                TextComponent::text(count.to_string()),
            ));
        }
        let chunks: Vec<_> = (min.x..=max.x)
            .flat_map(|x| (min.y..=max.y).map(move |z| Vector2::new(x, z)))
            .collect();
        let world = context.world();
        let mut tracker = ResponseTracker::new();
        for (pos, changed) in chunks.iter().zip(set_forced(world, &chunks, self.add)) {
            tracker.track(*pos, i32::from(changed));
        }

        let dimension = dimension_name(world);
        let (key, arguments) = match (tracker.non_zero(), self.add) {
            (Response::None, true) => return Err(ERROR_ALL_ADDED.create_without_context()),
            (Response::None, false) => return Err(ERROR_NONE_REMOVED.create_without_context()),
            (Response::Single(pos), add) => (
                if add {
                    translation::java::COMMANDS_FORCELOAD_ADDED_SINGLE
                } else {
                    translation::java::COMMANDS_FORCELOAD_REMOVED_SINGLE
                },
                vec![TextComponent::text(chunk_name(*pos)), dimension],
            ),
            (Response::Multiple(count), add) => (
                if add {
                    translation::java::COMMANDS_FORCELOAD_ADDED_MULTIPLE
                } else {
                    translation::java::COMMANDS_FORCELOAD_REMOVED_MULTIPLE
                },
                vec![
                    TextComponent::text(count.to_string()),
                    dimension,
                    TextComponent::text(chunk_name(min)),
                    TextComponent::text(chunk_name(max)),
                ],
            ),
        };
        context
            .source
            .send_feedback(TextComponent::translate_cross(key, key, arguments), true);
        Ok(tracker.total())
    }
}

/// The forced chunks in vanilla's order, by their packed position.
fn forced_chunks(world: &World) -> Vec<Vector2<i32>> {
    let mut chunks: Vec<_> = world
        .forced_chunks
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .copied()
        .collect();
    chunks.sort_unstable_by_key(|pos| (pos.y, pos.x as u32));
    chunks
}

#[expect(clippy::unnecessary_wraps)]
fn remove_all(context: &CommandContext) -> CommandExecutorResult {
    let world = context.world();
    set_forced(world, &forced_chunks(world), false);
    context.source.send_feedback(
        TextComponent::translate_cross(
            translation::java::COMMANDS_FORCELOAD_REMOVED_ALL,
            translation::java::COMMANDS_FORCELOAD_REMOVED_ALL,
            [dimension_name(world)],
        ),
        true,
    );
    Ok(0)
}

fn query(context: &CommandContext) -> CommandExecutorResult {
    let pos = ColumnPosArgumentType::get_column_pos(context, "pos")?.0;
    let pos = Vector2::new(pos.x >> 4, pos.y >> 4);
    let world = context.world();
    let is_forced = world
        .forced_chunks
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&pos);
    let name = TextComponent::text(chunk_name(pos));
    if !is_forced {
        return Err(ERROR_NOT_FORCED.create_without_context(name, dimension_name(world)));
    }
    context.source.send_feedback(
        TextComponent::translate_cross(
            translation::java::COMMANDS_FORCELOAD_QUERY_SUCCESS,
            translation::java::COMMANDS_FORCELOAD_QUERY_SUCCESS,
            [name, dimension_name(world)],
        ),
        false,
    );
    Ok(1)
}

#[expect(clippy::unnecessary_wraps)]
fn list(context: &CommandContext) -> CommandExecutorResult {
    let world = context.world();
    let chunks: Vec<_> = forced_chunks(world).into_iter().map(chunk_name).collect();
    let dimension = dimension_name(world);
    let names = TextComponent::text(chunks.join(", "));
    let (key, arguments) = match chunks.len() {
        0 => {
            context.source.send_error(TextComponent::translate_cross(
                translation::java::COMMANDS_FORCELOAD_ADDED_NONE,
                translation::java::COMMANDS_FORCELOAD_ADDED_NONE,
                [dimension],
            ));
            return Ok(0);
        }
        1 => (
            translation::java::COMMANDS_FORCELOAD_LIST_SINGLE,
            vec![dimension, names],
        ),
        count => (
            translation::java::COMMANDS_FORCELOAD_LIST_MULTIPLE,
            vec![TextComponent::text(count.to_string()), dimension, names],
        ),
    };
    context
        .source
        .send_feedback(TextComponent::translate_cross(key, key, arguments), false);
    Ok(chunks.len() as i32)
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let change = |add| {
        argument("from", ColumnPosArgumentType)
            .executes(ChangeExecutor { add, has_to: false })
            .then(
                argument("to", ColumnPosArgumentType)
                    .executes(ChangeExecutor { add, has_to: true }),
            )
    };
    let builder = command("forceload", DESCRIPTION)
        .requires(PERMISSION)
        .then(literal("add").then(change(true)))
        .then(
            literal("remove")
                .then(change(false))
                .then(literal("all").executes(remove_all as Execute)),
        )
        .then(
            literal("query")
                .executes(list as Execute)
                .then(argument("pos", ColumnPosArgumentType).executes(query as Execute)),
        );

    dispatcher.register(builder);
}
