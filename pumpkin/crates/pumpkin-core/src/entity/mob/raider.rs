use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::Sound;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;

use crate::entity::ai::behavior::fleeing::Flee;
use crate::entity::ai::goal::revenge::RevengeGoal;
use crate::entity::ai::goal::{Controls, Goal};
use crate::entity::ai::pathfinder::NavigatorGoal;
use crate::entity::ai::target_match::TargetMatch;
use crate::entity::mob::Mob;
use crate::entity::mob::patrol::{PatrolData, PatrollingMonster};
use crate::entity::{Entity, EntityBase};

#[must_use]
pub fn is_raider(entity_type: &'static EntityType) -> bool {
    entity_type.has_tag(&tag::EntityType::MINECRAFT_RAIDERS)
}

/// The part of vanilla `AbstractIllager.considersEntityAsAlly` for illagers without a team.
pub fn are_illager_friends(entity: &Entity, other: &dyn EntityBase) -> bool {
    entity
        .entity_type
        .has_tag(&tag::EntityType::MINECRAFT_ILLAGER)
        && other
            .get_entity()
            .entity_type
            .has_tag(&tag::EntityType::MINECRAFT_ILLAGER_FRIENDS)
        && entity.get_team_name().is_none()
        && other.get_team_name().is_none()
}

/// Vanilla `HurtByTargetGoal(this, Raider.class).setAlertOthers()`.
#[must_use]
pub fn revenge_goal() -> Box<RevengeGoal> {
    Box::new(RevengeGoal::new(true).ignoring(is_raider).alerting_others())
}

/// Illagers keep 8 blocks from a creaking.
#[must_use]
pub const fn flee_creaking(priority: u8, walk_speed: f64, sprint_speed: f64) -> Flee {
    Flee::new(
        priority,
        TargetMatch::Type(&EntityType::CREAKING),
        8.0,
        walk_speed,
        sprint_speed,
    )
}

#[must_use]
pub fn create_ominous_banner() -> ItemStack {
    use pumpkin_data::data_component::DataComponent;
    use pumpkin_data::data_component_impl::{CustomNameImpl, DataComponentImpl};
    let mut stack = ItemStack::new(1, &Item::WHITE_BANNER);
    stack.patch.push((
        DataComponent::CustomName,
        Some(
            CustomNameImpl {
                name: TextComponent::translate("block.minecraft.ominous_banner", []),
            }
            .to_dyn(),
        ),
    ));
    stack
}

/// Vanilla `ItemStack.matches(stack, Raid.getOminousBannerInstance(..))`: the same item, count
/// and components as the raid banner.
#[must_use]
pub fn is_ominous_banner(stack: &ItemStack) -> bool {
    stack.item.id == Item::WHITE_BANNER.id && stack.are_equal(&create_ominous_banner())
}

pub struct RaiderData {
    pub patrol_data: PatrolData,
    pub wave: AtomicI32,
    pub can_join_raid: AtomicBool,
    pub ticks_outside_raid: AtomicI32,
    pub is_celebrating: AtomicBool,
    pub raid_id: AtomicCell<Option<i32>>,
}

impl Default for RaiderData {
    fn default() -> Self {
        Self {
            patrol_data: PatrolData::default(),
            wave: AtomicI32::new(0),
            can_join_raid: AtomicBool::new(false),
            ticks_outside_raid: AtomicI32::new(0),
            is_celebrating: AtomicBool::new(false),
            raid_id: AtomicCell::new(None),
        }
    }
}

pub trait Raider: PatrollingMonster {
    fn get_raider_data(&self) -> &RaiderData;

    fn can_join_raid(&self) -> bool {
        self.get_raider_data().can_join_raid.load(Ordering::Relaxed)
    }

    fn set_can_join_raid(&self, can_join: bool) {
        self.get_raider_data()
            .can_join_raid
            .store(can_join, Ordering::Relaxed);
    }

    fn get_wave(&self) -> i32 {
        self.get_raider_data().wave.load(Ordering::Relaxed)
    }

    fn set_wave(&self, wave: i32) {
        self.get_raider_data().wave.store(wave, Ordering::Relaxed);
    }

    fn is_celebrating(&self) -> bool {
        self.get_raider_data()
            .is_celebrating
            .load(Ordering::Relaxed)
    }

    fn set_celebrating(&self, celebrating: bool) {
        self.get_raider_data()
            .is_celebrating
            .store(celebrating, Ordering::Relaxed);
        let entity = &self.get_mob_entity().living_entity.entity;
        entity.set_synced_data(tracked_data::pillager::IS_CELEBRATING, celebrating);
    }

    fn has_active_raid(&self) -> bool {
        self.get_raider_data().raid_id.load().is_some()
    }

    fn is_captain(&self) -> bool {
        self.is_patrol_leader()
    }

    fn get_celebrate_sound(&self) -> Sound;

    fn apply_raid_buffs(&self, _wave: i32, _is_captain: bool) {}

    fn write_raider_nbt(&self, nbt: &mut NbtCompound) {
        self.write_patrol_nbt(nbt);
        let data = self.get_raider_data();
        nbt.put_int("Wave", data.wave.load(Ordering::Relaxed));
        nbt.put_bool("CanJoinRaid", data.can_join_raid.load(Ordering::Relaxed));
        if let Some(raid_id) = data.raid_id.load() {
            nbt.put_int("RaidId", raid_id);
        }
    }

    fn read_raider_nbt(&self, nbt: &NbtCompound) {
        self.read_patrol_nbt(nbt);
        let data = self.get_raider_data();
        if let Some(wave) = nbt.get_int("Wave") {
            data.wave.store(wave, Ordering::Relaxed);
        }
        if let Some(can_join) = nbt.get_bool("CanJoinRaid") {
            data.can_join_raid.store(can_join, Ordering::Relaxed);
        }
        if let Some(raid_id) = nbt.get_int("RaidId") {
            data.raid_id.store(Some(raid_id));
        }
    }
}

/// Goal for raiders holding ground during patrols when spotting distant targets, alerting nearby raiders.
pub struct HoldGroundAttackGoal {
    hostile_radius_sqr: f64,
}

impl HoldGroundAttackGoal {
    #[must_use]
    pub fn new(hostile_radius: f32) -> Self {
        Self {
            hostile_radius_sqr: f64::from(hostile_radius * hostile_radius),
        }
    }
}

impl Goal for HoldGroundAttackGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        if raider.has_active_raid() || !raider.is_patrolling() {
            return false;
        }
        let target = mob.get_mob_entity().get_target().clone();
        target.is_some()
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        let target = mob.get_mob_entity().get_target().clone();
        target.is_some()
    }

    fn start(&mut self, mob: &dyn Mob) {
        mob.get_mob_entity().steered().navigator().stop();

        let target = mob.get_mob_entity().get_target().clone();
        if let Some(target) = target {
            let entity = mob.get_entity();
            let world = entity.world.load();
            let bb = entity.bounding_box.load().expand(8.0, 8.0, 8.0);
            let nearby = world.get_entities_at_box(&bb);

            for cand in nearby {
                if cand.get_entity().entity_id != entity.entity_id
                    && let Some(cand_mob) = cand.get_mob()
                    && cand_mob.as_raider().is_some()
                {
                    cand_mob.get_mob_entity().set_target(Some(target.clone()));
                }
            }
        }
    }

    fn controls(&self) -> Controls {
        Controls::MOVE | Controls::LOOK
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let target = mob.get_mob_entity().get_target().clone();
        if let Some(target) = target {
            let mob_pos = mob.get_entity().pos.load();
            let target_pos = target.get_entity().pos.load();
            let dist_sq = mob_pos.squared_distance_to_vec(&target_pos);

            if dist_sq > self.hostile_radius_sqr {
                mob.get_mob_entity()
                    .look_control
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .look_at_entity_with_range(&target, 30.0, 30.0);
            }
        }
    }
}

/// Vanilla `Raider.ObtainRaidLeaderBannerGoal`: a raider of a raid wave without a living leader
/// walks to a dropped ominous banner it can reach and becomes the wave's leader.
#[derive(Default)]
pub struct ObtainRaidLeaderBannerGoal {
    /// Banner item ids and the game time until which they count as unreachable.
    unreachable_banner_cache: std::collections::HashMap<i32, i64>,
    /// Vanilla `pathToBanner`: the path handed to the navigation. Its progress is read from the
    /// navigation while that still follows this same path; a path the navigation dropped or
    /// replaced keeps its last progress (the Java object is no longer advanced).
    path_to_banner: Option<crate::entity::ai::pathfinder::path::Path>,
    pursued_banner: Option<std::sync::Weak<dyn EntityBase>>,
}

impl ObtainRaidLeaderBannerGoal {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Vanilla `cannotPickUpBanner`.
    fn cannot_pick_up_banner(mob: &dyn Mob, raider: &dyn Raider) -> bool {
        let Some(raid_id) = raider.get_raider_data().raid_id.load() else {
            return true;
        };
        let world = mob.get_entity().world.load();
        let leader = {
            let raids = world.raids.lock_ignore_poison();
            // `!hasActiveRaid()`, then `getCurrentRaid().isOver()`.
            let Some(raid) = raids.get(raid_id).filter(|raid| raid.is_active()) else {
                return true;
            };
            if raid.is_over() {
                return true;
            }
            raid.group_to_leader_map.get(&raider.get_wave()).copied()
        };
        if !raider.can_be_leader() {
            return true;
        }
        let head = mob
            .get_mob_entity()
            .living_entity
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&EquipmentSlot::HEAD);
        if is_ominous_banner(&head) {
            return true;
        }
        // A leader that left the world is removed, so not alive (`Entity.isAlive`).
        leader
            .and_then(|uuid| world.get_entity_by_uuid(uuid))
            .is_some_and(|leader| leader.get_entity().is_alive())
    }

    /// Vanilla `Raider.ALLOWED_ITEMS`: an ominous banner that can be picked up.
    fn is_allowed_banner(candidate: &dyn EntityBase) -> bool {
        candidate.get_item_entity().is_some_and(|item| {
            item.get_pickup_delay() == 0
                && item.get_entity().is_alive()
                && is_ominous_banner(
                    &item
                        .get_item_stack()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                )
        })
    }

    /// Vanilla `pathToBanner.isDone()` (see [`Self::path_to_banner`]).
    fn path_to_banner_done(&mut self, mob: &dyn Mob) -> bool {
        let Some(path) = self.path_to_banner.as_mut() else {
            return true;
        };
        let steered = mob.get_mob_entity().steered();
        let navigator = steered.navigator();
        if let Some(followed) = navigator.get_path()
            && followed.is_same_object(path)
        {
            *path = followed.clone();
        }
        path.is_done()
    }
}

impl Goal for ObtainRaidLeaderBannerGoal {
    fn rebase_stamps(&mut self, delta: i64) {
        for until in self.unreachable_banner_cache.values_mut() {
            crate::server::regions::clock::shift_stamp(until, delta);
        }
    }

    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        if Self::cannot_pick_up_banner(mob, raider) {
            return false;
        }
        let living = &mob.get_mob_entity().living_entity;
        let entity = &living.entity;
        let world = entity.world.load();
        let follow_range = living.get_attribute_value(&Attributes::FOLLOW_RANGE);
        let area = entity
            .bounding_box
            .load()
            .expand(follow_range, 8.0, follow_range);
        let game_time = world.get_world_age();
        let mut temp_cache = std::collections::HashMap::new();
        // `getEntitiesOfClass(ItemEntity.class, box, ALLOWED_ITEMS)` in section order: the first
        // reachable banner is pursued.
        for banner in world.get_entities_of_type_at_box(&area, |kind| kind == &EntityType::ITEM) {
            if !Self::is_allowed_banner(banner.as_ref()) {
                continue;
            }
            let id = banner.get_entity().entity_id;
            let unreachable_until = self
                .unreachable_banner_cache
                .get(&id)
                .copied()
                .unwrap_or(i64::MIN);
            if game_time < unreachable_until {
                temp_cache.insert(id, unreachable_until);
                continue;
            }
            let steered = mob.get_mob_entity().steered();
            let path = steered.navigator().create_path(
                &steered.mob_entity().living_entity,
                banner.get_entity().pos.load(),
                1,
            );
            if let Some(path) = path
                && path.can_reach()
            {
                self.path_to_banner = Some(path);
                self.pursued_banner = Some(std::sync::Arc::downgrade(&banner));
                return true;
            }
            temp_cache.insert(id, game_time + 600);
        }
        self.unreachable_banner_cache = temp_cache;
        false
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        // `pursuedBannerItemEntity == null || pathToBanner == null`, `isRemoved()`, then
        // `pathToBanner.isDone()`.
        let banner_there = self
            .pursued_banner
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|banner| !banner.get_entity().is_removed());
        banner_there && !self.path_to_banner_done(mob) && !Self::cannot_pick_up_banner(mob, raider)
    }

    fn start(&mut self, mob: &dyn Mob) {
        let steered = mob.get_mob_entity().steered();
        steered.navigator().move_to_path(
            self.path_to_banner.clone(),
            1.15,
            &steered.mob_entity().living_entity,
        );
    }

    fn stop(&mut self, _mob: &dyn Mob) {
        self.path_to_banner = None;
        self.pursued_banner = None;
    }

    fn controls(&self) -> Controls {
        Controls::MOVE
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(raider) = mob.as_raider() else {
            return;
        };
        let Some(banner) = self
            .pursued_banner
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        else {
            return;
        };
        // `closerThan(mob, 1.414)`.
        if banner
            .get_entity()
            .pos
            .load()
            .squared_distance_to_vec(&mob.get_entity().pos.load())
            >= 1.414 * 1.414
        {
            return;
        }
        if let Some(item) = banner.get_item_entity() {
            raider_pick_up_item(mob, raider, item);
        }
    }
}

/// Vanilla `Raider.pickUpItem`.
///
/// An ominous banner (the exact stack) picked up by a raider of an active raid whose wave has no
/// leader yet makes it the leader, worn on its head; anything else is the mob's ordinary pickup
/// (`Mob.pickUpItem`).
pub fn raider_pick_up_item(
    mob: &dyn Mob,
    raider: &dyn Raider,
    item: &crate::entity::item::ItemEntity,
) {
    let stack = item
        .get_item_stack()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let entity = mob.get_entity();
    let world = entity.world.load();
    let wave = raider.get_wave();
    // `hasActiveRaid() && getLeader(wave) == null && matches(banner)`. The wave's leader is taken
    // under the same lock as the check, so two raiders ticking in parallel cannot both take it.
    let leads = !item.get_entity().is_removed()
        && is_ominous_banner(&stack)
        && raider
            .get_raider_data()
            .raid_id
            .load()
            .is_some_and(|raid_id| {
                let mut raids = world.raids.lock_ignore_poison();
                raids
                    .raid_map
                    .get_mut(&raid_id)
                    .filter(|raid| {
                        raid.is_active() && !raid.group_to_leader_map.contains_key(&wave)
                    })
                    .map(|raid| raid.group_to_leader_map.insert(wave, entity.entity_uuid))
                    .is_some()
            });
    if !leads {
        crate::entity::mob::equipment::pick_up_item_as_equipment(mob, item);
        return;
    }
    let mob_entity = mob.get_mob_entity();
    let living = &mob_entity.living_entity;
    let current = living
        .entity_equipment
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&EquipmentSlot::HEAD);
    if !current.is_empty()
        && (rand::random::<f32>() - 0.1).max(0.0) < mob_entity.drop_chance(&EquipmentSlot::HEAD)
    {
        entity.spawn_at_location(current);
    }
    living.on_item_pickup(item, &stack);
    let count = u32::from(stack.item_count);
    mob_entity.set_item_slot(&EquipmentSlot::HEAD, stack);
    // `take(entity, count)`, then `entity.discard()` (Paper: the PICKUP cause).
    living.send_pickup_animation(item.get_entity(), count);
    item.get_entity()
        .remove_with_cause(crate::entity::EntityRemoveCause::Pickup);
    raider.set_patrol_leader(true);
}

/// Goal for raiders celebrating victory.
pub struct RaiderCelebrationGoal;

impl Goal for RaiderCelebrationGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        let target = mob.get_mob_entity().get_target().clone();
        target.is_none() && raider.is_celebrating()
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        let target = mob.get_mob_entity().get_target().clone();
        target.is_none() && raider.is_celebrating()
    }

    fn start(&mut self, mob: &dyn Mob) {
        if let Some(raider) = mob.as_raider() {
            raider.set_celebrating(true);
        }
    }

    fn stop(&mut self, mob: &dyn Mob) {
        if let Some(raider) = mob.as_raider() {
            raider.set_celebrating(false);
        }
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(raider) = mob.as_raider() else {
            return;
        };
        let entity = mob.get_entity();
        let pos = entity.pos.load();
        let world = entity.world.load();

        let r: f32 = rand::random();
        if r < 0.02 && !entity.silent.load(Ordering::Relaxed) {
            world.play_sound(
                raider.get_celebrate_sound(),
                pumpkin_data::sound::SoundCategory::Hostile,
                &pos,
            );
        }
    }
}

/// Goal for moving through village homes during active raids.
pub struct RaiderMoveThroughVillageGoal {
    speed_modifier: f64,
}

impl RaiderMoveThroughVillageGoal {
    #[must_use]
    pub const fn new(speed_modifier: f64) -> Self {
        Self { speed_modifier }
    }
}

impl Goal for RaiderMoveThroughVillageGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        if !raider.has_active_raid() {
            return false;
        }
        let target = mob.get_mob_entity().get_target().clone();
        target.is_none()
    }

    fn controls(&self) -> Controls {
        Controls::MOVE
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let entity = mob.get_entity();
        let pos = entity.pos.load();
        let steered = mob.get_mob_entity().steered();
        let mut nav = steered.navigator();

        if nav.is_idle() {
            let dx: f64 = (rand::random::<f64>() - 0.5) * 32.0;
            let dz: f64 = (rand::random::<f64>() - 0.5) * 32.0;
            let dest = Vector3::new(pos.x + dx, pos.y, pos.z + dz);
            nav.set_progress(NavigatorGoal {
                current_progress: pos,
                destination: dest,
                speed: self.speed_modifier,
            });
        }
    }
}

pub use crate::entity::ai::goal::pathfind_to_raid::PathfindToRaidGoal;
