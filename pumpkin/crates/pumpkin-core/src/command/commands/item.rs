use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::translation;
use pumpkin_inventory::Inventory;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use serde_json::Value;

use crate::block::blocks::chests::unpack_loot_table;
use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, RequiredArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::coordinates::block_pos::BlockPosArgumentType;
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::item::ItemStackArgumentType;
use crate::command::argument_types::loot_resource::{LootResource, LootResourceArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::CommandExecutorResult;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::response_tracker::{Response, ResponseTracker, item_display_name};
use crate::command::slots::{
    ItemProvider, ItemProviderMode, SlotCollection, SlotProvider, SlotSelector, resolve_slot_source,
};
use crate::entity::EntityBase;
use crate::world::loot::{LootContextParameters, apply_item_modifier};

const DESCRIPTION: &str = "Modifies items in block or entity inventories.";
const PERMISSION: &str = "minecraft:command.item";

pub const ERROR_TARGET_NOT_A_CONTAINER: CommandErrorType<3> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_TARGET_NOT_A_CONTAINER,
    translation::java::COMMANDS_ITEM_TARGET_NOT_A_CONTAINER,
);

/// Vanilla `ItemInput.ERROR_STACK_TOO_BIG`.
const ERROR_STACK_TOO_BIG: CommandErrorType<2> = CommandErrorType::new(
    translation::java::ARGUMENTS_ITEM_OVERSTACKED,
    translation::java::ARGUMENTS_ITEM_OVERSTACKED,
);

const ERROR_SOURCE_NOT_A_CONTAINER: CommandErrorType<3> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_SOURCE_NOT_A_CONTAINER,
    translation::java::COMMANDS_ITEM_SOURCE_NOT_A_CONTAINER,
);

const ERROR_TARGET_NO_SUCH_SLOT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_TARGET_NO_SUCH_SLOT,
    translation::java::COMMANDS_ITEM_TARGET_NO_SUCH_SLOT,
);

const ERROR_TARGET_NO_SUCH_UNNAMED_SLOT: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_TARGET_NO_SUCH_SLOT_UNNAMED,
    translation::java::COMMANDS_ITEM_TARGET_NO_SUCH_SLOT_UNNAMED,
);

const ERROR_SOURCE_NO_SUCH_SLOT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_SOURCE_NO_SUCH_SLOT,
    translation::java::COMMANDS_ITEM_SOURCE_NO_SUCH_SLOT,
);

const ERROR_SOURCE_NO_SUCH_UNNAMED_SLOT: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_SOURCE_NO_SUCH_SLOT_UNNAMED,
    translation::java::COMMANDS_ITEM_SOURCE_NO_SUCH_SLOT_UNNAMED,
);

const ERROR_TARGET_NO_CHANGES: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_TARGET_FAILED,
    translation::java::COMMANDS_ITEM_TARGET_FAILED,
);

const ERROR_TARGET_NO_CHANGES_KNOWN_ITEM: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_ITEM_TARGET_FAILED_KNOWN_ITEM,
    translation::java::COMMANDS_ITEM_TARGET_FAILED_KNOWN_ITEM,
);

/// What has slots in the commands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ItemTargetKind {
    Entity,
    Block,
}

#[derive(Clone)]
enum ItemTarget {
    Entity(Arc<dyn EntityBase>),
    Block(BlockPos),
}

impl ItemTargetKind {
    pub const ALL: [Self; 2] = [Self::Entity, Self::Block];

    /// The branch, with the argument that the other functions read.
    pub fn branch(
        self,
        argument_name: &'static str,
        children: impl FnOnce(RequiredArgumentBuilder) -> RequiredArgumentBuilder,
    ) -> LiteralArgumentBuilder {
        let (name, target) = match self {
            Self::Entity => (
                "entity",
                argument(argument_name, EntityArgumentType::Entities),
            ),
            Self::Block => ("block", argument(argument_name, BlockPosArgumentType)),
        };
        literal(name).then(children(target))
    }

    /// Vanilla `ItemAccessor` creation: the targets exist (entities found, block position
    /// loaded). Vanilla does this before it creates the item; the container check comes later.
    fn access(
        self,
        context: &CommandContext,
        argument_name: &str,
    ) -> Result<(), CommandSyntaxError> {
        if self == Self::Entity {
            EntityArgumentType::get_entities(context, argument_name)?;
        } else {
            BlockPosArgumentType::get_loaded_block_pos(context, argument_name)?;
        }
        Ok(())
    }

    fn targets(
        self,
        context: &CommandContext,
        argument_name: &str,
        slots: &Value,
        not_a_container: &'static CommandErrorType<3>,
    ) -> Result<Vec<(ItemTarget, SlotCollection)>, CommandSyntaxError> {
        let resolve = |provider: &SlotProvider| {
            let this = context.source.entity.as_ref();
            resolve_slot_source(slots, provider, this, context.server())
        };
        if self == Self::Entity {
            let entities = EntityArgumentType::get_entities(context, argument_name)?;
            return Ok(entities
                .into_iter()
                .map(|entity| {
                    let slots = resolve(&SlotProvider::Entity(entity.clone()));
                    (ItemTarget::Entity(entity), slots)
                })
                .collect());
        }
        let pos = BlockPosArgumentType::get_loaded_block_pos(context, argument_name)?;
        let inventory = get_container(context, &pos, not_a_container)?;
        let slots = resolve(&SlotProvider::Block(inventory));
        Ok(vec![(ItemTarget::Block(pos), slots)])
    }

    /// The items in the slots of all sources.
    pub fn items(
        self,
        context: &CommandContext,
        argument_name: &str,
        slots: &LootResource,
    ) -> Result<Vec<ItemStack>, CommandSyntaxError> {
        let targets = self.targets(
            context,
            argument_name,
            &slots.value,
            &ERROR_SOURCE_NOT_A_CONTAINER,
        )?;
        Ok(targets
            .iter()
            .flat_map(|(_, slots)| slots.items())
            .collect())
    }
}

pub fn get_container(
    context: &CommandContext,
    pos: &BlockPos,
    not_a_container: &'static CommandErrorType<3>,
) -> Result<Arc<dyn Inventory>, CommandSyntaxError> {
    let world = context.world();
    let inventory = world.get_block_entity(pos).and_then(|block_entity| {
        unpack_loot_table(world, &block_entity, None);
        block_entity.get_inventory()
    });
    inventory.ok_or_else(|| {
        let [x, y, z] = coordinates(pos);
        not_a_container.create_without_context(x, y, z)
    })
}

fn coordinates(pos: &BlockPos) -> [TextComponent; 3] {
    [pos.0.x, pos.0.y, pos.0.z].map(|value| TextComponent::text(value.to_string()))
}

fn modify(context: &CommandContext, modifier: &Value, stack: ItemStack) -> ItemStack {
    let source = &context.source;
    let params = LootContextParameters {
        world: Some(source.world()),
        this_entity: source.entity.as_deref(),
        position: Some(source.position),
        ..Default::default()
    };
    let mut stack = apply_item_modifier(modifier, stack, &params);
    if !stack.is_empty() {
        stack.item_count = stack.item_count.min(stack.get_max_stack_size());
    }
    stack
}

/// Changes the slots of every target with `change`, which returns the number of changed slots.
fn change_slots(
    context: &CommandContext,
    kind: ItemTargetKind,
    selector: &SlotSelector,
    selected: &Cell<usize>,
    mut change: impl FnMut(&SlotCollection, &SlotSelector) -> usize,
) -> Result<ResponseTracker<ItemTarget>, CommandSyntaxError> {
    let slots = LootResourceArgumentType::get(context, "slots")?;
    let mut tracker = ResponseTracker::new();
    let targets = kind.targets(
        context,
        "target",
        &slots.value,
        &ERROR_TARGET_NOT_A_CONTAINER,
    )?;
    for (target, slots) in targets {
        let count = change(&slots, selector);
        if count > 0
            && let ItemTarget::Entity(entity) = &target
            && let Some(player) = entity.get_player()
        {
            player.sync_inventory_to_client();
        }
        tracker.track(target, count as i32);
    }
    if selected.get() == 0 {
        return Err(slots.name().map_or_else(
            || ERROR_TARGET_NO_SUCH_UNNAMED_SLOT.create_without_context(),
            |name| ERROR_TARGET_NO_SUCH_SLOT.create_without_context(TextComponent::text(name)),
        ));
    }
    Ok(tracker)
}

/// The translation keys of the messages for a single entity, several entities and a block.
type Messages = [&'static str; 3];

fn respond(
    context: &CommandContext,
    tracker: &ResponseTracker<ItemTarget>,
    item: Option<&ItemStack>,
    [single, multiple, block]: Messages,
) -> CommandExecutorResult {
    let total = || TextComponent::text(tracker.total().to_string());
    let (key, mut arguments) = match tracker.non_zero() {
        Response::None => {
            return Err(item.map_or_else(
                || ERROR_TARGET_NO_CHANGES.create_without_context(),
                |item| {
                    ERROR_TARGET_NO_CHANGES_KNOWN_ITEM
                        .create_without_context(item_display_name(item))
                },
            ));
        }
        Response::Single(ItemTarget::Entity(entity)) => {
            (single, vec![total(), entity.get_display_name()])
        }
        Response::Single(ItemTarget::Block(pos)) => {
            let mut arguments = vec![total()];
            arguments.extend(coordinates(pos));
            (block, arguments)
        }
        Response::Multiple(count) => (multiple, vec![TextComponent::text(count.to_string())]),
    };
    arguments.extend(item.map(item_display_name));
    context
        .source
        .send_feedback(TextComponent::translate_cross(key, key, arguments), true);
    Ok(tracker.total())
}

fn set_items(
    context: &CommandContext,
    kind: ItemTargetKind,
    mode: ItemProviderMode,
    items: Vec<ItemStack>,
    known_item: Option<&ItemStack>,
) -> CommandExecutorResult {
    let selected = Rc::default();
    let mut items = ItemProvider::new(items, mode);
    let tracker = change_slots(
        context,
        kind,
        &SlotSelector::counting(&selected),
        &selected,
        |slots, selector| {
            items.restart();
            slots.replace(&mut items, selector)
        },
    )?;
    let messages = if known_item.is_some() {
        [
            translation::java::COMMANDS_ITEM_ENTITY_REPLACE_SUCCESS_SINGLE_KNOWN_ITEM,
            translation::java::COMMANDS_ITEM_ENTITY_REPLACE_SUCCESS_MULTIPLE_KNOWN_ITEM,
            translation::java::COMMANDS_ITEM_BLOCK_REPLACE_SUCCESS_KNOWN_ITEM,
        ]
    } else {
        [
            translation::java::COMMANDS_ITEM_ENTITY_REPLACE_SUCCESS_SINGLE,
            translation::java::COMMANDS_ITEM_ENTITY_REPLACE_SUCCESS_MULTIPLE,
            translation::java::COMMANDS_ITEM_BLOCK_REPLACE_SUCCESS,
        ]
    };
    respond(context, &tracker, known_item, messages)
}

fn set_item(
    context: &CommandContext,
    kind: ItemTargetKind,
    mode: ItemProviderMode,
    count: i32,
) -> CommandExecutorResult {
    // Vanilla resolves the targets first, so a missing target wins over an overstacked count.
    kind.access(context, "target")?;
    let mut item = ItemStackArgumentType::get(context, "item")?;
    // Vanilla `ItemInput.createItemStack`: a count above the item's max stack size is refused.
    let max_stack_size = item.get_max_stack_size();
    if count > i32::from(max_stack_size) {
        return Err(ERROR_STACK_TOO_BIG.create_without_context(
            TextComponent::text(format!("minecraft:{}", item.item.registry_key)),
            TextComponent::text(max_stack_size.to_string()),
        ));
    }
    item.item_count = count as u8;
    set_items(context, kind, mode, vec![item.clone()], Some(&item))
}

fn copy_items(
    context: &CommandContext,
    target: ItemTargetKind,
    source: ItemTargetKind,
    mode: ItemProviderMode,
    modifier: Option<&Value>,
) -> CommandExecutorResult {
    let slots = LootResourceArgumentType::get(context, "sourceSlots")?;
    let mut items = source.items(context, "source", &slots)?;
    if items.is_empty() {
        return Err(slots.name().map_or_else(
            || ERROR_SOURCE_NO_SUCH_UNNAMED_SLOT.create_without_context(),
            |name| ERROR_SOURCE_NO_SUCH_SLOT.create_without_context(TextComponent::text(name)),
        ));
    }
    if let Some(modifier) = modifier {
        items = items
            .into_iter()
            .map(|item| modify(context, modifier, item))
            .collect();
    }
    set_items(context, target, mode, items, None)
}

fn modify_items(context: &CommandContext, kind: ItemTargetKind) -> CommandExecutorResult {
    let modifier = LootResourceArgumentType::get(context, "modifier")?;
    let selected = Rc::default();
    let selector =
        SlotSelector::counting(&selected).filter(Rc::new(|stack: &ItemStack| !stack.is_empty()));
    let tracker = change_slots(context, kind, &selector, &selected, |slots, selector| {
        let mut changed = 0;
        slots.modify(
            &mut |slot| {
                if slot.set(modify(context, &modifier.value, slot.get())) {
                    changed += 1;
                }
            },
            selector,
        );
        changed
    })?;
    let messages = [
        translation::java::COMMANDS_ITEM_ENTITY_MODIFY_SUCCESS_SINGLE,
        translation::java::COMMANDS_ITEM_ENTITY_MODIFY_SUCCESS_MULTIPLE,
        translation::java::COMMANDS_ITEM_BLOCK_MODIFY_SUCCESS,
    ];
    respond(context, &tracker, None, messages)
}

fn slots_with_items(target: ItemTargetKind, mode: ItemProviderMode) -> RequiredArgumentBuilder {
    let mut from = literal("from");
    for source in ItemTargetKind::ALL {
        from = from.then(source.branch("source", |builder| {
            builder.then(
                argument("sourceSlots", LootResourceArgumentType::SlotSource)
                    .executes(move |context: &CommandContext| -> CommandExecutorResult {
                        copy_items(context, target, source, mode, None)
                    })
                    .then(
                        argument("modifier", LootResourceArgumentType::ItemModifier).executes(
                            move |context: &CommandContext| -> CommandExecutorResult {
                                let modifier = LootResourceArgumentType::get(context, "modifier")?;
                                copy_items(context, target, source, mode, Some(&modifier.value))
                            },
                        ),
                    ),
            )
        }));
    }
    argument("slots", LootResourceArgumentType::SlotSource)
        .then(from)
        .then(
            literal("with").then(
                argument("item", ItemStackArgumentType)
                    .executes(move |context: &CommandContext| -> CommandExecutorResult {
                        set_item(context, target, mode, 1)
                    })
                    .then(argument("count", IntegerArgumentType::new(1, 99)).executes(
                        move |context: &CommandContext| -> CommandExecutorResult {
                            let count = IntegerArgumentType::get(context, "count")?;
                            set_item(context, target, mode, count)
                        },
                    )),
            ),
        )
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let mut builder = command("item", DESCRIPTION).requires(PERMISSION);
    for (name, mode) in [
        ("replace", ItemProviderMode::Once),
        ("fill", ItemProviderMode::Cycle),
        ("override", ItemProviderMode::OrElseEmpty),
    ] {
        let mut branch = literal(name);
        for target in ItemTargetKind::ALL {
            branch = branch.then(target.branch("target", |builder| {
                builder.then(slots_with_items(target, mode))
            }));
        }
        builder = builder.then(branch);
    }
    let mut branch = literal("modify");
    for target in ItemTargetKind::ALL {
        branch = branch.then(target.branch("target", |builder| {
            builder.then(
                argument("slots", LootResourceArgumentType::SlotSource).then(
                    argument("modifier", LootResourceArgumentType::ItemModifier).executes(
                        move |context: &CommandContext| -> CommandExecutorResult {
                            modify_items(context, target)
                        },
                    ),
                ),
            )
        }));
    }
    dispatcher.register(builder.then(branch));
}

#[cfg(test)]
mod tests {
    use pumpkin_data::{entity::EntityType, translation};
    use pumpkin_util::math::vector3::Vector3;

    use crate::entity::{Entity, passive::cow::CowEntity};
    use crate::world::scoreboard::server_tests::{TestResult, run, server, shutdown};

    /// The translation key of the error a command fails with.
    fn error_key(
        result: Result<i32, crate::command::errors::command_syntax_error::CommandSyntaxError>,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let Err(error) = result else {
            return Err("the command succeeded".into());
        };
        Ok(serde_json::to_value(error.message)?["translate"].clone())
    }

    /// Vanilla `item replace ... with <item> <count>` finds the targets (`ItemAccessor`) before
    /// `ItemInput.createItemStack` refuses a count above the max stack size, and checks for a
    /// container only after that.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_overstacked_count_is_refused_in_vanilla_order() -> TestResult {
        let folder = tempfile::tempdir()?;
        let server = server(&folder).await?;
        let worlds = server.worlds.load();
        let world = &worlds[0];
        let replace = |target: &str, item: &str| {
            run(
                &server,
                world,
                &format!("item replace {target} with {item}"),
            )
        };
        assert_eq!(
            error_key(replace("entity @e[type=cow] weapon.mainhand", "dirt 70"))?,
            translation::java::ARGUMENT_ENTITY_NOTFOUND_ENTITY
        );
        assert_eq!(
            error_key(replace("block 3000000 64 3000000 container.0", "dirt 70"))?,
            translation::java::ARGUMENT_POS_UNLOADED
        );
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::COW,
        ));
        world.spawn_entity(cow);
        assert_eq!(
            error_key(replace("entity @e[type=cow] weapon.mainhand", "dirt 70"))?,
            translation::java::ARGUMENTS_ITEM_OVERSTACKED
        );
        assert_eq!(
            error_key(replace(
                "entity @e[type=cow] weapon.mainhand",
                "diamond_sword 2"
            ))?,
            translation::java::ARGUMENTS_ITEM_OVERSTACKED
        );
        run(
            &server,
            world,
            "item replace entity @e[type=cow] weapon.mainhand with dirt 64",
        )
        .map_err(|error| error.message.get_text())?;
        drop(worlds);
        shutdown(&server).await;
        Ok(())
    }
}
