use std::sync::{Arc, atomic::Ordering};

use super::redstone::{binary_redstone_change, block_receives_redstone_power};
use crate::block::entities::command_block::CommandBlockEntity;
use crate::command::CommandSender;
use crate::entity::EntityBase;
use crate::plugin::api::events::server::server_command::CommandBlockSender;
use crate::{
    block::{
        BlockBehaviour, BlockMetadata, CanPlaceAtArgs, NormalUseArgs, OnNeighborUpdateArgs,
        OnPlaceArgs, OnScheduledTickArgs, PlacedArgs, registry::BlockActionResult,
    },
    server::Server,
    world::World,
};

use pumpkin_data::block_properties::{CommandBlockLikeProperties, Facing};
use pumpkin_data::{Block, BlockId, BlockState, BlockStateId, FacingExt, Rotation};

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::{codec::var_int::VarInt, java::client::play::CBlockEntityData};
use pumpkin_util::{GameMode, PermissionLvl, math::position::BlockPos, text::TextComponent};
use pumpkin_world::tick::TickPriority;
use tracing::warn;

pub struct CommandBlock;

impl CommandBlock {
    fn get_relative_facing(
        world: &World,
        pos: &BlockPos,
        dir: Facing,
    ) -> Option<(BlockPos, CommandBlockLikeProperties)> {
        let target_pos = pos.offset(dir.to_block_direction().to_offset());
        let (block, state_id) = world.get_block_and_state_id(&target_pos);
        if !matches!(
            block.id,
            BlockId::COMMAND_BLOCK
                | BlockId::CHAIN_COMMAND_BLOCK
                | BlockId::REPEATING_COMMAND_BLOCK
        ) {
            return None;
        }

        let props = CommandBlockLikeProperties::from_state_id(state_id);

        Some((target_pos, props))
    }

    /// Equivalent to vanilla `CommandBlockEntity.markConditionMet()`. Conditional
    /// command blocks inspect the command block behind their own facing direction.
    fn conditions_met(world: &World, pos: &BlockPos) -> bool {
        let (_block, state_id) = world.get_block_and_state_id(pos);
        let props = CommandBlockLikeProperties::from_state_id(state_id);

        if !props.conditional {
            return true;
        }

        let Some(before) = Self::get_relative_facing(world, pos, props.facing.opposite()) else {
            return false;
        };
        let Some(before_entity) = world.get_block_entity(&before.0) else {
            warn!("Command block has no matching entity");
            return false;
        };
        let Some(command_entity) = before_entity.as_any().downcast_ref::<CommandBlockEntity>()
        else {
            warn!("Block entity at {} is not a command block", before.0);
            return false;
        };

        command_entity.success_count.load(Ordering::Relaxed) > 0
    }

    fn mark_condition_met(
        world: &World,
        command_block: &CommandBlockEntity,
        pos: &BlockPos,
    ) -> bool {
        let condition_met = Self::conditions_met(world, pos);
        command_block
            .condition_met
            .store(condition_met, Ordering::Release);
        condition_met
    }

    /// Mirrors `CommandBlockEntity.setAutomatic` when `loadAdditional` transitions `auto` from
    /// `false` to `true` on an unpowered non-sequence command block.
    pub(crate) fn schedule_auto_if_needed(
        world: &World,
        command_block: &CommandBlockEntity,
        pos: &BlockPos,
        previous_auto: bool,
    ) {
        if previous_auto
            || !command_block.auto.load(Ordering::Relaxed)
            || command_block.powered.load(Ordering::Relaxed)
        {
            return;
        }
        let block = world.get_block(pos);
        if !matches!(
            block.id,
            BlockId::COMMAND_BLOCK | BlockId::REPEATING_COMMAND_BLOCK
        ) {
            return;
        }
        Self::mark_condition_met(world, command_block, pos);
        world.schedule_block_tick(block, *pos, 1, TickPriority::Normal);
    }

    /// Vanilla `CommandBlockEntity.onModeSwitch`.
    pub(crate) fn on_mode_switch(
        world: &World,
        command_block: &CommandBlockEntity,
        pos: &BlockPos,
    ) {
        let block = world.get_block(pos);
        if block.id == BlockId::REPEATING_COMMAND_BLOCK
            && (command_block.powered.load(Ordering::Relaxed)
                || command_block.auto.load(Ordering::Relaxed))
        {
            Self::mark_condition_met(world, command_block, pos);
            world.schedule_block_tick(block, *pos, 1, TickPriority::Normal);
        }
    }

    /// Mirrors vanilla CommandBlock.setPoweredAndUpdate: only a power edge mutates
    /// the powered state, and a REDSTONE-mode rising edge records the condition and
    /// schedules execution one tick later. Chain/automatic blocks do not schedule
    /// themselves from the edge.
    fn update(
        world: &Arc<World>,
        block: &Block,
        command_block: &CommandBlockEntity,
        pos: &BlockPos,
        powered: bool,
    ) {
        let was_powered = command_block.powered.load(Ordering::Relaxed);
        if was_powered == powered || !binary_redstone_change(world, pos, powered) {
            return;
        }

        command_block.powered.store(powered, Ordering::Relaxed);
        if !powered
            || command_block.auto.load(Ordering::Relaxed)
            || block.id == Block::CHAIN_COMMAND_BLOCK.id
        {
            return;
        }

        Self::mark_condition_met(world, command_block, pos);
        world.schedule_block_tick(block, *pos, 1, TickPriority::Normal);
    }

    /// Vanilla `BaseCommandBlock.performCommand`. Runs at most once a tick and returns `false`
    /// when it has already run.
    fn perform_command(
        server: &Arc<Server>,
        world: &Arc<World>,
        command_entity: &Arc<CommandBlockEntity>,
    ) -> bool {
        let game_time = world.get_world_age();
        if command_entity.last_execution.load(Ordering::Relaxed) == game_time {
            return false;
        }

        let command = command_entity
            .command
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if command.eq_ignore_ascii_case("Searge") {
            command_entity.set_last_output(Some(TextComponent::text("#itzlipofutzli")));
            command_entity.success_count.store(1, Ordering::Relaxed);
            return true;
        }

        command_entity.success_count.store(0, Ordering::Relaxed);
        if world.level_info.load().game_rules.command_blocks_work && !command.is_empty() {
            command_entity.set_last_output(None);
            let source = CommandSender::CommandBlock(command_entity.clone(), world.clone())
                .into_source(server)
                .with_command_block_sender(CommandBlockSender::Block {
                    world: world.clone(),
                    pos: command_entity.position,
                });
            // Paper: a cancelled `ServerCommandEvent` returns at once, without updating
            // `LastExecution`.
            if !source.perform_command_block_command(&command) {
                return true;
            }
        }

        command_entity.last_execution.store(
            if command_entity.update_last_execution {
                game_time
            } else {
                CommandBlockEntity::NO_LAST_EXECUTION
            },
            Ordering::Relaxed,
        );
        true
    }

    fn chain_execute(server: &Arc<Server>, world: &Arc<World>, start: BlockPos) {
        let limit = world
            .level_info
            .load()
            .game_rules
            .max_command_sequence_length;
        let mut pos = start;

        for _ in 0..limit {
            let (block, state_id) = world.get_block_and_state_id(&pos);
            if block.id != Block::CHAIN_COMMAND_BLOCK.id {
                return;
            }
            let Some(command_entity) = world
                .get_block_entity(&pos)
                .and_then(|entity| Arc::downcast::<CommandBlockEntity>(entity).ok())
            else {
                return;
            };
            let props = CommandBlockLikeProperties::from_state_id(state_id);

            if command_entity.powered.load(Ordering::Relaxed)
                || command_entity.auto.load(Ordering::Relaxed)
            {
                if Self::mark_condition_met(world, &command_entity, &pos) {
                    if !Self::perform_command(server, world, &command_entity) {
                        return;
                    }
                    world.update_neighbour_for_output_signal(&pos, block);
                } else if props.conditional {
                    command_entity.success_count.store(0, Ordering::Relaxed);
                }
            }

            // Each chain block's own facing leads on, so chains can turn.
            pos = pos.offset(props.facing.to_block_direction().to_offset());
        }
        warn!(
            "Command Block chain tried to execute more than {} steps!",
            limit.max(0)
        );
    }
}

impl BlockMetadata for CommandBlock {
    fn ids() -> Box<[BlockId]> {
        [
            BlockId::COMMAND_BLOCK,
            BlockId::CHAIN_COMMAND_BLOCK,
            BlockId::REPEATING_COMMAND_BLOCK,
        ]
        .into()
    }
}

impl BlockBehaviour for CommandBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut props = CommandBlockLikeProperties::default(args.block);
        props.facing = args.player.get_entity().get_facing().opposite();
        props.to_state_id(args.block)
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        {
            if args.player.permission_lvl.load() < PermissionLvl::Two {
                return BlockActionResult::Pass;
            }
            let Some(block_entity) = args.world.get_block_entity(args.position) else {
                return BlockActionResult::Pass;
            };
            args.world.update_block_entity(&block_entity);
            // Vanilla `ServerPlayer.openCommandBlock`: only who opens the screen gets the data.
            let mut nbt = NbtCompound::new();
            block_entity.write_nbt(&mut nbt);
            let bytes = pumpkin_nbt::Nbt::from(nbt).write_unnamed();
            args.player.try_send_client_packet(&CBlockEntityData::new(
                *args.position,
                VarInt(block_entity.get_id() as i32),
                bytes.as_ref().into(),
            ));
            BlockActionResult::SuccessServer
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        {
            if let Some(block_entity) = args.world.get_block_entity(args.position) {
                if block_entity.resource_location() != CommandBlockEntity::ID {
                    return;
                }
                let Some(command_entity) =
                    block_entity.as_any().downcast_ref::<CommandBlockEntity>()
                else {
                    warn!("Block entity at {} is not a command block", args.position);
                    return;
                };

                Self::update(
                    args.world,
                    args.block,
                    command_entity,
                    args.position,
                    block_receives_redstone_power(args.world, args.position),
                );
            }
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let Some(command_entity) = args
            .world
            .get_block_entity(args.position)
            .and_then(|entity| Arc::downcast::<CommandBlockEntity>(entity).ok())
        else {
            return;
        };
        let Some(server) = args.world.server.upgrade() else {
            return;
        };

        let block = args.world.get_block(args.position);
        let state_id = args.world.get_block_state_id(args.position);
        let props = CommandBlockLikeProperties::from_state_id(state_id);
        let was_condition_met = command_entity.condition_met.load(Ordering::Acquire);

        let should_execute = if block == &Block::REPEATING_COMMAND_BLOCK {
            // Vanilla computes the next condition before using the condition captured
            // for this tick.
            Self::mark_condition_met(args.world, &command_entity, args.position);
            was_condition_met
        } else if block == &Block::COMMAND_BLOCK {
            was_condition_met
        } else {
            // Sequence command blocks execute only as part of a chain.
            false
        };

        if should_execute {
            Self::perform_command(&server, args.world, &command_entity);
            Self::chain_execute(
                &server,
                args.world,
                args.position
                    .offset(props.facing.to_block_direction().to_offset()),
            );
        } else if props.conditional {
            command_entity.success_count.store(0, Ordering::Release);
        }

        let is_auto = command_entity.auto.load(Ordering::Relaxed);
        let can_run = command_entity.powered.load(Ordering::Relaxed) || is_auto;
        if block == &Block::REPEATING_COMMAND_BLOCK && can_run {
            args.world
                .schedule_block_tick(block, *args.position, 1, TickPriority::Normal);
        }

        args.world
            .update_neighbour_for_output_signal(args.position, block);
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        if let Some(player) = args.player
            && player.gamemode.load() == GameMode::Creative
        {
            return true;
        }

        false
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let send_command_feedback = args
            .world
            .level_info
            .load()
            .game_rules
            .send_command_feedback;

        let command_entity = if let Some(block_entity) = args.world.get_block_entity(args.position)
            && let Ok(existing) = Arc::downcast::<CommandBlockEntity>(block_entity)
        {
            existing
                .track_output
                .store(send_command_feedback, Ordering::Relaxed);
            if args.block.id == Block::CHAIN_COMMAND_BLOCK.id {
                existing.auto.store(true, Ordering::Relaxed);
            }
            existing
        } else {
            let entity = Arc::new(CommandBlockEntity::new(
                *args.position,
                send_command_feedback,
                args.block.id == Block::CHAIN_COMMAND_BLOCK.id,
            ));
            args.world.add_block_entity(entity.clone());
            entity
        };

        Self::update(
            args.world,
            args.block,
            &command_entity,
            args.position,
            block_receives_redstone_power(args.world, args.position),
        );
    }

    fn get_comparator_output(&self, args: crate::block::GetComparatorOutputArgs<'_>) -> Option<u8> {
        {
            let entity = args.world.get_block_entity(args.position);

            entity.map_or_else(
                || {
                    warn!("Command block is missing its corresponding block entity");
                    None
                },
                |entity| {
                    let command_block_entity: Option<&CommandBlockEntity> =
                        entity.as_any().downcast_ref();
                    command_block_entity
                        .map(|e| e.success_count.load(Ordering::Acquire).min(255) as u8)
                },
            )
        }
    }

    fn rotate(
        &self,
        block: &Block,
        state_id: BlockStateId,
        rotation: Rotation,
    ) -> &'static BlockState {
        let mut props = CommandBlockLikeProperties::from_state_id(state_id);
        props.facing = rotation
            .rotate(props.facing.to_block_direction())
            .to_facing();
        BlockState::from_id(props.to_state_id(block))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_world::world::BlockFlags;

    use super::*;
    use crate::plugin::{
        BoxFuture, EventRwHandler,
        api::events::{
            EventPriority, player::unknown_command::UnknownCommandEvent,
            server::server_command::ServerCommandEvent,
        },
    };

    /// Records the `ServerCommandEvent`s and `UnknownCommandEvent`s in their order, and cancels
    /// or changes the commands it is told to.
    #[derive(Default)]
    pub struct Recorder {
        pub log: Mutex<Vec<String>>,
        /// Cancels every command that contains this.
        pub cancel: Option<&'static str>,
        /// Changes every command to this.
        pub rewrite: Option<&'static str>,
    }

    pub fn describe(sender: Option<&CommandBlockSender>) -> String {
        match sender {
            Some(CommandBlockSender::Block { pos, .. }) => {
                format!("block {} {} {}", pos.0.x, pos.0.y, pos.0.z)
            }
            Some(CommandBlockSender::Minecart { entity_id }) => format!("minecart {entity_id}"),
            None => "console".to_owned(),
        }
    }

    impl Recorder {
        pub(crate) fn register(server: &Arc<Server>, recorder: &Arc<Self>) {
            server
                .plugin_manager
                .register_blocking::<ServerCommandEvent, _>(
                    recorder.clone(),
                    EventPriority::Normal,
                    None,
                );
            server
                .plugin_manager
                .register_blocking::<UnknownCommandEvent, _>(
                    recorder.clone(),
                    EventPriority::Normal,
                    None,
                );
        }

        pub(crate) fn log(&self) -> Vec<String> {
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }

        fn push(&self, entry: String) {
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(entry);
        }
    }

    impl EventRwHandler<ServerCommandEvent> for Recorder {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut ServerCommandEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.push(format!(
                    "server '{}' {}",
                    event.command,
                    describe(event.command_block.as_ref())
                ));
                if self.cancel.is_some_and(|text| event.command.contains(text)) {
                    event.cancelled = true;
                } else if let Some(rewrite) = self.rewrite {
                    rewrite.clone_into(&mut event.command);
                }
            })
        }
    }

    impl EventRwHandler<UnknownCommandEvent> for Recorder {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut UnknownCommandEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.push(format!(
                    "unknown '{}' {} player={}",
                    event.command,
                    describe(event.command_block.as_ref()),
                    event.sender.is_some()
                ));
            })
        }
    }

    async fn test_world() -> (tempfile::TempDir, Arc<Server>, Arc<World>) {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for cx in -1..=1 {
            for cz in -1..=1 {
                let chunk = Vector2::new(cx, cz);
                world
                    .level
                    .loaded_chunks
                    .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
            }
        }
        (folder, server, world)
    }

    /// Puts a command block facing east with `command`, without placement callbacks.
    fn command_block(
        world: &Arc<World>,
        block: &Block,
        pos: BlockPos,
        command: &str,
    ) -> Arc<CommandBlockEntity> {
        let mut props = CommandBlockLikeProperties::default(block);
        props.facing = Facing::East;
        world.set_block_state(
            &pos,
            props.to_state_id(block),
            BlockFlags::NOTIFY_LISTENERS
                | BlockFlags::UPDATE_KNOWN_SHAPE
                | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
        let entity = Arc::new(CommandBlockEntity::new(
            pos,
            true,
            block.id == Block::CHAIN_COMMAND_BLOCK.id,
        ));
        entity.set_command(command.to_owned());
        world.add_block_entity(entity.clone());
        entity
    }

    fn success(entity: &CommandBlockEntity) -> u32 {
        entity.success_count.load(Ordering::Relaxed)
    }

    fn last_output(entity: &CommandBlockEntity) -> Option<TextComponent> {
        entity
            .last_output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Paper `BaseCommandBlock.performCommand`: the event gets the command without its `/` and
    /// the block as the sender. A cancel returns at once: no success, no output, and
    /// `LastExecution` stays, so the block can run (and fire the event) again in the same tick.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_server_command_event_skips_the_command_and_last_execution() {
        let (_folder, server, world) = test_world().await;
        let pos = BlockPos::new(0, 1, 0);
        let entity = command_block(&world, &Block::COMMAND_BLOCK, pos, "/say hi");
        entity.set_last_output(Some(TextComponent::text("old")));
        entity.success_count.store(3, Ordering::Relaxed);
        let recorder = Arc::new(Recorder {
            cancel: Some("say"),
            ..Recorder::default()
        });
        Recorder::register(&server, &recorder);

        assert!(CommandBlock::perform_command(&server, &world, &entity));
        assert_eq!(recorder.log(), ["server 'say hi' block 0 1 0"]);
        assert_eq!(success(&entity), 0);
        assert_eq!(last_output(&entity), None);
        assert_eq!(
            entity.last_execution.load(Ordering::Relaxed),
            CommandBlockEntity::NO_LAST_EXECUTION
        );

        assert!(CommandBlock::perform_command(&server, &world, &entity));
        assert_eq!(recorder.log().len(), 2);
        server.shutdown().await;
    }

    /// Paper: the command of the event runs, and a command that does not parse fires
    /// `UnknownCommandEvent` with the command block as the sender, after the
    /// `ServerCommandEvent`.
    #[tokio::test(flavor = "multi_thread")]
    async fn changed_command_runs_and_an_unknown_one_names_the_block() {
        let (_folder, server, world) = test_world().await;
        let pos = BlockPos::new(2, 1, 0);
        let entity = command_block(&world, &Block::COMMAND_BLOCK, pos, "say hi");
        let recorder = Arc::new(Recorder {
            rewrite: Some("nonexistentcmd"),
            ..Recorder::default()
        });
        Recorder::register(&server, &recorder);

        assert!(CommandBlock::perform_command(&server, &world, &entity));
        assert_eq!(
            recorder.log(),
            [
                "server 'say hi' block 2 1 0",
                "unknown 'nonexistentcmd' block 2 1 0 player=false"
            ]
        );
        assert_eq!(success(&entity), 0);
        assert!(
            last_output(&entity).is_some(),
            "the error goes to LastOutput"
        );
        assert_eq!(
            entity.last_execution.load(Ordering::Relaxed),
            world.get_world_age()
        );
        server.shutdown().await;
    }

    /// Paper trims one `/` before the event and one more before parsing, so `//say hi` runs
    /// `say hi`, even without a plugin.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_slashes_are_trimmed_like_paper() {
        let (_folder, server, world) = test_world().await;
        let entity = command_block(
            &world,
            &Block::COMMAND_BLOCK,
            BlockPos::new(0, 2, 0),
            "//say hi",
        );
        assert!(CommandBlock::perform_command(&server, &world, &entity));
        assert_eq!(success(&entity), 1);
        server.shutdown().await;
    }

    /// Paper trims exactly two slashes: `///say hi` parses `/say hi`, which is unknown.
    #[tokio::test(flavor = "multi_thread")]
    async fn three_slashes_leave_an_unknown_command() {
        let (_folder, server, world) = test_world().await;
        let entity = command_block(
            &world,
            &Block::COMMAND_BLOCK,
            BlockPos::new(0, 3, 0),
            "///say hi",
        );
        let recorder = Arc::new(Recorder::default());
        Recorder::register(&server, &recorder);
        assert!(CommandBlock::perform_command(&server, &world, &entity));
        assert_eq!(
            recorder.log(),
            [
                "server '//say hi' block 0 3 0",
                "unknown '/say hi' block 0 3 0 player=false"
            ]
        );
        assert_eq!(success(&entity), 0);
        server.shutdown().await;
    }

    /// Without a plugin `/say hi` runs as before, and `Searge` fires no event (Paper).
    #[tokio::test(flavor = "multi_thread")]
    async fn plain_commands_and_searge_are_unchanged() {
        let (_folder, server, world) = test_world().await;
        let entity = command_block(
            &world,
            &Block::COMMAND_BLOCK,
            BlockPos::new(0, 4, 0),
            "/say hi",
        );
        assert!(CommandBlock::perform_command(&server, &world, &entity));
        assert_eq!(success(&entity), 1);
        assert_eq!(
            entity.last_execution.load(Ordering::Relaxed),
            world.get_world_age()
        );

        let searge = command_block(
            &world,
            &Block::COMMAND_BLOCK,
            BlockPos::new(0, 5, 0),
            "Searge",
        );
        let recorder = Arc::new(Recorder::default());
        Recorder::register(&server, &recorder);
        assert!(CommandBlock::perform_command(&server, &world, &searge));
        assert!(recorder.log().is_empty());
        assert_eq!(success(&searge), 1);
        server.shutdown().await;
    }

    /// A cancelled block still lets its chain run on (Paper `executeChain` stops only when
    /// `performCommand` returns false).
    #[tokio::test(flavor = "multi_thread")]
    async fn chain_runs_on_after_a_cancelled_block() {
        let (_folder, server, world) = test_world().await;
        let first = command_block(
            &world,
            &Block::COMMAND_BLOCK,
            BlockPos::new(0, 6, 0),
            "say blockme",
        );
        let chain = command_block(
            &world,
            &Block::CHAIN_COMMAND_BLOCK,
            BlockPos::new(1, 6, 0),
            "say b",
        );
        first.condition_met.store(true, Ordering::Release);
        let recorder = Arc::new(Recorder {
            cancel: Some("blockme"),
            ..Recorder::default()
        });
        Recorder::register(&server, &recorder);

        CommandBlock.on_scheduled_tick(OnScheduledTickArgs {
            world: &world,
            block: &Block::COMMAND_BLOCK,
            position: &BlockPos::new(0, 6, 0),
        });
        assert_eq!(
            recorder.log(),
            [
                "server 'say blockme' block 0 6 0",
                "server 'say b' block 1 6 0"
            ]
        );
        assert_eq!(success(&first), 0);
        assert_eq!(success(&chain), 1);
        server.shutdown().await;
    }
}
