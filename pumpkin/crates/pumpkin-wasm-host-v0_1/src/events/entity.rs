use pumpkin_data::item_stack::ItemStack;
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    events::{
        ToFromWasmEvent, cleanup_event, consume_player, consume_text_component, consume_world,
        from_wasm_block_position, from_wasm_position, to_wasm_block_position, to_wasm_position,
    },
    living_entity::{from_wit_damage_type, to_wit_damage_type},
    pumpkin::plugin::event::{
        AreaEffectCloudApplyEventData, ArrowBodyCountChangeEventData, BatToggleSleepEventData,
        CreatureSpawnEventData, CreeperPowerEventData, EnderDragonChangePhaseEventData,
        EntityAirChangeEventData, EntityBreakDoorEventData, EntityBreedEventData,
        EntityChangeBlockEventData, EntityCombustByBlockEventData, EntityCombustByEntityEventData,
        EntityCombustEventData, EntityDamageByBlockEventData, EntityDamageByEntityEventData,
        EntityDamageEventData, EntityDeathEventData, EntityDismountEventData,
        EntityDropItemEventData, EntityDyeEventData, EntityEnterBlockEventData,
        EntityEnterLoveModeEventData, EntityExhaustionEventData, EntityExplodeEventData,
        EntityInteractEventData, EntityKnockbackByEntityEventData, EntityKnockbackEventData,
        EntityMountEventData, EntityPickupItemEventData, EntityPlaceEventData,
        EntityPortalEnterEventData, EntityPortalEventData, EntityPortalExitEventData,
        EntityPoseChangeEventData, EntityPotionEffectEventData, EntityRegainHealthEventData,
        EntityRemoveEventData, EntityResurrectEventData, EntityShootBowEventData,
        EntitySpawnEventData, EntitySpellCastEventData, EntityTameEventData,
        EntityTargetBlockEventData, EntityTargetEventData, EntityTargetLivingEntityEventData,
        EntityTeleportEventData, EntityToggleGlideEventData, EntityToggleSwimEventData,
        EntityTransformEventData, EntityUnleashEventData, Event, ExpBottleEventData,
        ExplosionPrimeEventData, FireworkExplodeEventData, FoodLevelChangeEventData,
        HorseJumpEventData, ItemDespawnEventData, ItemMergeEventData, ItemSpawnEventData,
        LingeringPotionSplashEventData, PigZapEventData, PigZombieAngerEventData,
        PiglinBarterEventData, PlayerDeathEventData, PotionSplashEventData, ProjectileHitEventData,
        ProjectileLaunchEventData, SheepDyeWoolEventData, SheepRegrowWoolEventData,
        SlimeSplitEventData, SpawnerSpawnEventData, StriderTemperatureChangeEventData,
        TrialSpawnerSpawnEventData, VillagerAcquireTradeEventData, VillagerCareerChangeEventData,
        VillagerReplenishTradeEventData, VillagerReputationChangeEventData,
        WardenAngerChangeEventData,
    },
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
    entity_damage::EntityDamageEvent,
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
    entity_target_block::EntityTargetBlockEvent,
    entity_target_living_entity::EntityTargetLivingEntityEvent,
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

impl ToFromWasmEvent for EntityDamageEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityDamageEvent(EntityDamageEventData {
            entity_id: self.entity_id,
            damage: self.damage,
            damage_type: to_wit_damage_type(&self.damage_type),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityDamageEvent(data) = event {
            self.entity_id = data.entity_id;
            if data.damage.to_bits() != self.damage.to_bits() {
                self.set_damage(data.damage);
            }
            self.damage_type = from_wit_damage_type(data.damage_type);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDamageEvent(_) => panic!("Cannot construct EntityDamageEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityDeathEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityDeathEvent(EntityDeathEventData {
            entity_id: self.entity_id,
            dropped_exp: self.dropped_exp,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityDeathEvent(data) = event {
            self.dropped_exp = data.dropped_exp;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDeathEvent(_) => panic!("Cannot construct EntityDeathEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerDeathEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let death_message = state
            .add(self.death_message.clone())
            .expect("failed to add text component resource");

        Event::PlayerDeathEvent(PlayerDeathEventData {
            player,
            death_message,
            dropped_exp: self.dropped_exp,
            keep_inventory: self.keep_inventory,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        match event {
            Event::PlayerDeathEvent(data) => {
                self.player = consume_player(state, &data.player);
                self.death_message = consume_text_component(state, &data.death_message);
                self.dropped_exp = data.dropped_exp;
                if data.keep_inventory && !self.keep_inventory {
                    self.drops.clear();
                }
                self.keep_inventory = data.keep_inventory;
                self.cancelled = data.cancelled;
            }
            event => cleanup_event(&event, state),
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerDeathEvent(_) => panic!("Cannot construct PlayerDeathEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntitySpawnEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::EntitySpawnEvent(EntitySpawnEventData {
            entity_id: self.entity_id,
            entity_type: self.entity_type.clone(),
            position: to_wasm_position(self.position),
            target_world,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntitySpawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntitySpawnEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityCombustEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityCombustEvent(EntityCombustEventData {
            entity_id: self.entity_id,
            duration_secs: self.duration_secs,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityCombustEvent(data) => Self {
                entity_id: data.entity_id,
                duration_secs: data.duration_secs,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityRegainHealthEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityRegainHealthEvent(EntityRegainHealthEventData {
            entity_id: self.entity_id,
            amount: self.amount,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityRegainHealthEvent(data) = event {
            self.amount = data.amount;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityRegainHealthEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_air_change::EntityAirChangeEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityAirChangeEvent(EntityAirChangeEventData {
            entity_id: self.entity_id,
            amount: self.amount,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityAirChangeEvent(data) => Self {
                entity_id: data.entity_id,
                amount: data.amount,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_breed::EntityBreedEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityBreedEvent(EntityBreedEventData {
            father_id: self.father_id,
            mother_id: self.mother_id,
            child_id: self.child_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityBreedEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityBreedEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_dismount::EntityDismountEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityDismountEvent(EntityDismountEventData {
            entity_id: self.entity_id,
            dismounted_id: self.dismounted_id,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDismountEvent(data) => Self {
                entity_id: data.entity_id,
                dismounted_id: data.dismounted_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_dye::EntityDyeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = self.player.as_ref().and_then(|p| state.add(p.clone()).ok());
        Event::EntityDyeEvent(EntityDyeEventData {
            entity_id: self.entity_id,
            color: format!("{:?}", self.color),
            player,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDyeEvent(data) => Self {
                entity_id: data.entity_id,
                color: pumpkin_core::plugin::api::events::entity::entity_dye::DyeColor::White,
                player: data.player.map(|p| consume_player(state, &p)),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_enter_love_mode::EntityEnterLoveModeEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityEnterLoveModeEvent(EntityEnterLoveModeEventData {
            entity_id: self.entity_id,
            human_entity_id: self.human_entity_id,
            ticks_in_love: self.ticks_in_love,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityEnterLoveModeEvent(data) => Self {
                entity_id: data.entity_id,
                human_entity_id: data.human_entity_id,
                ticks_in_love: data.ticks_in_love,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_explode::EntityExplodeEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityExplodeEvent(EntityExplodeEventData {
            entity_id: self.entity_id,
            position: to_wasm_position(self.position),
            yield_rate: self.yield_rate,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityExplodeEvent(data) = event {
            self.entity_id = data.entity_id;
            self.position = pumpkin_util::math::vector3::Vector3::new(
                data.position.0,
                data.position.1,
                data.position.2,
            );
            self.yield_rate = data.yield_rate;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityExplodeEvent(_) => panic!("Cannot construct EntityExplodeEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_mount::EntityMountEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityMountEvent(EntityMountEventData {
            entity_id: self.entity_id,
            mounted_id: self.mount_id,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityMountEvent(data) => Self {
                entity_id: data.entity_id,
                mount_id: data.mounted_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_pickup_item::EntityPickupItemEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityPickupItemEvent(EntityPickupItemEventData {
            entity_id: self.entity_id,
            item_name: self.item_name.clone(),
            count: self.count,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityPickupItemEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityPickupItemEvent(data) => Self {
                entity_id: data.entity_id,
                item_name: data.item_name,
                count: data.count,
                item_id: 0,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_portal::EntityPortalEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityPortalEvent(EntityPortalEventData {
            entity_id: self.entity_id,
            portal_pos: to_wasm_block_position(self.portal_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityPortalEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPortalEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_resurrect::EntityResurrectEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityResurrectEvent(EntityResurrectEventData {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityResurrectEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityResurrectEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_shoot_bow::EntityShootBowEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityShootBowEvent(EntityShootBowEventData {
            entity_id: self.entity_id,
            weapon_name: self.weapon_name.clone(),
            force: self.force,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityShootBowEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityShootBowEvent(data) => Self {
                entity_id: data.entity_id,
                weapon_name: data.weapon_name,
                force: data.force,
                weapon: ItemStack::EMPTY.clone(),
                consumable: ItemStack::EMPTY.clone(),
                projectile_id: 0,
                hand: pumpkin_util::Hand::Right,
                spawn_projectile: true,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::entity::entity_tame::EntityTameEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let owner = state
            .add(self.owner.clone())
            .expect("failed to add player resource");
        Event::EntityTameEvent(EntityTameEventData {
            entity_id: self.entity_id,
            owner,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityTameEvent(data) => Self {
                entity_id: data.entity_id,
                owner: consume_player(state, &data.owner),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_target::EntityTargetEvent
{
    fn apply_wasm_event(&mut self, event: Event, _state: &mut PluginHostState) {
        if let Event::EntityTargetEvent(data) = event {
            self.target_id = data.target_id;
            self.cancelled = data.cancelled;
        }
    }

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityTargetEvent(EntityTargetEventData {
            entity_id: self.entity_id,
            target_id: self.target_id,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityTargetEvent(data) => Self {
                entity_id: data.entity_id,
                target_id: data.target_id,
                reason:
                    pumpkin_core::plugin::api::events::entity::entity_target::TargetReason::Unknown,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_teleport::EntityTeleportEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityTeleportEvent(EntityTeleportEventData {
            entity_id: self.entity_id,
            from_position: to_wasm_position(self.from_position),
            to_position: to_wasm_position(self.to_position),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityTeleportEvent(data) => Self {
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
                // v0.1 cannot describe them.
                end_gateway: None,
                to_rotation: None,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        // Keeps the gateway and the rotation, which v0.1 cannot describe.
        let (end_gateway, to_rotation) = (self.end_gateway, self.to_rotation);
        *self = Self::from_wasm_event(event, state);
        self.end_gateway = end_gateway;
        self.to_rotation = to_rotation;
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_toggle_glide::EntityToggleGlideEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityToggleGlideEvent(EntityToggleGlideEventData {
            entity_id: self.entity_id,
            is_gliding: self.is_gliding,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityToggleGlideEvent(data) => Self {
                entity_id: data.entity_id,
                is_gliding: data.is_gliding,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::entity::entity_transform::EntityTransformEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityTransformEvent(EntityTransformEventData {
            entity_id: self.entity_id,
            new_entity_id: self.new_entity_ids.first().copied().unwrap_or_default(),
            transform_reason: self.transform_reason.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, _state: &mut PluginHostState) {
        if let Event::EntityTransformEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityTransformEvent from WASM")
    }
}

impl ToFromWasmEvent for CreatureSpawnEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        Event::CreatureSpawnEvent(CreatureSpawnEventData {
            entity_id: self.entity_id,
            entity_type: self.entity_type.clone(),
            position: to_wasm_position(self.position),
            target_world,
            spawn_reason: self.spawn_reason.clone(),
            player,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::CreatureSpawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::CreatureSpawnEvent(data) => Self {
                entity_id: data.entity_id,
                entity_type: data.entity_type,
                position: from_wasm_position(data.position),
                world: consume_world(state, &data.target_world),
                spawn_reason: data.spawn_reason,
                player: data.player.map(|player| consume_player(state, &player)),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EnderDragonChangePhaseEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EnderDragonChangePhaseEvent(EnderDragonChangePhaseEventData {
            entity_id: self.entity_id,
            current_phase: self.current_phase.clone(),
            new_phase: self.new_phase.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EnderDragonChangePhaseEvent(data) = event {
            self.cancelled = data.cancelled;
            self.new_phase = data.new_phase;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EnderDragonChangePhaseEvent(data) => Self {
                entity_id: data.entity_id,
                current_phase: data.current_phase,
                new_phase: data.new_phase,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityBreakDoorEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityBreakDoorEvent(EntityBreakDoorEventData {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityBreakDoorEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityBreakDoorEvent(data) => Self {
                entity_id: data.entity_id,
                block_pos: from_wasm_block_position(data.block_pos),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityChangeBlockEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityChangeBlockEvent(EntityChangeBlockEventData {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            new_block: self.new_block.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityChangeBlockEvent(data) = event {
            self.cancelled = data.cancelled;
            self.new_block = data.new_block;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityChangeBlockEvent(_) => {
                panic!("Cannot construct EntityChangeBlockEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityDamageByBlockEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityDamageByBlockEvent(EntityDamageByBlockEventData {
            entity_id: self.entity_id,
            damager_pos: self.damager_pos.map(to_wasm_block_position),
            damage: self.damage,
            cause: self.cause.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityDamageByBlockEvent(data) = event {
            self.cancelled = data.cancelled;
            self.damage = data.damage;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDamageByBlockEvent(data) => Self {
                entity_id: data.entity_id,
                damager_pos: data.damager_pos.map(from_wasm_block_position),
                damage: data.damage,
                cause: data.cause,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityDamageByEntityEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityDamageByEntityEvent(EntityDamageByEntityEventData {
            entity_id: self.entity_id,
            damager_id: self.damager_id,
            damage: self.damage,
            cause: self.cause.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityDamageByEntityEvent(data) = event {
            self.cancelled = data.cancelled;
            self.damage = data.damage;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDamageByEntityEvent(data) => Self {
                entity_id: data.entity_id,
                damager_id: data.damager_id,
                damage: data.damage,
                cause: data.cause,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityDropItemEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityDropItemEvent(EntityDropItemEventData {
            entity_id: self.entity_id,
            item_name: self.item_name.clone(),
            count: self.count,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityDropItemEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityDropItemEvent(data) => Self {
                entity_id: data.entity_id,
                item_name: data.item_name,
                count: data.count,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityEnterBlockEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityEnterBlockEvent(EntityEnterBlockEventData {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityEnterBlockEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityEnterBlockEvent(data) => Self {
                entity_id: data.entity_id,
                block_pos: from_wasm_block_position(data.block_pos),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityExhaustionEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityExhaustionEvent(EntityExhaustionEventData {
            entity_id: self.entity_id,
            exhaustion: self.exhaustion,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityExhaustionEvent(data) = event {
            self.exhaustion = data.exhaustion;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityExhaustionEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityInteractEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityInteractEvent(EntityInteractEventData {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityInteractEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityInteractEvent(data) => Self {
                entity_id: data.entity_id,
                block_pos: from_wasm_block_position(data.block_pos),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityKnockbackEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityKnockbackEvent(EntityKnockbackEventData {
            entity_id: self.entity_id,
            hit_by_id: self.hit_by_id,
            knockback: to_wasm_position(self.knockback),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityKnockbackEvent(data) = event {
            self.knockback = from_wasm_position(data.knockback);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityKnockbackEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPlaceEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityPlaceEvent(EntityPlaceEventData {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            block_name: String::new(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityPlaceEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPlaceEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPoseChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityPoseChangeEvent(EntityPoseChangeEventData {
            entity_id: self.entity_id,
            pose: self.pose.to_string(),
            cancelled: false,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPoseChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityPotionEffectEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        let effect = self.new_effect.as_ref().or(self.old_effect.as_ref());
        Event::EntityPotionEffectEvent(EntityPotionEffectEventData {
            entity_id: self.entity_id,
            effect_name: effect.map_or_else(String::new, |effect| {
                effect.effect_type.translation_key.to_string()
            }),
            duration: effect.map_or(0, |effect| effect.duration),
            amplifier: effect.map_or(0, |effect| effect.amplifier),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityPotionEffectEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPotionEffectEvent from WASM")
    }
}

impl ToFromWasmEvent for EntitySpellCastEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntitySpellCastEvent(EntitySpellCastEventData {
            entity_id: self.entity_id,
            spell: self.spell.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntitySpellCastEvent(data) = event {
            self.cancelled = data.cancelled;
            self.spell = data.spell;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntitySpellCastEvent(data) => Self {
                entity_id: data.entity_id,
                spell: data.spell,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityTargetLivingEntityEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityTargetLivingEntityEvent(EntityTargetLivingEntityEventData {
            entity_id: self.entity_id,
            target_id: self.target_id,
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityTargetLivingEntityEvent(data) = event {
            self.cancelled = data.cancelled;
            self.target_id = data.target_id;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityTargetLivingEntityEvent(data) => Self {
                entity_id: data.entity_id,
                target_id: data.target_id,
                reason: data.reason,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityToggleSwimEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityToggleSwimEvent(EntityToggleSwimEventData {
            entity_id: self.entity_id,
            is_swimming: self.is_swimming,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityToggleSwimEvent(data) = event {
            self.cancelled = data.cancelled;
            self.is_swimming = data.is_swimming;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityToggleSwimEvent(data) => Self {
                entity_id: data.entity_id,
                is_swimming: data.is_swimming,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ExplosionPrimeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ExplosionPrimeEvent(ExplosionPrimeEventData {
            entity_id: self.entity_id,
            radius: self.radius,
            fire: self.fire,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ExplosionPrimeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.radius = data.radius;
            self.fire = data.fire;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ExplosionPrimeEvent(data) => Self {
                entity_id: data.entity_id,
                radius: data.radius,
                fire: data.fire,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for FireworkExplodeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::FireworkExplodeEvent(FireworkExplodeEventData {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::FireworkExplodeEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::FireworkExplodeEvent(data) => Self {
                entity_id: data.entity_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for FoodLevelChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::FoodLevelChangeEvent(FoodLevelChangeEventData {
            entity_id: self.entity_id,
            food_level: self.food_level,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::FoodLevelChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.food_level = data.food_level;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::FoodLevelChangeEvent(data) => Self {
                entity_id: data.entity_id,
                food_level: data.food_level,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ItemDespawnEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ItemDespawnEvent(ItemDespawnEventData {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ItemDespawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ItemDespawnEvent(data) => Self {
                entity_id: data.entity_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ItemMergeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ItemMergeEvent(ItemMergeEventData {
            entity_id: self.entity_id,
            target_id: self.target_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ItemMergeEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ItemMergeEvent(data) => Self {
                entity_id: data.entity_id,
                target_id: data.target_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ItemSpawnEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ItemSpawnEvent(ItemSpawnEventData {
            entity_id: self.entity_id,
            position: to_wasm_position(self.position),
            item_name: self.item_name.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ItemSpawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ItemSpawnEvent(data) => Self {
                entity_id: data.entity_id,
                position: from_wasm_position(data.position),
                item_name: data.item_name,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PiglinBarterEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let input_item = state
            .add(Arc::new(Mutex::new(self.input_item.clone())))
            .expect("failed to add item stack resource");
        let outcome = self
            .outcome
            .iter()
            .map(|i| {
                state
                    .add(Arc::new(Mutex::new(i.clone())))
                    .expect("failed to add item stack resource")
            })
            .collect();
        Event::PiglinBarterEvent(PiglinBarterEventData {
            entity_id: self.entity_id,
            input_item,
            outcome,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PiglinBarterEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PiglinBarterEvent from WASM")
    }
}

impl ToFromWasmEvent for ProjectileHitEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ProjectileHitEvent(ProjectileHitEventData {
            entity_id: self.entity_id,
            hit_position: to_wasm_position(self.hit_position),
            hit_entity_id: self.hit_entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ProjectileHitEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ProjectileHitEvent(data) => Self {
                entity_id: data.entity_id,
                hit_position: from_wasm_position(data.hit_position),
                hit_entity_id: data.hit_entity_id,
                hit_block: None,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ProjectileLaunchEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ProjectileLaunchEvent(ProjectileLaunchEventData {
            entity_id: self.entity_id,
            shooter_id: self.shooter_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ProjectileLaunchEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ProjectileLaunchEvent(data) => Self {
                entity_id: data.entity_id,
                shooter_id: data.shooter_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for SheepDyeWoolEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::SheepDyeWoolEvent(SheepDyeWoolEventData {
            entity_id: self.entity_id,
            dye_color: self.dye_color,
            player_id: self.player_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::SheepDyeWoolEvent(data) = event {
            self.cancelled = data.cancelled;
            self.dye_color = data.dye_color;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::SheepDyeWoolEvent(data) => Self {
                entity_id: data.entity_id,
                dye_color: data.dye_color,
                player_id: data.player_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for SheepRegrowWoolEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::SheepRegrowWoolEvent(SheepRegrowWoolEventData {
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::SheepRegrowWoolEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::SheepRegrowWoolEvent(data) => Self {
                entity_id: data.entity_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for SlimeSplitEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::SlimeSplitEvent(SlimeSplitEventData {
            entity_id: self.entity_id,
            count: self.count,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::SlimeSplitEvent(data) = event {
            self.cancelled = data.cancelled;
            self.count = data.count;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::SlimeSplitEvent(data) => Self {
                entity_id: data.entity_id,
                count: data.count,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for StriderTemperatureChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::StriderTemperatureChangeEvent(StriderTemperatureChangeEventData {
            entity_id: self.entity_id,
            is_shivering: self.is_shivering,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::StriderTemperatureChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.is_shivering = data.is_shivering;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::StriderTemperatureChangeEvent(data) => Self {
                entity_id: data.entity_id,
                is_shivering: data.is_shivering,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for VillagerAcquireTradeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::VillagerAcquireTradeEvent(VillagerAcquireTradeEventData {
            entity_id: self.entity_id,
            recipe_index: self.recipe_index,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::VillagerAcquireTradeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.recipe_index = data.recipe_index;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            // v0.1 cannot describe the recipe: a plugin-made event has an empty one.
            Event::VillagerAcquireTradeEvent(data) => Self {
                entity_id: data.entity_id,
                recipe_index: data.recipe_index,
                recipe: pumpkin_core::plugin::api::events::entity::MerchantRecipe::empty(),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for VillagerCareerChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::VillagerCareerChangeEvent(VillagerCareerChangeEventData {
            entity_id: self.entity_id,
            profession: self.profession.clone(),
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::VillagerCareerChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.profession = data.profession;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::VillagerCareerChangeEvent(data) => Self {
                entity_id: data.entity_id,
                profession: data.profession,
                reason: data.reason,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for VillagerReplenishTradeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::VillagerReplenishTradeEvent(VillagerReplenishTradeEventData {
            entity_id: self.entity_id,
            restock_quantity: self.restock_quantity,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::VillagerReplenishTradeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.restock_quantity = data.restock_quantity;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            // v0.1 cannot describe the recipe: a plugin-made event has an empty one.
            Event::VillagerReplenishTradeEvent(data) => Self {
                entity_id: data.entity_id,
                restock_quantity: data.restock_quantity,
                recipe: pumpkin_core::plugin::api::events::entity::MerchantRecipe::empty(),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for WardenAngerChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::WardenAngerChangeEvent(WardenAngerChangeEventData {
            entity_id: self.entity_id,
            target_id: self.target_id,
            old_anger: self.old_anger,
            new_anger: self.new_anger,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::WardenAngerChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.new_anger = data.new_anger;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::WardenAngerChangeEvent(data) => Self {
                entity_id: data.entity_id,
                target_id: data.target_id,
                old_anger: data.old_anger,
                new_anger: data.new_anger,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for AreaEffectCloudApplyEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::AreaEffectCloudApplyEvent(AreaEffectCloudApplyEventData {
            entity_id: self.entity_id,
            affected_entities: self.affected_entities.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::AreaEffectCloudApplyEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::AreaEffectCloudApplyEvent(data) => Self {
                entity_id: data.entity_id,
                affected_entities: data.affected_entities,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ArrowBodyCountChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ArrowBodyCountChangeEvent(ArrowBodyCountChangeEventData {
            entity_id: self.entity_id,
            old_amount: self.old_amount,
            new_amount: self.new_amount,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ArrowBodyCountChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.new_amount = data.new_amount;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::ArrowBodyCountChangeEvent(data) => Self {
                entity_id: data.entity_id,
                old_amount: data.old_amount,
                new_amount: data.new_amount,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for BatToggleSleepEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::BatToggleSleepEvent(BatToggleSleepEventData {
            entity_id: self.entity_id,
            is_awake: self.is_awake,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::BatToggleSleepEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::BatToggleSleepEvent(data) => Self {
                entity_id: data.entity_id,
                is_awake: data.is_awake,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for CreeperPowerEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::CreeperPowerEvent(CreeperPowerEventData {
            entity_id: self.entity_id,
            lightning_id: self.lightning_id,
            cause: self.cause.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::CreeperPowerEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct CreeperPowerEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityCombustByBlockEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityCombustByBlockEvent(EntityCombustByBlockEventData {
            entity_id: self.entity_id,
            combuster: to_wasm_block_position(self.combuster),
            duration: self.duration,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityCombustByBlockEvent(data) = event {
            self.cancelled = data.cancelled;
            self.duration = data.duration;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityCombustByBlockEvent(data) => Self {
                entity_id: data.entity_id,
                combuster: from_wasm_block_position(data.combuster),
                duration: data.duration,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityCombustByEntityEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityCombustByEntityEvent(EntityCombustByEntityEventData {
            entity_id: self.entity_id,
            combuster_id: self.combuster_id,
            duration: self.duration,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityCombustByEntityEvent(data) = event {
            self.cancelled = data.cancelled;
            self.duration = data.duration;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityCombustByEntityEvent(data) => Self {
                entity_id: data.entity_id,
                combuster_id: data.combuster_id,
                duration: data.duration,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityKnockbackByEntityEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityKnockbackByEntityEvent(EntityKnockbackByEntityEventData {
            entity_id: self.entity_id,
            hit_by_id: self.hit_by_id,
            force: self.force,
            x: self.x,
            z: self.z,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityKnockbackByEntityEvent(data) = event {
            self.cancelled = data.cancelled;
            self.force = data.force;
            self.x = data.x;
            self.z = data.z;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityKnockbackByEntityEvent(data) => Self {
                entity_id: data.entity_id,
                hit_by_id: data.hit_by_id,
                force: data.force,
                x: data.x,
                // v0.1 has no vertical part
                y: 0.0,
                z: data.z,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityPortalEnterEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityPortalEnterEvent(EntityPortalEnterEventData {
            entity_id: self.entity_id,
            location: to_wasm_block_position(self.location),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityPortalEnterEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPortalEnterEvent from WASM")
    }
}

/// v0.1 only has the blocks of both places: plugins see them and can cancel, the exact
/// destination and the velocities are v0.2 only.
impl ToFromWasmEvent for EntityPortalExitEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityPortalExitEvent(EntityPortalExitEventData {
            entity_id: self.entity_id,
            from_pos: to_wasm_block_position(pumpkin_util::math::position::BlockPos::floored_v(
                self.from_position,
            )),
            to_pos: Some(to_wasm_block_position(
                pumpkin_util::math::position::BlockPos::floored_v(self.to_position),
            )),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityPortalExitEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityPortalExitEvent from WASM")
    }
}

impl ToFromWasmEvent for EntityRemoveEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityRemoveEvent(EntityRemoveEventData {
            entity_id: self.entity_id,
            cause: self.cause.clone(),
            cancelled: self.cancelled,
        })
    }

    /// Paper's event is not cancellable and its cause is final.
    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityRemoveEvent(data) => Self {
                entity_id: data.entity_id,
                cause: data.cause,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityTargetBlockEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityTargetBlockEvent(EntityTargetBlockEventData {
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityTargetBlockEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::EntityTargetBlockEvent(data) => Self {
                entity_id: data.entity_id,
                block_pos: from_wasm_block_position(data.block_pos),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for EntityUnleashEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntityUnleashEvent(EntityUnleashEventData {
            entity_id: self.entity_id,
            reason: self.reason.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EntityUnleashEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityUnleashEvent from WASM")
    }
}

impl ToFromWasmEvent for ExpBottleEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ExpBottleEvent(ExpBottleEventData {
            entity_id: self.entity_id,
            experience: self.experience,
            location: to_wasm_block_position(
                self.block_pos
                    .unwrap_or(pumpkin_util::math::position::BlockPos::ZERO),
            ),
            show_effect: self.show_effect,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ExpBottleEvent(data) = event {
            self.experience = data.experience;
            self.show_effect = data.show_effect;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct ExpBottleEvent from WASM")
    }
}

impl ToFromWasmEvent for HorseJumpEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::HorseJumpEvent(HorseJumpEventData {
            entity_id: self.entity_id,
            power: self.power,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::HorseJumpEvent(data) = event {
            self.cancelled = data.cancelled;
            self.power = data.power;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::HorseJumpEvent(data) => Self {
                entity_id: data.entity_id,
                power: data.power,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for LingeringPotionSplashEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::LingeringPotionSplashEvent(LingeringPotionSplashEventData {
            entity_id: self.entity_id,
            location: to_wasm_block_position(self.location),
            potion_item: self.potion_item.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::LingeringPotionSplashEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::LingeringPotionSplashEvent(data) => Self {
                entity_id: data.entity_id,
                location: from_wasm_block_position(data.location),
                potion_item: data.potion_item,
                cloud_id: 0,
                hit_entity_id: None,
                hit_block: None,
                allow_empty_cloud: false,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PigZapEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::PigZapEvent(PigZapEventData {
            entity_id: self.entity_id,
            lightning_id: self.lightning_id,
            pig_zombie_id: self.pig_zombie_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PigZapEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PigZapEvent(data) => Self {
                entity_id: data.entity_id,
                lightning_id: data.lightning_id,
                pig_zombie_id: data.pig_zombie_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PigZombieAngerEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::PigZombieAngerEvent(PigZombieAngerEventData {
            entity_id: self.entity_id,
            target_id: self.target_id,
            new_anger: self.new_anger,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PigZombieAngerEvent(data) = event {
            self.cancelled = data.cancelled;
            self.new_anger = data.new_anger;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PigZombieAngerEvent(data) => Self {
                entity_id: data.entity_id,
                target_id: data.target_id,
                new_anger: data.new_anger,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PotionSplashEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::PotionSplashEvent(PotionSplashEventData {
            entity_id: self.entity_id,
            location: to_wasm_block_position(self.location),
            potion_item: self.potion_item.clone(),
            affected_entities: self
                .affected_entities
                .iter()
                .map(|(entity_id, _)| *entity_id)
                .collect(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PotionSplashEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PotionSplashEvent(data) => Self {
                entity_id: data.entity_id,
                location: from_wasm_block_position(data.location),
                potion_item: data.potion_item,
                affected_entities: data
                    .affected_entities
                    .into_iter()
                    .map(|entity_id| (entity_id, 1.0))
                    .collect(),
                hit_entity_id: None,
                hit_block: None,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for SpawnerSpawnEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::SpawnerSpawnEvent(SpawnerSpawnEventData {
            entity_id: self.entity_id,
            spawner_pos: to_wasm_block_position(self.spawner_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::SpawnerSpawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::SpawnerSpawnEvent(data) => Self {
                entity_id: data.entity_id,
                spawner_pos: from_wasm_block_position(data.spawner_pos),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for TrialSpawnerSpawnEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::TrialSpawnerSpawnEvent(TrialSpawnerSpawnEventData {
            entity_id: self.entity_id,
            spawner_pos: to_wasm_block_position(self.spawner_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::TrialSpawnerSpawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::TrialSpawnerSpawnEvent(data) => Self {
                entity_id: data.entity_id,
                spawner_pos: from_wasm_block_position(data.spawner_pos),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for VillagerReputationChangeEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::VillagerReputationChangeEvent(VillagerReputationChangeEventData {
            entity_id: self.entity_id,
            target_id: self.target_id,
            reputation_change: self.reputation_change,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::VillagerReputationChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.reputation_change = data.reputation_change;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::VillagerReputationChangeEvent(data) => Self {
                entity_id: data.entity_id,
                target_id: data.target_id,
                reputation_change: data.reputation_change,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}
