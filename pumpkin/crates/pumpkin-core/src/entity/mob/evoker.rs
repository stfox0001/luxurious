use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Weak};
use uuid::Uuid;

use pumpkin_data::entity::EntityType;
use pumpkin_data::sound::Sound;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::ai::behavior::fleeing::{self, Flee};
use crate::entity::ai::behavior::hunting::{self, Hunt};
use crate::entity::ai::brain::BrainState;
use crate::entity::ai::target_match::TargetMatch;
use crate::entity::ai::target_predicate::TargetPredicate;
use crate::entity::living::LivingEntity;
use crate::entity::mob::raider::are_illager_friends;
use crate::entity::mob::spawn::EntitySpawnReason;
use crate::entity::mob::vex::VexEntity;
use crate::entity::{
    Entity, EntityBase,
    ai::goal::{
        Controls, Goal, look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal,
        swim::SwimGoal, wander_around::WanderAroundGoal,
    },
    mob::{
        Mob, MobEntity,
        patrol::{PatrolData, PatrollingMonster},
        raider::{
            self, ObtainRaidLeaderBannerGoal, PathfindToRaidGoal, Raider, RaiderCelebrationGoal,
            RaiderData, RaiderMoveThroughVillageGoal,
        },
    },
    projectile::evoker_fangs::EvokerFangsEntity,
};
use crate::plugin::api::events::entity::creature_spawn::CreatureSpawnReason;
use crate::world::game_event::GameEventContext;
use pumpkin_data::game_event::GameEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum IllagerSpell {
    None = 0,
    SummonVex = 1,
    Fangs = 2,
    Wololo = 3,
    Disappear = 4,
    Blindness = 5,
}

impl IllagerSpell {
    #[must_use]
    pub const fn from_u8(val: u8) -> Self {
        match val {
            1 => Self::SummonVex,
            2 => Self::Fangs,
            3 => Self::Wololo,
            4 => Self::Disappear,
            5 => Self::Blindness,
            _ => Self::None,
        }
    }

    /// The name of Bukkit's `Spellcaster.Spell` (Paper `CraftSpellcaster.toBukkitSpell`: same names as vanilla).
    #[must_use]
    pub const fn bukkit_name(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::SummonVex => "SUMMON_VEX",
            Self::Fangs => "FANGS",
            Self::Wololo => "WOLOLO",
            Self::Disappear => "DISAPPEAR",
            Self::Blindness => "BLINDNESS",
        }
    }
}

const EVOKER_FLEES: &[Flee] = &[
    Flee::new(2, TargetMatch::Type(&EntityType::PLAYER), 8.0, 0.6, 1.0),
    raider::flee_creaking(3, 0.6, 1.0),
];

const EVOKER_HUNTS: &[Hunt] = &[
    Hunt::new(2, TargetMatch::Type(&EntityType::PLAYER), true).forget_unseen_after(300),
    Hunt::new(3, TargetMatch::VILLAGER_LIKE, false).forget_unseen_after(300),
    Hunt::new(3, TargetMatch::Type(&EntityType::IRON_GOLEM), false),
];

pub struct EvokerEntity {
    pub mob_entity: MobEntity,
    pub raider_data: RaiderData,
    spell_casting_tick_count: AtomicI32,
    current_spell: AtomicU8,
    wololo_target_id: Arc<Mutex<Option<i32>>>,
}

impl EvokerEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let evoker = Self {
            mob_entity,
            raider_data: RaiderData::default(),
            spell_casting_tick_count: AtomicI32::new(0),
            current_spell: AtomicU8::new(IllagerSpell::None as u8),
            wololo_target_id: Arc::new(Mutex::new(None)),
        };
        let mob_arc = Arc::new(evoker);
        let mob_weak: Weak<Self> = Arc::downgrade(&mob_arc);
        let mob_interface_weak: Weak<dyn Mob> = {
            let mob_dyn: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_dyn)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(1, Box::new(EvokerCastingSpellGoal::new(mob_weak.clone())));
            goal_selector.add_goal(2, Box::new(ObtainRaidLeaderBannerGoal::new()));
            fleeing::apply(goal_selector, EVOKER_FLEES);
            goal_selector.add_goal(3, Box::new(RaiderMoveThroughVillageGoal::new(1.05)));
            goal_selector.add_goal(3, Box::new(PathfindToRaidGoal::default()));
            goal_selector.add_goal(4, Box::new(EvokerSummonSpellGoal::new(mob_weak.clone())));
            goal_selector.add_goal(5, Box::new(EvokerAttackSpellGoal::new(mob_weak.clone())));
            goal_selector.add_goal(6, Box::new(EvokerWololoSpellGoal::new(mob_weak)));
            goal_selector.add_goal(7, Box::new(RaiderCelebrationGoal));
            goal_selector.add_goal(8, Box::new(WanderAroundGoal::new(0.6)));
            goal_selector.add_goal(
                9,
                LookAtEntityGoal::with_default(mob_interface_weak, &EntityType::PLAYER, 3.0),
            );
            goal_selector.add_goal(10, Box::new(RandomLookAroundGoal::default()));

            let target_selector = &mob_arc.mob_entity.target_selector;
            target_selector.add_goal(1, raider::revenge_goal());
            hunting::apply(target_selector, &mob_arc.mob_entity, EVOKER_HUNTS);
        };

        mob_arc
    }

    pub fn is_casting_spell(&self) -> bool {
        self.spell_casting_tick_count.load(Ordering::Relaxed) > 0
    }

    pub fn set_is_casting_spell(&self, spell: IllagerSpell) {
        self.current_spell.store(spell as u8, Ordering::Relaxed);
        let entity = &self.mob_entity.living_entity.entity;
        entity.set_synced_data(
            pumpkin_data::tracked_data::evoker::SPELL_CASTING_ID,
            spell as u8 as i8,
        );
    }

    pub fn get_current_spell(&self) -> IllagerSpell {
        IllagerSpell::from_u8(self.current_spell.load(Ordering::Relaxed))
    }

    /// Paper `CraftEventFactory.handleEntitySpellCastEvent`, called by
    /// `SpellcasterIllager.SpellcasterUseSpellGoal.tick` when the warmup reaches 0: whether the spell may be cast.
    /// The spell is the goal's own (`getSpell()`), and a listener cannot change it. Fired from the goal tick like
    /// Paper; no entity, world or brain lock is held here.
    fn may_cast_spell(&self, spell: IllagerSpell) -> bool {
        let entity = &self.mob_entity.living_entity.entity;
        let world = entity.world.load_full();
        !world.cancelled_by_plugin(|| {
            crate::plugin::api::events::entity::entity_spell_cast::EntitySpellCastEvent::new(
                entity.entity_id,
                spell.bukkit_name().to_string(),
            )
        })
    }

    /// Vanilla `SpellcasterUseSpellGoal.canContinueToUse`: the target is still there and alive.
    fn has_living_target(&self) -> bool {
        self.mob_entity.get_target().is_some_and(|target| {
            target
                .get_living_entity()
                .map_or_else(|| target.get_entity().is_alive(), LivingEntity::is_alive)
        })
    }

    pub fn get_spell_casting_time(&self) -> i32 {
        self.spell_casting_tick_count.load(Ordering::Relaxed)
    }

    pub fn set_spell_casting_time(&self, ticks: i32) {
        self.spell_casting_tick_count
            .store(ticks, Ordering::Relaxed);
    }
}

impl Mob for EvokerEntity {
    fn as_patrolling_monster(&self) -> Option<&dyn PatrollingMonster> {
        Some(self)
    }

    fn as_raider(&self) -> Option<&dyn Raider> {
        Some(self)
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_raider_nbt(nbt);
        nbt.put_int("SpellTicks", self.get_spell_casting_time());
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.read_raider_nbt(nbt);
        if let Some(ticks) = nbt.get_int("SpellTicks") {
            self.set_spell_casting_time(ticks);
        }
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn mob_considers_entity_as_ally(
        &self,
        other: &dyn EntityBase,
        _brain: Option<&BrainState>,
    ) -> Option<bool> {
        let entity = self.get_entity();
        let is_ally = |other: &dyn EntityBase| {
            other.get_entity().entity_id == entity.entity_id
                || self.is_on_same_team(other)
                || are_illager_friends(entity, other)
        };
        Some(
            is_ally(other)
                || other
                    .cast_any()
                    .downcast_ref::<VexEntity>()
                    .and_then(|vex| vex.owner.get(&entity.world.load()))
                    .is_some_and(|owner| is_ally(owner.as_ref())),
        )
    }

    fn mob_tick(&self, _caller: &dyn EntityBase) {
        let ticks = self.spell_casting_tick_count.load(Ordering::Relaxed);
        if ticks > 0 {
            self.spell_casting_tick_count
                .store(ticks - 1, Ordering::Relaxed);
        }
    }
}

impl PatrollingMonster for EvokerEntity {
    fn get_patrol_data(&self) -> &PatrolData {
        &self.raider_data.patrol_data
    }
}

impl Raider for EvokerEntity {
    fn get_raider_data(&self) -> &RaiderData {
        &self.raider_data
    }

    fn get_celebrate_sound(&self) -> Sound {
        Sound::EntityEvokerCelebrate
    }
}

pub struct EvokerCastingSpellGoal {
    evoker: Weak<EvokerEntity>,
}

impl EvokerCastingSpellGoal {
    #[must_use]
    pub const fn new(evoker: Weak<EvokerEntity>) -> Self {
        Self { evoker }
    }
}

impl Goal for EvokerCastingSpellGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        let Some(evoker) = self.evoker.upgrade() else {
            return false;
        };
        evoker.is_casting_spell()
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        let Some(evoker) = self.evoker.upgrade() else {
            return false;
        };
        evoker.is_casting_spell()
    }

    fn start(&mut self, _mob: &dyn Mob) {
        if let Some(evoker) = self.evoker.upgrade() {
            evoker
                .mob_entity
                .living_entity
                .entity
                .velocity
                .store(Vector3::new(0.0, 0.0, 0.0));
        }
    }

    fn stop(&mut self, _mob: &dyn Mob) {
        if let Some(evoker) = self.evoker.upgrade() {
            evoker.set_is_casting_spell(IllagerSpell::None);
        }
    }

    fn controls(&self) -> Controls {
        Controls::MOVE | Controls::LOOK
    }
}

pub struct EvokerAttackSpellGoal {
    evoker: Weak<EvokerEntity>,
    warmup_delay: i32,
    next_attack_tick: i32,
}

impl EvokerAttackSpellGoal {
    #[must_use]
    pub const fn new(evoker: Weak<EvokerEntity>) -> Self {
        Self {
            evoker,
            warmup_delay: 0,
            next_attack_tick: 0,
        }
    }
}

impl Goal for EvokerAttackSpellGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        let Some(evoker) = self.evoker.upgrade() else {
            return false;
        };
        if evoker.is_casting_spell() {
            return false;
        }
        let entity = &evoker.mob_entity.living_entity.entity;
        if entity.tick_count.load(Ordering::Relaxed) < self.next_attack_tick {
            return false;
        }
        // Vanilla SpellcasterUseSpellGoal.canUse: `target != null && target.isAlive()`.
        evoker.has_living_target()
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        self.warmup_delay > 0
            && self
                .evoker
                .upgrade()
                .is_some_and(|evoker| evoker.has_living_target())
    }

    fn start(&mut self, _mob: &dyn Mob) {
        // Vanilla `adjustedTickDelay(getCastWarmupTime())`: the goal only ticks every other tick.
        self.warmup_delay = self.get_tick_count(20);
        if let Some(evoker) = self.evoker.upgrade() {
            evoker.set_spell_casting_time(40);
            let age = evoker
                .mob_entity
                .living_entity
                .entity
                .tick_count
                .load(Ordering::Relaxed);
            self.next_attack_tick = age + 100;
            evoker.set_is_casting_spell(IllagerSpell::Fangs);
            evoker
                .mob_entity
                .living_entity
                .entity
                .play_sound(Sound::EntityEvokerPrepareAttack);
        }
    }

    fn tick(&mut self, _mob: &dyn Mob) {
        self.warmup_delay -= 1;
        if self.warmup_delay == 0 {
            let Some(evoker) = self.evoker.upgrade() else {
                return;
            };
            // Paper: the event comes first; a cancel casts nothing and plays no cast sound.
            if !evoker.may_cast_spell(IllagerSpell::Fangs) {
                return;
            }
            let evoker_ent = &evoker.mob_entity.living_entity.entity;
            if let Some(target) = evoker.mob_entity.get_target() {
                Self::perform_spell_casting(&evoker, target.as_ref());
            }
            // Vanilla plays the cast sound after `performSpellCasting`.
            evoker_ent.play_sound(Sound::EntityEvokerCastSpell);
        }
    }
}

impl EvokerAttackSpellGoal {
    /// Vanilla `EvokerAttackSpellGoal.performSpellCasting`.
    fn perform_spell_casting(evoker: &EvokerEntity, target: &dyn EntityBase) {
        {
            let evoker_ent = &evoker.mob_entity.living_entity.entity;
            let evoker_pos = evoker_ent.pos.load();
            let target_pos = target.get_entity().pos.load();

            let dx = target_pos.x - evoker_pos.x;
            let dz = target_pos.z - evoker_pos.z;
            let angle_towards_target = (dz.atan2(dx)) as f32;

            let min_y = evoker_pos.y.min(target_pos.y);
            let dist_sq = evoker_pos.squared_distance_to_vec(&target_pos);
            let world = evoker_ent.world.load();

            if dist_sq < 81.0 {
                // Close range: concentric rings around Evoker
                for i in 0..5 {
                    let angle = angle_towards_target + (i as f32) * std::f32::consts::PI * 0.4;
                    let spawn_x = evoker_pos.x + (angle.cos() as f64) * 1.5;
                    let spawn_z = evoker_pos.z + (angle.sin() as f64) * 1.5;
                    let pos = Vector3::new(spawn_x, min_y, spawn_z);

                    let entity = Entity::from_uuid(
                        Uuid::new_v4(),
                        world.clone(),
                        pos,
                        &EntityType::EVOKER_FANGS,
                    );
                    let fangs =
                        Arc::new(EvokerFangsEntity::new(entity, 0, angle, Some(evoker_ent)));
                    world.spawn_entity(fangs);
                }

                for i in 0..8 {
                    let angle = angle_towards_target
                        + (i as f32) * std::f32::consts::PI * 2.0 / 8.0
                        + 1.256_637_1;
                    let spawn_x = evoker_pos.x + (angle.cos() as f64) * 2.5;
                    let spawn_z = evoker_pos.z + (angle.sin() as f64) * 2.5;
                    let pos = Vector3::new(spawn_x, min_y, spawn_z);

                    let entity = Entity::from_uuid(
                        Uuid::new_v4(),
                        world.clone(),
                        pos,
                        &EntityType::EVOKER_FANGS,
                    );
                    let fangs =
                        Arc::new(EvokerFangsEntity::new(entity, 3, angle, Some(evoker_ent)));
                    world.spawn_entity(fangs);
                }
            } else {
                // Long range: line of fangs towards target
                for i in 0..16 {
                    let reach = 1.25 * ((i + 1) as f64);
                    let spawn_x = evoker_pos.x + (angle_towards_target.cos() as f64) * reach;
                    let spawn_z = evoker_pos.z + (angle_towards_target.sin() as f64) * reach;
                    let pos = Vector3::new(spawn_x, min_y, spawn_z);

                    let entity = Entity::from_uuid(
                        Uuid::new_v4(),
                        world.clone(),
                        pos,
                        &EntityType::EVOKER_FANGS,
                    );
                    let fangs = Arc::new(EvokerFangsEntity::new(
                        entity,
                        i as u32,
                        angle_towards_target,
                        Some(evoker_ent),
                    ));
                    world.spawn_entity(fangs);
                }
            }
        }
    }
}

pub struct EvokerSummonSpellGoal {
    evoker: Weak<EvokerEntity>,
    warmup_delay: i32,
    next_attack_tick: i32,
}

impl EvokerSummonSpellGoal {
    #[must_use]
    pub const fn new(evoker: Weak<EvokerEntity>) -> Self {
        Self {
            evoker,
            warmup_delay: 0,
            next_attack_tick: 0,
        }
    }
}

impl Goal for EvokerSummonSpellGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        let Some(evoker) = self.evoker.upgrade() else {
            return false;
        };
        if evoker.is_casting_spell() {
            return false;
        }
        let entity = &evoker.mob_entity.living_entity.entity;
        if entity.tick_count.load(Ordering::Relaxed) < self.next_attack_tick {
            return false;
        }
        let target = evoker.mob_entity.get_target();
        if target.is_none() {
            return false;
        }

        // `getNearbyEntities(Vex.class, vexCountTargeting, ...)`: the vexes in the box that
        // `forNonCombat().range(16).ignoreLineOfSight().ignoreInvisibilityTesting()` accepts.
        let bb = entity.bounding_box.load().expand(16.0, 16.0, 16.0);
        let world = entity.world.load();
        let vex_counting = TargetPredicate::create_non_attackable()
            .set_base_max_distance(16.0)
            .ignore_visibility()
            .ignore_distance_scaling_factor();
        let vex_count = world
            .get_entities_of_type_at_box(&bb, |kind| kind == &EntityType::VEX)
            .iter()
            .filter(|vex| {
                vex_counting.test(
                    &world,
                    Some(evoker.as_ref() as &dyn EntityBase),
                    vex.as_ref(),
                )
            })
            .count();

        let max_allowed = (rand::random::<u8>() % 8 + 1) as usize;
        vex_count < max_allowed
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        self.warmup_delay > 0
            && self
                .evoker
                .upgrade()
                .is_some_and(|evoker| evoker.has_living_target())
    }

    fn start(&mut self, _mob: &dyn Mob) {
        // Vanilla `adjustedTickDelay(getCastWarmupTime())`: the goal only ticks every other tick.
        self.warmup_delay = self.get_tick_count(20);
        if let Some(evoker) = self.evoker.upgrade() {
            evoker.set_spell_casting_time(100);
            let age = evoker
                .mob_entity
                .living_entity
                .entity
                .tick_count
                .load(Ordering::Relaxed);
            self.next_attack_tick = age + 340;
            evoker.set_is_casting_spell(IllagerSpell::SummonVex);
            evoker
                .mob_entity
                .living_entity
                .entity
                .play_sound(Sound::EntityEvokerPrepareSummon);
        }
    }

    fn tick(&mut self, _mob: &dyn Mob) {
        self.warmup_delay -= 1;
        if self.warmup_delay == 0 {
            let Some(evoker) = self.evoker.upgrade() else {
                return;
            };
            if !evoker.may_cast_spell(IllagerSpell::SummonVex) {
                return;
            }
            let evoker_ent = &evoker.mob_entity.living_entity.entity;

            let world = evoker_ent.world.load();
            let evoker_pos = evoker_ent.block_pos.load();

            for _ in 0..3 {
                let pos = evoker_pos.offset(Vector3::new(
                    rand::random_range(0..5) - 2,
                    1,
                    rand::random_range(0..5) - 2,
                ));
                let vex =
                    VexEntity::new(Entity::new(world.clone(), pos.to_f64(), &EntityType::VEX));
                vex.finalize_spawn(&world, EntitySpawnReason::MobSummoned, None);
                vex.owner.set_uuid(Some(evoker_ent.entity_uuid));
                vex.set_bound_origin(Some(pos));
                vex.set_limited_life(20 * (30 + rand::random_range(0..90)));
                if let Some(team) = evoker.get_team_name() {
                    vex.get_entity().join_team(&team);
                }
                world.spawn_creature(vex, CreatureSpawnReason::Spell, None);
                world.emit_game_event_with_context(
                    GameEvent::EntityPlace.name(),
                    pos.to_centered_f64(),
                    &GameEventContext {
                        source_entity: Some(evoker.as_ref()),
                    },
                );
            }
            evoker_ent.play_sound(Sound::EntityEvokerCastSpell);
        }
    }
}

pub struct EvokerWololoSpellGoal {
    evoker: Weak<EvokerEntity>,
    warmup_delay: i32,
    next_attack_tick: i32,
}

impl EvokerWololoSpellGoal {
    #[must_use]
    pub const fn new(evoker: Weak<EvokerEntity>) -> Self {
        Self {
            evoker,
            warmup_delay: 0,
            next_attack_tick: 0,
        }
    }
}

impl Goal for EvokerWololoSpellGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        let Some(evoker) = self.evoker.upgrade() else {
            return false;
        };
        if evoker.is_casting_spell() {
            return false;
        }
        let entity = &evoker.mob_entity.living_entity.entity;
        if entity.tick_count.load(Ordering::Relaxed) < self.next_attack_tick {
            return false;
        }
        let target = evoker.mob_entity.get_target();
        if target.is_some() {
            return false;
        }

        let world = entity.world.load();
        if !world.level_info.load().game_rules.mob_griefing {
            return false;
        }
        // `getNearbyEntities(Sheep.class, wololoTargeting, ...)`: the blue sheep in the box that
        // `forNonCombat().range(16)` accepts, in section order; one of them at random.
        let bb = entity.bounding_box.load().expand(16.0, 4.0, 16.0);
        let wololo_targeting = TargetPredicate::create_non_attackable().set_base_max_distance(16.0);
        let candidates: Vec<_> = world
            .get_entities_of_type_at_box(&bb, |kind| kind == &EntityType::SHEEP)
            .into_iter()
            .filter(|cand| {
                // Blue is dye colour 11.
                cand.cast_any()
                    .downcast_ref::<crate::entity::passive::sheep::SheepEntity>()
                    .is_some_and(|sheep| sheep.get_color() == 11)
                    && wololo_targeting.test(
                        &world,
                        Some(evoker.as_ref() as &dyn EntityBase),
                        cand.as_ref(),
                    )
            })
            .collect();
        if candidates.is_empty() {
            return false;
        }
        let chosen = &candidates[rand::random_range(0..candidates.len())];
        *evoker
            .wololo_target_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(chosen.get_entity().entity_id);
        true
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        self.warmup_delay > 0
    }

    fn start(&mut self, _mob: &dyn Mob) {
        self.warmup_delay = self.get_tick_count(40);
        if let Some(evoker) = self.evoker.upgrade() {
            evoker.set_spell_casting_time(60);
            let age = evoker
                .mob_entity
                .living_entity
                .entity
                .tick_count
                .load(Ordering::Relaxed);
            self.next_attack_tick = age + 140;
            evoker.set_is_casting_spell(IllagerSpell::Wololo);
            evoker
                .mob_entity
                .living_entity
                .entity
                .play_sound(Sound::EntityEvokerPrepareWololo);
        }
    }

    fn stop(&mut self, _mob: &dyn Mob) {
        if let Some(evoker) = self.evoker.upgrade() {
            *evoker
                .wololo_target_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    fn tick(&mut self, _mob: &dyn Mob) {
        self.warmup_delay -= 1;
        if self.warmup_delay == 0 {
            let Some(evoker) = self.evoker.upgrade() else {
                return;
            };
            if !evoker.may_cast_spell(IllagerSpell::Wololo) {
                return;
            }
            let evoker_ent = &evoker.mob_entity.living_entity.entity;

            let target_id = *evoker
                .wololo_target_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(target_id) = target_id {
                let world = evoker_ent.world.load();
                let bb = evoker_ent.bounding_box.load().expand(16.0, 4.0, 16.0);
                let candidates = world.get_entities_at_box(&bb);

                for cand in candidates {
                    // Vanilla performSpellCasting: `sheep != null && sheep.isAlive()`.
                    if cand.get_entity().entity_id == target_id
                        && cand.get_living_entity().is_some_and(LivingEntity::is_alive)
                        && let Some(sheep) =
                            cand.cast_any()
                                .downcast_ref::<crate::entity::passive::sheep::SheepEntity>()
                    {
                        // Convert color to Red (14)
                        sheep.set_color(14);
                        break;
                    }
                }
            }
            evoker_ent.play_sound(Sound::EntityEvokerCastSpell);
        }
    }
}

#[cfg(test)]
mod spell_cast_event_tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    use super::{EvokerEntity, EvokerSummonSpellGoal, IllagerSpell};
    use crate::entity::Entity;
    use crate::entity::ai::goal::Goal;
    use crate::plugin::api::events::EventPriority;
    use crate::plugin::api::events::entity::creature_spawn::CreatureSpawnEvent;
    use crate::plugin::api::events::entity::entity_spell_cast::EntitySpellCastEvent;
    use crate::plugin::{BoxFuture, EventRwHandler};
    use crate::server::Server;

    #[derive(Default)]
    struct Spells {
        seen: Mutex<Vec<(i32, String)>>,
        cancel: bool,
        /// Shared with [`Spawns`]: the order of spell and spawn events.
        order: Arc<Mutex<Vec<&'static str>>>,
    }

    impl EventRwHandler<EntitySpellCastEvent> for Spells {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut EntitySpellCastEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((event.entity_id, event.spell.clone()));
                self.order
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push("spell");
                // A listener cannot change the spell in Paper; Pumpkin must ignore this too.
                event.spell = "WOLOLO".into();
                event.cancelled = self.cancel;
            })
        }
    }

    #[derive(Default)]
    struct Spawns(Mutex<Vec<String>>, Arc<Mutex<Vec<&'static str>>>);

    impl EventRwHandler<CreatureSpawnEvent> for Spawns {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut CreatureSpawnEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(format!("{} {}", event.entity_type, event.spawn_reason));
                self.1
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push("spawn");
                // Keep the vexes out of the world, only the casting is checked.
                event.cancelled = true;
            })
        }
    }

    /// Runs one summon-vex cast (warmup 20 ticks); returns the spell events after each tick and the spawns.
    async fn summon_vex(
        cancel: bool,
    ) -> (Vec<Vec<(i32, String)>>, Vec<String>, i32, Vec<&'static str>) {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let order = Arc::new(Mutex::new(Vec::new()));
        let spells = Arc::new(Spells {
            cancel,
            order: order.clone(),
            ..Spells::default()
        });
        let spawns = Arc::new(Spawns(Mutex::default(), order.clone()));
        server
            .plugin_manager
            .register_blocking::<EntitySpellCastEvent, _>(
                spells.clone(),
                EventPriority::Normal,
                None,
            );
        server
            .plugin_manager
            .register_blocking::<CreatureSpawnEvent, _>(
                spawns.clone(),
                EventPriority::Normal,
                None,
            );
        let evoker = EvokerEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::EVOKER,
        ));
        let id = evoker.mob_entity.living_entity.entity.entity_id;
        let mut goal = EvokerSummonSpellGoal::new(Arc::downgrade(&evoker));
        goal.start(evoker.as_ref());
        assert_eq!(evoker.get_current_spell(), IllagerSpell::SummonVex);
        let mut per_tick = Vec::new();
        for _ in 0..25 {
            goal.tick(evoker.as_ref());
            per_tick.push(std::mem::take(
                &mut *spells.seen.lock().unwrap_or_else(PoisonError::into_inner),
            ));
        }
        let spawned = std::mem::take(&mut *spawns.0.lock().unwrap_or_else(PoisonError::into_inner));
        server.shutdown().await;
        let order = std::mem::take(&mut *order.lock().unwrap_or_else(PoisonError::into_inner));
        (per_tick, spawned, id, order)
    }

    /// Paper `SpellcasterUseSpellGoal.tick`: one `EntitySpellCastEvent(caster, SUMMON_VEX)` when the warmup reaches
    /// 0 (the 10th goal tick: `adjustedTickDelay(20)`, the goal ticks every other game tick), then the spell
    /// (three vexes, `CreatureSpawnEvent` reason SPELL).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_spell_event_comes_when_the_warmup_ends_and_the_spell_follows() {
        let (per_tick, spawned, id, order) = summon_vex(false).await;
        // Event first, then the spell's spawns (SpellcasterIllager.java:209-219).
        assert_eq!(order, ["spell", "spawn", "spawn", "spawn"]);
        for (tick, seen) in per_tick.iter().enumerate() {
            if tick == 9 {
                assert_eq!(seen, &vec![(id, "SUMMON_VEX".to_string())]);
            } else {
                assert!(seen.is_empty(), "tick {tick}: {seen:?}");
            }
        }
        assert_eq!(spawned.len(), 3, "{spawned:?}");
        assert!(
            spawned.iter().all(|s| s.ends_with("vex spell")),
            "{spawned:?}"
        );
    }

    /// A cancelled `EntitySpellCastEvent` casts nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_spell_is_not_cast() {
        let (per_tick, spawned, id, order) = summon_vex(true).await;
        assert_eq!(order, ["spell"]);
        assert_eq!(per_tick.concat(), vec![(id, "SUMMON_VEX".to_string())]);
        assert!(spawned.is_empty(), "{spawned:?}");
    }

    #[test]
    fn spells_have_bukkit_names() {
        for (spell, name) in [
            (IllagerSpell::None, "NONE"),
            (IllagerSpell::SummonVex, "SUMMON_VEX"),
            (IllagerSpell::Fangs, "FANGS"),
            (IllagerSpell::Wololo, "WOLOLO"),
            (IllagerSpell::Disappear, "DISAPPEAR"),
            (IllagerSpell::Blindness, "BLINDNESS"),
        ] {
            assert_eq!(spell.bukkit_name(), name);
        }
    }
}
