use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::EntityType;
use pumpkin_data::environment_attribute::EnvironmentAttribute;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::Sound;
use pumpkin_util::difficulty::Difficulty;
use pumpkin_util::fastutil_hash::IntKeyOrder;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;

use crate::entity::EntityBase;
use crate::entity::mob::raider::create_ominous_banner;
use crate::entity::mob::spawn::{EntitySpawnReason, finalize_spawn};
use crate::entity::player::Player;
use crate::entity::r#type::from_type;
use crate::world::World;
use crate::world::bossbar::{Bossbar, BossbarColor, BossbarDivisions};
use pumpkin_inventory::packet_lock::PacketMutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaidStatus {
    Ongoing,
    Victory,
    Loss,
    Stopped,
}

impl RaidStatus {
    #[must_use]
    pub const fn get_serialized_name(self) -> &'static str {
        match self {
            Self::Ongoing => "ongoing",
            Self::Victory => "victory",
            Self::Loss => "loss",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaiderType {
    Vindicator,
    Evoker,
    Pillager,
    Witch,
    Ravager,
}

impl RaiderType {
    pub const VALUES: [Self; 5] = [
        Self::Vindicator,
        Self::Evoker,
        Self::Pillager,
        Self::Witch,
        Self::Ravager,
    ];

    #[must_use]
    pub const fn entity_type(self) -> &'static EntityType {
        match self {
            Self::Vindicator => &EntityType::VINDICATOR,
            Self::Evoker => &EntityType::EVOKER,
            Self::Pillager => &EntityType::PILLAGER,
            Self::Witch => &EntityType::WITCH,
            Self::Ravager => &EntityType::RAVAGER,
        }
    }

    #[must_use]
    pub const fn spawns_per_wave(self) -> &'static [i32; 8] {
        match self {
            Self::Vindicator => &[0, 0, 2, 0, 1, 4, 2, 5],
            Self::Evoker => &[0, 0, 0, 0, 0, 1, 1, 2],
            Self::Pillager => &[0, 4, 3, 3, 4, 4, 4, 2],
            Self::Witch => &[0, 0, 0, 0, 3, 0, 0, 1],
            Self::Ravager => &[0, 0, 0, 1, 0, 1, 0, 2],
        }
    }
}

pub struct Raid {
    pub id: i32,
    pub center: BlockPos,
    pub status: RaidStatus,
    pub active: bool,
    pub started: bool,
    pub ticks_active: u64,
    pub raid_omen_level: i32,
    pub groups_spawned: i32,
    pub num_groups: i32,
    pub raid_cooldown_ticks: i32,
    pub post_raid_ticks: i32,
    pub celebration_ticks: u32,
    pub total_health: f32,
    pub bossbar: Bossbar,
    pub group_to_leader_map: HashMap<i32, Uuid>,
    pub group_raider_map: HashMap<i32, HashSet<Uuid>>,
    pub heroes_of_the_village: HashSet<Uuid>,
    pub players_in_raid: HashSet<Uuid>,
    pub wave_spawn_pos: Option<BlockPos>,
    /// The last health seen of each raider in `group_raider_map`. Vanilla's raid holds the
    /// raider objects, so a raider that is not in the world (unloaded, just created) still
    /// counts with the health it had.
    pub raider_health: HashMap<Uuid, f32>,
}

impl Raid {
    pub const VALID_RAID_RADIUS: f64 = 96.0;
    pub const VALID_RAID_RADIUS_SQR: f64 = 9216.0;
    pub const RAID_REMOVAL_THRESHOLD_SQR: f64 = 12544.0;
    pub const MAX_RAID_OMEN_LEVEL: i32 = 5;

    #[must_use]
    pub fn new(id: i32, center: BlockPos, difficulty: Difficulty) -> Self {
        let mut bossbar = Bossbar::new(TextComponent::translate("event.minecraft.raid", []));
        bossbar.color = BossbarColor::Red;
        bossbar.division = BossbarDivisions::Notches10;
        bossbar.health = 0.0;

        let num_groups = Self::get_num_groups(difficulty);

        Self {
            id,
            center,
            status: RaidStatus::Ongoing,
            active: true,
            started: false,
            ticks_active: 0,
            raid_omen_level: 0,
            groups_spawned: 0,
            num_groups,
            raid_cooldown_ticks: 300,
            post_raid_ticks: 0,
            celebration_ticks: 0,
            total_health: 0.0,
            bossbar,
            group_to_leader_map: HashMap::new(),
            group_raider_map: HashMap::new(),
            heroes_of_the_village: HashSet::new(),
            players_in_raid: HashSet::new(),
            wave_spawn_pos: None,
            raider_health: HashMap::new(),
        }
    }

    #[must_use]
    pub const fn get_num_groups(difficulty: Difficulty) -> i32 {
        match difficulty {
            Difficulty::Peaceful => 0,
            Difficulty::Easy => 3,
            Difficulty::Normal => 5,
            Difficulty::Hard => 7,
        }
    }

    #[must_use]
    pub const fn is_over(&self) -> bool {
        self.is_victory() || self.is_loss()
    }

    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        matches!(self.status, RaidStatus::Stopped)
    }

    #[must_use]
    pub const fn is_victory(&self) -> bool {
        matches!(self.status, RaidStatus::Victory)
    }

    #[must_use]
    pub const fn is_loss(&self) -> bool {
        matches!(self.status, RaidStatus::Loss)
    }

    #[must_use]
    pub const fn is_started(&self) -> bool {
        self.started
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// What Bukkit's `CraftRaid` gives a plugin, as the raid is now.
    #[must_use]
    pub fn snapshot(&self, world: &World) -> crate::plugin::api::events::raid::RaidSnapshot {
        crate::plugin::api::events::raid::RaidSnapshot {
            id: self.id,
            center: self.center,
            started: self.started,
            active_ticks: self.ticks_active,
            raid_omen_level: self.raid_omen_level,
            status: self.status,
            groups_spawned: self.groups_spawned,
            num_groups: self.num_groups,
            living_health: self.get_health_of_living_raiders(world),
            heroes: self.heroes_of_the_village.iter().copied().collect(),
            raiders: self
                .group_raider_map
                .values()
                .flat_map(|raiders| raiders.iter().copied())
                .collect(),
        }
    }

    #[must_use]
    pub const fn get_groups_spawned(&self) -> i32 {
        self.groups_spawned
    }

    #[must_use]
    pub const fn get_raid_omen_level(&self) -> i32 {
        self.raid_omen_level
    }

    pub fn set_raid_omen_level(&mut self, level: i32) {
        self.raid_omen_level = level.clamp(0, Self::MAX_RAID_OMEN_LEVEL);
    }

    #[must_use]
    pub const fn has_more_waves(&self) -> bool {
        if self.has_bonus_wave() {
            !self.has_spawned_bonus_wave()
        } else {
            !self.is_final_wave()
        }
    }

    #[must_use]
    pub const fn is_final_wave(&self) -> bool {
        self.groups_spawned == self.num_groups
    }

    #[must_use]
    pub const fn has_bonus_wave(&self) -> bool {
        self.raid_omen_level > 1
    }

    #[must_use]
    pub const fn has_spawned_bonus_wave(&self) -> bool {
        self.groups_spawned > self.num_groups
    }

    #[must_use]
    pub fn should_spawn_bonus_group(&self) -> bool {
        self.is_final_wave() && self.get_total_raiders_alive() == 0 && self.has_bonus_wave()
    }

    #[must_use]
    pub fn should_spawn_group(&self) -> bool {
        self.raid_cooldown_ticks == 0
            && (self.groups_spawned < self.num_groups || self.should_spawn_bonus_group())
            && self.get_total_raiders_alive() == 0
    }

    #[must_use]
    pub fn get_total_raiders_alive(&self) -> usize {
        self.group_raider_map.values().map(HashSet::len).sum()
    }

    #[must_use]
    pub fn get_all_raiders(&self) -> HashSet<Uuid> {
        let mut set = HashSet::new();
        for wave_set in self.group_raider_map.values() {
            set.extend(wave_set);
        }
        set
    }

    pub fn stop(&mut self, world: &World) {
        self.active = false;
        self.status = RaidStatus::Stopped;
        self.remove_all_players(world);
    }

    pub fn remove_all_players(&mut self, world: &World) {
        let players = world.players.load();
        for player in players.iter() {
            if self.players_in_raid.contains(&player.gameprofile.id) {
                player.remove_bossbar(self.bossbar.uuid);
            }
        }
        self.players_in_raid.clear();
    }

    /// `omen_amplifier` is the amplifier of the player's Raid Omen, if they have one.
    /// Returns whether the omen counts as triggering the raid.
    pub fn absorb_raid_omen(&mut self, omen_amplifier: Option<u8>) -> bool {
        let Some(amplifier) = omen_amplifier else {
            return false;
        };
        self.raid_omen_level =
            (self.raid_omen_level + i32::from(amplifier) + 1).clamp(0, Self::MAX_RAID_OMEN_LEVEL);
        self.groups_spawned == 0
    }

    pub fn add_hero_of_the_village(&mut self, killer_uuid: Uuid) {
        self.heroes_of_the_village.insert(killer_uuid);
    }

    const fn get_default_num_spawns(
        &self,
        raider_type: RaiderType,
        wave: i32,
        is_bonus_wave: bool,
    ) -> i32 {
        let spawns = raider_type.spawns_per_wave();
        if is_bonus_wave {
            spawns[self.num_groups as usize]
        } else {
            spawns[wave as usize]
        }
    }

    fn get_potential_bonus_spawns(
        raider_type: RaiderType,
        wave: i32,
        difficulty: Difficulty,
        is_bonus_wave: bool,
    ) -> i32 {
        let is_easy = difficulty == Difficulty::Easy;
        let is_normal = difficulty == Difficulty::Normal;
        let bonus_spawns = match raider_type {
            RaiderType::Vindicator | RaiderType::Pillager => {
                if is_easy {
                    rand::random::<u32>() % 2
                } else if is_normal {
                    1
                } else {
                    2
                }
            }
            RaiderType::Evoker => 0,
            RaiderType::Witch => u32::from(!(is_easy || wave <= 2 || wave == 4)),
            RaiderType::Ravager => u32::from(!is_easy && is_bonus_wave),
        };
        if bonus_spawns > 0 {
            (rand::random::<u32>() % (bonus_spawns + 1)) as i32
        } else {
            0
        }
    }

    /// Spawning fires plugin events, so the raiders enter the world through `deferred`,
    /// after the raids lock is released.
    pub fn spawn_group(
        &mut self,
        world: &Arc<World>,
        pos: BlockPos,
        deferred: &mut Vec<RaidAction>,
    ) {
        let mut leader_set = false;
        let group_number = self.groups_spawned + 1;
        self.total_health = 0.0;
        let is_bonus_group = self.should_spawn_bonus_group();

        let difficulty = world.level_info.load().difficulty;

        for raider_type in RaiderType::VALUES {
            let num_spawns = self.get_default_num_spawns(raider_type, group_number, is_bonus_group)
                + Self::get_potential_bonus_spawns(
                    raider_type,
                    group_number,
                    difficulty,
                    is_bonus_group,
                );
            let mut ravagers_spawned = 0;

            for _ in 0..num_spawns {
                let uuid = Uuid::new_v4();
                let spawn_pos = Vector3::new(
                    f64::from(pos.0.x) + 0.5,
                    f64::from(pos.0.y) + 1.0,
                    f64::from(pos.0.z) + 0.5,
                );
                let entity_base = from_type(raider_type.entity_type(), spawn_pos, world, uuid);
                finalize_spawn(&entity_base, world, EntitySpawnReason::Event, None);

                if let Some(mob) = entity_base.get_mob()
                    && let Some(raider) = mob.as_raider()
                {
                    if !leader_set && raider.can_be_leader() {
                        raider.set_patrol_leader(true);
                        let banner = create_ominous_banner();
                        let living = &mob.get_mob_entity().living_entity;
                        if let Ok(mut equipment) = living.entity_equipment.try_lock() {
                            equipment.put(&EquipmentSlot::HEAD, banner.clone());
                        }
                        living.send_equipment_changes(&[(EquipmentSlot::HEAD, banner)]);
                        self.group_to_leader_map.insert(group_number, uuid);
                        leader_set = true;
                    }
                    // Raid.joinRaid: setCurrentRaid(this).
                    raider.get_raider_data().raid_id.store(Some(self.id));
                    raider.set_wave(group_number);
                    raider.set_can_join_raid(true);
                    raider.apply_raid_buffs(group_number, false);
                }

                self.join_raid(group_number, uuid, &entity_base);

                if *raider_type.entity_type() == EntityType::RAVAGER {
                    let mut riding_type: Option<&'static EntityType> = None;
                    if group_number == Self::get_num_groups(Difficulty::Normal) {
                        riding_type = Some(&EntityType::PILLAGER);
                    } else if group_number >= Self::get_num_groups(Difficulty::Hard) {
                        if ravagers_spawned == 0 {
                            riding_type = Some(&EntityType::EVOKER);
                        } else {
                            riding_type = Some(&EntityType::VINDICATOR);
                        }
                    }
                    ravagers_spawned += 1;

                    if let Some(riding_type) = riding_type {
                        let rider_uuid = Uuid::new_v4();
                        let rider_base = from_type(riding_type, spawn_pos, world, rider_uuid);
                        finalize_spawn(&rider_base, world, EntitySpawnReason::Event, None);
                        if let Some(mob) = rider_base.get_mob()
                            && let Some(raider) = mob.as_raider()
                        {
                            raider.get_raider_data().raid_id.store(Some(self.id));
                            raider.set_wave(group_number);
                            raider.set_can_join_raid(true);
                            raider.apply_raid_buffs(group_number, false);
                        }
                        self.join_raid(group_number, rider_uuid, &rider_base);
                        if let Some(ravager) = entity_base.get_mob() {
                            ravager.get_mob_entity().add_pending_rider(rider_base);
                        }
                    }
                }
                deferred.push(RaidAction::Spawn(entity_base));
            }
        }

        self.wave_spawn_pos = None;
        self.groups_spawned += 1;
        // The raiders enter the world only after the raids lock is released; until then they
        // count with the health they were created with, as vanilla's raider objects do.
        self.update_bossbar(world);
    }

    /// Vanilla `Raid.addWaveMob(level, wave, raider, true)` without the boss bar update, which
    /// `spawn_group` does once the whole group is in (every update in between shows the same
    /// full bar).
    pub fn join_raid(&mut self, wave: i32, uuid: Uuid, entity_base: &Arc<dyn EntityBase>) {
        self.group_raider_map.entry(wave).or_default().insert(uuid);

        if let Some(living) = entity_base.get_living_entity() {
            let health = living.health.load();
            self.total_health += health;
            self.raider_health.insert(uuid, health);
        }
    }

    /// Vanilla `Raid.joinRaid(level, getGroupsSpawned(), raider, null, true)` for a raider that
    /// is already in the world (`PathfindToRaidGoal.recruitNearby`).
    pub fn join_raid_existing(&mut self, world: &World, mob: &dyn crate::entity::mob::Mob) {
        let Some(raider) = mob.as_raider() else {
            return;
        };
        let wave = self.groups_spawned;
        let uuid = mob.get_entity().entity_uuid;
        let health = mob.get_mob_entity().living_entity.health.load();
        // addWaveMob: a raider already in the wave is replaced, the health is added anyway.
        self.group_raider_map.entry(wave).or_default().insert(uuid);
        self.total_health += health;
        self.raider_health.insert(uuid, health);
        self.update_bossbar(world);
        let data = raider.get_raider_data();
        data.raid_id.store(Some(self.id));
        raider.set_wave(wave);
        raider.set_can_join_raid(true);
        data.ticks_outside_raid
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Vanilla `Raid.removeFromRaid`: `remove_from_total_health` takes the raider's health out of
    /// the total (a raider that left), a dead raider leaves it in.
    pub fn remove_from_raid(
        &mut self,
        world: &World,
        wave: i32,
        uuid: Uuid,
        health: f32,
        remove_from_total_health: bool,
    ) -> bool {
        let removed = self
            .group_raider_map
            .get_mut(&wave)
            .is_some_and(|raiders| raiders.remove(&uuid));
        if removed {
            self.raider_health.remove(&uuid);
            if remove_from_total_health {
                self.total_health -= health;
            }
            self.update_bossbar(world);
        }
        removed
    }

    #[must_use]
    pub fn find_random_spawn_pos(&self, max_tries: usize) -> Option<BlockPos> {
        let seconds_remaining = self.raid_cooldown_ticks / 20;
        let how_far = 0.22 * (seconds_remaining as f32) - 0.24;
        let start_angle = rand::random::<f32>() * std::f32::consts::PI * 2.0;

        for i in 0..max_tries {
            let angle = start_angle + std::f32::consts::PI * (i as f32) / 8.0;
            let spawn_x = self.center.0.x
                + ((angle.cos() * 32.0 * how_far) as i32)
                + (rand::random::<i32>().rem_euclid(3)) * (how_far as i32);
            let spawn_z = self.center.0.z
                + ((angle.sin() * 32.0 * how_far) as i32)
                + (rand::random::<i32>().rem_euclid(3)) * (how_far as i32);
            let spawn_y = self.center.0.y;

            if (spawn_y - self.center.0.y).abs() <= 96 {
                let spawn_pos = BlockPos(Vector3::new(spawn_x, spawn_y, spawn_z));
                return Some(spawn_pos);
            }
        }
        None
    }

    pub fn play_sound(&self, world: &World, pos: BlockPos) {
        let sound_pos = pos.to_centered_f64();
        world.play_sound_fine(
            Sound::EventRaidHorn,
            pumpkin_data::sound::SoundCategory::Neutral,
            &sound_pos,
            64.0,
            1.0,
        );
    }

    /// Vanilla `Raid.updatePlayers`: the bar shows to the living players of the level whose
    /// block position has this raid as `getRaidAt` (the nearest active raid closer than 96
    /// blocks, `raids` in map order with this raid's own state read live), and leaves every other
    /// player that had it, also one that left the level.
    pub fn update_players(
        &mut self,
        world: &World,
        raids: &dyn Fn() -> Vec<(i32, BlockPos, bool)>,
    ) {
        let raids = raids();
        let raids = raids.as_slice();
        let players = world.players.load();
        let valid: Vec<&Arc<Player>> = players
            .iter()
            .filter(|player| {
                let entity = player.get_entity();
                entity.is_alive()
                    && player.living_entity.health.load() > 0.0
                    && self.raid_id_at(raids, entity.block_pos.load()) == Some(self.id)
            })
            .collect();
        let valid_ids: HashSet<Uuid> = valid.iter().map(|player| player.gameprofile.id).collect();

        for player in &valid {
            if self.players_in_raid.insert(player.gameprofile.id) {
                player.send_bossbar(&self.bossbar);
            }
        }

        let leaving: Vec<Uuid> = self
            .players_in_raid
            .iter()
            .filter(|id| !valid_ids.contains(id))
            .copied()
            .collect();
        for id in leaving {
            self.players_in_raid.remove(&id);
            let player = world.get_player_by_uuid(id).or_else(|| {
                world
                    .server
                    .upgrade()
                    .and_then(|server| server.get_player_by_uuid(id))
            });
            if let Some(player) = player {
                player.remove_bossbar(self.bossbar.uuid);
            }
        }
    }

    /// `ServerLevel.getRaidAt(pos)` over `raids` (id, centre, active), this raid's own entry
    /// taken from its live state.
    fn raid_id_at(&self, raids: &[(i32, BlockPos, bool)], pos: BlockPos) -> Option<i32> {
        let pos_f64 = pos.to_f64();
        let mut closest = None;
        let mut closest_dist = Self::VALID_RAID_RADIUS_SQR;
        for &(id, center, active) in raids {
            let (center, active) = if id == self.id {
                (self.center, self.is_active())
            } else {
                (center, active)
            };
            let dist = center.to_f64().squared_distance_to_vec(&pos_f64);
            if active && dist < closest_dist {
                closest = Some(id);
                closest_dist = dist;
            }
        }
        closest
    }

    /// Vanilla `Raid.updateRaiders` as far as Pumpkin knows the conditions: a raider that is gone,
    /// dead or too far away leaves the raid (`removeFromRaid(level, raider, true)`) and is no
    /// longer its wave's leader.
    pub fn update_living_raiders(&mut self, world: &World) {
        let center_f64 = self.center.to_f64();
        let mut leaving = Vec::new();
        for (&wave, raiders) in &self.group_raider_map {
            for &raider_uuid in raiders {
                if let Some(e) = world.get_entity_by_uuid(raider_uuid) {
                    let health = e.get_living_entity().map(|living| living.health.load());
                    let is_dead = health.is_none_or(|health| health <= 0.0);
                    let pos = e.get_entity().pos.load();
                    let dist_sq = pos.squared_distance_to_vec(&center_f64);
                    if is_dead || dist_sq >= Self::RAID_REMOVAL_THRESHOLD_SQR {
                        // Raid.removeFromRaid: setCurrentRaid(null).
                        let leader = e.get_mob().and_then(|mob| mob.as_raider()).map(|raider| {
                            raider.get_raider_data().raid_id.store(None);
                            raider.is_patrol_leader()
                        });
                        leaving.push((
                            wave,
                            raider_uuid,
                            health.unwrap_or(0.0),
                            leader.unwrap_or(false),
                        ));
                    }
                } else {
                    let health = self.raider_health.get(&raider_uuid).copied().unwrap_or(0.0);
                    let leader = self.group_to_leader_map.get(&wave) == Some(&raider_uuid);
                    leaving.push((wave, raider_uuid, health, leader));
                }
            }
        }

        for (wave, uuid, health, leader) in leaving {
            self.remove_from_raid(world, wave, uuid, health, true);
            if leader {
                self.group_to_leader_map.remove(&wave);
            }
        }
    }

    /// Vanilla `Raid.updateBossbar`.
    pub fn update_bossbar(&mut self, world: &World) {
        let living_health = self.refresh_health_of_living_raiders(world);
        // Mth.clamp(health / totalHealth, 0, 1) in Java float arithmetic: NaN stays NaN.
        let ratio = living_health / self.total_health;
        let progress = if ratio.is_nan() {
            f32::NAN
        } else if ratio < 0.0 {
            0.0
        } else {
            ratio.min(1.0)
        };
        self.set_progress(world, progress);
    }

    /// Vanilla `ServerBossEvent.setProgress`: the players see a change, and only a change.
    pub fn set_progress(&mut self, world: &World, progress: f32) {
        // Java `progress != this.progress`: NaN always counts as a change.
        #[expect(clippy::float_cmp)]
        if progress == self.bossbar.health {
            return;
        }
        self.bossbar.health = progress;
        for player in world.players.load().iter() {
            if self.players_in_raid.contains(&player.gameprofile.id) {
                player.update_bossbar_health(&self.bossbar.uuid, progress);
            }
        }
    }

    /// Vanilla `ServerBossEvent.setName`: the players see a change, and only a change.
    pub fn set_name(&mut self, world: &World, title: TextComponent) {
        if title == self.bossbar.title {
            return;
        }
        self.bossbar.title = title;
        for player in world.players.load().iter() {
            if self.players_in_raid.contains(&player.gameprofile.id) {
                player.update_bossbar_title(&self.bossbar.uuid, self.bossbar.title.clone());
            }
        }
    }

    /// Vanilla `Raid.getHealthOfLivingRaiders`: every raider of the raid, with the health it has
    /// now or, while it is not in the world, the last health seen.
    #[must_use]
    pub fn get_health_of_living_raiders(&self, world: &World) -> f32 {
        let mut health = 0.0;
        for raiders in self.group_raider_map.values() {
            for &uuid in raiders {
                health += world
                    .get_entity_by_uuid(uuid)
                    .and_then(|e| e.get_living_entity().map(|living| living.health.load()))
                    .or_else(|| self.raider_health.get(&uuid).copied())
                    .unwrap_or(0.0);
            }
        }
        health
    }

    /// [`Self::get_health_of_living_raiders`] that also remembers the health it sees.
    fn refresh_health_of_living_raiders(&mut self, world: &World) -> f32 {
        let mut health = 0.0;
        for raiders in self.group_raider_map.values() {
            for &uuid in raiders {
                if let Some(now) = world
                    .get_entity_by_uuid(uuid)
                    .and_then(|e| e.get_living_entity().map(|living| living.health.load()))
                {
                    self.raider_health.insert(uuid, now);
                    health += now;
                } else {
                    health += self.raider_health.get(&uuid).copied().unwrap_or(0.0);
                }
            }
        }
        health
    }

    #[allow(clippy::too_many_lines)]
    /// What fires plugin events is queued in `deferred`; `Raids::tick_all` runs it once the
    /// raids lock is released.
    pub fn tick(
        &mut self,
        world: &Arc<World>,
        deferred: &mut Vec<RaidAction>,
        raids: &dyn Fn() -> Vec<(i32, BlockPos, bool)>,
    ) {
        if self.is_stopped() {
            return;
        }

        if self.status == RaidStatus::Ongoing {
            if world.level_info.load().difficulty == Difficulty::Peaceful {
                self.stop(world);
                return;
            }

            self.ticks_active += 1;
            if self.ticks_active >= 48000 {
                self.stop(world);
                return;
            }

            let raiders_alive = self.get_total_raiders_alive();
            if raiders_alive == 0 && self.has_more_waves() {
                if self.raid_cooldown_ticks <= 0 {
                    if self.raid_cooldown_ticks == 0 && self.groups_spawned > 0 {
                        self.raid_cooldown_ticks = 300;
                        self.set_name(world, TextComponent::translate("event.minecraft.raid", []));
                        return;
                    }
                } else {
                    if self.wave_spawn_pos.is_none() && self.raid_cooldown_ticks % 5 == 0 {
                        self.wave_spawn_pos = self.find_random_spawn_pos(8);
                    }

                    if self.raid_cooldown_ticks == 300 || self.raid_cooldown_ticks % 20 == 0 {
                        self.update_players(world, raids);
                    }

                    self.raid_cooldown_ticks -= 1;
                    self.set_progress(
                        world,
                        ((300 - self.raid_cooldown_ticks) as f32 / 300.0).clamp(0.0, 1.0),
                    );
                }
            }

            if self.ticks_active.is_multiple_of(20) {
                self.update_players(world, raids);
                self.update_living_raiders(world);
                // Vanilla names the bar from the count of the start of the tick, and leaves the
                // progress alone (it would overwrite the countdown).
                let title = if raiders_alive > 0 && raiders_alive <= 2 {
                    TextComponent::translate("event.minecraft.raid", [])
                        .add_text(" - ")
                        .add_child(TextComponent::translate(
                            "event.minecraft.raid.raiders_remaining",
                            [TextComponent::text(raiders_alive.to_string())],
                        ))
                } else {
                    TextComponent::translate("event.minecraft.raid", [])
                };
                self.set_name(world, title);
            }

            while self.should_spawn_group() {
                let spawn_pos = self
                    .wave_spawn_pos
                    .or_else(|| self.find_random_spawn_pos(20))
                    .unwrap_or(self.center);

                self.started = true;
                self.spawn_group(world, spawn_pos, deferred);
                self.play_sound(world, spawn_pos);
            }

            let raiders_alive = self.get_total_raiders_alive();
            if self.is_started() && !self.has_more_waves() && raiders_alive == 0 {
                if self.post_raid_ticks < 40 {
                    self.post_raid_ticks += 1;
                } else {
                    self.status = RaidStatus::Victory;
                    let effect = Effect {
                        effect_type: &StatusEffect::HERO_OF_THE_VILLAGE,
                        duration: 48000,
                        amplifier: (self.raid_omen_level - 1).max(0) as u8,
                        ambient: false,
                        show_particles: false,
                        show_icon: true,
                        blend: true,
                    };
                    // Vanilla gives the effect to every hero still in the level that is no
                    // spectator (`level.getEntity(uuid)`, `!entity.isSpectator()`).
                    let players = world.players.load();
                    for player in players.iter() {
                        if self.heroes_of_the_village.contains(&player.gameprofile.id)
                            && !player.is_spectator()
                        {
                            deferred.push(RaidAction::Hero(player.clone(), effect.clone()));
                        }
                    }
                }
            }
        } else if self.is_over() {
            self.celebration_ticks += 1;
            if self.celebration_ticks >= 600 {
                self.stop(world);
                return;
            }

            if self.celebration_ticks.is_multiple_of(20) {
                self.update_players(world, raids);
                if self.is_victory() {
                    self.set_progress(world, 0.0);
                    self.set_name(
                        world,
                        TextComponent::translate("event.minecraft.raid.victory.full", []),
                    );
                } else {
                    self.set_name(
                        world,
                        TextComponent::translate("event.minecraft.raid.defeat.full", []),
                    );
                }
            }
        }
    }
}

/// Raid work that fires plugin events, run after the raids lock is released.
pub enum RaidAction {
    /// A raider (with its pending riders) enters the world.
    Spawn(Arc<dyn EntityBase>),
    /// A hero of the village gets the effect, the stat and the advancement.
    Hero(Arc<Player>, Effect),
}

impl RaidAction {
    fn run(self, world: &Arc<World>) {
        match self {
            Self::Spawn(entity) => {
                world.spawn_entity_for(entity, crate::world::CreatureSpawnReason::Raid);
            }
            Self::Hero(player, effect) => {
                player.add_effect(effect);
                player.increment_stat(
                    pumpkin_data::statistic::StatisticCategory::Custom,
                    pumpkin_data::statistic::CustomStatistic::RaidWin as i32,
                    1,
                );
                player.trigger_advancement(
                    crate::entity::player::advancement::trigger::AdvancementTrigger::HeroOfTheVillage,
                );
            }
        }
    }
}

pub struct Raids {
    pub raid_map: HashMap<i32, Raid>,
    /// The ids in the order of vanilla's `Int2ObjectOpenHashMap` (`Raids.raidMap`): raids tick
    /// and are looked up in this order. Changed only with `raid_map`.
    order: IntKeyOrder,
    pub next_id: i32,
    pub tick_counter: u64,
}

impl Default for Raids {
    /// Vanilla `new Raids()`: `nextId = 1`, so the first raid gets id 2.
    fn default() -> Self {
        Self {
            raid_map: HashMap::new(),
            order: IntKeyOrder::new(),
            next_id: 1,
            tick_counter: 0,
        }
    }
}

impl Raids {
    /// The raids in vanilla's map order.
    fn in_order(&self) -> impl Iterator<Item = (i32, &Raid)> {
        self.order
            .iter()
            .filter_map(|id| self.raid_map.get(&id).map(|raid| (id, raid)))
    }

    /// Vanilla `ServerLevel.getRaidAt` (`getNearbyRaid(pos, 9216)`): the nearest active raid
    /// closer than 96 blocks, the first in map order on equal distance.
    fn raid_id_at(&self, pos: &BlockPos) -> Option<i32> {
        self.nearby_raid_id(pos, Raid::VALID_RAID_RADIUS_SQR)
    }

    /// Vanilla `Raids.getNearbyRaid`.
    fn nearby_raid_id(&self, pos: &BlockPos, max_dist_sqr: f64) -> Option<i32> {
        let pos_f64 = pos.to_f64();
        let mut closest = None;
        let mut closest_dist = max_dist_sqr;
        for (id, raid) in self.in_order() {
            let dist = raid.center.to_f64().squared_distance_to_vec(&pos_f64);
            if raid.is_active() && dist < closest_dist {
                closest = Some(id);
                closest_dist = dist;
            }
        }
        closest
    }

    #[must_use]
    pub fn get(&self, raid_id: i32) -> Option<&Raid> {
        self.raid_map.get(&raid_id)
    }

    pub fn get_mut(&mut self, raid_id: i32) -> Option<&mut Raid> {
        self.raid_map.get_mut(&raid_id)
    }

    /// Vanilla `ServerLevel.getRaidAt`.
    #[must_use]
    pub fn get_raid_at(&self, pos: &BlockPos) -> Option<&Raid> {
        self.raid_map.get(&self.raid_id_at(pos)?)
    }

    pub fn get_raid_at_mut(&mut self, pos: &BlockPos) -> Option<&mut Raid> {
        let id = self.raid_id_at(pos)?;
        self.raid_map.get_mut(&id)
    }

    #[must_use]
    pub fn get_nearby_raid(&self, pos: &BlockPos, max_dist_sqr: f64) -> Option<&Raid> {
        self.raid_map.get(&self.nearby_raid_id(pos, max_dist_sqr)?)
    }

    /// Returns the raid id and whether the omen triggered it, or `None` when no
    /// raid may start (vanilla `Raids.createOrExtendRaid`).
    pub fn create_or_extend_raid(
        &mut self,
        player: &Player,
        raid_position: BlockPos,
        world: &Arc<World>,
        omen_amplifier: Option<u8>,
    ) -> Option<(i32, bool)> {
        if !Self::may_start_raid(player, raid_position, world) {
            return None;
        }
        let raid_center_pos = raid_position;
        let existing_id = self.raid_near(raid_center_pos);
        let id = existing_id
            .unwrap_or_else(|| self.add_raid(raid_center_pos, world.level_info.load().difficulty));
        let raid = self.raid_map.get_mut(&id)?;
        let triggered = (!raid.is_started() || raid.raid_omen_level < Raid::MAX_RAID_OMEN_LEVEL)
            && raid.absorb_raid_omen(omen_amplifier);
        Some((id, triggered))
    }

    fn may_start_raid(player: &Player, raid_position: BlockPos, world: &Arc<World>) -> bool {
        !player.is_spectator()
            && world.level_info.load().game_rules.raids
            && world
                .environment_attributes()
                .get_value_bool(EnvironmentAttribute::GameplayCanStartRaid, &raid_position)
    }

    /// The raid vanilla `Raids.getOrCreateRaid` extends: `level.getRaidAt(raidCenterPos)`.
    fn raid_near(&self, raid_center_pos: BlockPos) -> Option<i32> {
        self.raid_id_at(&raid_center_pos)
    }

    /// The raid `create_or_extend_raid` would start or extend, the case in which Paper fires
    /// `RaidTriggerEvent`, as the event gives it: a raid that is not made yet has id -1.
    fn trigger_snapshot(
        &self,
        player: &Player,
        raid_position: BlockPos,
        world: &Arc<World>,
    ) -> Option<crate::plugin::api::events::raid::RaidSnapshot> {
        if !Self::may_start_raid(player, raid_position, world) {
            return None;
        }
        self.raid_near(raid_position).map_or_else(
            || {
                Some(
                    Raid::new(-1, raid_position, world.level_info.load().difficulty)
                        .snapshot(world),
                )
            },
            |id| {
                self.raid_map.get(&id).and_then(|raid| {
                    (!raid.is_started() || raid.raid_omen_level < Raid::MAX_RAID_OMEN_LEVEL)
                        .then(|| raid.snapshot(world))
                })
            },
        )
    }

    /// Paper `Raids.createOrExtendRaid`: before a raid is started or extended the cancellable
    /// `RaidTriggerEvent` fires; a cancel takes the player's Raid Omen and starts nothing.
    /// The event fires while the raids lock is not held, as a handler may use the raids.
    pub fn create_or_extend_raid_with_event(
        raids: &PacketMutex<Self>,
        player: &Arc<Player>,
        raid_position: BlockPos,
        world: &Arc<World>,
        omen_amplifier: Option<u8>,
    ) -> Option<(i32, bool)> {
        let lock = || {
            raids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        // Without a handler nothing can cancel, so the raid is not copied for the event.
        let listened = world.server.upgrade().is_some_and(|server| {
            server
                .plugin_manager
                .has_handlers::<crate::plugin::api::events::raid::RaidTriggerEvent>()
        });
        // A statement of its own, so the lock is released before the event fires.
        let raid = listened
            .then(|| lock().trigger_snapshot(player, raid_position, world))
            .flatten();
        if let Some(raid) = raid
            && !world.trigger_raid(player, raid)
        {
            player.remove_effect(&pumpkin_data::effect::StatusEffect::RAID_OMEN);
            return None;
        }
        lock().create_or_extend_raid(player, raid_position, world, omen_amplifier)
    }

    /// Vanilla `Raider.hurtServer`: before the hit lands, the bar of the raider's active raid is
    /// brought up to date (so it shows the health from before this hit).
    pub fn raider_hurt(world: &World, raid_id: i32) {
        let mut raids = world.raids.lock_ignore_poison();
        if let Some(raid) = raids.get_mut(raid_id)
            && raid.is_active()
        {
            raid.update_bossbar(world);
        }
    }

    /// Vanilla `Raider.die`: the raider stops leading its wave, a player who killed it becomes a
    /// hero of the village, and it leaves the raid with its health kept in the total.
    pub fn raider_died(
        world: &World,
        raider: &dyn crate::entity::mob::raider::Raider,
        killer: Option<&dyn EntityBase>,
    ) {
        let data = raider.get_raider_data();
        let Some(raid_id) = data.raid_id.load() else {
            return;
        };
        let wave = raider.get_wave();
        let uuid = raider.get_entity().entity_uuid;
        let health = raider.get_mob_entity().living_entity.health.load();
        let mut raids = world.raids.lock_ignore_poison();
        let Some(raid) = raids.get_mut(raid_id) else {
            return;
        };
        if raider.is_patrol_leader() {
            raid.group_to_leader_map.remove(&wave);
        }
        if let Some(killer) = killer
            && killer.get_entity().entity_type == &EntityType::PLAYER
        {
            raid.add_hero_of_the_village(killer.get_entity().entity_uuid);
        }
        if raid.remove_from_raid(world, wave, uuid, health, false) {
            data.raid_id.store(None);
        }
    }

    /// Adds a new raid with the next id and returns the id.
    pub fn add_raid(&mut self, center: BlockPos, difficulty: Difficulty) -> i32 {
        self.next_id += 1;
        let id = self.next_id;
        self.raid_map.insert(id, Raid::new(id, center, difficulty));
        self.order.insert(id);
        id
    }

    /// Ticks every raid. Every raid stays in the map while it ticks, so other threads (a
    /// `/raid stop`, a villager looking for its raid) always find it; what fires plugin events
    /// runs after the lock is released.
    pub fn tick_all(raids: &PacketMutex<Self>, world: &Arc<World>) {
        Self::tick_where(raids, world, true, |_| true);
    }

    /// [`Self::tick_all`] for the raids whose centre `ticks` accepts: one region's raids
    /// (FINAL §3.3, by raid centre). Each raid is ticked in place by exactly one party.
    /// `count_tick`: this call is the world's raid tick and advances `tick_counter` (vanilla
    /// `Raids.tick`, once per level tick); exactly one call per world tick passes `true`.
    pub fn tick_where(
        raids: &PacketMutex<Self>,
        world: &Arc<World>,
        count_tick: bool,
        ticks: impl Fn(BlockPos) -> bool,
    ) {
        let raids_enabled = world.level_info.load().game_rules.raids;
        let mut deferred = Vec::new();
        // The world-wide lock is held for one raid at a time (S9): regions on their own loops
        // tick their raids at the same moment, and one region's raid must not hold up the
        // others for its whole tick. The ids are taken in vanilla's map order (`Raids.tick`
        // walks `raidMap.values()` and removes the stopped raids through the iterator, which
        // can move a later raid to the end of the walk), so one caller ticks its raids in the
        // order one lock hold would. A raid tick never borrows a region (it holds this leaf
        // lock), so the lock cannot be part of a wait between regions.
        let (ids, removed): (Vec<i32>, HashSet<i32>) = {
            let mut guard = raids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if count_tick {
                guard.tick_counter += 1;
            }
            let guard = &mut *guard;
            let raid_map = &guard.raid_map;
            let mut removed = HashSet::new();
            // A raid ticking never stops another one, so whether a raid is removed when the walk
            // reaches it is known before the walk.
            let ids = guard
                .order
                .iterate_removing(|id| {
                    let Some(raid) = raid_map.get(&id) else {
                        return false;
                    };
                    let remove = ticks(raid.center) && (!raids_enabled || raid.is_stopped());
                    if remove {
                        removed.insert(id);
                    }
                    remove
                })
                .into_iter()
                .filter(|id| raid_map.get(id).is_some_and(|raid| ticks(raid.center)))
                .collect();
            (ids, removed)
        };
        let mut stopped_ids = Vec::new();
        for id in ids {
            let mut guard = raids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if removed.contains(&id) {
                let Some(raid) = guard.raid_map.get_mut(&id) else {
                    continue;
                };
                if !raids_enabled {
                    raid.stop(world);
                }
                stopped_ids.push(id);
                continue;
            }
            // Taken out of the map while it ticks (the key order is kept apart in `order`), so
            // `getRaidAt` in `updatePlayers` can read every raid in map order, and only on the
            // ticks that update the players (a raid's tick changes no other raid).
            let Some(mut raid) = guard.raid_map.remove(&id) else {
                continue;
            };
            if !raid.is_stopped() {
                // A raid stopped by another thread since the walk began is removed on the next
                // tick.
                let others = &*guard;
                let own_center = raid.center;
                let all = || {
                    others
                        .order
                        .iter()
                        .filter_map(|other| {
                            if other == id {
                                // `raid_id_at` reads the ticking raid's own live state.
                                return Some((id, own_center, false));
                            }
                            let raid = others.raid_map.get(&other)?;
                            Some((other, raid.center, raid.is_active()))
                        })
                        .collect()
                };
                raid.tick(world, &mut deferred, &all);
            }
            guard.raid_map.insert(id, raid);
        }
        let stopped: Vec<Raid> = if stopped_ids.is_empty() {
            Vec::new()
        } else {
            let mut guard = raids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            stopped_ids
                .into_iter()
                .filter_map(|id| guard.raid_map.remove(&id))
                .collect()
        };

        for mut raid in stopped {
            raid.remove_all_players(world);
        }
        for action in deferred {
            action.run(world);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Vanilla `Raids`: ids start at 2, `getRaidAt` takes the nearest raid closer than 96
    /// blocks (not the first one in range), equally near raids go to the first in the
    /// `Int2ObjectOpenHashMap` order, and the walk follows that order.
    #[test]
    fn raid_lookups_follow_vanilla_map_order() {
        let mut raids = Raids::default();
        let ids: Vec<i32> = [-100, 100, 0, 300]
            .into_iter()
            .map(|x| raids.add_raid(BlockPos::new(x, 64, 0), Difficulty::Normal))
            .collect();
        assert_eq!(ids, [2, 3, 4, 5]);
        // `HashCommon.mix(id) & 31`: 2 -> 28, 3 -> 13, 4 -> 25, 5 -> 8, walked from the end
        // (checked with fastutil in `IntMapOrder.java`'s model).
        assert_eq!(raids.order.iter().collect::<Vec<_>>(), [2, 4, 3, 5]);
        let at = |raids: &Raids, x: i32| raids.get_raid_at(&BlockPos::new(x, 64, 0)).map(|r| r.id);
        // Both -100 and 0 are in range of -40: the nearer one, not the first.
        assert_eq!(at(&raids, -40), Some(4));
        assert_eq!(at(&raids, -60), Some(2));
        // Exactly 96 blocks away is out of range (`distance < 9216`).
        assert_eq!(at(&raids, 204), None);
        // -50 and 50 are equally near -100/0 and 0/100: the first in map order wins.
        assert_eq!(at(&raids, -50), Some(2));
        assert_eq!(at(&raids, 50), Some(4));
        // The walk of a tick removes stopped raids through the iterator.
        if let Some(raid) = raids.raid_map.get_mut(&4) {
            raid.status = RaidStatus::Stopped;
        }
        let visited = raids
            .order
            .iterate_removing(|id| raids.raid_map[&id].is_stopped());
        assert_eq!(visited, [2, 4, 3, 5]);
        assert_eq!(raids.order.iter().collect::<Vec<_>>(), [2, 3, 5]);
    }

    /// Raids that another thread adds while the raids tick are neither lost nor overwritten.
    #[tokio::test(flavor = "multi_thread")]
    async fn raids_added_during_the_tick_stay() {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let world = crate::entity::ai::test_support::world(&folder);
        let done = AtomicBool::new(false);
        let mut created = Vec::new();
        let ticks = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let ticker = s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    Raids::tick_all(&world.raids, &world);
                    ticks.fetch_add(1, Ordering::Relaxed);
                }
            });
            for i in 0..10_000 {
                // Every 500 raids, wait for a tick, so ticks and adds overlap.
                if i % 500 == 0 {
                    let seen = ticks.load(Ordering::Relaxed);
                    while ticks.load(Ordering::Relaxed) == seen {
                        std::thread::yield_now();
                    }
                }
                let center = BlockPos::new(i * 1000, 64, 0);
                created.push(
                    world
                        .raids
                        .lock_ignore_poison()
                        .add_raid(center, Difficulty::Normal),
                );
            }
            done.store(true, Ordering::Relaxed);
            ticker.join().expect("the ticking thread");
        });
        assert!(ticks.load(Ordering::Relaxed) >= 20);
        let raids = world.raids.lock_ignore_poison();
        assert_eq!(raids.raid_map.len(), created.len());
        for (i, id) in created.into_iter().enumerate() {
            let raid = raids.get(id).expect("every raid is still there");
            assert_eq!((raid.id, raid.center.0.x), (id, i as i32 * 1000));
        }
    }

    struct CancelsTrigger {
        fired: Arc<AtomicUsize>,
        unlocked: Arc<AtomicUsize>,
        cancel: bool,
    }

    impl
        crate::plugin::EventRwHandler<
            crate::plugin::api::events::raid::raid_trigger::RaidTriggerEvent,
        > for CancelsTrigger
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut crate::plugin::api::events::raid::raid_trigger::RaidTriggerEvent,
        ) -> crate::plugin::BoxFuture<'a, ()> {
            Box::pin(async move {
                self.fired.fetch_add(1, Ordering::SeqCst);
                if event.world.raids.try_lock().is_ok() {
                    self.unlocked.fetch_add(1, Ordering::SeqCst);
                }
                event.cancelled = self.cancel;
            })
        }
    }

    /// Paper `Raids.createOrExtendRaid`: `RaidTriggerEvent` fires (without the raids lock)
    /// before a raid starts; a cancel removes the Raid Omen and starts no raid.
    #[tokio::test(flavor = "multi_thread")]
    async fn raid_trigger_event_fires_and_its_cancel_starts_no_raid() {
        use pumpkin_data::effect::StatusEffect;
        use pumpkin_data::potion::Effect;
        for cancel in [true, false] {
            let folder = tempfile::tempdir().expect("a temporary folder");
            let server = crate::entity::ai::test_support::server(&folder)
                .await
                .expect("a server");
            let world = server.worlds.load().first().cloned().expect("a world");
            let (player, _peer) =
                crate::entity::ai::test_support::java_sound_recipient(&server, &world, "RaidTest")
                    .expect("a player");
            let fired = Arc::new(AtomicUsize::new(0));
            let unlocked = Arc::new(AtomicUsize::new(0));
            server.plugin_manager.register_blocking(
                Arc::new(CancelsTrigger {
                    fired: fired.clone(),
                    unlocked: unlocked.clone(),
                    cancel,
                }),
                crate::plugin::EventPriority::Normal,
                None,
            );
            player.add_effect(Effect {
                effect_type: &StatusEffect::RAID_OMEN,
                duration: 600,
                amplifier: 0,
                ambient: false,
                show_particles: true,
                show_icon: true,
                blend: false,
            });
            let result = Raids::create_or_extend_raid_with_event(
                &world.raids,
                &player,
                BlockPos::new(0, 64, 0),
                &world,
                Some(0),
            );
            assert_eq!(
                fired.load(Ordering::SeqCst),
                1,
                "cancel={cancel}: one event"
            );
            assert_eq!(
                unlocked.load(Ordering::SeqCst),
                1,
                "cancel={cancel}: fired under the lock"
            );
            let raids = world.raids.lock_ignore_poison().raid_map.len();
            let has_omen = player.get_effect(&StatusEffect::RAID_OMEN).is_some();
            if cancel {
                assert!(result.is_none());
                assert_eq!(raids, 0, "a cancelled trigger made a raid");
                assert!(!has_omen, "a cancelled trigger keeps the Raid Omen");
            } else {
                assert!(result.is_some_and(|(_, triggered)| triggered));
                assert_eq!(raids, 1);
            }
            server.shutdown().await;
        }
    }

    type SeenTrigger = (
        Arc<Player>,
        Arc<World>,
        BlockPos,
        crate::plugin::api::events::raid::RaidSnapshot,
    );

    struct RecordsTrigger {
        seen: Arc<std::sync::Mutex<Vec<SeenTrigger>>>,
    }

    impl
        crate::plugin::EventRwHandler<
            crate::plugin::api::events::raid::raid_trigger::RaidTriggerEvent,
        > for RecordsTrigger
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut crate::plugin::api::events::raid::raid_trigger::RaidTriggerEvent,
        ) -> crate::plugin::BoxFuture<'a, ()> {
            Box::pin(async move {
                self.seen.lock().expect("the record").push((
                    event.player.clone(),
                    event.world.clone(),
                    event.pos,
                    event.raid.clone(),
                ));
            })
        }
    }

    /// Paper `RaidTriggerEvent(raid, world, player)`: the event carries the player whose omen
    /// triggers, the world, and the raid as it is before the omen is absorbed (a raid that is
    /// not made yet has id -1, like Paper's `idOrNegativeOne`).
    #[tokio::test(flavor = "multi_thread")]
    async fn raid_trigger_event_carries_the_player_and_the_raid() {
        use pumpkin_data::effect::StatusEffect;
        use pumpkin_data::potion::Effect;
        let folder = tempfile::tempdir().expect("a temporary folder");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("a server");
        let world = server.worlds.load().first().cloned().expect("a world");
        let (player, _peer) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &world, "RaidPlayer")
                .expect("a player");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        server.plugin_manager.register_blocking(
            Arc::new(RecordsTrigger { seen: seen.clone() }),
            crate::plugin::EventPriority::Normal,
            None,
        );
        let omen = || Effect {
            effect_type: &StatusEffect::RAID_OMEN,
            duration: 600,
            amplifier: 0,
            ambient: false,
            show_particles: true,
            show_icon: true,
            blend: false,
        };
        let pos = BlockPos::new(8, 64, -8);
        player.add_effect(omen());
        let (id, _) =
            Raids::create_or_extend_raid_with_event(&world.raids, &player, pos, &world, Some(0))
                .expect("a raid");
        let level = world
            .raids
            .lock_ignore_poison()
            .get(id)
            .expect("the raid")
            .raid_omen_level;
        // The same raid is extended from a little further away.
        player.add_effect(omen());
        Raids::create_or_extend_raid_with_event(
            &world.raids,
            &player,
            BlockPos::new(20, 64, -8),
            &world,
            Some(0),
        );
        let seen_level = {
            let seen = seen.lock().expect("the record");
            assert_eq!(seen.len(), 2);
            for (who, in_world, _, _) in seen.iter() {
                assert!(
                    Arc::ptr_eq(who, &player),
                    "the event's player is the triggering one"
                );
                assert!(Arc::ptr_eq(in_world, &world));
            }
            let (_, _, first_pos, first) = &seen[0];
            assert_eq!(*first_pos, pos);
            assert_eq!((first.id, first.center, first.started), (-1, pos, false));
            assert_eq!((first.raid_omen_level, first.groups_spawned), (0, 0));
            assert_eq!(first.status, RaidStatus::Ongoing);
            let (_, _, second_pos, second) = &seen[1];
            assert_eq!(*second_pos, pos, "the event gives the raid's center");
            assert_eq!((second.id, second.center), (id, pos));
            second.raid_omen_level
        };
        assert_eq!(seen_level, level);
        server.shutdown().await;
    }

    struct StopsRaidOnSpawn {
        id: i32,
        found: Arc<AtomicUsize>,
        missed: Arc<AtomicUsize>,
    }

    impl
        crate::plugin::EventRwHandler<
            crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent,
        > for StopsRaidOnSpawn
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent,
        ) -> crate::plugin::BoxFuture<'a, ()> {
            Box::pin(async move {
                let world = event.world.clone();
                let Ok(mut raids) = world.raids.try_lock() else {
                    self.missed.fetch_add(1, Ordering::SeqCst);
                    return;
                };
                if let Some(raid) = raids.get_mut(self.id) {
                    raid.stop(&world);
                    self.found.fetch_add(1, Ordering::SeqCst);
                } else {
                    self.missed.fetch_add(1, Ordering::SeqCst);
                }
            })
        }
    }

    /// The spawn events of a raid's wave fire without the raids lock and with the raid in the
    /// map, so a handler finds it and its stop is kept (the raid used to be out of the map).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_raid_is_in_the_map_while_its_wave_spawns() {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("a server");
        let world = server.worlds.load().first().cloned().expect("a world");
        let center = BlockPos::new(0, 64, 0);
        let found = Arc::new(AtomicUsize::new(0));
        let missed = Arc::new(AtomicUsize::new(0));
        let id = {
            let mut raids = world.raids.lock_ignore_poison();
            let id = raids.add_raid(center, Difficulty::Normal);
            raids.get_mut(id).expect("the raid").raid_cooldown_ticks = 1;
            id
        };
        server.plugin_manager.register_blocking(
            Arc::new(StopsRaidOnSpawn {
                id,
                found: found.clone(),
                missed: missed.clone(),
            }),
            crate::plugin::EventPriority::Normal,
            None,
        );
        // The cooldown ends and the first wave spawns in this tick.
        Raids::tick_all(&world.raids, &world);
        assert_eq!(
            missed.load(Ordering::SeqCst),
            0,
            "a spawn handler missed the raid"
        );
        assert!(found.load(Ordering::SeqCst) > 0, "no raider spawned");
        assert!(
            world
                .raids
                .lock_ignore_poison()
                .get(id)
                .is_some_and(|raid| (raid.bossbar.health - 1.0).abs() < f32::EPSILON),
            "the boss bar is not full after the wave spawned"
        );
        // Raid.joinRaid links each raider to the raid, which keeps it from despawning.
        let entities = world.entities.load();
        let raiders: Vec<_> = entities
            .iter()
            .filter_map(|e| e.get_mob())
            .filter_map(|mob| mob.as_raider().map(|raider| (mob, raider)))
            .collect();
        assert!(!raiders.is_empty(), "no raider in the world");
        for (mob, raider) in raiders {
            assert_eq!(raider.get_raider_data().raid_id.load(), Some(id));
            assert!(
                !mob.remove_when_far_away(1.0e6),
                "a raider in a raid despawns"
            );
            assert!(mob.requires_custom_persistence());
        }
        assert!(
            world
                .raids
                .lock_ignore_poison()
                .get(id)
                .is_some_and(Raid::is_stopped),
            "the handler's stop was lost"
        );
        Raids::tick_all(&world.raids, &world);
        assert!(
            world.raids.lock_ignore_poison().get(id).is_none(),
            "a stopped raid stays"
        );
        server.shutdown().await;
    }

    /// Vanilla fills the bar during the 300 tick countdown; the 20 tick update only renames it
    /// (it used to set the progress from the raiders' health, 0 between waves).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_countdown_bar_is_not_overwritten_every_20_ticks() {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("a server");
        let world = server.worlds.load().first().cloned().expect("a world");
        let id = {
            let mut raids = world.raids.lock_ignore_poison();
            let id = raids.add_raid(BlockPos::new(0, 64, 0), Difficulty::Normal);
            let raid = raids.get_mut(id).expect("the raid");
            // A wave was fought: the next countdown starts.
            raid.groups_spawned = 1;
            raid.raid_cooldown_ticks = 0;
            id
        };
        Raids::tick_all(&world.raids, &world);
        assert_eq!(
            world
                .raids
                .lock_ignore_poison()
                .get(id)
                .expect("the raid")
                .raid_cooldown_ticks,
            300
        );
        for tick in 0..60 {
            Raids::tick_all(&world.raids, &world);
            let raids = world.raids.lock_ignore_poison();
            let raid = raids.get(id).expect("the raid");
            let expected = (300 - raid.raid_cooldown_ticks) as f32 / 300.0;
            assert!(
                (raid.bossbar.health - expected).abs() < 1e-6,
                "tick {tick} (active {}): bar {} instead of {expected}",
                raid.ticks_active,
                raid.bossbar.health
            );
        }
        server.shutdown().await;
    }

    /// Vanilla `Raider.hurtServer` updates the bar before the hit (it shows the health from
    /// before), `Raider.die` takes the raider out of the raid at once and keeps its health in
    /// the total, and every raider of the group counts.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_follows_the_raiders_like_vanilla() {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("a server");
        let world = server.worlds.load().first().cloned().expect("a world");
        let id = {
            let mut raids = world.raids.lock_ignore_poison();
            let id = raids.add_raid(BlockPos::new(0, 64, 0), Difficulty::Normal);
            raids.get_mut(id).expect("the raid").raid_cooldown_ticks = 1;
            id
        };
        Raids::tick_all(&world.raids, &world);
        let (total, alive) = {
            let raids = world.raids.lock_ignore_poison();
            let raid = raids.get(id).expect("the raid");
            assert!(raid.total_health > 0.0, "no wave spawned");
            // Every raider of the group is found and counts with its health.
            assert!(
                (raid.get_health_of_living_raiders(&world) - raid.total_health).abs() < 1e-3,
                "living {} of {}",
                raid.get_health_of_living_raiders(&world),
                raid.total_health
            );
            assert!((raid.bossbar.health - 1.0).abs() < f32::EPSILON);
            (raid.total_health, raid.get_total_raiders_alive())
        };
        let raider = world
            .entities
            .load()
            .iter()
            .find(|e| {
                e.get_mob()
                    .and_then(|mob| mob.as_raider())
                    .is_some_and(|r| r.get_raider_data().raid_id.load() == Some(id))
            })
            .cloned()
            .expect("a raider of the raid");
        let living = raider.get_living_entity().expect("a living raider");
        let before = living.health.load();
        assert!(living.damage(
            raider.as_ref(),
            4.0,
            pumpkin_data::damage::DamageType::GENERIC
        ));
        assert!((living.health.load() - (before - 4.0)).abs() < 1e-3);
        let raids = world.raids.lock_ignore_poison();
        let raid = raids.get(id).expect("the raid");
        assert!(
            (raid.bossbar.health - 1.0).abs() < f32::EPSILON,
            "the bar does not show this hit yet: {}",
            raid.bossbar.health
        );
        drop(raids);
        // The next hit shows the first one.
        living
            .hurt_cooldown
            .store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(living.damage(
            raider.as_ref(),
            1.0,
            pumpkin_data::damage::DamageType::GENERIC
        ));
        let raids = world.raids.lock_ignore_poison();
        let raid = raids.get(id).expect("the raid");
        let expected = (total - 4.0) / total;
        assert!(
            (raid.bossbar.health - expected).abs() < 1e-5,
            "bar {} instead of {expected}",
            raid.bossbar.health
        );
        drop(raids);
        // Death: out of the raid at once, the total keeps its health.
        living.die(raider.as_ref(), pumpkin_data::damage::DamageType::GENERIC);
        let raids = world.raids.lock_ignore_poison();
        let raid = raids.get(id).expect("the raid");
        assert_eq!(raid.get_total_raiders_alive(), alive - 1);
        assert!((raid.total_health - total).abs() < 1e-3);
        let expected = raid.get_health_of_living_raiders(&world) / total;
        assert!(
            (raid.bossbar.health - expected).abs() < 1e-5,
            "bar {} instead of {expected}",
            raid.bossbar.health
        );
        drop(raids);
        let data = raider
            .get_mob()
            .and_then(|mob| mob.as_raider())
            .expect("a raider")
            .get_raider_data()
            .raid_id
            .load();
        assert_eq!(data, None, "a dead raider stays in the raid");
        server.shutdown().await;
    }
}
