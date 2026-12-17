use std::sync::Arc;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::item::ItemStackArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::item_display_name;
use crate::entity::EntityBase;
use crate::entity::player::Player;

const DESCRIPTION: &str = "Give items to player(s).";
const PERMISSION: &str = "minecraft:command.give";

const MAX_STACKS: i32 = 100;

const ERROR_TOO_MANY_ITEMS: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_GIVE_FAILED_TOOMANYITEMS,
    translation::java::COMMANDS_GIVE_FAILED_TOOMANYITEMS,
);

struct GiveExecutor {
    has_count: bool,
}

fn give_stack(player: &Player, mut stack: ItemStack) {
    let mut single = stack.clone();
    single.item_count = 1;
    if player.inventory().insert_stack_anywhere(&mut stack) && stack.is_empty() {
        let drop = player.create_dropped_item(single);
        drop.make_fake();
        player.world().spawn_entity(Arc::new(drop));
        let pitch = (rand::random::<f32>() - rand::random::<f32>()).mul_add(0.7, 1.0) * 2.0;
        player.world().play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Players,
            &player.position(),
            0.2,
            pitch,
        );
    } else {
        let drop = player.create_dropped_item(stack);
        drop.set_pickup_delay(0);
        drop.set_target(player.gameprofile.id);
        player.world().spawn_entity(Arc::new(drop));
    }
}

impl CommandExecutor for GiveExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_players(context, "targets")?;
        let mut item = ItemStackArgumentType::get(context, "item")?;
        item.item_count = 1;
        let count = if self.has_count {
            IntegerArgumentType::get(context, "count")?
        } else {
            1
        };
        let max_stack_size = i32::from(item.get_max_stack_size());
        let max_count = max_stack_size * MAX_STACKS;
        if count > max_count {
            return Err(ERROR_TOO_MANY_ITEMS.create_without_context(
                TextComponent::text(max_count.to_string()),
                item_display_name(&item),
            ));
        }

        for target in &targets {
            let mut remaining = count;
            while remaining > 0 {
                let size = remaining.min(max_stack_size);
                remaining -= size;
                let mut stack = item.clone();
                stack.item_count = size as u8;
                give_stack(target, stack);
            }
        }

        let (key, target) = match targets.as_slice() {
            [target] => (
                translation::java::COMMANDS_GIVE_SUCCESS_SINGLE,
                target.get_display_name(),
            ),
            targets => (
                translation::java::COMMANDS_GIVE_SUCCESS_MULTIPLE,
                TextComponent::text(targets.len().to_string()),
            ),
        };
        let arguments = [
            TextComponent::text(count.to_string()),
            item_display_name(&item),
            target,
        ];
        context.source.send_feedback(
            TextComponent::translate_cross(
                key,
                translation::bedrock::COMMANDS_GIVE_SUCCESS,
                arguments,
            ),
            true,
        );
        Ok(targets.len() as i32)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("give", DESCRIPTION).requires(PERMISSION).then(
            argument("targets", EntityArgumentType::Players).then(
                argument("item", ItemStackArgumentType)
                    .executes(GiveExecutor { has_count: false })
                    .then(
                        argument("count", IntegerArgumentType::with_min(1))
                            .executes(GiveExecutor { has_count: true }),
                    ),
            ),
        ),
    );
}
