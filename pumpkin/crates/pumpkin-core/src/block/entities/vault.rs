use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pumpkin_data::{
    attributes::Attributes,
    block_properties::{VaultLikeProperties, VaultState},
    item::Item,
    item_stack::ItemStack,
    sound::{Sound, SoundCategory},
    statistic::StatisticCategory,
    world::WorldEvent,
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::{
    BlockEntity,
    trial_spawner::{PlayerDetector, TrialSpawner, eject_upwards, uuids_from_nbt, uuids_to_nbt},
};
use crate::{
    entity::{EntityBase, player::Player},
    plugin::api::events::block::{
        block_dispense_loot::BlockDispenseLootEvent, vault_change_state::VaultChangeStateEvent,
        vault_display_item::VaultDisplayItemEvent,
    },
    world::{
        World,
        loot::{LootContextParameters, generate_loot_from_handle},
    },
};

/// Vanilla `VaultConfig`.
struct VaultConfig {
    loot_table: String,
    activation_range: f64,
    deactivation_range: f64,
    key_item: ItemStack,
    override_loot_table_to_display: Option<String>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            loot_table: "minecraft:chests/trial_chambers/reward".to_string(),
            activation_range: 4.0,
            deactivation_range: 4.5,
            key_item: ItemStack::new(1, &Item::TRIAL_KEY),
            override_loot_table_to_display: None,
        }
    }
}

impl VaultConfig {
    fn from_nbt(nbt: &NbtCompound) -> Self {
        let defaults = Self::default();
        let config = Self {
            loot_table: nbt
                .get_string("loot_table")
                .map_or(defaults.loot_table, ToString::to_string),
            activation_range: nbt
                .get_numeric_double("activation_range")
                .unwrap_or(defaults.activation_range),
            deactivation_range: nbt
                .get_numeric_double("deactivation_range")
                .unwrap_or(defaults.deactivation_range),
            key_item: read_item(nbt, "key_item"),
            override_loot_table_to_display: nbt
                .get_string("override_loot_table_to_display")
                .map(ToString::to_string),
        };
        if config.activation_range > config.deactivation_range {
            return Self::default();
        }
        config
    }
}

fn read_item(nbt: &NbtCompound, name: &str) -> ItemStack {
    nbt.get_compound(name)
        .and_then(ItemStack::read_item_stack)
        .unwrap_or_else(|| ItemStack::EMPTY.clone())
}

/// Vanilla `VaultServerData` and `VaultSharedData`.
#[derive(Default)]
struct VaultData {
    /// In the order they were rewarded.
    rewarded_players: Vec<Uuid>,
    state_updating_resumes_at: i64,
    items_to_eject: Vec<ItemStack>,
    last_insert_fail_timestamp: i64,
    total_ejections_needed: i32,
    display_item: Option<ItemStack>,
    connected_players: Vec<Uuid>,
    connected_particles_range: Option<f64>,
    shared_is_dirty: bool,
}

impl VaultData {
    const MAX_REWARD_PLAYERS: usize = 128;

    fn set_display_item(&mut self, stack: Option<&ItemStack>) {
        let stack = stack.filter(|stack| !stack.is_empty());
        let same = match (&self.display_item, stack) {
            (Some(shown), Some(stack)) => shown.are_equal(stack),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.display_item = stack.cloned();
            self.shared_is_dirty = true;
        }
    }

    fn show_next_item_to_eject(&mut self) {
        let next = self.items_to_eject.last().cloned();
        self.set_display_item(next.as_ref());
    }

    fn add_to_rewarded_players(&mut self, player: Uuid) {
        if !self.rewarded_players.contains(&player) {
            self.rewarded_players.push(player);
        }
        if self.rewarded_players.len() > Self::MAX_REWARD_PLAYERS {
            self.rewarded_players.remove(0);
        }
    }

    fn ejection_progress(&self) -> f32 {
        if self.total_ejections_needed == 1 {
            return 1.0;
        }
        let left = self.items_to_eject.len() as f32;
        1.0 - (left - 1.0) / (self.total_ejections_needed as f32 - 1.0)
    }

    fn read_nbt(&mut self, nbt: &NbtCompound) {
        if let Some(server) = nbt.get_compound("server_data") {
            for player in uuids_from_nbt(server, "rewarded_players") {
                self.add_to_rewarded_players(player);
            }
            self.state_updating_resumes_at =
                server.get_long("state_updating_resumes_at").unwrap_or(0);
            self.items_to_eject = server
                .get_list("items_to_eject")
                .unwrap_or_default()
                .iter()
                .filter_map(|item| ItemStack::read_item_stack(item.extract_compound()?))
                .collect();
            self.total_ejections_needed = server
                .get_numeric_int("total_ejections_needed")
                .unwrap_or(0);
        }
        if let Some(shared) = nbt.get_compound("shared_data") {
            self.display_item = Some(read_item(shared, "display_item"))
                .filter(|display_item| !display_item.is_empty());
            self.connected_players = uuids_from_nbt(shared, "connected_players").collect();
            self.connected_particles_range = shared.get_numeric_double("connected_particles_range");
        }
    }

    fn server_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        if !self.rewarded_players.is_empty() {
            nbt.put("rewarded_players", uuids_to_nbt(&self.rewarded_players));
        }
        if self.state_updating_resumes_at != 0 {
            nbt.put_long("state_updating_resumes_at", self.state_updating_resumes_at);
        }
        let items: Vec<_> = self
            .items_to_eject
            .iter()
            .filter_map(ItemStack::to_nbt)
            .map(NbtTag::Compound)
            .collect();
        if !items.is_empty() {
            nbt.put_list("items_to_eject", items);
        }
        if self.total_ejections_needed != 0 {
            nbt.put_int("total_ejections_needed", self.total_ejections_needed);
        }
        nbt
    }

    fn shared_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        if let Some(item) = self.display_item.as_ref().and_then(ItemStack::to_nbt) {
            nbt.put_compound("display_item", item);
        }
        if !self.connected_players.is_empty() {
            nbt.put("connected_players", uuids_to_nbt(&self.connected_players));
        }
        if let Some(range) = self.connected_particles_range {
            nbt.put_double("connected_particles_range", range);
        }
        nbt
    }
}

pub struct VaultBlockEntity {
    pub position: BlockPos,
    config: VaultConfig,
    /// The config as it was read, saved again as it was.
    config_nbt: Option<NbtCompound>,
    data: Mutex<VaultData>,
}

impl BlockEntity for VaultBlockEntity {
    fn shift_stamps(&self, delta: i64) {
        let mut data = self.lock();
        if data.state_updating_resumes_at != 0 {
            crate::server::regions::clock::shift_stamp(&mut data.state_updating_resumes_at, delta);
        }
        crate::server::regions::clock::shift_stamp(&mut data.last_insert_fail_timestamp, delta);
    }

    fn stamps_to_world(&self, nbt: &mut NbtCompound, lag: i64) {
        crate::server::regions::clock::shift_saved_long(
            nbt,
            &["server_data"],
            "state_updating_resumes_at",
            lag,
            |t| t != 0,
        );
    }

    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// Vanilla `VaultBlockEntity.Server.tick`.
    fn tick(&self, world: &Arc<World>) {
        let Some(state) = self.state(world) else {
            return;
        };
        let game_time = TrialSpawner::game_time(world);
        if game_time % Self::DISPLAY_CYCLE_TICK_RATE == 0 && state == VaultState::Active {
            self.cycle_display_item(world, state);
        }
        if game_time >= self.lock().state_updating_resumes_at {
            let next = self.tick_and_get_next(world, state, game_time);
            if next != state {
                self.set_vault_state(world, next, None);
            }
        }
        if std::mem::take(&mut self.lock().shared_is_dirty)
            && let Some(block_entity) = world.get_block_entity(&self.position)
        {
            world.update_block_entity(&block_entity);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let config_nbt = nbt.get_compound("config").cloned();
        let mut data = VaultData::default();
        data.read_nbt(nbt);
        Self {
            position,
            config: config_nbt
                .as_ref()
                .map_or_else(VaultConfig::default, VaultConfig::from_nbt),
            config_nbt,
            data: Mutex::new(data),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let config = self.config_nbt.clone().unwrap_or_else(|| {
            let mut config = NbtCompound::new();
            if let Some(key_item) = self.config.key_item.to_nbt() {
                config.put_compound("key_item", key_item);
            }
            config
        });
        nbt.put_compound("config", config);
        let data = self.lock();
        nbt.put_compound("shared_data", data.shared_nbt());
        nbt.put_compound("server_data", data.server_nbt());
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        nbt.put_compound("shared_data", self.lock().shared_nbt());
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl VaultBlockEntity {
    pub const ID: &'static str = "minecraft:vault";
    const UNLOCKING_DELAY_TICKS: i64 = 14;
    const DISPLAY_CYCLE_TICK_RATE: i64 = 20;
    const INSERT_FAIL_SOUND_BUFFER_TICKS: i64 = 15;
    const UPDATE_CONNECTED_PLAYERS_TICK_RATE: i64 = 20;
    const DELAY_BETWEEN_EJECTIONS_TICKS: i64 = 20;
    const DELAY_BEFORE_FIRST_EJECTION_TICKS: i64 = 20;

    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            config: VaultConfig::default(),
            config_nbt: None,
            data: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, VaultData> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn properties(&self, world: &World) -> Option<VaultLikeProperties> {
        (world.get_block(&self.position) == &pumpkin_data::Block::VAULT)
            .then(|| VaultLikeProperties::from_state_id(world.get_block_state_id(&self.position)))
    }

    fn state(&self, world: &World) -> Option<VaultState> {
        Some(self.properties(world)?.vault_state)
    }

    /// Vanilla `VaultState.tickAndGetNext`.
    fn tick_and_get_next(
        &self,
        world: &Arc<World>,
        state: VaultState,
        game_time: i64,
    ) -> VaultState {
        match state {
            VaultState::Inactive => self.update_state_for_connected_players(
                world,
                game_time,
                self.config.activation_range,
            ),
            VaultState::Active => self.update_state_for_connected_players(
                world,
                game_time,
                self.config.deactivation_range,
            ),
            VaultState::Unlocking => {
                self.lock().state_updating_resumes_at =
                    game_time + Self::DELAY_BEFORE_FIRST_EJECTION_TICKS;
                VaultState::Ejecting
            }
            VaultState::Ejecting => {
                let ejected = {
                    let mut data = self.lock();
                    let progress = data.ejection_progress();
                    data.items_to_eject.pop().map(|item| (item, progress))
                };
                let Some((item, progress)) = ejected else {
                    self.lock().total_ejections_needed = 0;
                    return self.update_state_for_connected_players(
                        world,
                        game_time,
                        self.config.deactivation_range,
                    );
                };
                eject_upwards(world, self.position, item);
                world.sync_world_event(WorldEvent::AnimationVaultEjectItem, self.position, 0);
                world.play_sound_fine(
                    Sound::BlockVaultEjectItem,
                    SoundCategory::Blocks,
                    &self.position.to_centered_f64(),
                    1.0,
                    0.4f32.mul_add(progress, 0.8),
                );
                let mut data = self.lock();
                data.show_next_item_to_eject();
                data.state_updating_resumes_at = game_time + Self::DELAY_BETWEEN_EJECTIONS_TICKS;
                VaultState::Ejecting
            }
        }
    }

    fn update_state_for_connected_players(
        &self,
        world: &World,
        game_time: i64,
        range: f64,
    ) -> VaultState {
        self.update_connected_players(world, range);
        let mut data = self.lock();
        data.state_updating_resumes_at = game_time + Self::UPDATE_CONNECTED_PLAYERS_TICK_RATE;
        if data.connected_players.is_empty() {
            VaultState::Inactive
        } else {
            VaultState::Active
        }
    }

    fn update_connected_players(&self, world: &World, range: f64) {
        let mut players =
            PlayerDetector::IncludingCreativePlayers.detect(world, self.position, range, false);
        players.sort_unstable();
        let mut data = self.lock();
        players.retain(|player| !data.rewarded_players.contains(player));
        if data.connected_players != players {
            data.connected_players = players;
            data.shared_is_dirty = true;
        }
    }

    fn set_vault_state(&self, world: &Arc<World>, state: VaultState, player: Option<&Arc<Player>>) {
        let Some(mut properties) = self.properties(world) else {
            return;
        };
        let previous = std::mem::replace(&mut properties.vault_state, state);
        if world.cancelled_by_plugin(|| VaultChangeStateEvent {
            block_pos: self.position,
            world: world.clone(),
            player: player.cloned().or_else(|| {
                let first = *self.lock().connected_players.first()?;
                (state == VaultState::Active)
                    .then(|| world.server.upgrade()?.get_player_by_uuid(first))
                    .flatten()
            }),
            old_state: previous.to_value(),
            new_state: state.to_value(),
            cancelled: false,
        }) {
            return;
        }
        world.set_block_state(
            &self.position,
            properties.to_state_id(&pumpkin_data::Block::VAULT),
            BlockFlags::NOTIFY_ALL,
        );
        if previous == VaultState::Ejecting {
            self.play_sound(world, Sound::BlockVaultCloseShutter);
        }
        let ominous = i32::from(properties.ominous);
        match state {
            VaultState::Inactive => {
                self.lock().set_display_item(None);
                world.sync_world_event(
                    WorldEvent::AnimationVaultDeactivate,
                    self.position,
                    ominous,
                );
            }
            VaultState::Active => {
                if self.lock().display_item.is_none() {
                    self.cycle_display_item(world, state);
                }
                world.sync_world_event(WorldEvent::AnimationVaultActivate, self.position, ominous);
            }
            VaultState::Unlocking => self.play_sound(world, Sound::BlockVaultInsertItem),
            VaultState::Ejecting => self.play_sound(world, Sound::BlockVaultOpenShutter),
        }
    }

    fn play_sound(&self, world: &Arc<World>, sound: Sound) {
        world.play_sound(
            sound,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
        );
    }

    fn can_eject_reward(&self, state: VaultState) -> bool {
        !self.config.key_item.is_empty() && state != VaultState::Inactive
    }

    fn cycle_display_item(&self, world: &Arc<World>, state: VaultState) {
        if !self.can_eject_reward(state) {
            self.lock().set_display_item(None);
            return;
        }
        let loot_table = self
            .config
            .override_loot_table_to_display
            .as_ref()
            .unwrap_or(&self.config.loot_table);
        let mut items = Self::generate_loot(
            world,
            loot_table,
            &LootContextParameters {
                world: Some(world),
                position: Some(self.position.to_centered_f64()),
                ..Default::default()
            },
        );
        let mut item = if items.is_empty() {
            ItemStack::EMPTY.clone()
        } else {
            items.swap_remove(rand::random_range(0..items.len()))
        };
        if let Some(event) = world.plugin_event(|| VaultDisplayItemEvent {
            block_pos: self.position,
            world: world.clone(),
            item: item.clone(),
            cancelled: false,
        }) {
            if event.cancelled {
                return;
            }
            item = event.item;
        }
        self.lock().set_display_item(Some(&item));
    }

    fn generate_loot(
        world: &World,
        loot_table: &str,
        params: &LootContextParameters<'_>,
    ) -> Vec<ItemStack> {
        world
            .get_loot_table(loot_table)
            .map(|table| generate_loot_from_handle(&table, rand::random(), params))
            .unwrap_or_default()
    }

    /// Vanilla `VaultBlockEntity.Server.tryInsertKey`.
    pub(crate) fn try_insert_key(
        &self,
        world: &Arc<World>,
        player: &Arc<Player>,
        stack: &mut ItemStack,
    ) {
        if !self
            .state(world)
            .is_some_and(|state| self.can_eject_reward(state))
        {
            return;
        }
        let key_item = &self.config.key_item;
        if !stack.are_items_and_components_equal(key_item) || stack.item_count < key_item.item_count
        {
            self.play_insert_fail_sound(world, Sound::BlockVaultInsertItemFail);
            return;
        }
        let uuid = player.gameprofile.id;
        if self.lock().rewarded_players.contains(&uuid) {
            self.play_insert_fail_sound(world, Sound::BlockVaultRejectRewardedPlayer);
            return;
        }
        let mut items = Self::generate_loot(
            world,
            &self.config.loot_table,
            &LootContextParameters {
                world: Some(world),
                position: Some(self.position.to_centered_f64()),
                this_entity: Some(player.as_ref() as &dyn EntityBase),
                luck: player.living_entity.get_attribute_value(&Attributes::LUCK) as f32,
                tool: Some(stack.clone()),
                ..Default::default()
            },
        );
        if items.is_empty() {
            return;
        }
        player.increment_stat(StatisticCategory::Used, i32::from(stack.item.id), 1);
        stack.decrement_unless_creative(player.gamemode.load(), key_item.item_count);
        if let Some(event) = world.plugin_event(|| BlockDispenseLootEvent {
            block_pos: self.position,
            world: world.clone(),
            items: items.clone(),
            player: Some(player.clone()),
            loot_table: self.config.loot_table.clone(),
            cancelled: false,
        }) {
            if event.cancelled {
                return;
            }
            items = event.items;
        }

        let mut data = self.lock();
        data.total_ejections_needed = items.len() as i32;
        data.items_to_eject = items;
        data.show_next_item_to_eject();
        data.state_updating_resumes_at =
            TrialSpawner::game_time(world) + Self::UNLOCKING_DELAY_TICKS;
        data.add_to_rewarded_players(uuid);
        drop(data);
        self.set_vault_state(world, VaultState::Unlocking, Some(player));
        self.update_connected_players(world, self.config.deactivation_range);
    }

    fn play_insert_fail_sound(&self, world: &Arc<World>, sound: Sound) {
        let game_time = TrialSpawner::game_time(world);
        let mut data = self.lock();
        if game_time < data.last_insert_fail_timestamp + Self::INSERT_FAIL_SOUND_BUFFER_TICKS {
            return;
        }
        data.last_insert_fail_timestamp = game_time;
        drop(data);
        self.play_sound(world, sound);
    }
}
