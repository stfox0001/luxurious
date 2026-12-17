use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering},
};

use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::{math::position::BlockPos, text::TextComponent};

use super::BlockEntity;
use crate::entity::{component_from_nbt, component_to_nbt};

pub struct CommandBlockEntity {
    pub position: BlockPos,
    pub powered: AtomicBool,
    pub condition_met: AtomicBool,
    pub auto: AtomicBool,
    pub dirty: AtomicBool,
    pub command: StdMutex<String>,
    pub last_output: StdMutex<Option<TextComponent>>,
    pub track_output: AtomicBool,
    pub success_count: AtomicU32,
    pub custom_name: Option<TextComponent>,
    pub update_last_execution: bool,
    pub last_execution: AtomicI64,
}

impl CommandBlockEntity {
    pub const ID: &'static str = "minecraft:command_block";
    pub const NO_LAST_EXECUTION: i64 = -1;

    #[must_use]
    pub const fn new(position: BlockPos, track_output: bool, is_chain: bool) -> Self {
        Self {
            position,
            powered: AtomicBool::new(false),
            condition_met: AtomicBool::new(false),
            auto: AtomicBool::new(is_chain),
            dirty: AtomicBool::new(false),
            command: StdMutex::new(String::new()),
            last_output: StdMutex::new(None),
            track_output: AtomicBool::new(track_output),
            success_count: AtomicU32::new(0),
            custom_name: None,
            update_last_execution: true,
            last_execution: AtomicI64::new(Self::NO_LAST_EXECUTION),
        }
    }

    /// Vanilla `BaseCommandBlock.getName`.
    #[must_use]
    pub fn get_name(&self) -> TextComponent {
        self.custom_name
            .clone()
            .unwrap_or_else(|| TextComponent::text("@"))
    }

    #[must_use]
    pub fn last_output_text(&self) -> String {
        self.last_output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map_or_else(String::new, TextComponent::get_text)
    }

    pub fn set_last_output(&self, output: Option<TextComponent>) {
        *self
            .last_output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = output;
    }

    pub fn set_command(&self, command: String) {
        *self
            .command
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = command;
        self.success_count.store(0, Ordering::Relaxed);
    }

    fn last_output_nbt(&self) -> Option<NbtTag> {
        if !self.track_output.load(Ordering::SeqCst) {
            return None;
        }
        self.last_output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(component_to_nbt)
    }

    fn write_sync_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("auto", self.auto.load(Ordering::SeqCst));
        nbt.put_string(
            "Command",
            self.command
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .to_string(),
        );
        nbt.put_bool("conditionMet", self.condition_met.load(Ordering::SeqCst));
        if let Some(last_output) = self.last_output_nbt() {
            nbt.put("LastOutput", last_output);
        }
        if let Some(custom_name) = &self.custom_name {
            nbt.put("CustomName", component_to_nbt(custom_name));
        }
        nbt.put_bool("powered", self.powered.load(Ordering::SeqCst));
        nbt.put_bool("TrackOutput", self.track_output.load(Ordering::SeqCst));
        nbt.put_bool("UpdateLastExecution", self.update_last_execution);
        let last_execution = self.last_execution.load(Ordering::Relaxed);
        if self.update_last_execution && last_execution != Self::NO_LAST_EXECUTION {
            nbt.put_long("LastExecution", last_execution);
        }
        nbt.put_int(
            "SuccessCount",
            self.success_count.load(Ordering::SeqCst).cast_signed(),
        );
    }
}

impl BlockEntity for CommandBlockEntity {
    fn shift_stamps(&self, delta: i64) {
        if self.last_execution.load(Ordering::Relaxed) != Self::NO_LAST_EXECUTION {
            crate::server::regions::clock::shift_stamp_atomic(&self.last_execution, delta);
        }
    }

    fn stamps_to_world(&self, nbt: &mut NbtCompound, lag: i64) {
        crate::server::regions::clock::shift_saved_long(nbt, &[], "LastExecution", lag, |t| {
            t != Self::NO_LAST_EXECUTION
        });
    }

    fn resource_location(&self) -> &'static str {
        Self::ID
    }
    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let condition_met = AtomicBool::new(nbt.get_bool("conditionMet").unwrap_or(false));
        let auto = AtomicBool::new(nbt.get_bool("auto").unwrap_or(false));
        let powered = AtomicBool::new(nbt.get_bool("powered").unwrap_or(false));
        let command = StdMutex::new(nbt.get_string("Command").unwrap_or("").to_string());
        let track_output_val = nbt.get_bool("TrackOutput").unwrap_or(true);
        let last_output = StdMutex::new(
            nbt.get("LastOutput")
                .filter(|_| track_output_val)
                .map(component_from_nbt),
        );
        let update_last_execution = nbt.get_bool("UpdateLastExecution").unwrap_or(true);
        let last_execution = AtomicI64::new(
            nbt.get_long("LastExecution")
                .filter(|_| update_last_execution)
                .unwrap_or(Self::NO_LAST_EXECUTION),
        );
        let track_output = AtomicBool::new(track_output_val);
        let success_count = AtomicU32::new(
            nbt.get_numeric_int("SuccessCount")
                .unwrap_or(0)
                .cast_unsigned(),
        );

        Self {
            position,
            condition_met,
            auto,
            powered,
            command,
            last_output,
            track_output,
            success_count,
            custom_name: nbt.get("CustomName").map(component_from_nbt),
            update_last_execution,
            last_execution,
            dirty: AtomicBool::new(false),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_sync_nbt(nbt);
    }

    fn bedrock_block_actor_data(
        &self,
        state_id: pumpkin_data::BlockStateId,
    ) -> Option<NbtCompound> {
        let conditional =
            pumpkin_data::block_properties::CommandBlockProperties::from_state_id(state_id)
                .conditional;
        let command = self
            .command
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let last_output = self.last_output_text();
        Some(build_command_block_actor(
            self.position,
            &command,
            self.custom_name
                .clone()
                .map(TextComponent::get_text)
                .as_deref(),
            self.auto.load(Ordering::Relaxed),
            self.condition_met.load(Ordering::Relaxed),
            conditional,
            self.powered.load(Ordering::Relaxed),
            self.success_count.load(Ordering::Relaxed),
            self.track_output.load(Ordering::Relaxed),
            &last_output,
        ))
    }

    fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }

    fn on_nbt_loaded(
        &self,
        world: &std::sync::Arc<crate::world::World>,
        previous: Option<&dyn BlockEntity>,
    ) {
        let previous_auto = previous
            .and_then(|prev| prev.as_any().downcast_ref::<Self>())
            .is_some_and(|prev| prev.auto.load(Ordering::Relaxed));
        crate::block::blocks::command::CommandBlock::schedule_auto_if_needed(
            world,
            self,
            &self.position,
            previous_auto,
        );
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Builds the Bedrock block-actor NBT for command blocks.
#[expect(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
#[must_use]
pub fn build_command_block_actor(
    position: BlockPos,
    command: &str,
    custom_name: Option<&str>,
    auto: bool,
    condition_met: bool,
    conditional: bool,
    powered: bool,
    success_count: u32,
    track_output: bool,
    last_output: &str,
) -> NbtCompound {
    super::bedrock::BedrockBlockActorBuilder::new("CommandBlock", position)
        .movable(false)
        .custom_name(custom_name)
        .put_string("Command", command)
        .put_bool("auto", auto)
        .put_bool("conditionMet", condition_met)
        .put_bool("conditionalMode", conditional)
        .put_bool("powered", powered)
        .put_int("SuccessCount", success_count as i32)
        .put_bool("TrackOutput", track_output)
        .put_string("LastOutput", last_output)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_block_actor_builder() {
        let pos = BlockPos::new(6, 64, 6);
        let nbt = build_command_block_actor(
            pos,
            "say hi",
            Some("Cmd"),
            true,
            true,
            false,
            false,
            1,
            true,
            "hi",
        );
        assert_eq!(nbt.get_string("id"), Some("CommandBlock"));
        assert_eq!(nbt.get_string("Command"), Some("say hi"));
        assert_eq!(nbt.get_string("CustomName"), Some("Cmd"));
        assert_eq!(nbt.get_bool("auto"), Some(true));
        assert_eq!(nbt.get_bool("conditionMet"), Some(true));
        assert_eq!(nbt.get_bool("conditionalMode"), Some(false));
        assert_eq!(nbt.get_bool("powered"), Some(false));
        assert_eq!(nbt.get_int("SuccessCount"), Some(1));
        assert_eq!(nbt.get_bool("isMovable"), Some(false));
    }
}
