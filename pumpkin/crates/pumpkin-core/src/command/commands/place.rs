use pumpkin_data::configured_feature::ConfiguredFeature as FeatureKey;
use pumpkin_data::placed_feature::PlacedFeature;
use pumpkin_data::structures::{Structure, StructureKeys};
use pumpkin_data::{Mirror, Rotation, translation};
use pumpkin_util::PermissionLvl;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::math::block_box::BlockBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::random::RandomGenerator;
use pumpkin_util::random::xoroshiro128::Xoroshiro;
use pumpkin_util::text::TextComponent;
use pumpkin_world::generation::feature::configured_features::CONFIGURED_FEATURES;
use pumpkin_world::generation::generator::structure_finder::generate_structure_at;
use pumpkin_world::generation::height_limit::HeightLimitView;
use pumpkin_world::generation::proto_chunk::ProtoChunk;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::block_entity_from_nbt;
use crate::block::entities::jigsaw_block::JigsawBlockEntity;
use crate::block::entities::structure_block::{
    StructurePlacementSettings, load_or_cache_structure_template, place_structure_template_in_world,
};
use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::argument_type::JavaClientArgumentType;
use crate::command::argument_types::coordinates::Coordinates;
use crate::command::argument_types::coordinates::block_pos::{
    BlockPosArgumentType, NOT_LOADED_ERROR_TYPE,
};
use crate::command::argument_types::core::float::FloatArgumentType;
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::identifier::IdentifierArgumentType;
use crate::command::argument_types::loot_resource::ERROR_NO_SUCH_ELEMENT;
use crate::command::argument_types::named::NamedArgumentType;
use crate::command::argument_types::registry_id::RegistryIdArgumentType;
use crate::command::argument_types::template::TemplateNameArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::CommandExecutorResult;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::plugin::api::events::world::async_structure_generate::StructureGenerateCause;
use crate::world::World;
use crate::world::generation_cache::WorldGenerationCache;
use pumpkin_world::generation::structure::transform::place_with_transformers;

const DESCRIPTION: &str = "Places a feature, jigsaw, structure, or template at a given location.";
const PERMISSION: &str = "minecraft:command.place";

const TEMPLATE_INVALID_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_TEMPLATE_INVALID,
    translation::java::COMMANDS_PLACE_TEMPLATE_INVALID,
);
const TEMPLATE_FAILED_ERROR: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_TEMPLATE_FAILED,
    translation::java::COMMANDS_PLACE_TEMPLATE_FAILED,
);
const JIGSAW_INVALID_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_JIGSAW_INVALID,
    translation::java::COMMANDS_PLACE_JIGSAW_INVALID,
);
const JIGSAW_FAILED_ERROR: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_JIGSAW_FAILED,
    translation::java::COMMANDS_PLACE_JIGSAW_FAILED,
);
const STRUCTURE_INVALID_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_STRUCTURE_INVALID,
    translation::java::COMMANDS_PLACE_STRUCTURE_INVALID,
);
const STRUCTURE_FAILED_ERROR: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_STRUCTURE_FAILED,
    translation::java::COMMANDS_PLACE_STRUCTURE_FAILED,
);
const FEATURE_FAILED_ERROR: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_PLACE_FEATURE_FAILED,
    translation::java::COMMANDS_PLACE_FEATURE_FAILED,
);

type Execute = fn(&CommandContext) -> CommandExecutorResult;

fn position(context: &CommandContext, name: &str) -> Result<BlockPos, CommandSyntaxError> {
    if context.get_argument::<Coordinates>(name).is_ok() {
        BlockPosArgumentType::get_loaded_block_pos(context, name)
    } else {
        Ok(BlockPos::floored_v(context.source.position))
    }
}

fn check_loaded(
    world: &World,
    min: Vector2<i32>,
    max: Vector2<i32>,
) -> Result<(), CommandSyntaxError> {
    let chunks = &world.level.loaded_chunks;
    let loaded =
        (min.x..=max.x).all(|x| (min.y..=max.y).all(|z| chunks.contains_key(&Vector2::new(x, z))));
    if loaded {
        Ok(())
    } else {
        Err(NOT_LOADED_ERROR_TYPE.create_without_context())
    }
}

fn send_success(context: &CommandContext, key: &'static str, name: Option<String>, pos: BlockPos) {
    let mut arguments: Vec<_> = name.map(TextComponent::text).into_iter().collect();
    arguments
        .extend([pos.0.x, pos.0.y, pos.0.z].map(|value| TextComponent::text(value.to_string())));
    context.source.send_feedback(
        TextComponent::translate_cross(
            key,
            translation::bedrock::COMMANDS_PLACE_SUCCESS,
            arguments,
        ),
        true,
    );
}

fn random() -> RandomGenerator {
    RandomGenerator::Xoroshiro(Xoroshiro::from_seed(rand::random()))
}

fn place_feature(context: &CommandContext) -> CommandExecutorResult {
    let name = context.get_argument::<Identifier>("feature")?.to_string();
    let Some(feature) = FeatureKey::from_name(&name).and_then(|key| CONFIGURED_FEATURES.get(&key))
    else {
        return Err(ERROR_NO_SUCH_ELEMENT.create_without_context(
            TextComponent::text(name),
            TextComponent::text("minecraft:worldgen/feature"),
        ));
    };
    let pos = position(context, "pos")?;
    let world = context.source.world();
    let chunk = pos.chunk_position();
    check_loaded(
        world,
        Vector2::new(chunk.x - 1, chunk.y - 1),
        Vector2::new(chunk.x + 1, chunk.y + 1),
    )?;

    let portal = world.level.world_portal.load_full();
    let Some(portal) = portal.as_ref() else {
        return Err(FEATURE_FAILED_ERROR.create_without_context());
    };
    let mut cache = WorldGenerationCache::new(world.clone(), &pos);
    let (min_y, height) = (cache.bottom_y(), cache.height());
    let placed = feature.generate(
        &mut cache,
        &**portal,
        min_y,
        height,
        // Only the biome filters of nested placed features read this name.
        PlacedFeature::from_name(&name).unwrap_or(PlacedFeature::LushCavesVegetation),
        &mut random(),
        pos,
    );
    if !placed {
        return Err(FEATURE_FAILED_ERROR.create_without_context());
    }
    cache.apply();
    send_success(
        context,
        translation::java::COMMANDS_PLACE_FEATURE_SUCCESS,
        Some(name),
        pos,
    );
    Ok(1)
}

fn place_jigsaw(context: &CommandContext) -> CommandExecutorResult {
    let pool = context.get_argument::<Identifier>("pool")?.to_string();
    let known = pumpkin_world::generation::structure::template::all_pool_names()
        .iter()
        .any(|name| pool.strip_prefix("minecraft:") == Some(name) || *name == pool);
    if !known {
        return Err(JIGSAW_INVALID_ERROR.create_without_context(TextComponent::text(pool)));
    }
    let target = context.get_argument::<Identifier>("target")?.to_string();
    let max_depth = IntegerArgumentType::get(context, "max_depth")?;
    let pos = position(context, "position")?;
    let world = context.source.world();
    let chunk = pos.chunk_position();
    check_loaded(world, chunk, chunk)?;

    if !JigsawBlockEntity::generate_at(world, &pool, &target, max_depth, pos, false) {
        return Err(JIGSAW_FAILED_ERROR.create_without_context());
    }
    send_success(
        context,
        translation::java::COMMANDS_PLACE_JIGSAW_SUCCESS,
        None,
        pos,
    );
    Ok(1)
}

#[expect(clippy::too_many_lines)]
fn place_structure(context: &CommandContext) -> CommandExecutorResult {
    let name = context.get_argument::<Identifier>("structure")?.to_string();
    let key = StructureKeys::from_name(&name).ok_or_else(|| {
        STRUCTURE_INVALID_ERROR.create_without_context(TextComponent::text(name.clone()))
    })?;
    let pos = position(context, "pos")?;
    let world = context.source.world();
    let generator = world.level.world_gen();
    let chunk = pos.chunk_position();
    let Some(start) =
        generate_structure_at(&generator, key, Structure::get(&key), chunk.x, chunk.y)
    else {
        return Err(STRUCTURE_FAILED_ERROR.create_without_context());
    };

    let bounds = {
        let mut pieces = start
            .collector
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pieces.pieces.is_empty() {
            return Err(STRUCTURE_FAILED_ERROR.create_without_context());
        }
        pieces.get_bounding_box()
    };
    let min = Vector2::new(bounds.min.x >> 4, bounds.min.z >> 4);
    let max = Vector2::new(bounds.max.x >> 4, bounds.max.z >> 4);
    check_loaded(world, min, max)?;

    let portal = world.level.world_portal.load_full();
    let Some(portal) = portal.as_ref() else {
        return Err(STRUCTURE_FAILED_ERROR.create_without_context());
    };
    let seed = world.level_info.load().world_gen_settings.seed;
    let mut random = random();
    for x in min.x..=max.x {
        for z in min.y..=max.y {
            let Some(mut chunk) = world
                .level
                .loaded_chunks
                .get(&Vector2::new(x, z))
                .map(|chunk| ProtoChunk::from_chunk_data(&chunk, &generator))
            else {
                continue;
            };
            // Paper PlaceCommand.placeStructure: placeInChunk with cause COMMAND and the box
            // (chunk minX, level minY, chunk minZ, chunk maxX, level maxY + 1, chunk maxZ).
            let area = BlockBox::new(
                x << 4,
                world.dimension.min_y,
                z << 4,
                (x << 4) + 15,
                world.dimension.min_y + world.dimension.height,
                (z << 4) + 15,
            );
            let reaches_chunk = start
                .collector
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .has_piece_in(&area);
            // Without the collector lock: generation threads may need it.
            let transform = if reaches_chunk {
                world.fire_structure_generate(
                    false,
                    StructureGenerateCause::Command,
                    key,
                    &area,
                    x,
                    z,
                )
            } else {
                None
            };
            let mut place = |chunk: &mut ProtoChunk| {
                start
                    .collector
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .generate_in_chunk(chunk, &**portal, &mut random, seed);
            };
            match transform {
                // Paper PlaceCommand: the transformers run on the main thread (async = false).
                Some(request) => {
                    place_with_transformers(&mut chunk, key, request, place, |batch| {
                        world.fire_structure_transform(false, batch);
                    });
                }
                None => place(&mut chunk),
            }
            // Paper `Structure.afterPlace` (e.g. the mansion's foundation): after the
            // transformers, past them.
            start
                .collector
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .after_place_in_chunk(&mut chunk, &**portal, &mut random, seed);
            apply_chunk(world, &mut chunk);
            let entities = chunk
                .take_pending_structure_entities()
                .into_iter()
                .map(|entity| (entity, world.get_biome(&pos)))
                .collect();
            portal.spawn_structure_entities(entities);
        }
    }
    send_success(
        context,
        translation::java::COMMANDS_PLACE_STRUCTURE_SUCCESS,
        Some(name),
        pos,
    );
    Ok(1)
}

/// Writes what the pieces changed in their copy of the chunk to the world.
fn apply_chunk(world: &std::sync::Arc<World>, chunk: &mut ProtoChunk) {
    let flags = BlockFlags::NOTIFY_LISTENERS | BlockFlags::UPDATE_KNOWN_SHAPE;
    let min_y = i32::from(chunk.bottom_y());
    for y in min_y..min_y + i32::from(chunk.height()) {
        for x in 0..16 {
            for z in 0..16 {
                let pos = Vector3::new((chunk.x << 4) + x, y, (chunk.z << 4) + z);
                let state = chunk.get_block_state(&pos);
                let pos = BlockPos(pos);
                if state != world.get_block_state_id(&pos) {
                    world.set_block_state(&pos, state, flags);
                }
            }
        }
    }
    for nbt in chunk.pending_block_entities.drain(..) {
        if let Some(block_entity) = block_entity_from_nbt(&nbt) {
            world.add_block_entity(block_entity);
        }
    }
}

fn place_template_loosely(context: &CommandContext) -> CommandExecutorResult {
    place_template(context, false)
}

fn place_template_strictly(context: &CommandContext) -> CommandExecutorResult {
    place_template(context, true)
}

fn place_template(context: &CommandContext, strict: bool) -> CommandExecutorResult {
    let name = context.get_argument::<Identifier>("template")?.to_string();
    let pos = position(context, "pos")?;
    let world = context.source.world();
    let template = load_or_cache_structure_template(world, &name).ok_or_else(|| {
        TEMPLATE_INVALID_ERROR.create_without_context(TextComponent::text(name.clone()))
    })?;
    let end = BlockPos(pos.0.add(&template.get_size()));
    check_loaded(world, pos.chunk_position(), end.chunk_position())?;

    let settings = StructurePlacementSettings {
        rotation: context
            .get_argument::<Rotation>("rotation")
            .copied()
            .unwrap_or_default(),
        mirror: context
            .get_argument::<Mirror>("mirror")
            .copied()
            .unwrap_or_default(),
        integrity: FloatArgumentType::get(context, "integrity").unwrap_or(1.0),
        seed: IntegerArgumentType::get(context, "seed").map_or(0, i64::from),
        strict,
    };
    if !place_structure_template_in_world(world, &template, pos, &settings) {
        return Err(TEMPLATE_FAILED_ERROR.create_without_context());
    }
    send_success(
        context,
        translation::java::COMMANDS_PLACE_TEMPLATE_SUCCESS,
        Some(name),
        pos,
    );
    Ok(1)
}

fn feature_names() -> Vec<String> {
    let mut names: Vec<_> = CONFIGURED_FEATURES
        .keys()
        .map(|key| format!("minecraft:{}", key.to_name()))
        .collect();
    names.sort_unstable();
    names
}

fn pool_names() -> Vec<String> {
    pumpkin_world::generation::structure::template::all_pool_names()
        .iter()
        .map(|name| format!("minecraft:{name}"))
        .collect()
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let feature_type = RegistryIdArgumentType::with_names(
        JavaClientArgumentType::Feature,
        feature_names,
        &["minecraft:acacia", "minecraft:amethyst_geode"],
    );
    let feature = argument("feature", feature_type)
        .executes(place_feature as Execute)
        .then(argument("pos", BlockPosArgumentType).executes(place_feature as Execute));
    let pool = RegistryIdArgumentType::with_names(
        JavaClientArgumentType::ResourceKey {
            identifier: Identifier::vanilla_static("worldgen/template_pool"),
        },
        pool_names,
        &["minecraft:village/plains/houses"],
    );
    let jigsaw = argument("pool", pool).then(
        argument("target", IdentifierArgumentType).then(
            argument("max_depth", IntegerArgumentType::new(1, 20))
                .executes(place_jigsaw as Execute)
                .then(argument("position", BlockPosArgumentType).executes(place_jigsaw as Execute)),
        ),
    );
    let structure = argument("structure", RegistryIdArgumentType::structure())
        .executes(place_structure as Execute)
        .then(argument("pos", BlockPosArgumentType).executes(place_structure as Execute));
    let seed = argument("seed", IntegerArgumentType::any())
        .executes(place_template_loosely as Execute)
        .then(literal("strict").executes(place_template_strictly as Execute));
    let mirror = argument("mirror", NamedArgumentType::mirror())
        .executes(place_template_loosely as Execute)
        .then(
            argument("integrity", FloatArgumentType::new(0.0, 1.0))
                .executes(place_template_loosely as Execute)
                .then(seed),
        );
    let template = argument("template", TemplateNameArgumentType)
        .executes(place_template_loosely as Execute)
        .then(
            argument("pos", BlockPosArgumentType)
                .executes(place_template_loosely as Execute)
                .then(
                    argument("rotation", NamedArgumentType::rotation())
                        .executes(place_template_loosely as Execute)
                        .then(mirror),
                ),
        );

    dispatcher.register(
        command("place", DESCRIPTION)
            .requires(PERMISSION)
            .then(literal("feature").then(feature))
            .then(literal("jigsaw").then(jigsaw))
            .then(literal("structure").then(structure))
            .then(literal("template").then(template)),
    );
}
