use std::sync::Arc;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::item_predicate::{ItemPredicate, ItemPredicateArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::context::command_source::CommandSource;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::{Response, ResponseTracker};
use crate::command::slots::{get_entity_slot, set_entity_slot};
use crate::entity::EntityBase;
use crate::entity::player::Player;

const DESCRIPTION: &str = "Clear your inventory or that of target(s).";
const PERMISSION: &str = "minecraft:command.clear";

const ERROR_SINGLE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::CLEAR_FAILED_SINGLE,
    translation::java::CLEAR_FAILED_SINGLE,
);

const ERROR_MULTIPLE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::CLEAR_FAILED_MULTIPLE,
    translation::java::CLEAR_FAILED_MULTIPLE,
);

/// Vanilla `Inventory.clearOrCountMatchingItems`: goes through the inventory, the crafting grid and
/// the cursor. A `max` of 0 only counts, and a negative one clears everything.
fn clear_player(player: &Player, predicate: &ItemPredicate, max: i32) -> i32 {
    const INVENTORY: std::ops::Range<usize> = 0..36;
    const EQUIPMENT: [usize; 7] = [100, 101, 102, 103, 99, 105, 106];
    const CRAFTING: std::ops::Range<usize> = 500..504;
    const CURSOR: usize = 499;

    let mut count = 0;
    for slot in INVENTORY
        .chain(EQUIPMENT)
        .chain(CRAFTING)
        .chain(std::iter::once(CURSOR))
    {
        let Some(mut stack) = get_entity_slot(player, slot) else {
            continue;
        };
        if stack.is_empty() || !predicate.test(&stack) {
            continue;
        }
        let in_slot = i32::from(stack.item_count);
        if max == 0 {
            count += in_slot;
            continue;
        }
        let taken = if max < 0 {
            in_slot
        } else {
            in_slot.min(max - count)
        };
        if taken > 0 {
            count += taken;
            if taken == in_slot {
                stack = ItemStack::EMPTY.clone();
            } else {
                stack.decrement(taken as u8);
            }
            set_entity_slot(player, slot, stack);
        }
    }
    if max != 0 && count != 0 {
        player.sync_inventory_to_client();
    }
    count
}

fn clear_inventory(
    source: &CommandSource,
    players: &[Arc<Player>],
    predicate: &ItemPredicate,
    max_count: i32,
) -> Result<i32, CommandSyntaxError> {
    let mut tracker = ResponseTracker::new();
    for player in players {
        tracker.track(player.clone(), clear_player(player, predicate, max_count));
    }
    if tracker.total() == 0 {
        return Err(match tracker.any() {
            Response::Single(player) => {
                ERROR_SINGLE.create_without_context(player.get_display_name())
            }
            _ => ERROR_MULTIPLE
                .create_without_context(TextComponent::text(players.len().to_string())),
        });
    }
    let (single, multiple) = if max_count == 0 {
        (
            translation::java::COMMANDS_CLEAR_TEST_SINGLE,
            translation::java::COMMANDS_CLEAR_TEST_MULTIPLE,
        )
    } else {
        (
            translation::java::COMMANDS_CLEAR_SUCCESS_SINGLE,
            translation::java::COMMANDS_CLEAR_SUCCESS_MULTIPLE,
        )
    };
    let (key, target) = match tracker.non_zero() {
        Response::Single(player) => (single, player.get_display_name()),
        Response::Multiple(count) => (multiple, TextComponent::text(count.to_string())),
        Response::None => return Ok(0),
    };
    let total = TextComponent::text(tracker.total().to_string());
    source.send_feedback(
        TextComponent::translate_cross(key, key, [total, target]),
        true,
    );
    Ok(tracker.total())
}

#[derive(Clone, Copy)]
enum ClearStep {
    CallerOnly,
    TargetsOnly,
    WithItem,
    WithMaxCount,
}

struct ClearExecutor {
    step: ClearStep,
}

impl CommandExecutor for ClearExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        match self.step {
            ClearStep::CallerOnly => {
                let player = context.source.as_player_or_err()?;
                clear_inventory(
                    &context.source,
                    std::slice::from_ref(&player),
                    &ItemPredicate::any(),
                    -1,
                )
            }
            ClearStep::TargetsOnly => {
                let targets = EntityArgumentType::get_players(context, "targets")?;
                clear_inventory(&context.source, &targets, &ItemPredicate::any(), -1)
            }
            ClearStep::WithItem => {
                let targets = EntityArgumentType::get_players(context, "targets")?;
                let item = ItemPredicateArgumentType::get(context, "item")?;
                clear_inventory(&context.source, &targets, &item, -1)
            }
            ClearStep::WithMaxCount => {
                let targets = EntityArgumentType::get_players(context, "targets")?;
                let item = ItemPredicateArgumentType::get(context, "item")?;
                let max_count = IntegerArgumentType::get(context, "maxCount")?;
                clear_inventory(&context.source, &targets, &item, max_count)
            }
        }
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("clear", DESCRIPTION)
            .requires(PERMISSION)
            .executes(ClearExecutor {
                step: ClearStep::CallerOnly,
            })
            .then(
                argument("targets", EntityArgumentType::Players)
                    .executes(ClearExecutor {
                        step: ClearStep::TargetsOnly,
                    })
                    .then(
                        argument("item", ItemPredicateArgumentType)
                            .executes(ClearExecutor {
                                step: ClearStep::WithItem,
                            })
                            .then(
                                argument("maxCount", IntegerArgumentType::with_min(0)).executes(
                                    ClearExecutor {
                                        step: ClearStep::WithMaxCount,
                                    },
                                ),
                            ),
                    ),
            ),
    );
}
