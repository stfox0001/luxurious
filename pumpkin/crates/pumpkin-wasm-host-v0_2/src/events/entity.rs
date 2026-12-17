use crate::pumpkin::plugin::event::EndermanAttackPlayerEvent as EndermanAttackPlayerEventData;
use crate::pumpkin::plugin::event::EntityPortalReadyEvent as EntityPortalReadyEventData;
use crate::pumpkin::plugin::event::FishHookStateChangeEvent as FishHookStateChangeEventData;
use crate::pumpkin::plugin::event::PreCreatureSpawnEvent as PreCreatureSpawnEventData;
use pumpkin_core::plugin::entity::EndermanAttackPlayerEvent;
use pumpkin_core::plugin::entity::EntityBreedEvent;
use pumpkin_core::plugin::entity::EntityEnterLoveModeEvent;
use pumpkin_core::plugin::entity::EntityPortalEvent;
use pumpkin_core::plugin::entity::EntityPortalReadyEvent;
use pumpkin_core::plugin::entity::EntityResurrectEvent;
use pumpkin_core::plugin::entity::EntityTransformEvent;
use pumpkin_core::plugin::entity::FishHookStateChangeEvent;
use pumpkin_core::plugin::entity::PreCreatureSpawnEvent;
use pumpkin_data::BlockDirection;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;
use tokio::sync::Mutex;
use wasmtime::component::Resource;

use crate::pumpkin::plugin::common::BlockPos as WitBlockPos;
use crate::pumpkin::plugin::event::{
    BlockedDamage as WitBlockedDamage, DamageCause as WitDamageCause,
    DamageModifiers as WitDamageModifiers, DamageReductions as WitDamageReductions,
    SplashedEntity as WitSplashedEntity,
};
use crate::pumpkin::plugin::item_stack::ItemStack as WitItemStack;
use crate::pumpkin::plugin::world::BlockDirection as WitBlockDirection;
use crate::{
    events::{
        CleanupEvent, ToFromWasmEvent, consume_player, consume_text_component, consume_world,
        from_wasm_block_position, from_wasm_hand, from_wasm_position, to_wasm_block_position,
        to_wasm_hand, to_wasm_position,
    },
    living_entity::{from_wit_damage_type, to_wit_damage_type},
    mob::{from_wit_block_direction, to_wit_block_direction},
    pumpkin::plugin::event::{
        AreaEffectCloudApplyEvent as AreaEffectCloudApplyEventData,
        ArrowBodyCountChangeEvent as ArrowBodyCountChangeEventData,
        BatToggleSleepEvent as BatToggleSleepEventData,
        CreatureSpawnEvent as CreatureSpawnEventData, CreeperPowerEvent as CreeperPowerEventData,
        EnderDragonChangePhaseEvent as EnderDragonChangePhaseEventData,
        EntityAirChangeEvent as EntityAirChangeEventData,
        EntityBreakDoorEvent as EntityBreakDoorEventData, EntityBreedEvent as EntityBreedEventData,
        EntityChangeBlockEvent as EntityChangeBlockEventData,
        EntityCombustByBlockEvent as EntityCombustByBlockEventData,
        EntityCombustByEntityEvent as EntityCombustByEntityEventData,
        EntityCombustEvent as EntityCombustEventData,
        EntityDamageByBlockEvent as EntityDamageByBlockEventData,
        EntityDamageByEntityEvent as EntityDamageByEntityEventData,
        EntityDamageEvent as EntityDamageEventData, EntityDeathEvent as EntityDeathEventData,
        EntityDismountEvent as EntityDismountEventData,
        EntityDropItemEvent as EntityDropItemEventData, EntityDyeEvent as EntityDyeEventData,
        EntityEnterBlockEvent as EntityEnterBlockEventData,
        EntityEnterLoveModeEvent as EntityEnterLoveModeEventData,
        EntityExhaustionEvent as EntityExhaustionEventData,
        EntityExplodeEvent as EntityExplodeEventData,
        EntityInteractEvent as EntityInteractEventData,
        EntityKnockbackByEntityEvent as EntityKnockbackByEntityEventData,
        EntityKnockbackEvent as EntityKnockbackEventData, EntityMountEvent as EntityMountEventData,
        EntityPickupItemEvent as EntityPickupItemEventData,
        EntityPlaceEvent as EntityPlaceEventData,
        EntityPortalEnterEvent as EntityPortalEnterEventData,
        EntityPortalEvent as EntityPortalEventData,
        EntityPortalExitEvent as EntityPortalExitEventData,
        EntityPoseChangeEvent as EntityPoseChangeEventData,
        EntityPotionEffectEvent as EntityPotionEffectEventData,
        EntityRegainHealthEvent as EntityRegainHealthEventData,
        EntityRemoveEvent as EntityRemoveEventData,
        EntityResurrectEvent as EntityResurrectEventData,
        EntityShootBowEvent as EntityShootBowEventData, EntitySpawnEvent as EntitySpawnEventData,
        EntitySpellCastEvent as EntitySpellCastEventData, EntityTameEvent as EntityTameEventData,
        EntityTargetBlockEvent as EntityTargetBlockEventData,
        EntityTargetEvent as EntityTargetEventData,
        EntityTargetLivingEntityEvent as EntityTargetLivingEntityEventData,
        EntityTeleportEvent as EntityTeleportEventData,
        EntityToggleGlideEvent as EntityToggleGlideEventData,
        EntityToggleSitEvent as EntityToggleSitEventData,
        EntityToggleSwimEvent as EntityToggleSwimEventData,
        EntityTransformEvent as EntityTransformEventData,
        EntityUnleashEvent as EntityUnleashEventData, ExpBottleEvent as ExpBottleEventData,
        ExplosionPrimeEvent as ExplosionPrimeEventData,
        FireworkExplodeEvent as FireworkExplodeEventData,
        FoodLevelChangeEvent as FoodLevelChangeEventData, HorseJumpEvent as HorseJumpEventData,
        ItemDespawnEvent as ItemDespawnEventData, ItemMergeEvent as ItemMergeEventData,
        ItemSpawnEvent as ItemSpawnEventData,
        LingeringPotionSplashEvent as LingeringPotionSplashEventData,
        PigZapEvent as PigZapEventData, PigZombieAngerEvent as PigZombieAngerEventData,
        PiglinBarterEvent as PiglinBarterEventData, PlayerDeathEvent as PlayerDeathEventData,
        PotionSplashEvent as PotionSplashEventData, ProjectileHitEvent as ProjectileHitEventData,
        ProjectileLaunchEvent as ProjectileLaunchEventData,
        SheepDyeWoolEvent as SheepDyeWoolEventData,
        SheepRegrowWoolEvent as SheepRegrowWoolEventData, SlimeSplitEvent as SlimeSplitEventData,
        SpawnerSpawnEvent as SpawnerSpawnEventData,
        StriderTemperatureChangeEvent as StriderTemperatureChangeEventData,
        TargetReason as WitTargetReason, TrialSpawnerSpawnEvent as TrialSpawnerSpawnEventData,
        VillagerAcquireTradeEvent as VillagerAcquireTradeEventData,
        VillagerCareerChangeEvent as VillagerCareerChangeEventData,
        VillagerReplenishTradeEvent as VillagerReplenishTradeEventData,
        VillagerReputationChangeEvent as VillagerReputationChangeEventData,
        WardenAngerChangeEvent as WardenAngerChangeEventData,
    },
};
use pumpkin_core::plugin::api::events::entity::entity_damage::{
    BlockedDamage, DamageModifiers, DamageReductions,
};
use pumpkin_core::plugin::entity::{
    area_effect_cloud_apply::AreaEffectCloudApplyEvent,
    arrow_body_count_change::ArrowBodyCountChangeEvent,
    bat_toggle_sleep::BatToggleSleepEvent,
    creature_spawn::CreatureSpawnEvent,
    creeper_power::CreeperPowerEvent,
    ender_dragon_change_phase::EnderDragonChangePhaseEvent,
    entity_break_door::EntityBreakDoorEvent,
    entity_change_block::EntityChangeBlockEvent,
    entity_combust::EntityCombustEvent,
    entity_combust_by_block::EntityCombustByBlockEvent,
    entity_combust_by_entity::EntityCombustByEntityEvent,
    entity_damage::{DamageCause, EntityDamageEvent},
    entity_damage_by_block::EntityDamageByBlockEvent,
    entity_damage_by_entity::EntityDamageByEntityEvent,
    entity_death::{EntityDeathEvent, PlayerDeathEvent},
    entity_drop_item::EntityDropItemEvent,
    entity_enter_block::EntityEnterBlockEvent,
    entity_exhaustion::EntityExhaustionEvent,
    entity_interact::EntityInteractEvent,
    entity_knockback::EntityKnockbackEvent,
    entity_knockback_by_entity::EntityKnockbackByEntityEvent,
    entity_place::EntityPlaceEvent,
    entity_portal_enter::EntityPortalEnterEvent,
    entity_portal_exit::EntityPortalExitEvent,
    entity_pose_change::EntityPoseChangeEvent,
    entity_potion_effect::EntityPotionEffectEvent,
    entity_regain_health::EntityRegainHealthEvent,
    entity_remove::EntityRemoveEvent,
    entity_spawn::EntitySpawnEvent,
    entity_spell_cast::EntitySpellCastEvent,
    entity_target::TargetReason,
    entity_target_block::EntityTargetBlockEvent,
    entity_target_living_entity::EntityTargetLivingEntityEvent,
    entity_toggle_sit::EntityToggleSitEvent,
    entity_toggle_swim::EntityToggleSwimEvent,
    entity_unleash::EntityUnleashEvent,
    exp_bottle::ExpBottleEvent,
    explosion_prime::ExplosionPrimeEvent,
    firework_explode::FireworkExplodeEvent,
    food_level_change::FoodLevelChangeEvent,
    horse_jump::HorseJumpEvent,
    item_despawn::ItemDespawnEvent,
    item_merge::ItemMergeEvent,
    item_spawn::ItemSpawnEvent,
    lingering_potion_splash::LingeringPotionSplashEvent,
    pig_zap::PigZapEvent,
    pig_zombie_anger::PigZombieAngerEvent,
    piglin_barter::PiglinBarterEvent,
    potion_splash::PotionSplashEvent,
    projectile_hit::ProjectileHitEvent,
    projectile_launch::ProjectileLaunchEvent,
    sheep_dye_wool::SheepDyeWoolEvent,
    sheep_regrow_wool::SheepRegrowWoolEvent,
    slime_split::SlimeSplitEvent,
    spawner_spawn::SpawnerSpawnEvent,
    strider_temperature_change::StriderTemperatureChangeEvent,
    trial_spawner_spawn::TrialSpawnerSpawnEvent,
    villager_acquire_trade::VillagerAcquireTradeEvent,
    villager_career_change::VillagerCareerChangeEvent,
    villager_replenish_trade::VillagerReplenishTradeEvent,
    villager_reputation_change::VillagerReputationChangeEvent,
    warden_anger_change::WardenAngerChangeEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

const fn to_wasm_hit_block(
    (pos, face): (BlockPos, BlockDirection),
) -> (WitBlockPos, WitBlockDirection) {
    (to_wasm_block_position(pos), to_wit_block_direction(face))
}

const fn from_wasm_hit_block(
    (pos, face): (WitBlockPos, WitBlockDirection),
) -> (BlockPos, BlockDirection) {
    (
        from_wasm_block_position(pos),
        from_wit_block_direction(face),
    )
}

fn from_wasm_splashed_entities(entities: &[WitSplashedEntity]) -> Vec<(i32, f64)> {
    entities
        .iter()
        .map(|entity| (entity.entity_id, entity.intensity))
        .collect()
}

pub(super) fn add_item_stack(
    state: &mut PluginHostState,
    item: &ItemStack,
) -> Resource<WitItemStack> {
    state
        .add(Arc::new(Mutex::new(item.clone())))
        .expect("failed to add item stack resource")
}

pub(super) fn add_item_stacks(
    state: &mut PluginHostState,
    items: &[ItemStack],
) -> Vec<Resource<WitItemStack>> {
    items
        .iter()
        .map(|item| add_item_stack(state, item))
        .collect()
}

pub(super) fn consume_item_stacks(
    state: &mut PluginHostState,
    items: &[Resource<WitItemStack>],
) -> Vec<ItemStack> {
    items
        .iter()
        .map(|item| super::enchantment::consume_item_stack(state, item))
        .collect()
}

const fn to_wit_damage_modifiers(modifiers: DamageModifiers) -> WitDamageModifiers {
    WitDamageModifiers {
        invulnerability_reduction: modifiers.invulnerability_reduction,
        freezing: modifiers.freezing,
        hard_hat: modifiers.hard_hat,
        blocking: modifiers.blocking,
        armor: modifiers.armor,
        resistance: modifiers.resistance,
        magic: modifiers.magic,
        absorption: modifiers.absorption,
    }
}

const fn from_wit_damage_modifiers(modifiers: WitDamageModifiers) -> DamageModifiers {
    DamageModifiers {
        invulnerability_reduction: modifiers.invulnerability_reduction,
        freezing: modifiers.freezing,
        hard_hat: modifiers.hard_hat,
        blocking: modifiers.blocking,
        armor: modifiers.armor,
        resistance: modifiers.resistance,
        magic: modifiers.magic,
        absorption: modifiers.absorption,
    }
}

fn to_wit_damage_reductions(reductions: &DamageReductions) -> WitDamageReductions {
    WitDamageReductions {
        last_damage: reductions.last_damage,
        freezing_factor: reductions.freezing_factor,
        helmet_factor: reductions.helmet_factor,
        blocked: reductions.blocked.as_ref().map(|blocked| {
            blocked
                .iter()
                .map(|blocked| WitBlockedDamage {
                    base: blocked.base,
                    factor: blocked.factor,
                })
                .collect()
        }),
        armor: reductions.armor,
        armor_toughness: reductions.armor_toughness,
        armor_effectiveness_change: reductions.armor_effectiveness_change,
        resistance_level: reductions.resistance_level,
        protection: reductions.protection,
        absorption: reductions.absorption,
    }
}

fn from_wit_damage_reductions(reductions: WitDamageReductions) -> DamageReductions {
    DamageReductions {
        last_damage: reductions.last_damage,
        freezing_factor: reductions.freezing_factor,
        helmet_factor: reductions.helmet_factor,
        blocked: reductions.blocked.map(|blocked| {
            blocked
                .into_iter()
                .map(|blocked| BlockedDamage {
                    base: blocked.base,
                    factor: blocked.factor,
                })
                .collect()
        }),
        armor: reductions.armor,
        armor_toughness: reductions.armor_toughness,
        armor_effectiveness_change: reductions.armor_effectiveness_change,
        resistance_level: reductions.resistance_level,
        protection: reductions.protection,
        absorption: reductions.absorption,
    }
}

const fn to_wit_damage_cause(cause: DamageCause) -> WitDamageCause {
    match cause {
        DamageCause::SweepAttack => WitDamageCause::SweepAttack,
        DamageCause::Poison => WitDamageCause::Poison,
        DamageCause::DryOut => WitDamageCause::DryOut,
        DamageCause::Melting => WitDamageCause::Melting,
        DamageCause::Contact => WitDamageCause::Contact,
    }
}

const fn from_wit_damage_cause(cause: WitDamageCause) -> DamageCause {
    match cause {
        WitDamageCause::SweepAttack => DamageCause::SweepAttack,
        WitDamageCause::Poison => DamageCause::Poison,
        WitDamageCause::DryOut => DamageCause::DryOut,
        WitDamageCause::Melting => DamageCause::Melting,
        WitDamageCause::Contact => DamageCause::Contact,
    }
}

impl ToFromWasmEvent for EntityDamageEvent {
    type Wit = EntityDamageEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            damage: self.damage,
            modifiers: to_wit_damage_modifiers(self.modifiers),
            reductions: self.reductions.as_ref().map(to_wit_damage_reductions),
            damage_type: to_wit_damage_type(&self.damage_type),
            known_cause: self.known_cause.map(to_wit_damage_cause),
            critical: self.critical,
            damager_id: self.damager_id,
            causing_entity_id: self.causing_entity_id,
            damager_pos: self.damager_pos.map(to_wasm_block_position),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            damage: data.damage,
            modifiers: from_wit_damage_modifiers(data.modifiers),
            reductions: data.reductions.map(from_wit_damage_reductions),
            damage_type: from_wit_damage_type(data.damage_type),
            known_cause: data.known_cause.map(from_wit_damage_cause),
            critical: data.critical,
            damager_id: data.damager_id,
            causing_entity_id: data.causing_entity_id,
            damager_pos: data.damager_pos.map(from_wasm_block_position),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityDeathEvent {
    type Wit = EntityDeathEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            damage_type: to_wit_damage_type(&self.damage_type),
            damager_id: self.damager_id,
            causing_entity_id: self.causing_entity_id,
            killer_id: self.killer_id,
            drops: add_item_stacks(state, &self.drops),
            dropped_exp: self.dropped_exp,
            play_death_sound: self.play_death_sound,
            revive_health: self.revive_health,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            damage_type: from_wit_damage_type(data.damage_type),
            damager_id: data.damager_id,
            causing_entity_id: data.causing_entity_id,
            killer_id: data.killer_id,
            drops: consume_item_stacks(state, &data.drops),
            dropped_exp: data.dropped_exp,
            play_death_sound: data.play_death_sound,
            revive_health: data.revive_health,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerDeathEvent {
    type Wit = PlayerDeathEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let death_message = state
            .add(self.death_message.clone())
            .expect("failed to add text component resource");
        let death_screen_message = self.death_screen_message.clone().map(|message| {
            state
                .add(message)
                .expect("failed to add text component resource")
        });

        Self::Wit {
            player,
            death_message,
            death_screen_message,
            show_death_messages: self.show_death_messages,
            damage_type: to_wit_damage_type(&self.damage_type),
            damager_id: self.damager_id,
            causing_entity_id: self.causing_entity_id,
            killer_id: self.killer_id,
            drops: add_item_stacks(state, &self.drops),
            items_to_keep: add_item_stacks(state, &self.items_to_keep),
            dropped_exp: self.dropped_exp,
            keep_inventory: self.keep_inventory,
            keep_level: self.keep_level,
            new_level: self.new_level,
            new_exp: self.new_exp,
            play_death_sound: self.play_death_sound,
            revive_health: self.revive_health,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            death_message: consume_text_component(state, &data.death_message),
            death_screen_message: data
                .death_screen_message
                .map(|message| consume_text_component(state, &message)),
            show_death_messages: data.show_death_messages,
            damage_type: from_wit_damage_type(data.damage_type),
            damager_id: data.damager_id,
            causing_entity_id: data.causing_entity_id,
            killer_id: data.killer_id,
            drops: consume_item_stacks(state, &data.drops),
            items_to_keep: consume_item_stacks(state, &data.items_to_keep),
            dropped_exp: data.dropped_exp,
            keep_inventory: data.keep_inventory,
            keep_level: data.keep_level,
            new_level: data.new_level,
            new_exp: data.new_exp,
            play_death_sound: data.play_death_sound,
            revive_health: data.revive_health,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntitySpawnEvent {
    type Wit = EntitySpawnEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            entity_id: self.entity_id,
            entity_type: self.entity_type.clone(),
            position: to_wasm_position(self.position),
            target_world,
            spawn_reason: self.spawn_reason.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntitySpawnEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityCombustEvent {
    type Wit = EntityCombustEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            duration_secs: self.duration_secs,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            duration_secs: data.duration_secs,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityRegainHealthEvent {
    type Wit = EntityRegainHealthEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            amount: self.amount,
            reason: self.reason.to_string(),
            is_fast_regen: self.is_fast_regen,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.amount = data.amount;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityRegainHealthEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_air_change::EntityAirChangeEvent
{
    type Wit = EntityAirChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            amount: self.amount,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            amount: data.amount,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityBreedEvent {
    type Wit = EntityBreedEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let breeder = self.breeder.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        let bred_with = self
            .bred_with
            .as_ref()
            .map(|item| add_item_stack(state, item));
        Self::Wit {
            father_id: self.father_id,
            mother_id: self.mother_id,
            child_id: self.child_id,
            breeder,
            bred_with,
            experience: self.experience,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.experience = data.experience;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityBreedEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_dismount::EntityDismountEvent
{
    type Wit = EntityDismountEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            dismounted_id: self.dismounted_id,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            dismounted_id: data.dismounted_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_dye::EntityDyeEvent {
    type Wit = EntityDyeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = self.player.as_ref().and_then(|p| state.add(p.clone()).ok());
        Self::Wit {
            entity_id: self.entity_id,
            color: format!("{:?}", self.color),
            player,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            color: pumpkin_core::plugin::api::events::entity::entity_dye::DyeColor::White,
            player: data.player.map(|p| consume_player(state, &p)),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityEnterLoveModeEvent {
    type Wit = EntityEnterLoveModeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            human_entity_id: self.human_entity_id,
            ticks_in_love: self.ticks_in_love,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.ticks_in_love = data.ticks_in_love;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityEnterLoveModeEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_explode::EntityExplodeEvent
{
    type Wit = EntityExplodeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            blocks: self
                .blocks
                .iter()
                .copied()
                .map(to_wasm_block_position)
                .collect(),
            entity_id: self.entity_id,
            position: to_wasm_position(self.position),
            yield_rate: self.yield_rate,
            triggers_blocks: self.triggers_blocks,
            drop_decay: self.drop_decay,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            blocks: data
                .blocks
                .into_iter()
                .map(from_wasm_block_position)
                .collect(),
            entity_id: data.entity_id,
            position: pumpkin_util::math::vector3::Vector3::new(
                data.position.0,
                data.position.1,
                data.position.2,
            ),
            yield_rate: data.yield_rate,
            triggers_blocks: data.triggers_blocks,
            drop_decay: data.drop_decay,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_mount::EntityMountEvent {
    type Wit = EntityMountEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            mounted_id: self.mount_id,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            mount_id: data.mounted_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_pickup_item::EntityPickupItemEvent
{
    type Wit = EntityPickupItemEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            item_name: super::to_wasm_key(&self.item_name),
            count: self.count,
            item_id: self.item_id,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            item_name: super::from_wasm_key(data.item_name),
            count: data.count,
            item_id: data.item_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityPortalEvent {
    type Wit = EntityPortalEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let to_world = state
            .add(self.to_world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            entity_id: self.entity_id,
            portal_pos: to_wasm_block_position(self.portal_pos),
            portal_type: self.portal_type.to_string(),
            to_world,
            to_position: to_wasm_position(self.to_position),
            yaw: self.yaw,
            pitch: self.pitch,
            search_radius: self.search_radius,
            can_create_portal: self.can_create_portal,
            creation_radius: self.creation_radius,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.to_world = consume_world(state, &data.to_world);
        data.cleanup_event(state);
        self.to_position = from_wasm_position(data.to_position);
        self.yaw = data.yaw;
        self.pitch = data.pitch;
        self.search_radius = data.search_radius;
        self.can_create_portal = data.can_create_portal;
        self.creation_radius = data.creation_radius;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPortalEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityResurrectEvent {
    type Wit = EntityResurrectEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            hand: self.hand.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityResurrectEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_shoot_bow::EntityShootBowEvent
{
    type Wit = EntityShootBowEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            weapon_name: super::to_wasm_key(&self.weapon_name),
            force: self.force,
            weapon: add_item_stack(state, &self.weapon),
            consumable: add_item_stack(state, &self.consumable),
            projectile_id: self.projectile_id,
            hand: to_wasm_hand(self.hand),
            spawn_projectile: self.spawn_projectile,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.spawn_projectile = data.spawn_projectile;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            weapon_name: super::from_wasm_key(data.weapon_name),
            force: data.force,
            weapon: super::enchantment::consume_item_stack(state, &data.weapon),
            consumable: super::enchantment::consume_item_stack(state, &data.consumable),
            projectile_id: data.projectile_id,
            hand: from_wasm_hand(data.hand),
            spawn_projectile: data.spawn_projectile,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_tame::EntityTameEvent {
    type Wit = EntityTameEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let owner = state
            .add(self.owner.clone())
            .expect("failed to add player resource");
        Self::Wit {
            entity_id: self.entity_id,
            owner,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            owner: consume_player(state, &data.owner),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_target::EntityTargetEvent
{
    type Wit = EntityTargetEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            target_id: self.target_id,
            reason: to_wit_target_reason(self.reason),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            target_id: data.target_id,
            reason: from_wit_target_reason(data.reason),
            cancelled: data.cancelled,
        }
    }
}

const fn to_wit_target_reason(reason: TargetReason) -> WitTargetReason {
    match reason {
        TargetReason::ClosestPlayer => WitTargetReason::ClosestPlayer,
        TargetReason::ClosestEntity => WitTargetReason::ClosestEntity,
        TargetReason::RandomTarget => WitTargetReason::RandomTarget,
        TargetReason::TargetAttackedEntity => WitTargetReason::TargetAttackedEntity,
        TargetReason::TargetAttackedNearbyEntity => WitTargetReason::TargetAttackedNearbyEntity,
        TargetReason::TargetAttackedOwner => WitTargetReason::TargetAttackedOwner,
        TargetReason::OwnerAttackedTarget => WitTargetReason::OwnerAttackedTarget,
        TargetReason::PigZombieTarget => WitTargetReason::PigZombieTarget,
        TargetReason::Angry => WitTargetReason::Angry,
        TargetReason::ForgotTarget => WitTargetReason::ForgotTarget,
        TargetReason::Fleeing => WitTargetReason::Fleeing,
        TargetReason::Unknown => WitTargetReason::Unknown,
    }
}

const fn from_wit_target_reason(reason: WitTargetReason) -> TargetReason {
    match reason {
        WitTargetReason::ClosestPlayer => TargetReason::ClosestPlayer,
        WitTargetReason::ClosestEntity => TargetReason::ClosestEntity,
        WitTargetReason::RandomTarget => TargetReason::RandomTarget,
        WitTargetReason::TargetAttackedEntity => TargetReason::TargetAttackedEntity,
        WitTargetReason::TargetAttackedNearbyEntity => TargetReason::TargetAttackedNearbyEntity,
        WitTargetReason::TargetAttackedOwner => TargetReason::TargetAttackedOwner,
        WitTargetReason::OwnerAttackedTarget => TargetReason::OwnerAttackedTarget,
        WitTargetReason::PigZombieTarget => TargetReason::PigZombieTarget,
        WitTargetReason::Angry => TargetReason::Angry,
        WitTargetReason::ForgotTarget => TargetReason::ForgotTarget,
        WitTargetReason::Fleeing => TargetReason::Fleeing,
        WitTargetReason::Unknown => TargetReason::Unknown,
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_teleport::EntityTeleportEvent
{
    type Wit = EntityTeleportEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            from_position: to_wasm_position(self.from_position),
            to_position: to_wasm_position(self.to_position),
            end_gateway: self.end_gateway.map(to_wasm_block_position),
            to_rotation: self.to_rotation,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            from_position: pumpkin_util::math::vector3::Vector3::new(
                data.from_position.0,
                data.from_position.1,
                data.from_position.2,
            ),
            to_position: pumpkin_util::math::vector3::Vector3::new(
                data.to_position.0,
                data.to_position.1,
                data.to_position.2,
            ),
            end_gateway: data.end_gateway.map(from_wasm_block_position),
            to_rotation: data.to_rotation,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_toggle_glide::EntityToggleGlideEvent
{
    type Wit = EntityToggleGlideEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            is_gliding: self.is_gliding,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            is_gliding: data.is_gliding,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for CreatureSpawnEvent {
    type Wit = CreatureSpawnEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        Self::Wit {
            entity_id: self.entity_id,
            entity_type: self.entity_type.clone(),
            position: to_wasm_position(self.position),
            target_world,
            spawn_reason: self.spawn_reason.clone(),
            player,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            entity_type: data.entity_type,
            position: from_wasm_position(data.position),
            world: consume_world(state, &data.target_world),
            spawn_reason: data.spawn_reason,
            player: data.player.map(|player| consume_player(state, &player)),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EnderDragonChangePhaseEvent {
    type Wit = EnderDragonChangePhaseEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            current_phase: self.current_phase.clone(),
            new_phase: self.new_phase.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.new_phase = data.new_phase;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            current_phase: data.current_phase,
            new_phase: data.new_phase,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityBreakDoorEvent {
    type Wit = EntityBreakDoorEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityChangeBlockEvent {
    type Wit = EntityChangeBlockEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            new_block: super::to_wasm_key(&self.new_block),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.new_block = super::from_wasm_key(data.new_block);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityChangeBlockEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityDamageByBlockEvent {
    type Wit = EntityDamageByBlockEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            damager_pos: self.damager_pos.map(to_wasm_block_position),
            damage: self.damage,
            cause: self.cause.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.damage = data.damage;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            damager_pos: data.damager_pos.map(from_wasm_block_position),
            damage: data.damage,
            cause: data.cause,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityDamageByEntityEvent {
    type Wit = EntityDamageByEntityEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            damager_id: self.damager_id,
            damage: self.damage,
            cause: self.cause.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.damage = data.damage;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            damager_id: data.damager_id,
            damage: data.damage,
            cause: data.cause,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityDropItemEvent {
    type Wit = EntityDropItemEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            item_name: super::to_wasm_key(&self.item_name),
            count: self.count,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            item_name: super::from_wasm_key(data.item_name),
            count: data.count,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityEnterBlockEvent {
    type Wit = EntityEnterBlockEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityExhaustionEvent {
    type Wit = EntityExhaustionEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            reason: self.reason.to_string(),
            exhaustion: self.exhaustion,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.exhaustion = data.exhaustion;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityExhaustionEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityInteractEvent {
    type Wit = EntityInteractEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityKnockbackEvent {
    type Wit = EntityKnockbackEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            hit_by_id: self.hit_by_id,
            attacker_id: self.attacker_id,
            cause: self.cause.to_string(),
            strength: self.strength,
            knockback: to_wasm_position(self.knockback),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.knockback = from_wasm_position(data.knockback);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityKnockbackEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPlaceEvent {
    type Wit = EntityPlaceEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        Self::Wit {
            entity_id: self.entity_id,
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            face: crate::world::to_wasm_block_direction(self.face),
            hand: to_wasm_hand(self.hand),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPlaceEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPoseChangeEvent {
    type Wit = EntityPoseChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            pose: self.pose,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPoseChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPotionEffectEvent {
    type Wit = EntityPotionEffectEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            old_effect: self.old_effect.as_ref().map(to_wit_effect),
            new_effect: self.new_effect.as_ref().map(to_wit_effect),
            source_id: self.source_id,
            cause: self.cause.to_string(),
            action: self.action.to_string(),
            overrides: self.overrides,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.overrides = data.overrides;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPotionEffectEvent from WASM")
    }
}

impl ToFromWasmEvent for EntitySpellCastEvent {
    type Wit = EntitySpellCastEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            spell: self.spell.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.spell = data.spell;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            spell: data.spell,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityTargetLivingEntityEvent {
    type Wit = EntityTargetLivingEntityEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            target_id: self.target_id,
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.target_id = data.target_id;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            target_id: data.target_id,
            reason: data.reason,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityToggleSitEvent {
    type Wit = EntityToggleSitEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            sitting: self.sitting,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            sitting: data.sitting,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityToggleSwimEvent {
    type Wit = EntityToggleSwimEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            is_swimming: self.is_swimming,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.is_swimming = data.is_swimming;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            is_swimming: data.is_swimming,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ExplosionPrimeEvent {
    type Wit = ExplosionPrimeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            radius: self.radius,
            fire: self.fire,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.radius = data.radius;
        self.fire = data.fire;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            radius: data.radius,
            fire: data.fire,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for FireworkExplodeEvent {
    type Wit = FireworkExplodeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for FoodLevelChangeEvent {
    type Wit = FoodLevelChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            food_level: self.food_level,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.food_level = data.food_level;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            food_level: data.food_level,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ItemDespawnEvent {
    type Wit = ItemDespawnEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ItemMergeEvent {
    type Wit = ItemMergeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            target_id: self.target_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            target_id: data.target_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ItemSpawnEvent {
    type Wit = ItemSpawnEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            position: to_wasm_position(self.position),
            item_name: super::to_wasm_key(&self.item_name),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            position: from_wasm_position(data.position),
            item_name: super::from_wasm_key(data.item_name),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PiglinBarterEvent {
    type Wit = PiglinBarterEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let input_item = add_item_stack(state, &self.input_item);
        let outcome = add_item_stacks(state, &self.outcome);
        Self::Wit {
            entity_id: self.entity_id,
            input_item,
            outcome,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.outcome = consume_item_stacks(state, &data.outcome);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PiglinBarterEvent from WASM")
    }
}

impl ToFromWasmEvent for ProjectileHitEvent {
    type Wit = ProjectileHitEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            hit_position: to_wasm_position(self.hit_position),
            hit_entity_id: self.hit_entity_id,
            hit_block: self.hit_block.map(to_wasm_hit_block),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            hit_position: from_wasm_position(data.hit_position),
            hit_entity_id: data.hit_entity_id,
            hit_block: data.hit_block.map(from_wasm_hit_block),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ProjectileLaunchEvent {
    type Wit = ProjectileLaunchEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            shooter_id: self.shooter_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            shooter_id: data.shooter_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for SheepDyeWoolEvent {
    type Wit = SheepDyeWoolEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            dye_color: self.dye_color,
            player_id: self.player_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.dye_color = data.dye_color;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct SheepDyeWoolEvent from WASM")
    }
}

impl ToFromWasmEvent for SheepRegrowWoolEvent {
    type Wit = SheepRegrowWoolEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for SlimeSplitEvent {
    type Wit = SlimeSplitEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            count: self.count,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.count = data.count;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct SlimeSplitEvent from WASM")
    }
}
impl ToFromWasmEvent for StriderTemperatureChangeEvent {
    type Wit = StriderTemperatureChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            is_shivering: self.is_shivering,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.is_shivering = data.is_shivering;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            is_shivering: data.is_shivering,
            cancelled: data.cancelled,
        }
    }
}

fn to_wit_merchant_recipe(
    state: &mut PluginHostState,
    recipe: &pumpkin_core::plugin::api::events::entity::MerchantRecipe,
) -> crate::pumpkin::plugin::event::MerchantRecipe {
    crate::pumpkin::plugin::event::MerchantRecipe {
        result: add_item_stack(state, &recipe.result),
        ingredients: add_item_stacks(state, &recipe.ingredients),
        uses: recipe.uses,
        max_uses: recipe.max_uses,
        experience_reward: recipe.experience_reward,
        villager_experience: recipe.villager_experience,
        price_multiplier: recipe.price_multiplier,
        demand: recipe.demand,
        special_price: recipe.special_price,
    }
}

/// Takes the item stack resources of the recipe.
fn from_wit_merchant_recipe(
    state: &mut PluginHostState,
    recipe: &crate::pumpkin::plugin::event::MerchantRecipe,
) -> pumpkin_core::plugin::api::events::entity::MerchantRecipe {
    pumpkin_core::plugin::api::events::entity::MerchantRecipe {
        result: super::enchantment::consume_item_stack(state, &recipe.result),
        ingredients: consume_item_stacks(state, &recipe.ingredients),
        uses: recipe.uses,
        max_uses: recipe.max_uses,
        experience_reward: recipe.experience_reward,
        villager_experience: recipe.villager_experience,
        price_multiplier: recipe.price_multiplier,
        demand: recipe.demand,
        special_price: recipe.special_price,
    }
}

impl ToFromWasmEvent for VillagerAcquireTradeEvent {
    type Wit = VillagerAcquireTradeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            recipe_index: self.recipe_index,
            recipe: to_wit_merchant_recipe(state, &self.recipe),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        // The recipe the listeners left is the one that is added.
        self.cancelled = data.cancelled;
        self.recipe = from_wit_merchant_recipe(state, &data.recipe);
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            recipe_index: data.recipe_index,
            recipe: from_wit_merchant_recipe(state, &data.recipe),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for VillagerCareerChangeEvent {
    type Wit = VillagerCareerChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            profession: self.profession.clone(),
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.profession = data.profession;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            profession: data.profession,
            reason: data.reason,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for VillagerReplenishTradeEvent {
    type Wit = VillagerReplenishTradeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            restock_quantity: self.restock_quantity,
            recipe: to_wit_merchant_recipe(state, &self.recipe),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        // The values of the recipe the listeners left become the offer's.
        self.cancelled = data.cancelled;
        self.restock_quantity = data.restock_quantity;
        self.recipe = from_wit_merchant_recipe(state, &data.recipe);
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            restock_quantity: data.restock_quantity,
            recipe: from_wit_merchant_recipe(state, &data.recipe),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for WardenAngerChangeEvent {
    type Wit = WardenAngerChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            target_id: self.target_id,
            old_anger: self.old_anger,
            new_anger: self.new_anger,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.new_anger = data.new_anger;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            target_id: data.target_id,
            old_anger: data.old_anger,
            new_anger: data.new_anger,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for AreaEffectCloudApplyEvent {
    type Wit = AreaEffectCloudApplyEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            affected_entities: self.affected_entities.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.affected_entities = data.affected_entities;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            affected_entities: data.affected_entities,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ArrowBodyCountChangeEvent {
    type Wit = ArrowBodyCountChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            old_amount: self.old_amount,
            new_amount: self.new_amount,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.new_amount = data.new_amount;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            old_amount: data.old_amount,
            new_amount: data.new_amount,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BatToggleSleepEvent {
    type Wit = BatToggleSleepEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            is_awake: self.is_awake,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            is_awake: data.is_awake,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for CreeperPowerEvent {
    type Wit = CreeperPowerEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            lightning_id: self.lightning_id,
            cause: self.cause.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct CreeperPowerEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityCombustByBlockEvent {
    type Wit = EntityCombustByBlockEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            combuster: to_wasm_block_position(self.combuster),
            duration: self.duration,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.duration = data.duration;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            combuster: from_wasm_block_position(data.combuster),
            duration: data.duration,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityCombustByEntityEvent {
    type Wit = EntityCombustByEntityEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            combuster_id: self.combuster_id,
            duration: self.duration,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.duration = data.duration;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            combuster_id: data.combuster_id,
            duration: data.duration,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityKnockbackByEntityEvent {
    type Wit = EntityKnockbackByEntityEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            hit_by_id: self.hit_by_id,
            force: self.force,
            x: self.x,
            y: self.y,
            z: self.z,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.force = data.force;
        self.x = data.x;
        self.y = data.y;
        self.z = data.z;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            hit_by_id: data.hit_by_id,
            force: data.force,
            x: data.x,
            y: data.y,
            z: data.z,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityPortalEnterEvent {
    type Wit = EntityPortalEnterEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            location: to_wasm_block_position(self.location),
            portal_type: self.portal_type.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPortalEnterEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPortalExitEvent {
    type Wit = EntityPortalExitEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            from_world: state
                .add(self.from_world.clone())
                .expect("failed to add world resource"),
            from_position: to_wasm_position(self.from_position),
            from_yaw: self.from_yaw,
            from_pitch: self.from_pitch,
            to_world: state
                .add(self.to_world.clone())
                .expect("failed to add world resource"),
            to_position: to_wasm_position(self.to_position),
            to_yaw: self.to_yaw,
            to_pitch: self.to_pitch,
            before: to_wasm_position(self.before),
            after: to_wasm_position(self.after),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        let returned = Self::from_wasm_event(data, state);
        self.cancelled = returned.cancelled;
        // getFrom() is used on cancel (Entity.teleport: to = event.getFrom()); its world
        // is replaced by the destination world there, so from_world stays ignored.
        self.from_position = returned.from_position;
        self.from_yaw = returned.from_yaw;
        self.from_pitch = returned.from_pitch;
        self.to_world = returned.to_world;
        self.to_position = returned.to_position;
        self.to_yaw = returned.to_yaw;
        self.to_pitch = returned.to_pitch;
        self.after = returned.after;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            from_world: consume_world(state, &data.from_world),
            from_position: from_wasm_position(data.from_position),
            from_yaw: data.from_yaw,
            from_pitch: data.from_pitch,
            to_world: consume_world(state, &data.to_world),
            to_position: from_wasm_position(data.to_position),
            to_yaw: data.to_yaw,
            to_pitch: data.to_pitch,
            before: from_wasm_position(data.before),
            after: from_wasm_position(data.after),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityRemoveEvent {
    type Wit = EntityRemoveEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            cause: self.cause.clone(),
            cancelled: self.cancelled,
        }
    }

    /// Paper's event is not cancellable and its cause is final.
    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            cause: data.cause,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityTargetBlockEvent {
    type Wit = EntityTargetBlockEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for EntityUnleashEvent {
    type Wit = EntityUnleashEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            reason: self.reason.to_string(),
            drop_leash: self.drop_leash,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.drop_leash = data.drop_leash;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityUnleashEvent from WASM")
    }
}

impl ToFromWasmEvent for ExpBottleEvent {
    type Wit = ExpBottleEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            hit_entity_id: self.hit_entity_id,
            block_pos: self.block_pos.map(to_wasm_block_position),
            face: self.face.map(crate::world::to_wasm_block_direction),
            experience: self.experience,
            show_effect: self.show_effect,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.experience = data.experience;
        self.show_effect = data.show_effect;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct ExpBottleEvent from WASM")
    }
}

impl ToFromWasmEvent for HorseJumpEvent {
    type Wit = HorseJumpEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            power: self.power,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.power = data.power;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            power: data.power,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for LingeringPotionSplashEvent {
    type Wit = LingeringPotionSplashEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            location: to_wasm_block_position(self.location),
            potion_item: super::to_wasm_key(&self.potion_item),
            cloud_id: self.cloud_id,
            hit_entity_id: self.hit_entity_id,
            hit_block: self.hit_block.map(to_wasm_hit_block),
            allow_empty_cloud: self.allow_empty_cloud,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.allow_empty_cloud = data.allow_empty_cloud;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            location: from_wasm_block_position(data.location),
            potion_item: super::from_wasm_key(data.potion_item),
            cloud_id: data.cloud_id,
            hit_entity_id: data.hit_entity_id,
            hit_block: data.hit_block.map(from_wasm_hit_block),
            allow_empty_cloud: data.allow_empty_cloud,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PigZapEvent {
    type Wit = PigZapEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            lightning_id: self.lightning_id,
            pig_zombie_id: self.pig_zombie_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PigZapEvent from WASM")
    }
}

impl ToFromWasmEvent for PigZombieAngerEvent {
    type Wit = PigZombieAngerEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            target_id: self.target_id,
            new_anger: self.new_anger,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_anger = data.new_anger;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PigZombieAngerEvent from WASM")
    }
}

impl ToFromWasmEvent for PotionSplashEvent {
    type Wit = PotionSplashEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            location: to_wasm_block_position(self.location),
            potion_item: super::to_wasm_key(&self.potion_item),
            affected_entities: self
                .affected_entities
                .iter()
                .map(|&(entity_id, intensity)| WitSplashedEntity {
                    entity_id,
                    intensity,
                })
                .collect(),
            hit_entity_id: self.hit_entity_id,
            hit_block: self.hit_block.map(to_wasm_hit_block),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.affected_entities = from_wasm_splashed_entities(&data.affected_entities);
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            location: from_wasm_block_position(data.location),
            potion_item: super::from_wasm_key(data.potion_item),
            affected_entities: from_wasm_splashed_entities(&data.affected_entities),
            hit_entity_id: data.hit_entity_id,
            hit_block: data.hit_block.map(from_wasm_hit_block),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for SpawnerSpawnEvent {
    type Wit = SpawnerSpawnEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            spawner_pos: to_wasm_block_position(self.spawner_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            spawner_pos: from_wasm_block_position(data.spawner_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for TrialSpawnerSpawnEvent {
    type Wit = TrialSpawnerSpawnEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            spawner_pos: to_wasm_block_position(self.spawner_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            spawner_pos: from_wasm_block_position(data.spawner_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for VillagerReputationChangeEvent {
    type Wit = VillagerReputationChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            target_id: self.target_id,
            reputation_change: self.reputation_change,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.reputation_change = data.reputation_change;
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            entity_id: data.entity_id,
            target_id: data.target_id,
            reputation_change: data.reputation_change,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PreCreatureSpawnEvent {
    type Wit = PreCreatureSpawnEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        Self::Wit {
            target_world,
            position: to_wasm_position(self.position),
            entity_type: self.entity_type.clone(),
            spawn_reason: self.spawn_reason.to_string(),
            spawner_pos: self.spawner_pos.map(to_wasm_block_position),
            player,
            abort: self.abort,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.abort = data.abort;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PreCreatureSpawnEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityTransformEvent {
    type Wit = EntityTransformEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            new_entity_ids: self.new_entity_ids.clone(),
            transform_reason: self.transform_reason.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityTransformEvent from WASM")
    }
}

fn to_wit_effect(
    effect: &pumpkin_data::potion::Effect,
) -> crate::pumpkin::plugin::event::EffectData {
    crate::pumpkin::plugin::event::EffectData {
        effect: effect.effect_type.minecraft_name.to_string(),
        duration: effect.duration,
        amplifier: effect.amplifier,
        ambient: effect.ambient,
        show_particles: effect.show_particles,
        show_icon: effect.show_icon,
    }
}

impl ToFromWasmEvent for EntityPortalReadyEvent {
    type Wit = EntityPortalReadyEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target = state
            .add(self.target.clone())
            .expect("failed to add world resource");
        Self::Wit {
            entity_id: self.entity_id,
            target,
            portal_type: self.portal_type.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.target = consume_world(state, &data.target);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPortalReadyEvent from WASM")
    }
}

impl ToFromWasmEvent for FishHookStateChangeEvent {
    type Wit = FishHookStateChangeEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            entity_id: self.entity_id,
            new_state: self.new_state.to_string(),
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct FishHookStateChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for EndermanAttackPlayerEvent {
    type Wit = EndermanAttackPlayerEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            entity_id: self.entity_id,
            player,
            staring: self.staring,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EndermanAttackPlayerEvent from WASM")
    }
}
