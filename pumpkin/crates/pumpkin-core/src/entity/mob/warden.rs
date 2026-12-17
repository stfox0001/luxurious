use std::sync::{
    Arc, Mutex, PoisonError, Weak,
    atomic::{AtomicI32, Ordering},
};

use pumpkin_data::damage::DamageType;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;

use pumpkin_data::BlockState;
use pumpkin_data::{
    effect::StatusEffect,
    entity::{EntityPose, EntityType},
    potion::Effect,
    sound::{Sound, SoundCategory},
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::effect::add_effect_to_players_around;
use crate::entity::mob::spawn::SpawnRuleLevel;
use crate::entity::{
    Entity, EntityBase,
    ai::goal::{
        Controls, Goal, look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal,
        melee_attack::MeleeAttackGoal, swim::SwimGoal, wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
};
use crate::plugin::api::events::entity::entity_target::TargetReason;

use super::warden_anger::{AngerLevel, AngerManagement, Removal, Suspect};
use crate::world::World;

const EMERGE_DURATION: i32 = 134;
const DARKNESS_DISPLAY_LIMIT: i32 = 200;
const DARKNESS_DURATION: i32 = 260;
const DARKNESS_RADIUS: f64 = 20.0;
const DARKNESS_INTERVAL: i32 = 120;

/// Vanilla `MemoryModuleType.TOUCH_COOLDOWN` of `doPush`.
const TOUCH_COOLDOWN: i32 = 20;
/// Vanilla `increaseAngerAt(entity)`.
const DEFAULT_ANGER: i32 = 35;

pub struct WardenEntity {
    pub mob_entity: MobEntity,
    emerge_ticks: Arc<AtomicI32>,
    /// Vanilla `angerManagement`.
    anger: Mutex<AngerManagement>,
    /// The suspects' entities, as vanilla's suspect list holds them: their removal reason is
    /// read after they left the world. Locked only after `anger`, never before it.
    suspect_entities: Mutex<Vec<Arc<dyn EntityBase>>>,
    /// The tick count until which the touch cooldown lasts.
    touch_cooldown_until: AtomicI32,
}

struct EmergeGoal {
    emerge_ticks: Arc<AtomicI32>,
}

impl Goal for EmergeGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        self.emerge_ticks.load(Ordering::Relaxed) > 0
    }

    fn start(&mut self, mob: &dyn Mob) {
        mob.get_mob_entity().steered().navigator().stop();
    }

    fn stop(&mut self, mob: &dyn Mob) {
        let entity = &mob.get_mob_entity().living_entity.entity;
        if entity.pose.load() == EntityPose::Emerging {
            entity.set_pose(EntityPose::Standing);
        }
    }

    fn tick(&mut self, _mob: &dyn Mob) {
        self.emerge_ticks.fetch_sub(1, Ordering::Relaxed);
    }

    fn should_run_every_tick(&self) -> bool {
        true
    }

    fn can_stop(&self) -> bool {
        false
    }

    fn controls(&self) -> Controls {
        Controls::MOVE | Controls::LOOK | Controls::JUMP | Controls::TARGET
    }
}

impl WardenEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let emerge_ticks = Arc::new(AtomicI32::new(0));
        let warden = Self {
            mob_entity,
            emerge_ticks: emerge_ticks.clone(),
            anger: Mutex::new(AngerManagement::with_random_delay(Vec::new())),
            suspect_entities: Mutex::new(Vec::new()),
            touch_cooldown_until: AtomicI32::new(i32::MIN),
        };
        let mob_arc = Arc::new(warden);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(EmergeGoal { emerge_ticks }));
            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(4, Box::new(MeleeAttackGoal::new(1.0, true)));
            goal_selector.add_goal(5, Box::new(WanderAroundGoal::new(0.5)));
            goal_selector.add_goal(
                6,
                LookAtEntityGoal::with_default(mob_weak.clone(), &EntityType::PLAYER, 8.0),
            );
            goal_selector.add_goal(7, Box::new(RandomLookAroundGoal::default()));

            // The warden attacks what it is angry at (`getEntityAngryAt`), set in
            // `custom_server_ai_step`.
        };

        mob_arc
    }

    fn anger(&self) -> std::sync::MutexGuard<'_, AngerManagement> {
        self.anger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn suspect_entities(&self) -> std::sync::MutexGuard<'_, Vec<Arc<dyn EntityBase>>> {
        self.suspect_entities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps the entity of a new suspect (vanilla keeps the `Entity` in its suspect list).
    fn remember_suspect(&self, entity: Arc<dyn EntityBase>) {
        let mut entities = self.suspect_entities();
        let id = entity.get_entity().entity_id;
        if !entities.iter().any(|e| e.get_entity().entity_id == id) {
            entities.push(entity);
        }
    }

    fn suspect_of(entity: &dyn EntityBase) -> Suspect {
        let e = entity.get_entity();
        Suspect {
            id: e.entity_id,
            uuid: e.entity_uuid,
            is_player: entity.get_player().is_some(),
        }
    }

    /// Vanilla `canTargetEntity`.
    pub fn can_target_entity(&self, target: &dyn EntityBase) -> bool {
        let own = &self.mob_entity.living_entity.entity;
        let Some(living) = target.get_living_entity() else {
            return false;
        };
        let entity = target.get_entity();
        Arc::ptr_eq(&own.world.load_full(), &entity.world.load_full())
            && target
                .get_player()
                .is_none_or(|player| !player.is_spectator() && !player.is_creative())
            && !(self as &dyn EntityBase).is_allied_to(target)
            && entity.entity_type != &EntityType::ARMOR_STAND
            && entity.entity_type != &EntityType::WARDEN
            && !entity.invulnerable.load(Ordering::Relaxed)
            && living.health.load() > 0.0
            && own
                .world
                .load()
                .worldborder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_within_bounds_aabb(&entity.bounding_box.load())
    }

    fn can_target_id(&self, id: i32) -> bool {
        let world = self.mob_entity.living_entity.entity.world.load();
        world
            .get_entity_by_id(id)
            .is_some_and(|target| self.can_target_entity(target.as_ref()))
    }

    /// Vanilla `getActiveAnger`.
    pub fn active_anger(&self) -> i32 {
        let target = self
            .mob_entity
            .get_target()
            .map(|target| target.get_entity().entity_id);
        self.anger().active_anger(target)
    }

    /// Vanilla `getAngerLevel`.
    pub fn anger_level(&self) -> AngerLevel {
        AngerLevel::by_anger(self.active_anger())
    }

    fn sync_client_anger_level(&self) {
        let anger = self.active_anger();
        self.mob_entity.living_entity.entity.set_synced_data(
            pumpkin_data::tracked_data::warden::CLIENT_ANGER_LEVEL,
            VarInt(anger),
        );
    }

    /// Vanilla `getEntityAngryAt`.
    pub fn entity_angry_at(&self) -> Option<Arc<dyn EntityBase>> {
        if !self.anger_level().is_angry() {
            return None;
        }
        let world = self.mob_entity.living_entity.entity.world.load();
        let suspect = self
            .anger()
            .top_suspect(|suspect| self.can_target_id(suspect.id))?;
        world
            .get_entity_by_id(suspect.id)
            .filter(|target| target.get_living_entity().is_some())
    }

    /// Vanilla `increaseAngerAt(entity, amount, playSound)`.
    pub fn increase_anger_at(&self, target: &dyn EntityBase, amount: i32, play_sound: bool) {
        if self.mob_entity.is_no_ai() || !self.can_target_entity(target) {
            return;
        }
        let current_target = self.mob_entity.get_target();
        let maybe_switch_target = current_target
            .as_ref()
            .is_none_or(|target| target.get_player().is_none());
        let new_anger = {
            let mut anger = self.anger();
            let new_anger = anger.increase_anger(Self::suspect_of(target), amount);
            let id = target.get_entity().entity_id;
            if let Some(entity) = self
                .mob_entity
                .living_entity
                .entity
                .world
                .load()
                .get_entity_by_id(id)
            {
                self.remember_suspect(entity);
            }
            new_anger
        };
        if target.get_player().is_some()
            && maybe_switch_target
            && AngerLevel::by_anger(new_anger).is_angry()
        {
            self.set_mob_target(None, TargetReason::Angry);
        }
        if play_sound {
            self.play_listening_sound();
        }
    }

    /// Vanilla `playListeningSound`.
    fn play_listening_sound(&self) {
        let sound = if self.anger_level() == AngerLevel::Calm {
            Sound::EntityWardenListening
        } else {
            Sound::EntityWardenListeningAngry
        };
        let pitch = {
            use rand::RngExt;
            let mut random = self.get_random();
            (random.random::<f32>() - random.random::<f32>()) * 0.2 + 1.0
        };
        self.mob_entity
            .living_entity
            .make_sound(sound, SoundCategory::Hostile, 10.0, pitch);
    }

    fn is_digging_or_emerging(&self) -> bool {
        let pose = self.mob_entity.living_entity.entity.pose.load();
        pose == EntityPose::Digging || pose == EntityPose::Emerging
    }

    /// Vanilla `angerManagement.tick` every 20 ticks with `syncClientAngerLevel`.
    fn tick_anger(&self) {
        let world = self.mob_entity.living_entity.entity.world.load();
        let find = |uuid| {
            world.get_entity_by_uuid(uuid).map(|target| {
                let suspect = Self::suspect_of(target.as_ref());
                self.remember_suspect(target);
                suspect
            })
        };
        let valid = |suspect: &Suspect| self.can_target_id(suspect.id);
        let removal = |suspect: &Suspect| {
            let reason = self
                .suspect_entities()
                .iter()
                .find(|e| e.get_entity().entity_id == suspect.id)
                .map(|e| e.get_entity().removal_reason.load());
            // Not seen as an entity (cannot happen): ask the world.
            reason.map_or_else(
                || {
                    world
                        .get_entity_by_id(suspect.id)
                        .map_or(Removal::Gone, |target| {
                            Removal::of(target.get_entity().removal_reason.load())
                        })
                },
                Removal::of,
            )
        };
        // The lock is held for the whole tick, so an `increase_anger_at` from another thread
        // waits for it instead of being lost (`find`, `valid` and `removal` never lock
        // `anger`). It is released before the sync, which locks it again.
        let mut anger = self.anger();
        anger.tick(find, valid, removal);
        self.suspect_entities()
            .retain(|e| anger.is_suspect(e.get_entity().entity_id));
        drop(anger);
        self.sync_client_anger_level();
    }

    pub fn emerge(&self) {
        let entity = &self.mob_entity.living_entity.entity;
        entity.set_pose(EntityPose::Emerging);
        self.emerge_ticks.store(EMERGE_DURATION, Ordering::Relaxed);
        entity.world.load().play_sound_fine(
            Sound::EntityWardenAgitated,
            SoundCategory::Hostile,
            &entity.pos.load(),
            5.0,
            1.0,
        );
    }

    pub fn apply_darkness_around(
        world: &World,
        position: Vector3<f64>,
        source: Option<&dyn EntityBase>,
        radius: f64,
    ) {
        let darkness = Effect {
            effect_type: &StatusEffect::DARKNESS,
            duration: DARKNESS_DURATION,
            amplifier: 0,
            ambient: false,
            show_particles: false,
            show_icon: false,
            blend: false,
        };
        add_effect_to_players_around(
            world,
            source,
            position,
            radius,
            &darkness,
            DARKNESS_DISPLAY_LIMIT,
        );
    }
}

impl Mob for WardenEntity {
    fn get_walk_target_value_in(
        &self,
        _pos: &pumpkin_util::math::position::BlockPos,
        _level: &dyn SpawnRuleLevel,
    ) -> f32 {
        0.0
    }

    fn mob_is_pushable(&self) -> bool {
        let pose = self.mob_entity.living_entity.entity.pose.load();
        pose != EntityPose::Digging
            && pose != EntityPose::Emerging
            && self.mob_entity.living_entity.is_pushable()
    }

    fn mob_play_step_sound(&self, _pos: &BlockPos, _state: &BlockState) {
        self.play_entity_sound(Sound::EntityWardenStep, 10.0, 1.0);
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    /// Vanilla `Warden.doHurtTarget`: the client plays the attack animation on this event.
    fn do_hurt_target(&self, target: &dyn EntityBase) -> bool {
        let entity = &self.mob_entity.living_entity.entity;
        entity.world.load().send_entity_status(
            entity,
            pumpkin_data::entity::EntityStatus::StartAttacking,
            pumpkin_protocol::bedrock::server::actor_event::ActorEventID::StartAttacking,
        );
        self.mob_entity.try_attack(self.get_entity(), target)
    }

    fn custom_server_ai_step(&self, _caller: &dyn EntityBase) {
        let entity = &self.mob_entity.living_entity.entity;
        let tick_count = entity.tick_count.load(Ordering::Relaxed);
        if (tick_count + entity.entity_id) % DARKNESS_INTERVAL == 0 {
            Self::apply_darkness_around(
                &entity.world.load(),
                entity.pos.load(),
                Some(self),
                DARKNESS_RADIUS,
            );
        }
        if tick_count % 20 == 0 {
            self.tick_anger();
        }
        // Vanilla's fight activity targets `getEntityAngryAt` (after its roar).
        if self.mob_entity.get_target().is_none()
            && let Some(target) = self.entity_angry_at()
        {
            self.set_mob_target(Some(target), TargetReason::Angry);
        }
    }

    /// Vanilla `hurtServer` after `super.hurtServer`: anger at the attacker, and it becomes the
    /// target if there is none and it hit directly or from within 5 blocks.
    fn post_damage_with_context(
        &self,
        _damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) {
        if self.mob_entity.is_no_ai() || self.is_digging_or_emerging() {
            return;
        }
        let Some(attacker) = cause.or(source) else {
            return;
        };
        self.increase_anger_at(attacker, AngerLevel::Angry.minimum_anger() + 20, false);
        // Vanilla `isDirect`: `causingEntity == directEntity`. A cause without a direct entity
        // is not direct.
        let direct = source
            .is_some_and(|direct| direct.get_entity().entity_id == attacker.get_entity().entity_id);
        let own = self.mob_entity.living_entity.entity.pos.load();
        let close = attacker
            .get_entity()
            .pos
            .load()
            .squared_distance_to_vec(&own)
            < 25.0;
        if self.mob_entity.get_target().is_none()
            && attacker.get_living_entity().is_some()
            && (direct || close)
            && let Some(attacker) = self
                .mob_entity
                .living_entity
                .entity
                .world
                .load()
                .get_entity_by_id(attacker.get_entity().entity_id)
        {
            self.set_mob_target(Some(attacker), TargetReason::TargetAttackedEntity);
        }
    }

    fn do_push_has_effects(&self) -> bool {
        true
    }

    /// Vanilla `doPush`: a touch angers the warden, at most once per 20 ticks.
    fn do_push(&self, entity: &Arc<dyn EntityBase>) {
        let tick_count = self
            .mob_entity
            .living_entity
            .entity
            .tick_count
            .load(Ordering::Relaxed);
        if self.mob_entity.is_no_ai()
            || tick_count < self.touch_cooldown_until.load(Ordering::Relaxed)
        {
            return;
        }
        self.touch_cooldown_until
            .store(tick_count + TOUCH_COOLDOWN, Ordering::Relaxed);
        self.increase_anger_at(entity.as_ref(), DEFAULT_ANGER, true);
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put("anger", self.anger().to_nbt());
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        let saved = nbt
            .get_compound("anger")
            .map(AngerManagement::from_nbt)
            .unwrap_or_default();
        *self.anger() = AngerManagement::with_random_delay(saved);
        self.sync_client_anger_level();
    }

    fn check_spawn_obstruction(&self, level: &dyn SpawnRuleLevel) -> bool {
        let entity = &self.mob_entity.living_entity.entity;
        let bounding_box = entity.bounding_box.load();
        !level.contains_any_liquid(bounding_box)
            && level.world().is_unobstructed(entity)
            && level.is_space_empty(bounding_box)
    }
}
