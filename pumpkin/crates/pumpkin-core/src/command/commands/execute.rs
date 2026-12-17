use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_command::execution::{ExecutionControl, ModifierStep, QueuedModifier};
use pumpkin_command::source::{ResultValueTaker, ReturnValue};
use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::PermissionLvl;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, RequiredArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::block_predicate::BlockPredicateArgumentType;
use crate::command::argument_types::coordinates::block_pos::{
    BlockPosArgumentType, NOT_LOADED_ERROR_TYPE,
};
use crate::command::argument_types::coordinates::rotation::RotationArgumentType;
use crate::command::argument_types::coordinates::swizzle::SwizzleArgumentType;
use crate::command::argument_types::coordinates::vec3::Vec3ArgumentType;
use crate::command::argument_types::core::double::DoubleArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::entity_anchor::{EntityAnchor, EntityAnchorArgumentType};
use crate::command::argument_types::function::FunctionArgumentType;
use crate::command::argument_types::heightmap::HeightmapArgumentType;
use crate::command::argument_types::identifier::IdentifierArgumentType;
use crate::command::argument_types::item_predicate::ItemPredicateArgumentType;
use crate::command::argument_types::loot_resource::LootResourceArgumentType;
use crate::command::argument_types::nbt_path::{NbtPath, NbtPathArgumentType};
use crate::command::argument_types::objective::ObjectiveArgumentType;
use crate::command::argument_types::range::{FloatRangeArgumentType, IntRangeArgumentType};
use crate::command::argument_types::resource::{ENTITY_TYPE_ARGUMENT, ResourceArgument};
use crate::command::argument_types::resource_key::{
    BIOME_REGISTRY, DIMENSION_REGISTRY, ResourceKeyArgument,
};
use crate::command::argument_types::resource_or_tag::{ResourceOrTag, ResourceOrTagArgument};
use crate::command::argument_types::score_holder::ScoreHolderArgumentType;
use crate::command::commands::bossbar::BossbarIdArgumentType;
use crate::command::commands::data::TargetKind;
use crate::command::commands::function::FunctionSuggestionProvider;
use crate::command::commands::item::ItemTargetKind;
use crate::command::commands::stopwatch::{self, StopwatchSuggestionProvider};
use crate::command::commands::summon::summon_entity;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::attached::{CommandNodeId, NodeId};
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::tree::Tree;
use crate::command::node::{
    CommandExecutorResult, RedirectModifier, RedirectModifierResult, Redirection,
};
use crate::entity::EntityBase;
use crate::entity::area_effect_cloud::AreaEffectCloudEntity;
use crate::entity::projectile::evoker_fangs::EvokerFangsEntity;
use crate::entity::tnt::TNTEntity;
use crate::world::World;
use crate::world::loot::{LootContextParameters, evaluate_predicate_value};
use crate::world::scoreboard::Scoreboard;
use crate::world::stopwatches::Stopwatches;

const DESCRIPTION: &str = "Execute a command with a modified context.";
const PERMISSION: &str = "minecraft:command.execute";

const MAX_TEST_AREA: i64 = 32768;

static ERROR_INVALID_DIMENSION: CommandErrorType<1> =
    CommandErrorType::new("argument.dimension.invalid", "argument.dimension.invalid");

const ERROR_AREA_TOO_LARGE: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_EXECUTE_BLOCKS_TOOBIG,
    translation::java::COMMANDS_EXECUTE_BLOCKS_TOOBIG,
);

const ERROR_CONDITIONAL_FAILED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL,
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL,
);

const ERROR_CONDITIONAL_FAILED_COUNT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL_COUNT,
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL_COUNT,
);

const ERROR_FUNCTION_INSTANTIATION_FAILURE: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_EXECUTE_FUNCTION_INSTANTIATIONFAILURE,
    translation::java::COMMANDS_EXECUTE_FUNCTION_INSTANTIATIONFAILURE,
);

/// Continues with one changed source.
fn redirect<B: ArgumentBuilder>(
    builder: B,
    change: impl Fn(&CommandContext, CommandSource) -> Result<CommandSource, CommandSyntaxError>
    + Send
    + Sync
    + 'static,
) -> B {
    builder.redirect_with_modifier(
        Redirection::Root,
        RedirectModifier::Custom(Arc::new(move |context: &CommandContext| {
            let source = change(context, context.source.as_ref().clone())?;
            Ok(vec![Arc::new(source)])
        })),
    )
}

fn fork<B: ArgumentBuilder>(
    builder: B,
    modifier: impl Fn(&CommandContext) -> RedirectModifierResult + Send + Sync + 'static,
) -> B {
    builder.fork(
        Redirection::Root,
        RedirectModifier::Custom(Arc::new(modifier)),
    )
}

type SourceChange = fn(
    &CommandContext,
    CommandSource,
    &Arc<dyn EntityBase>,
) -> Result<CommandSource, CommandSyntaxError>;

/// Continues once for each entity of the argument `targets`.
fn fork_targets(builder: RequiredArgumentBuilder, change: SourceChange) -> RequiredArgumentBuilder {
    fork(builder, move |context| {
        EntityArgumentType::get_optional_entities(context, "targets")?
            .iter()
            .map(|entity| change(context, context.source.as_ref().clone(), entity).map(Arc::new))
            .collect()
    })
}

fn targets() -> RequiredArgumentBuilder {
    argument("targets", EntityArgumentType::Entities)
}

fn rotation_of(entity: &dyn EntityBase) -> Vector2<f32> {
    let entity = entity.get_entity();
    Vector2::new(entity.pitch.load(), entity.yaw.load())
}

fn get_dimension(context: &CommandContext) -> Result<Arc<World>, CommandSyntaxError> {
    let key = ResourceKeyArgument::get_registry_key(
        context,
        "dimension",
        &Identifier::vanilla_static("dimension"),
        &ERROR_INVALID_DIMENSION,
    )?;
    let name = key.identifier.to_string();
    context
        .server()
        .worlds
        .load()
        .iter()
        .find(|world| world.dimension.minecraft_name == name)
        .cloned()
        .ok_or_else(|| ERROR_INVALID_DIMENSION.create_without_context(TextComponent::text(name)))
}

fn position_over(
    context: &CommandContext,
    source: CommandSource,
) -> Result<CommandSource, CommandSyntaxError> {
    let heightmap = HeightmapArgumentType::get(context, "heightmap")?;
    let mut position = source.position;
    let (x, z) = (position.x.floor() as i32, position.z.floor() as i32);
    let world = source.world();
    if !world.level.is_chunk_loaded(&Vector2::new(x >> 4, z >> 4)) {
        return Err(NOT_LOADED_ERROR_TYPE.create_without_context());
    }
    position.y = f64::from(world.get_heightmap_height(heightmap, x, z) + 1);
    Ok(source.with_position(position))
}

fn entity_by_uuid(context: &CommandContext, uuid: uuid::Uuid) -> Option<Arc<dyn EntityBase>> {
    let server = context.server();
    if let Some(player) = server.get_player_by_uuid(uuid) {
        return Some(player);
    }
    let worlds = server.worlds.load();
    worlds
        .iter()
        .find_map(|world| world.get_entity_by_uuid(uuid))
}

type Relation = fn(&CommandContext, &Arc<dyn EntityBase>) -> Vec<Arc<dyn EntityBase>>;

const RELATIONS: [(&str, Relation); 8] = [
    ("owner", |context, entity| {
        let uuid = entity
            .get_mob()
            .and_then(crate::entity::mob::Mob::get_owner_uuid);
        let owner = uuid.and_then(|uuid| entity_by_uuid(context, uuid));
        owner
            .filter(|owner| owner.get_living_entity().is_some())
            .into_iter()
            .collect()
    }),
    ("leasher", |_, entity| {
        entity.get_entity().get_leash_holder().into_iter().collect()
    }),
    ("target", |_, entity| {
        let mob = entity.get_mob();
        mob.and_then(|mob| mob.get_mob_entity().get_target())
            .into_iter()
            .collect()
    }),
    ("attacker", |_, entity| {
        let living = entity.get_living_entity();
        living
            .and_then(crate::entity::living::LivingEntity::get_last_hurt_by_mob)
            .into_iter()
            .collect()
    }),
    ("vehicle", |_, entity| {
        entity.get_entity().get_vehicle().into_iter().collect()
    }),
    ("controller", |_, entity| {
        entity.get_controlling_passenger().into_iter().collect()
    }),
    ("origin", |_, entity| {
        origin_of(entity).into_iter().collect()
    }),
    ("passengers", |_, entity| {
        entity
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }),
];

/// Who threw, shot or lit the entity.
fn origin_of(entity: &Arc<dyn EntityBase>) -> Option<Arc<dyn EntityBase>> {
    if let Some(owner) = entity.get_owner_entity() {
        return Some(owner);
    }
    let any = entity.cast_any();
    let owner = if let Some(tnt) = any.downcast_ref::<TNTEntity>() {
        &tnt.owner
    } else if let Some(cloud) = any.downcast_ref::<AreaEffectCloudEntity>() {
        &cloud.owner
    } else {
        &any.downcast_ref::<EvokerFangsEntity>()?.owner
    };
    owner
        .get(&entity.get_entity().world.load())
        .filter(|owner| owner.get_living_entity().is_some())
}

fn relations() -> LiteralArgumentBuilder {
    let mut on = literal("on");
    for (name, relation) in RELATIONS {
        on = on.then(fork(literal(name), move |context| {
            let Some(entity) = &context.source.entity else {
                return Ok(Vec::new());
            };
            Ok(relation(context, entity)
                .into_iter()
                .filter(|entity| !entity.get_entity().is_removed())
                .map(|entity| Arc::new(context.source.as_ref().clone().with_entity(entity)))
                .collect())
        }));
    }
    on
}

/// Gives the result of the command, or whether it was successful, to `store`.
fn with_store(
    source: CommandSource,
    is_result: bool,
    store: impl Fn(i32) + Send + Sync + 'static,
) -> CommandSource {
    source.merge_command_result_taker(&ResultValueTaker(vec![Arc::new(
        move |value: ReturnValue| {
            store(if is_result {
                value.result_value()
            } else {
                i32::from(value.success_value())
            });
        },
    )]))
}

fn store_score(
    context: &CommandContext,
    source: CommandSource,
    is_result: bool,
) -> Result<CommandSource, CommandSyntaxError> {
    let holders = ScoreHolderArgumentType::get_score_holders(context, "targets")?;
    let objective = ObjectiveArgumentType::get(context, "objective")?.to_owned();
    let world = context.world().clone();
    ObjectiveArgumentType::objective_or_error(
        &world
            .scoreboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        &objective,
    )?;
    Ok(with_store(source, is_result, move |value| {
        let mut scoreboard = world
            .scoreboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if scoreboard.get_objective(&objective).is_none() {
            return;
        }
        for holder in &holders {
            scoreboard.set_score_value(&world, holder.name.clone(), objective.clone(), value);
        }
    }))
}

fn store_bossbar(
    context: &CommandContext,
    source: CommandSource,
    is_result: bool,
    is_value: bool,
) -> Result<CommandSource, CommandSyntaxError> {
    let id = BossbarIdArgumentType::get_existing(context, "id")?;
    let server = context.server().clone();
    Ok(with_store(source, is_result, move |value| {
        let mut bossbars = server
            .bossbars
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // It is no error when the value stays the same.
        let _ = if is_value {
            bossbars.update_value(&server, id.clone(), value)
        } else {
            bossbars.update_max(&server, id.clone(), value)
        };
    }))
}

type ToTag = fn(f64) -> NbtTag;

/// The number types of `execute store`. Like in Java, a short or a byte is cut from an int.
const STORE_TYPES: [(&str, ToTag); 6] = [
    ("int", |value| NbtTag::Int(value as i32)),
    ("float", |value| NbtTag::Float(value as f32)),
    ("short", |value| NbtTag::Short(value as i32 as i16)),
    ("long", |value| NbtTag::Long(value as i64)),
    ("double", NbtTag::Double),
    ("byte", |value| NbtTag::Byte(value as i32 as i8)),
];

fn store_data(
    context: &CommandContext,
    source: CommandSource,
    is_result: bool,
    target: TargetKind,
    to_tag: ToTag,
) -> Result<CommandSource, CommandSyntaxError> {
    let accessor = target.access(context, "target")?;
    let path = context.get_argument::<NbtPath>("path")?.clone();
    let scale = DoubleArgumentType::get(context, "scale")?;
    Ok(with_store(source, is_result, move |value| {
        let store = || -> Result<(), CommandSyntaxError> {
            let mut data = NbtTag::Compound(accessor.get_data()?);
            path.set(&mut data, &to_tag(f64::from(value) * scale))?;
            if let NbtTag::Compound(data) = &data {
                accessor.set_data(data)?;
            }
            Ok(())
        };
        let _ = store();
    }))
}

fn stores(name: &'static str, is_result: bool) -> LiteralArgumentBuilder {
    let mut branch =
        literal(name)
            .then(literal("score").then(
                argument("targets", ScoreHolderArgumentType::Multiple).then(redirect(
                    argument("objective", ObjectiveArgumentType),
                    move |context, source| store_score(context, source, is_result),
                )),
            ))
            .then(
                literal("bossbar").then(
                    argument("id", BossbarIdArgumentType)
                        .then(redirect(literal("value"), move |context, source| {
                            store_bossbar(context, source, is_result, true)
                        }))
                        .then(redirect(literal("max"), move |context, source| {
                            store_bossbar(context, source, is_result, false)
                        })),
                ),
            );
    for target in TargetKind::ALL {
        branch = branch.then(target.branch("target", |builder| {
            let mut path = argument("path", NbtPathArgumentType);
            for (name, to_tag) in STORE_TYPES {
                path = path.then(literal(name).then(redirect(
                    argument("scale", DoubleArgumentType::any()),
                    move |context, source| store_data(context, source, is_result, target, to_tag),
                )));
            }
            builder.then(path)
        }));
    }
    branch
}

fn continue_if(context: &CommandContext, is_met: bool) -> Vec<Arc<CommandSource>> {
    if is_met {
        vec![context.source.clone()]
    } else {
        Vec::new()
    }
}

fn pass(context: &CommandContext) -> i32 {
    context.source.send_feedback(
        TextComponent::translate_cross(
            translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS,
            translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS,
            [],
        ),
        false,
    );
    1
}

/// A condition that goes on with the command, or is the end of it.
fn condition(
    builder: RequiredArgumentBuilder,
    expected: bool,
    test: impl Fn(&CommandContext) -> Result<bool, CommandSyntaxError> + Copy + Send + Sync + 'static,
) -> RequiredArgumentBuilder {
    fork(builder, move |context| {
        Ok(continue_if(context, test(context)? == expected))
    })
    .executes(move |context: &CommandContext| -> CommandExecutorResult {
        if test(context)? == expected {
            Ok(pass(context))
        } else {
            Err(ERROR_CONDITIONAL_FAILED.create_without_context())
        }
    })
}

/// A condition whose result is the number of matches. `None` is no match.
fn counting_condition<B: ArgumentBuilder>(
    builder: B,
    expected: bool,
    count: impl Fn(&CommandContext) -> Result<Option<i32>, CommandSyntaxError>
    + Copy
    + Send
    + Sync
    + 'static,
) -> B {
    fork(builder, move |context| {
        Ok(continue_if(context, count(context)?.is_some() == expected))
    })
    .executes(move |context: &CommandContext| -> CommandExecutorResult {
        match (expected, count(context)?) {
            (true, Some(count)) => {
                context.source.send_feedback(
                    TextComponent::translate_cross(
                        translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS_COUNT,
                        translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS_COUNT,
                        [TextComponent::text(count.to_string())],
                    ),
                    false,
                );
                Ok(count)
            }
            (false, None) => Ok(pass(context)),
            (false, Some(count)) => Err(ERROR_CONDITIONAL_FAILED_COUNT
                .create_without_context(TextComponent::text(count.to_string()))),
            (true, None) => Err(ERROR_CONDITIONAL_FAILED.create_without_context()),
        }
    })
}

fn non_zero(count: usize) -> Option<i32> {
    (count != 0).then(|| i32::try_from(count).unwrap_or(i32::MAX))
}

fn is_chunk_ticking(context: &CommandContext) -> Result<bool, CommandSyntaxError> {
    let chunk = BlockPosArgumentType::get_block_pos(context, "pos")?.chunk_position();
    let world = context.world();
    Ok(world.level.is_chunk_loaded(&chunk)
        && world
            .active_chunks
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&chunk))
}

fn get_score_value(
    scoreboard: &Scoreboard,
    target: &str,
    objective: &str,
) -> Result<Option<i32>, CommandSyntaxError> {
    ObjectiveArgumentType::objective_or_error(scoreboard, objective)?;
    Ok(scoreboard
        .get_score(target, objective)
        .map(|score| score.value.0))
}

fn get_score(
    context: &CommandContext,
    holder: &str,
    objective: &str,
) -> Result<Option<i32>, CommandSyntaxError> {
    let holder = ScoreHolderArgumentType::get_score_holder(context, holder)?.name;
    let objective = ObjectiveArgumentType::get(context, objective)?;
    let scoreboard = context
        .world()
        .scoreboard
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    get_score_value(&scoreboard, &holder, objective)
}

type Comparison = fn(&i32, &i32) -> bool;

const SCORE_COMPARISONS: [(&str, Comparison); 5] = [
    ("=", i32::eq),
    ("<", i32::lt),
    ("<=", i32::le),
    (">", i32::gt),
    (">=", i32::ge),
];

fn scores(expected: bool) -> RequiredArgumentBuilder {
    let mut objective = argument("targetObjective", ObjectiveArgumentType);
    for (name, compare) in SCORE_COMPARISONS {
        objective = objective.then(literal(name).then(
            argument("source", ScoreHolderArgumentType::Single).then(condition(
                argument("sourceObjective", ObjectiveArgumentType),
                expected,
                move |context| {
                    let target = get_score(context, "target", "targetObjective")?;
                    let source = get_score(context, "source", "sourceObjective")?;
                    Ok(target.zip(source).is_some_and(|(a, b)| compare(&a, &b)))
                },
            )),
        ));
    }
    let matches = literal("matches").then(condition(
        argument("range", IntRangeArgumentType),
        expected,
        |context| {
            let range = IntRangeArgumentType::get(context, "range")?;
            let score = get_score(context, "target", "targetObjective")?;
            Ok(score.is_some_and(|score| range.matches(score)))
        },
    ));
    argument("target", ScoreHolderArgumentType::Single).then(objective.then(matches))
}

/// The number of compared blocks, `None` when the regions differ.
fn compare_regions(
    context: &CommandContext,
    is_masked: bool,
) -> Result<Option<i32>, CommandSyntaxError> {
    let start = BlockPosArgumentType::get_loaded_block_pos(context, "start")?.0;
    let end = BlockPosArgumentType::get_loaded_block_pos(context, "end")?.0;
    let destination = BlockPosArgumentType::get_loaded_block_pos(context, "destination")?.0;
    let (min_x, max_x) = (start.x.min(end.x), start.x.max(end.x));
    let (min_y, max_y) = (start.y.min(end.y), start.y.max(end.y));
    let (min_z, max_z) = (start.z.min(end.z), start.z.max(end.z));
    let span = |min: i32, max: i32| i64::from(max) - i64::from(min) + 1;
    let area = span(min_x, max_x)
        .saturating_mul(span(min_y, max_y))
        .saturating_mul(span(min_z, max_z));
    if area > MAX_TEST_AREA {
        return Err(ERROR_AREA_TOO_LARGE.create_without_context(
            TextComponent::text(MAX_TEST_AREA.to_string()),
            TextComponent::text(area.to_string()),
        ));
    }

    let world = context.world();
    let mut count = 0;
    for z in min_z..=max_z {
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let from = BlockPos::new(x, y, z);
                let to = BlockPos::new(
                    destination.x + x - min_x,
                    destination.y + y - min_y,
                    destination.z + z - min_z,
                );
                let state = world.get_block_state_id(&from);
                if is_masked && state == pumpkin_data::Block::AIR.default_state.id {
                    continue;
                }
                if state != world.get_block_state_id(&to) || !has_equal_data(world, &from, &to) {
                    return Ok(None);
                }
                count += 1;
            }
        }
    }
    Ok(Some(count))
}

fn has_equal_data(world: &World, from: &BlockPos, to: &BlockPos) -> bool {
    let Some(from) = world.get_block_entity(from) else {
        return true;
    };
    let Some(to) = world.get_block_entity(to) else {
        return false;
    };
    if from.resource_location() != to.resource_location() {
        return false;
    }
    let mut from_nbt = NbtCompound::new();
    from.write_nbt(&mut from_nbt);
    let mut to_nbt = NbtCompound::new();
    to.write_nbt(&mut to_nbt);
    from_nbt == to_nbt
}

fn test_stopwatch(context: &CommandContext) -> Result<bool, CommandSyntaxError> {
    let id = context.get_argument::<Identifier>("id")?.to_string();
    let range = FloatRangeArgumentType::get(context, "range")?;
    let stopwatches = context
        .server()
        .stopwatches
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(stopwatch) = stopwatches.get(&id) else {
        return Err(stopwatch::ERROR_DOES_NOT_EXIST.create_without_context(TextComponent::text(id)));
    };
    Ok(range.matches(stopwatch.elapsed_seconds(Stopwatches::current_time())))
}

/// `if function` and `unless function`: runs the functions for every source and goes on with
/// those that got the expected result.
struct FunctionCondition {
    expected: bool,
}

impl QueuedModifier<CommandSource> for FunctionCondition {
    fn apply(
        &self,
        step: ModifierStep<CommandSource>,
        control: &mut ExecutionControl<'_, CommandSource>,
    ) {
        let context = CommandContext {
            source: step.original_source.clone(),
            parsed: step.chain.get_top_context().clone(),
        };
        let is_forked = step.modifiers.forked;
        let functions = match FunctionArgumentType::get_functions(&context, "name") {
            Ok(functions) => functions,
            Err(error) => {
                control.handle_error(&step.original_source, error, is_forked);
                return;
            }
        };
        if functions.is_empty() {
            return;
        }
        let mut instances = Vec::with_capacity(functions.len());
        for function in functions {
            match function.instantiate(None, context.server()) {
                Ok(instance) => instances.push(instance),
                Err(reason) => {
                    let id = TextComponent::text(function.id.to_string());
                    let error =
                        ERROR_FUNCTION_INSTANTIATION_FAILURE.create_without_context(id, reason);
                    control.handle_error(&step.original_source, error, is_forked);
                    break;
                }
            }
        }

        let instances: Arc<[_]> = instances.into();
        let kept = Arc::new(Mutex::new(Vec::new()));
        for source in &step.sources {
            let function_source = Arc::new(source.as_ref().clone().into_function_source());
            let expected = self.expected;
            let source = source.clone();
            let kept = kept.clone();
            let output = ResultValueTaker(vec![Arc::new(move |value: ReturnValue| {
                if (value.result_value() != 0) == expected {
                    kept.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(source.clone());
                }
            })]);
            let instances = instances.clone();
            control.queue_isolated(output, move |control| {
                for instance in instances.iter() {
                    let consumer = control.current_frame().return_value_consumer().clone();
                    control.queue_function(
                        instance.clone(),
                        function_source.clone(),
                        consumer,
                        true,
                    );
                }
                control.queue_fallthrough();
            });
        }
        control.queue_task(move |control| {
            let sources = std::mem::take(&mut *kept.lock().unwrap_or_else(PoisonError::into_inner));
            control.queue_continuation(ModifierStep { sources, ..step });
        });
    }
}

#[expect(clippy::too_many_lines)]
fn conditions(name: &'static str, expected: bool) -> LiteralArgumentBuilder {
    let pos = || argument("pos", BlockPosArgumentType);
    let mut data = literal("data");
    for target in TargetKind::ALL {
        data = data.then(target.branch("source", |source| {
            source.then(counting_condition(
                argument("path", NbtPathArgumentType),
                expected,
                move |context| {
                    let path = context.get_argument::<NbtPath>("path")?;
                    let data = target.access(context, "source")?.get_data()?;
                    Ok(non_zero(path.count_matching(&NbtTag::Compound(data))))
                },
            ))
        }));
    }

    let mut items = literal("items");
    let mut slots = literal("slots");
    for target in ItemTargetKind::ALL {
        items = items.then(target.branch("source", |source| {
            source.then(
                argument("slots", LootResourceArgumentType::SlotSource).then(counting_condition(
                    argument("item_predicate", ItemPredicateArgumentType),
                    expected,
                    move |context| {
                        let predicate = ItemPredicateArgumentType::get(context, "item_predicate")?;
                        let slots = LootResourceArgumentType::get(context, "slots")?;
                        let items = target.items(context, "source", &slots)?;
                        let matching = items.iter().filter(|item| predicate.test(item));
                        Ok(non_zero(
                            matching.map(|item| usize::from(item.item_count)).sum(),
                        ))
                    },
                )),
            )
        }));
        slots = slots.then(target.branch("source", |source| {
            source.then(counting_condition(
                argument("slots", LootResourceArgumentType::SlotSource),
                expected,
                move |context| {
                    let slots = LootResourceArgumentType::get(context, "slots")?;
                    Ok(non_zero(target.items(context, "source", &slots)?.len()))
                },
            ))
        }));
    }

    literal(name)
        .then(literal("block").then(pos().then(condition(
            argument("block", BlockPredicateArgumentType),
            expected,
            |context| {
                let pos = BlockPosArgumentType::get_loaded_block_pos(context, "pos")?;
                let predicate = BlockPredicateArgumentType::get(context, "block")?;
                let world = context.world();
                Ok(predicate.test(world.get_block_state_id(&pos), || {
                    world.get_block_entity_nbt(&pos)
                }))
            },
        ))))
        .then(literal("biome").then(pos().then(condition(
            argument("biome", ResourceOrTagArgument(BIOME_REGISTRY.clone())),
            expected,
            |context| {
                let biomes = context.get_argument::<ResourceOrTag>("biome")?.biome_ids();
                let pos = BlockPosArgumentType::get_loaded_block_pos(context, "pos")?;
                Ok(biomes.contains(&context.world().get_biome(&pos).id))
            },
        ))))
        .then(literal("loaded").then(condition(pos(), expected, is_chunk_ticking)))
        .then(literal("dimension").then(condition(
            argument("dimension", ResourceKeyArgument(DIMENSION_REGISTRY)),
            expected,
            |context| Ok(get_dimension(context)?.uuid == context.world().uuid),
        )))
        .then(literal("score").then(scores(expected)))
        .then(
            literal("blocks").then(
                argument("start", BlockPosArgumentType).then(
                    argument("end", BlockPosArgumentType).then(
                        argument("destination", BlockPosArgumentType)
                            .then(counting_condition(literal("all"), expected, |context| {
                                compare_regions(context, false)
                            }))
                            .then(counting_condition(literal("masked"), expected, |context| {
                                compare_regions(context, true)
                            })),
                    ),
                ),
            ),
        )
        .then(literal("entity").then(counting_condition(
            argument("entities", EntityArgumentType::Entities),
            expected,
            |context| {
                let entities = EntityArgumentType::get_optional_entities(context, "entities")?;
                Ok(non_zero(entities.len()))
            },
        )))
        .then(literal("predicate").then(condition(
            argument("predicate", LootResourceArgumentType::Predicate),
            expected,
            |context| {
                let predicate = LootResourceArgumentType::get(context, "predicate")?;
                let source = &context.source;
                Ok(evaluate_predicate_value(
                    &predicate.value,
                    &LootContextParameters {
                        world: Some(context.world()),
                        position: Some(source.position),
                        this_entity: source.entity.as_deref(),
                        ..Default::default()
                    },
                ))
            },
        )))
        .then(
            literal("function").then(
                argument("name", FunctionArgumentType)
                    .suggests(FunctionSuggestionProvider)
                    .fork(
                        Redirection::Root,
                        RedirectModifier::Queued(Arc::new(FunctionCondition { expected })),
                    ),
            ),
        )
        .then(
            literal("stopwatch").then(
                argument("id", IdentifierArgumentType)
                    .suggests(StopwatchSuggestionProvider)
                    .then(condition(
                        argument("range", FloatRangeArgumentType),
                        expected,
                        test_stopwatch,
                    )),
            ),
        )
        .then(data)
        .then(items)
        .then(slots)
}

#[expect(clippy::too_many_lines)]
pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let positioned = literal("positioned")
        .then(redirect(
            argument("pos", Vec3ArgumentType::Default),
            |context, source| {
                Ok(source
                    .with_position(Vec3ArgumentType::get_vector3(context, "pos")?)
                    .with_entity_anchor(EntityAnchor::Feet))
            },
        ))
        .then(
            literal("as").then(fork_targets(targets(), |_, source, entity| {
                Ok(source.with_position(entity.get_entity().pos.load()))
            })),
        )
        .then(literal("over").then(redirect(
            argument("heightmap", HeightmapArgumentType),
            position_over,
        )));
    let rotated = literal("rotated")
        .then(redirect(
            argument("rot", RotationArgumentType),
            |context, source| {
                let rotation = RotationArgumentType::get(context, "rot")?.rotation(&context.source);
                Ok(source.with_rotation(rotation))
            },
        ))
        .then(
            literal("as").then(fork_targets(targets(), |_, source, entity| {
                Ok(source.with_rotation(rotation_of(entity.as_ref())))
            })),
        );
    let facing = literal("facing")
        .then(literal("entity").then(targets().then(fork_targets(
            argument("anchor", EntityAnchorArgumentType),
            |context, source, entity| {
                let anchor = EntityAnchorArgumentType::get(context, "anchor")?;
                Ok(source.with_looking_at_entity(entity, anchor))
            },
        ))))
        .then(redirect(
            argument("pos", Vec3ArgumentType::Default),
            |context, source| {
                let pos = Vec3ArgumentType::get_vector3(context, "pos")?;
                Ok(source.with_looking_at_pos(pos))
            },
        ));

    let builder = command("execute", DESCRIPTION)
        .requires(PERMISSION)
        .then(literal("run").redirect(Redirection::Root))
        .then(conditions("if", true))
        .then(conditions("unless", false))
        .then(
            literal("as").then(fork_targets(targets(), |_, source, entity| {
                Ok(source.with_entity(entity.clone()))
            })),
        )
        .then(
            literal("at").then(fork_targets(targets(), |_, source, entity| {
                let base = entity.get_entity();
                Ok(source
                    .with_world(base.world.load_full())
                    .with_position(base.pos.load())
                    .with_rotation(rotation_of(entity.as_ref())))
            })),
        )
        .then(
            literal("store")
                .then(stores("result", true))
                .then(stores("success", false)),
        )
        .then(positioned)
        .then(rotated)
        .then(facing)
        .then(literal("align").then(redirect(
            argument("axes", SwizzleArgumentType),
            |context, source| {
                let position = SwizzleArgumentType::get(context, "axes")?.align(source.position);
                Ok(source.with_position(position))
            },
        )))
        .then(literal("anchored").then(redirect(
            argument("anchor", EntityAnchorArgumentType),
            |context, source| {
                Ok(source.with_entity_anchor(EntityAnchorArgumentType::get(context, "anchor")?))
            },
        )))
        .then(literal("in").then(redirect(
            argument("dimension", ResourceKeyArgument(DIMENSION_REGISTRY)),
            |context, source| Ok(source.with_world(get_dimension(context)?)),
        )))
        .then(literal("summon").then(redirect(
            argument("entity", ENTITY_TYPE_ARGUMENT.clone()),
            |context, source| {
                let entity_type = ResourceArgument::get_summonable_entity_type(context, "entity")?;
                let entity = summon_entity(&source, entity_type, source.position, None)?;
                Ok(source.with_entity(entity))
            },
        )))
        .then(relations());

    let execute_id = dispatcher.register(builder);
    redirect_to_execute(
        Arc::make_mut(&mut dispatcher.tree),
        NodeId::from(execute_id),
        execute_id,
    );
}

/// Everything but `run` continues with a sub-command of `execute`, whose id is not known before
/// it is registered.
fn redirect_to_execute(tree: &mut Tree, parent: NodeId, execute_id: CommandNodeId) {
    for child_id in tree.get_children(parent) {
        if let Some(redirect) = tree[child_id].redirect()
            && matches!(redirect, Redirection::Root)
            && tree[child_id].name() != "run"
        {
            tree[child_id].set_redirect(Some(Redirection::Local(NodeId::from(execute_id))));
        }
        redirect_to_execute(tree, child_id, execute_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::CommandSource;
    use crate::world::scoreboard::{NoTarget, ScoreboardObjective};
    use pumpkin_protocol::java::client::play::RenderType;

    #[test]
    fn score_lookup_distinguishes_missing_objectives_and_scores() {
        let mut scoreboard = Scoreboard::new();
        let error = get_score_value(&scoreboard, "#target", "missing").unwrap_err();
        let message = serde_json::to_value(error.message).unwrap();
        assert_eq!(
            message["translate"],
            translation::java::ARGUMENTS_OBJECTIVE_NOTFOUND
        );
        assert_eq!(message["with"][0]["text"], "missing");

        for criterion in ["dummy", "health"] {
            scoreboard.add_objective(
                &NoTarget,
                ScoreboardObjective::new(
                    criterion,
                    TextComponent::text(criterion),
                    RenderType::Integer,
                    None,
                    criterion,
                ),
            );
            assert_eq!(
                get_score_value(&scoreboard, "#target", criterion).unwrap(),
                None
            );
            assert!(scoreboard.get_score("#target", criterion).is_none());
            for value in [0, -7, i32::MAX] {
                scoreboard.set_score_value(&NoTarget, "#target", criterion, value);
                assert_eq!(
                    get_score_value(&scoreboard, "#target", criterion).unwrap(),
                    Some(value)
                );
            }
        }
    }

    #[test]
    fn add_conditionals_accept_single_score_holders() {
        let mut dispatcher = CommandDispatcher::new();
        register(&mut dispatcher, &PermissionRegistry::default());
        let source = Arc::new(CommandSource::dummy());
        for condition in ["if", "unless"] {
            for holder in ["Fake", "#temp", "$x", "@s", "@e[limit=1]"] {
                for comparison in [
                    "matches 1..",
                    "= @s other",
                    "< @e[limit=1] other",
                    "<= $reference other",
                    "> #reference other",
                    ">= Fake other",
                ] {
                    let input = format!("execute {condition} score {holder} test {comparison}");
                    let result = dispatcher.parse_input(&input, &source);
                    assert!(result.errors.is_empty(), "{input}: {:?}", result.errors);
                    assert_eq!(result.reader.remaining_length(), 0, "{input}");
                    assert!(result.context.command.is_some(), "{input}");
                }
            }
        }
    }

    #[test]
    fn add_conditionals_reject_multiple_holder_selectors() {
        let mut dispatcher = CommandDispatcher::new();
        register(&mut dispatcher, &PermissionRegistry::default());
        let source = Arc::new(CommandSource::dummy());
        for condition in ["if", "unless"] {
            for arguments in [
                "@a test matches 1",
                "@e test matches 1",
                "Fake test = @a other",
                "@s test >= @e other",
            ] {
                let input = format!("execute {condition} score {arguments}");
                let result = dispatcher.parse_input(&input, &source);
                assert!(!result.errors.is_empty(), "{input}");
            }
        }
    }
}
