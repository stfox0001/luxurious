use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::entity::experience_orb::ExperienceOrbEntity;
use crate::entity::item::ItemEntity;
use crate::entity::projectile::owner::ProjectileOwner;
use crate::entity::projectile::{
    ProjectileHit, get_hit_result_on_move_vector, hit_target_or_deflect_self, update_rotation,
};
use crate::plugin::player::fish::{PlayerFishEvent, PlayerFishState};
use crate::world::World;
use crate::world::loot::{LootContextParameters, LootTableHandle, generate_loot_from_handle};
use crate::{
    entity::{Entity, EntityBase, living::LivingEntity, player::Player},
    server::Server,
};
use pumpkin_data::Block;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::entity::{EntityStatus, EntityType};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_protocol::bedrock::server::ActorEventID;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::random::{RandomImpl, legacy_rand::LegacyRand};
use pumpkin_world::clip::ClipBlock;
use rand::RngExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FishHookState {
    Flying,
    HookedInEntity,
    Bobbing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenWaterType {
    AboveWater,
    InsideWater,
    Invalid,
}

/// The fields of Paper's `FishingHook` that plugins can read and change.
#[derive(Clone, Copy)]
pub struct FishHookSettings {
    /// The shortest and the longest time.
    pub wait_time: (i32, i32),
    pub lure_time: (i32, i32),
    pub lure_angle: (f32, f32),
    pub sky_influenced: bool,
    pub rain_influenced: bool,
    pub apply_lure: bool,
    pub time_until_lured: i32,
    pub time_until_hooked: i32,
    pub fish_angle: f32,
}

struct Fishing {
    state: FishHookState,
    life: i32,
    out_of_water_time: i32,
    nibble: i32,
    settings: FishHookSettings,
    open_water: bool,
    biting: bool,
}

pub struct FishingBobberEntity {
    pub entity: Entity,
    pub owner: ProjectileOwner,
    pub hooked_entity_id: AtomicI32,
    fishing: Mutex<Fishing>,
    pub lure_speed: i32,
    luck: f32,
}

impl FishingBobberEntity {
    const GRAVITY: f64 = 0.03;
    const INERTIA: f64 = 0.92;
    const MAX_OUT_OF_WATER_TIME: i32 = 10;
    const MAX_LIFE_ON_GROUND: i32 = 1200;
    const MAX_DISTANCE_TO_OWNER_SQUARED: f64 = 1024.0;
    const NIBBLE_TIME: RangeInclusive<i32> = 20..=40;

    pub fn new(entity: Entity, owner: &Player, luck: f32, lure_speed: i32) -> Self {
        // Spawn data: the client drops a hook whose owner it doesn't know.
        entity.data.store(owner.entity_id(), Ordering::Relaxed);
        Self {
            entity,
            owner: ProjectileOwner::new(Some(&owner.living_entity.entity)),
            hooked_entity_id: AtomicI32::new(0),
            fishing: Mutex::new(Fishing {
                state: FishHookState::Flying,
                life: 0,
                out_of_water_time: 0,
                nibble: 0,
                settings: FishHookSettings {
                    wait_time: (100, 600),
                    lure_time: (20, 80),
                    lure_angle: (0.0, 360.0),
                    sky_influenced: true,
                    rain_influenced: true,
                    apply_lure: true,
                    time_until_lured: 0,
                    time_until_hooked: 0,
                    fish_angle: 0.0,
                },
                open_water: true,
                biting: false,
            }),
            lure_speed: lure_speed.max(0),
            luck: luck.max(0.0),
        }
    }

    fn fishing(&self) -> MutexGuard<'_, Fishing> {
        self.fishing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn settings(&self) -> FishHookSettings {
        self.fishing().settings
    }

    pub fn set_settings(&self, settings: FishHookSettings) {
        self.fishing().settings = settings;
    }

    pub fn state(&self) -> FishHookState {
        self.fishing().state
    }

    pub fn out_of_water_time(&self) -> i32 {
        self.fishing().out_of_water_time
    }

    /// Vanilla `isOpenWaterFishing`.
    pub fn is_open_water_fishing(&self) -> bool {
        self.fishing().open_water
    }

    /// Returns the experience for the catch, or nothing if a plugin cancelled the event.
    pub fn ask_plugins(
        &self,
        player: &Player,
        caught: Option<&Entity>,
        state: PlayerFishState,
        hand: Hand,
        exp: i32,
    ) -> Option<i32> {
        let world = self.entity.world.load();
        let event = world
            .get_player_by_uuid(player.gameprofile.id)
            .and_then(|player| {
                world.plugin_event(|| {
                    PlayerFishEvent::new(
                        player,
                        caught.map(|caught| caught.entity_uuid),
                        self.entity.entity_uuid,
                        caught.map_or_else(String::new, |caught| {
                            caught.entity_type.resource_name.to_string()
                        }),
                        state,
                        hand,
                        exp,
                    )
                })
            });
        match event {
            Some(event) if event.cancelled => None,
            Some(event) => Some(event.exp_to_drop),
            None => Some(exp),
        }
    }

    /// Vanilla `retrieve`: the damage of the rod. The hook stays out if a plugin cancels the event.
    pub fn retrieve(&self, player: &Player, rod: &ItemStack, hand: Hand) -> i32 {
        if self.should_stop_fishing(player) {
            return 0;
        }
        let dmg = self.reel_in(player, rod, hand);
        if dmg.is_some() {
            // Paper FishingHook.retrieve (FishingHook.java:588): DESPAWN.
            self.entity
                .remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
        }
        dmg.unwrap_or(0)
    }

    fn reel_in(&self, player: &Player, rod: &ItemStack, hand: Hand) -> Option<i32> {
        let world = self.entity.world.load();
        let mut dmg = 0;

        if let Some(hooked) = self.hooked_entity() {
            self.ask_plugins(
                player,
                Some(hooked.get_entity()),
                PlayerFishState::CaughtEntity,
                hand,
                0,
            )?;
            // A listener may have released it.
            if let Some(hooked) = self.hooked_entity() {
                let delta = player.get_entity().pos.load() - self.entity.pos.load();
                // The client of a hooked player pulls itself.
                if hooked.get_player().is_none() {
                    hooked.get_entity().add_velocity(delta * 0.1);
                }
                world.send_entity_status(
                    &self.entity,
                    EntityStatus::FishingRodReelIn,
                    ActorEventID::FishhookHookTime,
                );
                dmg = if hooked.get_entity().entity_type == &EntityType::ITEM {
                    3
                } else {
                    5
                };
            }
        } else if self.fishing().nibble > 0 {
            self.catch_loot(player, rod, hand)?;
            dmg = 1;
        }

        if self.entity.on_ground.load(Ordering::Relaxed) {
            self.ask_plugins(player, None, PlayerFishState::InGround, hand, 0)?;
            dmg = 2;
        }
        if dmg == 0 {
            self.ask_plugins(player, None, PlayerFishState::ReelIn, hand, 0)?;
        }

        Some(dmg)
    }

    /// Vanilla `pullEntity`. Returns whether there is an entity on the hook.
    pub fn pull_hooked_entity(&self) -> bool {
        let world = self.entity.world.load();
        let owner = self.owner.get(&world);
        let (Some(hooked), Some(owner)) = (self.hooked_entity(), owner) else {
            return false;
        };
        let delta = owner.get_entity().pos.load() - self.entity.pos.load();
        hooked.get_entity().add_velocity(delta * 0.1);
        true
    }

    pub fn hooked_entity(&self) -> Option<Arc<dyn EntityBase>> {
        match self.hooked_entity_id.load(Ordering::Relaxed) {
            0 => None,
            id => self.entity.world.load().get_entity_by_id(id),
        }
    }

    /// Throws the loot of a bite to the player, until a plugin cancels it.
    fn catch_loot(&self, player: &Player, rod: &ItemStack, hand: Hand) -> Option<()> {
        let world = self.entity.world.load();
        let luck = self.luck + player.living_entity.get_attribute_value(&Attributes::LUCK) as f32;
        let bobber_pos = self.entity.pos.load();
        let player_pos = player.get_entity().pos.load();
        let params = LootContextParameters {
            position: Some(bobber_pos),
            tool: Some(rod.clone()),
            this_entity: Some(self),
            world: Some(&world),
            luck,
            ..Default::default()
        };
        let handle = world
            .server
            .upgrade()
            .and_then(|s| {
                s.datapack_manager
                    .get_loot_table("minecraft:gameplay/fishing")
            })
            .unwrap_or(LootTableHandle::Static(
                &pumpkin_data::loot_table::GAMEPLAY_FISHING,
            ));
        let items = generate_loot_from_handle(&handle, 0, &params);
        let delta = player_pos - bobber_pos;
        let vy = delta.y * 0.1 + delta.length().sqrt() * 0.08;

        for item_stack in items {
            if item_stack.is_empty() {
                continue;
            }
            let is_fish = item_stack
                .item
                .has_tag(&pumpkin_data::tag::Item::MINECRAFT_FISHES);
            player.trigger_advancement(
                crate::entity::player::advancement::trigger::AdvancementTrigger::FishedItem {
                    item_id: format!("minecraft:{}", item_stack.item.registry_key),
                },
            );
            let item_entity = ItemEntity::new_with_velocity(
                Entity::new(world.clone(), bobber_pos, &EntityType::ITEM),
                item_stack,
                Vector3::new(delta.x * 0.1, vy, delta.z * 0.1),
                0,
            );
            let item_entity: Arc<dyn EntityBase> = Arc::new(item_entity);
            let exp = world.with_unplaced_entity(&item_entity, || {
                self.ask_plugins(
                    player,
                    Some(item_entity.get_entity()),
                    PlayerFishState::CaughtFish,
                    hand,
                    rand::rng().random_range(1..=6),
                )
            })?;
            world.spawn_entity(item_entity);
            if exp > 0 {
                let orb_pos = player_pos.add_raw(0.0, 0.5, 0.5);
                world.spawn_entity(Arc::new(ExperienceOrbEntity::new_with_direction(
                    &world,
                    orb_pos,
                    Vector3::default(),
                    exp as u32,
                )));
            }
            if is_fish {
                player.increment_stat(
                    pumpkin_data::statistic::StatisticCategory::Custom,
                    pumpkin_data::statistic::CustomStatistic::FishCaught as i32,
                    1,
                );
            }
        }
        Some(())
    }

    fn ask_owner(&self, owner: &Player, state: PlayerFishState) -> bool {
        self.ask_plugins(owner, None, state, Hand::Right, 0)
            .is_some()
    }

    /// Vanilla `shouldStopFishing`.
    fn should_stop_fishing(&self, owner: &Player) -> bool {
        let holds_rod = [Hand::Right, Hand::Left]
            .into_iter()
            .any(|hand| owner.inventory().get_stack_in_hand(hand).item.id == Item::FISHING_ROD.id);
        let distance = self
            .entity
            .pos
            .load()
            .squared_distance_to_vec(&owner.get_entity().pos.load());
        if holds_rod
            && owner.can_interact_with_level()
            && distance <= Self::MAX_DISTANCE_TO_OWNER_SQUARED
        {
            return false;
        }
        // Paper FishingHook.shouldStopFishing (FishingHook.java:287): DESPAWN.
        self.entity
            .remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
        true
    }

    #[expect(clippy::too_many_lines)]
    fn process_tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = &self.entity;
        let world = entity.world.load_full();
        // The client draws the same numbers.
        let mut synchronized_random = LegacyRand::from_seed(
            (entity.entity_uuid.as_u64_pair().1 as i64 ^ world.get_world_age()) as u64,
        );
        entity.update_fluid_state(caller);
        self.owner.tick(entity);
        let owner = self.owner.get(&world);
        let Some(owner) = owner.as_ref().and_then(|owner| owner.get_player()) else {
            // Paper FishingHook.tick (FishingHook.java:177): DESPAWN.
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
            return;
        };
        if self.should_stop_fishing(owner) {
            return;
        }

        let on_ground = entity.on_ground.load(Ordering::Relaxed);
        let mut fishing = self.fishing();
        fishing.life = if on_ground { fishing.life + 1 } else { 0 };
        if fishing.life >= Self::MAX_LIFE_ON_GROUND {
            // Paper FishingHook.tick (FishingHook.java:182): DESPAWN.
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
            return;
        }

        let block_pos = entity.block_pos.load();
        let (fluid, fluid_state) = world.get_fluid_and_fluid_state(&block_pos);
        let is_water = fluid.has_tag(&tag::Fluid::MINECRAFT_WATER);
        let liquid_height = if is_water {
            f64::from(world.get_fluid_height(&block_pos, fluid, &fluid_state))
        } else {
            0.0
        };
        let is_in_water = liquid_height > 0.0;

        match fishing.state {
            FishHookState::Flying => {
                if self.hooked_entity_id.load(Ordering::Relaxed) != 0 {
                    entity.velocity.store(Vector3::default());
                    drop(fishing);
                    self.set_state(FishHookState::HookedInEntity);
                    return;
                }
                if is_in_water {
                    entity
                        .velocity
                        .store(entity.velocity.load().multiply(0.3, 0.2, 0.3));
                    drop(fishing);
                    self.set_state(FishHookState::Bobbing);
                    return;
                }
                drop(fishing);
                self.check_collision(caller, server);
            }
            FishHookState::HookedInEntity => {
                match self.hooked_entity() {
                    Some(hooked) if hooked.can_interact_with_level() => {
                        let base = hooked.get_entity();
                        let mut pos = base.pos.load();
                        pos.y = base.get_y(0.8);
                        entity.set_pos(pos);
                    }
                    _ => {
                        drop(fishing);
                        self.set_hooked_entity(None);
                        self.set_state(FishHookState::Flying);
                    }
                }
                return;
            }
            FishHookState::Bobbing => {
                let velocity = entity.velocity.load();
                let mut force =
                    entity.pos.load().y + velocity.y - f64::from(block_pos.0.y) - liquid_height;
                if force.abs() < 0.01 && force != 0.0 {
                    force += force.signum() * 0.1;
                }
                entity.velocity.store(Vector3::new(
                    velocity.x * 0.9,
                    velocity.y - force * f64::from(rand::random::<f32>()) * 0.2,
                    velocity.z * 0.9,
                ));
                fishing.open_water = fishing.nibble <= 0 && fishing.settings.time_until_hooked <= 0
                    || fishing.open_water
                        && fishing.out_of_water_time < Self::MAX_OUT_OF_WATER_TIME
                        && calculate_open_water(&world, &block_pos);
                if is_in_water {
                    fishing.out_of_water_time = (fishing.out_of_water_time - 1).max(0);
                    if fishing.biting {
                        let pull = synchronized_random.next_f32() * synchronized_random.next_f32();
                        entity.velocity.store(entity.velocity.load().add_raw(
                            0.0,
                            -0.1 * f64::from(pull),
                            0.0,
                        ));
                    }
                    drop(fishing);
                    self.catching_fish(&world, owner, &block_pos, &mut synchronized_random);
                } else {
                    fishing.out_of_water_time =
                        (fishing.out_of_water_time + 1).min(Self::MAX_OUT_OF_WATER_TIME);
                    drop(fishing);
                }
            }
        }

        if !is_water && !on_ground && self.hooked_entity_id.load(Ordering::Relaxed) == 0 {
            entity
                .velocity
                .store(entity.velocity.load().add_raw(0.0, -Self::GRAVITY, 0.0));
        }
        entity.move_entity(caller, entity.velocity.load());
        entity.tick_block_collisions(caller);
        update_rotation(entity, false);
        if self.fishing().state == FishHookState::Flying
            && (entity.on_ground.load(Ordering::Relaxed)
                || entity.horizontal_collision.load(Ordering::Relaxed))
        {
            entity.velocity.store(Vector3::default());
        }
        entity
            .velocity
            .store(entity.velocity.load() * Self::INERTIA);
    }

    fn check_collision(&self, caller: &dyn EntityBase, server: &Server) {
        let world = self.entity.world.load();
        let hit = get_hit_result_on_move_vector(
            caller,
            |other| {
                (other.can_be_hit_by_projectile() && self.owner.can_hit(&world, other.get_entity()))
                    || (other.get_entity().is_alive()
                        && other.get_entity().entity_type == &EntityType::ITEM)
            },
            ClipBlock::Collider,
        );
        if let Some(hit) = hit {
            hit_target_or_deflect_self(caller, hit, server);
        }
    }

    /// Vanilla `catchingFish`. No lock is held while plugins are asked.
    #[expect(clippy::too_many_lines)]
    fn catching_fish(
        &self,
        world: &Arc<World>,
        owner: &Player,
        block_pos: &BlockPos,
        synchronized_random: &mut LegacyRand,
    ) {
        let mut rng = rand::rng();
        let above = block_pos.up();
        let mut fishing_speed = 1;
        let settings = self.settings();
        if settings.rain_influenced && rng.random::<f32>() < 0.25 && world.is_raining_at(&above) {
            fishing_speed += 1;
        }
        if settings.sky_influenced && rng.random::<f32>() < 0.5 && !world.can_see_sky(&above) {
            fishing_speed -= 1;
        }
        let pos = self.entity.pos.load();
        let surface = pos.y.floor() + 1.0;
        let is_water_block = |x: f64, z: f64| {
            world.get_block(&BlockPos::floored(x, surface - 1.0, z)) == &Block::WATER
        };

        let mut fishing = self.fishing();
        if fishing.nibble > 0 {
            fishing.nibble -= 1;
            if fishing.nibble <= 0 {
                fishing.settings.time_until_lured = 0;
                fishing.settings.time_until_hooked = 0;
                fishing.biting = false;
                drop(fishing);
                self.entity
                    .set_synced_data(tracked_data::fishing_bobber::DATA_BITING, false);
                self.ask_owner(owner, PlayerFishState::FailedAttempt);
            }
        } else if fishing.settings.time_until_hooked > 0 {
            fishing.settings.time_until_hooked -= fishing_speed;
            if fishing.settings.time_until_hooked > 0 {
                fishing.settings.fish_angle += 9.188 * (rng.random::<f32>() - rng.random::<f32>());
                let (sin, cos) = fishing.settings.fish_angle.to_radians().sin_cos();
                let distance = f64::from(fishing.settings.time_until_hooked as f32 * 0.1);
                drop(fishing);
                let x = f64::from(sin).mul_add(distance, pos.x);
                let z = f64::from(cos).mul_add(distance, pos.z);
                if is_water_block(x, z) {
                    if rng.random::<f32>() < 0.15 {
                        world.spawn_particle(
                            Vector3::new(x, surface - 0.1, z),
                            Vector3::new(sin, 0.1, cos),
                            0.0,
                            1,
                            Particle::Bubble,
                        );
                    }
                    let (dx, dz) = (sin * 0.04, cos * 0.04);
                    for (dx, dz) in [(dz, -dx), (-dz, dx)] {
                        world.spawn_particle(
                            Vector3::new(x, surface, z),
                            Vector3::new(dx, 0.01, dz),
                            1.0,
                            0,
                            Particle::Fishing,
                        );
                    }
                }
            } else {
                drop(fishing);
                if !self.ask_owner(owner, PlayerFishState::Bite) {
                    return;
                }
                world.play_sound_fine(
                    Sound::EntityFishingBobberSplash,
                    SoundCategory::Neutral,
                    &pos,
                    0.25,
                    (rng.random::<f32>() - rng.random::<f32>()).mul_add(0.4, 1.0),
                );
                let width = self.entity.entity_dimension.load().width;
                for particle in [Particle::Bubble, Particle::Fishing] {
                    world.spawn_particle(
                        pos.add_raw(0.0, 0.5, 0.0),
                        Vector3::new(width, 0.0, width),
                        0.2,
                        width.mul_add(20.0, 1.0) as i32,
                        particle,
                    );
                }
                let mut fishing = self.fishing();
                fishing.nibble = rng.random_range(Self::NIBBLE_TIME);
                fishing.biting = true;
                drop(fishing);
                let mut velocity = self.entity.velocity.load();
                velocity.y = -0.4 * f64::from(synchronized_random.next_f32().mul_add(0.4, 0.6));
                self.entity.velocity.store(velocity);
                self.entity
                    .set_synced_data(tracked_data::fishing_bobber::DATA_BITING, true);
            }
        } else if fishing.settings.time_until_lured > 0 {
            fishing.settings.time_until_lured -= fishing_speed;
            let time_until_lured = fishing.settings.time_until_lured;
            let tease_chance = 0.15
                + match time_until_lured {
                    ..20 => (20 - time_until_lured) as f32 * 0.05,
                    20..40 => (40 - time_until_lured) as f32 * 0.02,
                    40..60 => (60 - time_until_lured) as f32 * 0.01,
                    _ => 0.0,
                };
            if rng.random::<f32>() < tease_chance {
                let angle = (rng.random::<f32>() * 360.0).to_radians();
                let distance = f64::from(rng.random::<f32>().mul_add(35.0, 25.0)) * 0.1;
                let x = f64::from(angle.sin()).mul_add(distance, pos.x);
                let z = f64::from(angle.cos()).mul_add(distance, pos.z);
                if is_water_block(x, z) {
                    world.spawn_particle(
                        Vector3::new(x, surface, z),
                        Vector3::new(0.1, 0.0, 0.1),
                        0.0,
                        rng.random_range(2..4),
                        Particle::Splash,
                    );
                }
            }
            if time_until_lured <= 0 {
                let (min, max) = fishing.settings.lure_angle;
                fishing.settings.fish_angle = rng.random::<f32>().mul_add(max - min, min);
                let (min, max) = fishing.settings.lure_time;
                fishing.settings.time_until_hooked = rng.random_range(min..=max.max(min));
                drop(fishing);
                if !self.ask_owner(owner, PlayerFishState::Lured) {
                    self.fishing().settings.time_until_hooked = 0;
                }
            }
        } else {
            let (min, max) = fishing.settings.wait_time;
            let wait = rng.random_range(min..=max.max(min));
            fishing.settings.time_until_lured = if !fishing.settings.apply_lure {
                wait
            } else if self.lure_speed >= max {
                1
            } else {
                wait - self.lure_speed
            };
        }
    }

    /// Fires `FishHookStateChangeEvent` while the hook still has the old state.
    fn set_state(&self, state: FishHookState) {
        let entity = self.get_entity();
        entity.world.load().plugin_event(|| {
            crate::plugin::api::events::entity::fish_hook_state_change::FishHookStateChangeEvent {
                entity_id: entity.entity_id,
                new_state: match state {
                    FishHookState::Flying => "UNHOOKED",
                    FishHookState::HookedInEntity => "HOOKED_ENTITY",
                    FishHookState::Bobbing => "BOBBING",
                },
            }
        });
        self.fishing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state = state;
    }

    pub fn set_hooked_entity(&self, hooked: Option<&Entity>) {
        let id = hooked.map_or(0, |hooked| hooked.entity_id);
        self.hooked_entity_id.store(id, Ordering::Relaxed);
        self.entity.set_synced_data(
            tracked_data::fishing_bobber::DATA_HOOKED_ENTITY,
            hooked.map_or(0, |_| id + 1),
        );
    }
}

/// Vanilla `calculateOpenWater`.
fn calculate_open_water(world: &World, block_pos: &BlockPos) -> bool {
    let mut previous_layer = OpenWaterType::Invalid;
    for y in -1..=2 {
        let mut blocks = BlockPos::iterate(block_pos.add(-2, y, -2), block_pos.add(2, y, 2))
            .map(|pos| open_water_type(world, &pos));
        let layer = blocks.next().unwrap_or(OpenWaterType::Invalid);
        if blocks.any(|block| block != layer) {
            return false;
        }
        match layer {
            OpenWaterType::AboveWater if previous_layer == OpenWaterType::Invalid => return false,
            OpenWaterType::InsideWater if previous_layer == OpenWaterType::AboveWater => {
                return false;
            }
            OpenWaterType::Invalid => return false,
            _ => {}
        }
        previous_layer = layer;
    }
    true
}

fn open_water_type(world: &World, pos: &BlockPos) -> OpenWaterType {
    let (block, state) = world.get_block_and_state(pos);
    if state.is_air() || block == &Block::LILY_PAD {
        return OpenWaterType::AboveWater;
    }
    let (fluid, fluid_state) = world.get_fluid_and_fluid_state(pos);
    if fluid.has_tag(&tag::Fluid::MINECRAFT_WATER)
        && fluid_state.is_source
        && state.collision_shapes.is_empty()
    {
        OpenWaterType::InsideWater
    } else {
        OpenWaterType::Invalid
    }
}

impl EntityBase for FishingBobberEntity {
    fn should_bounce_on_world_border(&self) -> bool {
        true
    }

    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.owner)
    }

    fn entity_bedrock_spawn_metadata(
        &self,
    ) -> Option<pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList> {
        let mut meta =
            pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList::new();
        meta.set(
            pumpkin_protocol::bedrock::client::set_actor_data::entity_data_key::OWNER,
            pumpkin_protocol::bedrock::client::set_actor_data::MetadataValue::Int64(i64::from(
                self.owner
                    .get(&self.entity.world.load())
                    .map_or(0, |owner| owner.get_entity().entity_id),
            )),
        );
        Some(meta)
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
    fn on_hit(&self, hit: ProjectileHit) {
        match hit {
            ProjectileHit::Entity { entity, .. } => {
                self.set_hooked_entity(Some(entity.get_entity()));
            }
            ProjectileHit::Block { hit_pos, .. } => {
                let entity = &self.entity;
                let distance = (hit_pos - entity.pos.load()).length();
                let velocity = entity.velocity.load().normalize() * distance;
                entity.velocity.store(velocity);
            }
        }
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        self.process_tick(caller, server);
    }
}
