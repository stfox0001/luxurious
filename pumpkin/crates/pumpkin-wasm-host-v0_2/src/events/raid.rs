use crate::{
    events::{
        CleanupEvent, ToFromWasmEvent, consume_player, consume_world, from_wasm_block_position,
        to_wasm_block_position,
    },
    pumpkin::plugin::event::{
        RaidFinishEvent as RaidFinishEventData, RaidSnapshot as WitRaidSnapshot,
        RaidSpawnWaveEvent as RaidSpawnWaveEventData, RaidStatus as WitRaidStatus,
        RaidStopEvent as RaidStopEventData, RaidTriggerEvent as RaidTriggerEventData,
    },
    pumpkin::plugin::uuid::Uuid as WitUuid,
    uuid::UuidExt,
};
use pumpkin_core::plugin::raid::{
    RaidSnapshot, raid_finish::RaidFinishEvent, raid_spawn_wave::RaidSpawnWaveEvent,
    raid_stop::RaidStopEvent, raid_trigger::RaidTriggerEvent,
};
use pumpkin_core::world::raid::RaidStatus;
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for RaidFinishEvent {
    type Wit = RaidFinishEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            victory: self.victory,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            victory: data.victory,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for RaidSpawnWaveEvent {
    type Wit = RaidSpawnWaveEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            wave: self.wave,
            pos: to_wasm_block_position(self.pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            wave: data.wave,
            pos: from_wasm_block_position(data.pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for RaidStopEvent {
    type Wit = RaidStopEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.reason = data.reason;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            reason: data.reason,
            cancelled: data.cancelled,
        }
    }
}

const fn to_wit_raid_status(status: RaidStatus) -> WitRaidStatus {
    match status {
        RaidStatus::Ongoing => WitRaidStatus::Ongoing,
        RaidStatus::Victory => WitRaidStatus::Victory,
        RaidStatus::Loss => WitRaidStatus::Loss,
        RaidStatus::Stopped => WitRaidStatus::Stopped,
    }
}

const fn from_wit_raid_status(status: WitRaidStatus) -> RaidStatus {
    match status {
        WitRaidStatus::Ongoing => RaidStatus::Ongoing,
        WitRaidStatus::Victory => RaidStatus::Victory,
        WitRaidStatus::Loss => RaidStatus::Loss,
        WitRaidStatus::Stopped => RaidStatus::Stopped,
    }
}

fn to_wit_raid(raid: &RaidSnapshot) -> WitRaidSnapshot {
    WitRaidSnapshot {
        id: raid.id,
        center: to_wasm_block_position(raid.center),
        started: raid.started,
        active_ticks: raid.active_ticks,
        raid_omen_level: raid.raid_omen_level,
        status: to_wit_raid_status(raid.status),
        groups_spawned: raid.groups_spawned,
        num_groups: raid.num_groups,
        living_health: raid.living_health,
        heroes: raid.heroes.iter().map(WitUuid::to_wit).collect(),
        raiders: raid.raiders.iter().map(WitUuid::to_wit).collect(),
    }
}

fn from_wit_raid(raid: &WitRaidSnapshot) -> RaidSnapshot {
    RaidSnapshot {
        id: raid.id,
        center: from_wasm_block_position(raid.center),
        started: raid.started,
        active_ticks: raid.active_ticks,
        raid_omen_level: raid.raid_omen_level,
        status: from_wit_raid_status(raid.status),
        groups_spawned: raid.groups_spawned,
        num_groups: raid.num_groups,
        living_health: raid.living_health,
        heroes: raid.heroes.iter().map(WitUuid::from_wit).collect(),
        raiders: raid.raiders.iter().map(WitUuid::from_wit).collect(),
    }
}

impl ToFromWasmEvent for RaidTriggerEvent {
    type Wit = RaidTriggerEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            target_world,
            pos: to_wasm_block_position(self.pos),
            player,
            raid: to_wit_raid(&self.raid),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            pos: from_wasm_block_position(data.pos),
            player: consume_player(state, &data.player),
            raid: from_wit_raid(&data.raid),
            cancelled: data.cancelled,
        }
    }
}
