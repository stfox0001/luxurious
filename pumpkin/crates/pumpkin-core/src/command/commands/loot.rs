use std::sync::Arc;

use pumpkin_data::Block;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::translation;
use pumpkin_inventory::Inventory;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, RequiredArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::coordinates::block_pos::BlockPosArgumentType;
use crate::command::argument_types::coordinates::vec3::Vec3ArgumentType;
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::item::ItemStackArgumentType;
use crate::command::argument_types::loot_table::LootTableArgumentType;
use crate::command::argument_types::slot::SlotArgumentType;
use crate::command::commands::item::{ERROR_TARGET_NOT_A_CONTAINER, get_container};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::CommandExecutorResult;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::response_tracker::{Response, ResponseTracker, item_display_name};
use crate::command::slots::{get_entity_slot, set_entity_slot};
use crate::entity::Entity;
use crate::entity::item::ItemEntity;
use crate::world::loot::{LootContextParameters, LootTableHandle, generate_loot_from_handle};

const DESCRIPTION: &str =
    "Drops the given loot table into the specified inventory or into the world.";
const PERMISSION: &str = "minecraft:command.loot";

const ERROR_NO_HELD_ITEMS: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DROP_NO_HELD_ITEMS,
    translation::java::COMMANDS_DROP_NO_HELD_ITEMS,
);

const ERROR_NO_ENTITY_LOOT_TABLE: CommandErrorType<1> = CommandErrorType::new(
    // Vanilla has no translation for this key either.
    "commands.drop.no_loot_table.entity",
    "commands.drop.no_loot_table.entity",
);

const ERROR_NO_BLOCK_LOOT_TABLE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DROP_NO_LOOT_TABLE_BLOCK,
    translation::java::COMMANDS_DROP_NO_LOOT_TABLE_BLOCK,
);

const ERROR_NO_SUCH_SLOT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_TARGET_NO_SUCH_SLOT,
    translation::java::COMMANDS_ITEM_TARGET_NO_SUCH_SLOT,
);

#[derive(Clone, Copy)]
enum Target {
    Give,
    Spawn,
    Insert,
    ReplaceEntity { has_count: bool },
    ReplaceBlock { has_count: bool },
}

#[derive(Clone, Copy)]
enum ToolSource {
    None,
    Item,
    MainHand,
    OffHand,
}

#[derive(Clone, Copy)]
enum Source {
    Loot,
    Kill,
    Mine(ToolSource),
    Fish(ToolSource),
}

impl ToolSource {
    fn get(self, context: &CommandContext) -> Result<ItemStack, CommandSyntaxError> {
        let slot = match self {
            Self::None => return Ok(ItemStack::EMPTY.clone()),
            Self::Item => return ItemStackArgumentType::get(context, "tool"),
            Self::MainHand => 98,
            Self::OffHand => 99,
        };
        let entity = context.source.entity_or_err()?;
        if entity.get_living_entity().is_none() {
            return Err(ERROR_NO_HELD_ITEMS.create_without_context(entity.get_display_name()));
        }
        Ok(get_entity_slot(entity.as_ref(), slot).unwrap_or_else(|| ItemStack::EMPTY.clone()))
    }
}

impl Source {
    /// The drops, and the name of the table if the command did not name it.
    fn drops(
        self,
        context: &CommandContext,
    ) -> Result<(Vec<ItemStack>, Option<String>), CommandSyntaxError> {
        let source = &context.source;
        let params = LootContextParameters {
            world: Some(source.world()),
            this_entity: source.entity.as_deref(),
            position: Some(source.position),
            ..Default::default()
        };
        match self {
            Self::Loot => {
                let table = LootTableArgumentType::get(context, "loot_table")?;
                Ok((roll(&table, &params), None))
            }
            Self::Fish(tool) => {
                let table = LootTableArgumentType::get(context, "loot_table")?;
                let pos = BlockPosArgumentType::get_loaded_block_pos(context, "pos")?;
                let params = LootContextParameters {
                    position: Some(pos.to_centered_f64()),
                    tool: Some(tool.get(context)?),
                    ..params
                };
                Ok((roll(&table, &params), None))
            }
            Self::Mine(tool) => {
                let pos = BlockPosArgumentType::get_loaded_block_pos(context, "pos")?;
                let params = LootContextParameters {
                    position: Some(pos.to_centered_f64()),
                    tool: Some(tool.get(context)?),
                    ..params
                };
                mine(context, &pos, params)
            }
            Self::Kill => kill(context, &params),
        }
    }
}

fn roll(table: &LootTableHandle, params: &LootContextParameters) -> Vec<ItemStack> {
    generate_loot_from_handle(table, rand::random(), params)
}

fn mine(
    context: &CommandContext,
    pos: &BlockPos,
    params: LootContextParameters,
) -> Result<(Vec<ItemStack>, Option<String>), CommandSyntaxError> {
    let world = context.world();
    let (block, state) = world.get_block_and_state(pos);
    let Some(key) = block.loot_table else {
        return Err(ERROR_NO_BLOCK_LOOT_TABLE.create_without_context(block_name(block)));
    };
    let params = LootContextParameters {
        block_state: Some(state),
        ..params
    };
    let mut drops = world
        .get_loot_table(key)
        .map_or_else(Vec::new, |table| roll(&table, &params));
    if let Some(block_entity) = world.get_block_entity(pos) {
        for stack in &mut drops {
            if Block::from_item_id(stack.item.id) == Some(block) {
                block_entity.collect_item_components(stack);
            }
        }
    }
    Ok((drops, Some(with_namespace(key))))
}

fn kill(
    context: &CommandContext,
    params: &LootContextParameters,
) -> Result<(Vec<ItemStack>, Option<String>), CommandSyntaxError> {
    let target = EntityArgumentType::get_entity(context, "target")?;
    let key = target.get_living_entity().map_or_else(
        || {
            format!(
                "minecraft:entities/{}",
                target.get_entity().entity_type.resource_name
            )
        },
        |living| living.loot_table_key(target.as_ref()),
    );
    let Some(table) = context.server().datapack_manager.get_loot_table(&key) else {
        return Err(ERROR_NO_ENTITY_LOOT_TABLE.create_without_context(target.get_display_name()));
    };
    let killer = params.this_entity;
    let params = LootContextParameters {
        this_entity: Some(target.as_ref()),
        killer_entity: killer,
        direct_killer_entity: killer,
        killed_by_player: Some(killer.is_some_and(|killer| killer.get_player().is_some())),
        damage_type: Some(DamageType::MAGIC),
        is_on_fire: Some(target.is_on_fire()),
        ..params.clone()
    };
    Ok((roll(&table, &params), Some(with_namespace(&key))))
}

fn block_name(block: &Block) -> TextComponent {
    let key = format!("block.minecraft.{}", block.name);
    TextComponent::translate_cross(key.clone(), key, [])
}

fn with_namespace(key: &str) -> String {
    if key.contains(':') {
        key.to_owned()
    } else {
        format!("minecraft:{key}")
    }
}

impl Target {
    fn accept(
        self,
        context: &CommandContext,
        drops: &[ItemStack],
        used: &mut ResponseTracker<ItemStack>,
    ) -> Result<(), CommandSyntaxError> {
        match self {
            Self::Give => {
                let players = EntityArgumentType::get_players(context, "players")?;
                for drop in drops {
                    for player in &players {
                        if player.inventory().insert_stack_anywhere(&mut drop.clone()) {
                            used.track(drop.clone(), 1);
                        }
                    }
                }
            }
            Self::Spawn => {
                let pos = Vec3ArgumentType::get_vector3(context, "targetPos")?;
                let world = context.world();
                for drop in drops {
                    let entity = Entity::new(world.clone(), pos, &EntityType::ITEM);
                    world.spawn_entity(Arc::new(ItemEntity::new(entity, drop.clone())));
                    used.track(drop.clone(), 1);
                }
            }
            Self::Insert => {
                let inventory = target_container(context)?;
                for drop in drops {
                    if distribute_to_container(inventory.as_ref(), drop.clone()) {
                        used.track(drop.clone(), 1);
                    }
                }
            }
            Self::ReplaceBlock { has_count } => {
                let slot = SlotArgumentType::get(context, "slot")?;
                let count = slot_count(context, has_count, drops)?;
                let inventory = target_container(context)?;
                if slot >= inventory.size() {
                    return Err(ERROR_NO_SUCH_SLOT
                        .create_without_context(TextComponent::text(slot.to_string())));
                }
                for (slot, drop) in (slot..inventory.size()).zip(filled_up(drops, count)) {
                    if inventory.is_valid_slot_for(slot, &drop) {
                        inventory.set_stack(slot, drop.clone());
                        used.track(drop, 1);
                    }
                }
                inventory.mark_dirty();
            }
            Self::ReplaceEntity { has_count } => {
                let slot = SlotArgumentType::get(context, "slot")?;
                let count = slot_count(context, has_count, drops)?;
                for entity in EntityArgumentType::get_entities(context, "entities")? {
                    for (index, drop) in filled_up(drops, count).enumerate() {
                        if set_entity_slot(entity.as_ref(), slot + index, drop.clone()) {
                            used.track(drop, 1);
                        }
                    }
                    if let Some(player) = entity.get_player() {
                        player.sync_inventory_to_client();
                    }
                }
            }
        }
        Ok(())
    }
}

fn target_container(context: &CommandContext) -> Result<Arc<dyn Inventory>, CommandSyntaxError> {
    let pos = BlockPosArgumentType::get_loaded_block_pos(context, "targetPos")?;
    get_container(context, &pos, &ERROR_TARGET_NOT_A_CONTAINER)
}

fn slot_count(
    context: &CommandContext,
    has_count: bool,
    drops: &[ItemStack],
) -> Result<usize, CommandSyntaxError> {
    if has_count {
        Ok(IntegerArgumentType::get(context, "count")? as usize)
    } else {
        Ok(drops.len())
    }
}

/// The first `count` drops. Empty stacks stand for missing ones.
fn filled_up(drops: &[ItemStack], count: usize) -> impl Iterator<Item = ItemStack> {
    drops
        .iter()
        .chain(std::iter::repeat(ItemStack::EMPTY))
        .take(count)
        .cloned()
}

fn distribute_to_container(inventory: &dyn Inventory, mut stack: ItemStack) -> bool {
    let mut changed = false;
    for slot in 0..inventory.size() {
        if stack.is_empty() {
            break;
        }
        if !inventory.is_valid_slot_for(slot, &stack) {
            continue;
        }
        let mut current = inventory.get_stack(slot);
        if current.is_empty() {
            inventory.set_stack(slot, stack);
            changed = true;
            break;
        }
        if current.item_count <= current.get_max_stack_size()
            && current.are_items_and_components_equal(&stack)
        {
            let space = stack
                .get_max_stack_size()
                .saturating_sub(current.item_count);
            let count = stack.item_count.min(space);
            if count > 0 {
                stack.decrement(count);
                current.increment(count);
                inventory.set_stack(slot, current);
            }
            changed = true;
        }
    }
    if changed {
        inventory.mark_dirty();
    }
    changed
}

fn drop_loot(context: &CommandContext, target: Target, source: Source) -> CommandExecutorResult {
    let (drops, table) = source.drops(context)?;
    let mut used = ResponseTracker::new();
    target.accept(context, &drops, &mut used)?;

    let (key, mut arguments) = match (used.non_zero(), &table) {
        (Response::Single(drop), table) => (
            if table.is_some() {
                translation::java::COMMANDS_DROP_SUCCESS_SINGLE_WITH_TABLE
            } else {
                translation::java::COMMANDS_DROP_SUCCESS_SINGLE
            },
            vec![
                TextComponent::text(drop.item_count.to_string()),
                item_display_name(drop),
            ],
        ),
        (response, table) => {
            let count = match response {
                Response::Multiple(count) => count,
                _ => 0,
            };
            (
                if table.is_some() {
                    translation::java::COMMANDS_DROP_SUCCESS_MULTIPLE_WITH_TABLE
                } else {
                    translation::java::COMMANDS_DROP_SUCCESS_MULTIPLE
                },
                vec![TextComponent::text(count.to_string())],
            )
        }
    };
    arguments.extend(table.map(TextComponent::text));
    context
        .source
        .send_feedback(TextComponent::translate_cross(key, key, arguments), false);
    Ok(used.total())
}

/// Adds the sources of the loot below an argument of the target.
fn with_sources(builder: RequiredArgumentBuilder, target: Target) -> RequiredArgumentBuilder {
    let executor = move |source: Source| {
        move |context: &CommandContext| -> CommandExecutorResult {
            drop_loot(context, target, source)
        }
    };
    let with_tools = |source: fn(ToolSource) -> Source| {
        argument("pos", BlockPosArgumentType)
            .executes(executor(source(ToolSource::None)))
            .then(
                argument("tool", ItemStackArgumentType)
                    .executes(executor(source(ToolSource::Item))),
            )
            .then(literal("mainhand").executes(executor(source(ToolSource::MainHand))))
            .then(literal("offhand").executes(executor(source(ToolSource::OffHand))))
    };
    let kill: LiteralArgumentBuilder = literal("kill")
        .then(argument("target", EntityArgumentType::Entity).executes(executor(Source::Kill)));
    builder
        .then(
            literal("fish")
                .then(argument("loot_table", LootTableArgumentType).then(with_tools(Source::Fish))),
        )
        .then(
            literal("loot").then(
                argument("loot_table", LootTableArgumentType).executes(executor(Source::Loot)),
            ),
        )
        .then(kill)
        .then(literal("mine").then(with_tools(Source::Mine)))
}

fn slot_with_sources(target: fn(bool) -> Target) -> RequiredArgumentBuilder {
    with_sources(argument("slot", SlotArgumentType), target(false)).then(with_sources(
        argument("count", IntegerArgumentType::with_min(0)),
        target(true),
    ))
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let replace = literal("replace")
        .then(
            literal("entity").then(argument("entities", EntityArgumentType::Entities).then(
                slot_with_sources(|has_count| Target::ReplaceEntity { has_count }),
            )),
        )
        .then(
            literal("block").then(argument("targetPos", BlockPosArgumentType).then(
                slot_with_sources(|has_count| Target::ReplaceBlock { has_count }),
            )),
        );
    dispatcher.register(
        command("loot", DESCRIPTION)
            .requires(PERMISSION)
            .then(replace)
            .then(literal("insert").then(with_sources(
                argument("targetPos", BlockPosArgumentType),
                Target::Insert,
            )))
            .then(literal("give").then(with_sources(
                argument("players", EntityArgumentType::Players),
                Target::Give,
            )))
            .then(literal("spawn").then(with_sources(
                argument("targetPos", Vec3ArgumentType::Default),
                Target::Spawn,
            ))),
    );
}
