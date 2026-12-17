#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_set_command_block(&self, player: &Arc<Player>, command: &SSetCommandBlock<'_>) {
        if !player.is_creative() || player.permission_lvl.load() < PermissionLvl::Two {
            player.send_system_message(&TextComponent::translate_cross(
                translation::java::ADVMODE_NOTALLOWED,
                translation::java::ADVMODE_NOTALLOWED,
                [],
            ));
            return;
        }
        let Ok(mode) = CommandBlockMode::try_from(command.mode) else {
            self.try_kick(&TextComponent::text("Invalid Command block mode"));
            return;
        };
        let pos = command.pos;
        let world = player.world();
        let Some(command_block) = world
            .get_block_entity(&pos)
            .and_then(|entity| Arc::downcast::<CommandBlockEntity>(entity).ok())
        else {
            return;
        };

        let (old_block, old_state_id) = world.get_block_and_state_id(&pos);
        let block = match mode {
            CommandBlockMode::Chain => &Block::CHAIN_COMMAND_BLOCK,
            CommandBlockMode::Repeating => &Block::REPEATING_COMMAND_BLOCK,
            CommandBlockMode::Impulse => &Block::COMMAND_BLOCK,
        };
        let mut props = CommandBlockLikeProperties::from_state_id(old_state_id);
        props.conditional = command.is_conditional();
        let state_id = props.to_state_id(block);
        if state_id != old_state_id {
            world.set_block_state(
                &pos,
                state_id,
                BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
            );
            world.add_block_entity(command_block.clone());
        }

        command_block.set_command(command.command.to_string());
        command_block
            .track_output
            .store(command.track_output(), Ordering::Relaxed);
        if !command.track_output() {
            command_block.set_last_output(None);
        }

        let was_automatic = command_block
            .auto
            .swap(command.is_automatic(), Ordering::Relaxed);
        CommandBlock::schedule_auto_if_needed(&world, &command_block, &pos, was_automatic);
        if old_block != block {
            CommandBlock::on_mode_switch(&world, &command_block, &pos);
        }
        command_block.dirty.store(true, Ordering::Relaxed);

        let enabled = world.level_info.load().game_rules.command_blocks_work;
        if enabled {
            let block_entity: Arc<dyn BlockEntity> = command_block;
            world.update_block_entity(&block_entity);
        }
        if !command.command.is_empty() {
            let key = if enabled {
                translation::java::ADVMODE_SETCOMMAND_SUCCESS
            } else {
                translation::java::ADVMODE_SETCOMMAND_DISABLED
            };
            player.send_system_message(&TextComponent::translate_cross(
                key,
                key,
                [TextComponent::text(command.command.to_string())],
            ));
        }
    }
}
