use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Weak};

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::Sound;
use pumpkin_nbt::compound::NbtCompound;

use crate::entity::ai::behavior::fleeing::{self, Flee};
use crate::entity::ai::behavior::hunting::{self, Hunt};
use crate::entity::ai::target_match::TargetMatch;
use crate::entity::living::LivingEntity;
use crate::entity::mob::equipment::RegionalDifficulty;
use crate::entity::mob::evoker::IllagerSpell;
use crate::entity::mob::spawn::{EntitySpawnReason, SpawnGroupData};
use crate::entity::{
    Entity, EntityBase,
    ai::goal::{
        Controls, Goal, bow_attack::BowAttackGoal, look_at_entity::LookAtEntityGoal,
        swim::SwimGoal, wander_around::WanderAroundGoal,
    },
    mob::{
        Mob, MobEntity,
        patrol::{LongDistancePatrolGoal, PatrolData, PatrollingMonster},
        raider::{
            self, ObtainRaidLeaderBannerGoal, PathfindToRaidGoal, Raider, RaiderCelebrationGoal,
            RaiderData, RaiderMoveThroughVillageGoal,
        },
    },
};
use crate::world::World;

/// Vanilla `Illusioner.registerGoals`: `AvoidEntityGoal<>(this, Creaking.class, 8.0F, 1.0, 1.2)` at 3.
const ILLUSIONER_FLEES: &[Flee] = &[raider::flee_creaking(3, 1.0, 1.2)];

const ILLUSIONER_HUNTS: &[Hunt] = &[
    Hunt::new(2, TargetMatch::Type(&EntityType::PLAYER), true).forget_unseen_after(300),
    Hunt::new(3, TargetMatch::VILLAGER_LIKE, false).forget_unseen_after(300),
    Hunt::new(3, TargetMatch::Type(&EntityType::IRON_GOLEM), false).forget_unseen_after(300),
];

/// Vanilla `Illusioner` (a `SpellcasterIllager`, the only one besides the evoker).
pub struct IllusionerEntity {
    pub mob_entity: MobEntity,
    pub raider_data: RaiderData,
    /// Vanilla `SpellcasterIllager.spellCastingTickCount` (saved as `SpellTicks`).
    spell_casting_tick_count: AtomicI32,
    /// Vanilla `SpellcasterIllager.currentSpell`.
    current_spell: AtomicU8,
}

impl IllusionerEntity {
    #[must_use]
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let illusioner = Self {
            mob_entity,
            raider_data: RaiderData::default(),
            spell_casting_tick_count: AtomicI32::new(0),
            current_spell: AtomicU8::new(IllagerSpell::None as u8),
        };
        let mob_arc = Arc::new(illusioner);
        let mob_self: Weak<Self> = Arc::downgrade(&mob_arc);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            // Registration order of vanilla: PatrollingMonster, Raider, then Illusioner.registerGoals.
            goal_selector.add_goal(4, Box::new(LongDistancePatrolGoal::new(0.7, 0.595)));
            goal_selector.add_goal(1, Box::new(ObtainRaidLeaderBannerGoal::new()));
            goal_selector.add_goal(3, Box::new(PathfindToRaidGoal::default()));
            goal_selector.add_goal(4, Box::new(RaiderMoveThroughVillageGoal::new(1.05)));
            goal_selector.add_goal(5, Box::new(RaiderCelebrationGoal));
            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(
                1,
                Box::new(SpellcasterCastingSpellGoal::new(mob_self.clone())),
            );
            fleeing::apply(goal_selector, ILLUSIONER_FLEES);
            goal_selector.add_goal(
                4,
                Box::new(IllusionerSpellGoal::new(
                    mob_self.clone(),
                    IllusionerSpell::Mirror,
                )),
            );
            goal_selector.add_goal(
                5,
                Box::new(IllusionerSpellGoal::new(
                    mob_self,
                    IllusionerSpell::Blindness,
                )),
            );
            // `new RangedBowAttackGoal<>(this, 0.5, 20, 15.0F)`: no skeleton, so no weapon reassessing.
            goal_selector.add_goal(6, Box::new(BowAttackGoal::fixed_interval(0.5, 20, 15.0)));
            goal_selector.add_goal(8, Box::new(WanderAroundGoal::new(0.6)));
            goal_selector.add_goal(
                9,
                Box::new(LookAtEntityGoal::new(
                    mob_weak.clone(),
                    &EntityType::PLAYER,
                    3.0,
                    1.0,
                    false,
                )),
            );
            goal_selector.add_goal(
                10,
                Box::new(LookAtEntityGoal::matching(
                    mob_weak,
                    TargetMatch::Mob,
                    8.0,
                    0.02,
                    false,
                )),
            );

            let target_selector = &mob_arc.mob_entity.target_selector;
            target_selector.add_goal(1, raider::revenge_goal());
            hunting::apply(target_selector, &mob_arc.mob_entity, ILLUSIONER_HUNTS);
        };

        mob_arc
    }

    /// Vanilla `SpellcasterIllager.isCastingSpell` (server side).
    pub fn is_casting_spell(&self) -> bool {
        self.spell_casting_tick_count.load(Ordering::Relaxed) > 0
    }

    /// Vanilla `SpellcasterIllager.setIsCastingSpell`: the synced spell id drives the client's spell particles
    /// (`SpellcasterIllager.tick` on the client) and the arm pose.
    pub fn set_is_casting_spell(&self, spell: IllagerSpell) {
        self.current_spell.store(spell as u8, Ordering::Relaxed);
        self.mob_entity.living_entity.entity.set_synced_data(
            pumpkin_data::tracked_data::illusioner::SPELL_CASTING_ID,
            spell as u8 as i8,
        );
    }

    pub fn get_current_spell(&self) -> IllagerSpell {
        IllagerSpell::from_u8(self.current_spell.load(Ordering::Relaxed))
    }

    pub fn get_spell_casting_time(&self) -> i32 {
        self.spell_casting_tick_count.load(Ordering::Relaxed)
    }

    pub fn set_spell_casting_time(&self, ticks: i32) {
        self.spell_casting_tick_count
            .store(ticks, Ordering::Relaxed);
    }

    /// Paper `CraftEventFactory.handleEntitySpellCastEvent`, called by `SpellcasterUseSpellGoal.tick`
    /// (SpellcasterIllager.java:212): whether the goal's spell may be cast. The spell cannot be changed by a
    /// listener. Fired from the goal tick; no entity, world or brain lock is held here.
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

    /// `target != null && target.isAlive()` of `SpellcasterUseSpellGoal.canUse`/`canContinueToUse`.
    fn living_target(&self) -> Option<Arc<dyn EntityBase>> {
        self.mob_entity.get_target().filter(|target| {
            target
                .get_living_entity()
                .map_or_else(|| target.get_entity().is_alive(), LivingEntity::is_alive)
        })
    }
}

impl Mob for IllusionerEntity {
    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn as_patrolling_monster(&self) -> Option<&dyn PatrollingMonster> {
        Some(self)
    }

    fn as_raider(&self) -> Option<&dyn Raider> {
        Some(self)
    }

    /// Vanilla `Illusioner.finalizeSpawn`: a bow in the main hand, then `super.finalizeSpawn`.
    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        self.mob_entity
            .set_item_slot(&EquipmentSlot::MAIN_HAND, ItemStack::new(1, &Item::BOW));
        self.finalize_patrol_spawn(reason);
        self.default_finalize_spawn(world, group_data)
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_raider_nbt(nbt);
        nbt.put_int("SpellTicks", self.get_spell_casting_time());
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.read_raider_nbt(nbt);
        self.set_spell_casting_time(nbt.get_int("SpellTicks").unwrap_or(0));
    }

    /// Vanilla `SpellcasterIllager.customServerAiStep`: the casting time runs down after the goals.
    fn custom_server_ai_step(&self, _caller: &dyn EntityBase) {
        let ticks = self.spell_casting_tick_count.load(Ordering::Relaxed);
        if ticks > 0 {
            self.spell_casting_tick_count
                .store(ticks - 1, Ordering::Relaxed);
        }
    }
}

impl PatrollingMonster for IllusionerEntity {
    fn get_patrol_data(&self) -> &PatrolData {
        &self.raider_data.patrol_data
    }
}

impl Raider for IllusionerEntity {
    fn get_raider_data(&self) -> &RaiderData {
        &self.raider_data
    }

    /// Vanilla `Illusioner.getCelebrateSound`.
    fn get_celebrate_sound(&self) -> Sound {
        Sound::EntityIllusionerAmbient
    }
}

/// Vanilla `SpellcasterIllager.SpellcasterCastingSpellGoal`: stands still and looks at the target while a spell
/// is being cast.
pub struct SpellcasterCastingSpellGoal {
    caster: Weak<IllusionerEntity>,
}

impl SpellcasterCastingSpellGoal {
    #[must_use]
    pub const fn new(caster: Weak<IllusionerEntity>) -> Self {
        Self { caster }
    }
}

impl Goal for SpellcasterCastingSpellGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        self.caster
            .upgrade()
            .is_some_and(|caster| caster.get_spell_casting_time() > 0)
    }

    fn start(&mut self, mob: &dyn Mob) {
        mob.get_mob_entity().steered().navigator().stop();
    }

    fn stop(&mut self, _mob: &dyn Mob) {
        if let Some(caster) = self.caster.upgrade() {
            caster.set_is_casting_spell(IllagerSpell::None);
        }
    }

    fn tick(&mut self, mob: &dyn Mob) {
        // `getLookControl().setLookAt(getTarget(), getMaxHeadYRot(), getMaxHeadXRot())`.
        if let Some(target) = mob.get_mob_entity().get_target() {
            let max_yaw = mob.get_max_head_rotation();
            let max_pitch = mob.get_max_look_pitch_change();
            mob.get_mob_entity()
                .look_control
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .look_at_entity_with_range(&target, max_yaw, max_pitch);
        }
    }

    fn controls(&self) -> Controls {
        Controls::MOVE | Controls::LOOK
    }
}

/// The two `SpellcasterUseSpellGoal`s of vanilla `Illusioner`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IllusionerSpell {
    /// `IllusionerMirrorSpellGoal`: DISAPPEAR, invisibility for 1200 ticks.
    Mirror,
    /// `IllusionerBlindnessSpellGoal`: BLINDNESS, 400 ticks on the target, once per target id.
    Blindness,
}

impl IllusionerSpell {
    const fn spell(self) -> IllagerSpell {
        match self {
            Self::Mirror => IllagerSpell::Disappear,
            Self::Blindness => IllagerSpell::Blindness,
        }
    }

    /// `getCastingTime`: 20 for both.
    #[allow(clippy::unused_self)]
    const fn casting_time(self) -> i32 {
        20
    }

    /// `getCastingInterval`.
    const fn casting_interval(self) -> i32 {
        match self {
            Self::Mirror => 340,
            Self::Blindness => 180,
        }
    }

    /// `getSpellPrepareSound`.
    const fn prepare_sound(self) -> Sound {
        match self {
            Self::Mirror => Sound::EntityIllusionerPrepareMirror,
            Self::Blindness => Sound::EntityIllusionerPrepareBlindness,
        }
    }
}

/// Vanilla `SpellcasterIllager.SpellcasterUseSpellGoal` with the illusioner's two spells.
pub struct IllusionerSpellGoal {
    caster: Weak<IllusionerEntity>,
    kind: IllusionerSpell,
    attack_warmup_delay: i32,
    next_attack_tick_count: i32,
    /// `IllusionerBlindnessSpellGoal.lastTargetId` (a Java `int`, so 0 until the first cast).
    last_target_id: i32,
}

impl IllusionerSpellGoal {
    #[must_use]
    pub const fn new(caster: Weak<IllusionerEntity>, kind: IllusionerSpell) -> Self {
        Self {
            caster,
            kind,
            attack_warmup_delay: 0,
            next_attack_tick_count: 0,
            last_target_id: 0,
        }
    }

    /// The spell's own part of `canUse`, after `super.canUse()`.
    fn spell_can_use(&self, caster: &IllusionerEntity, target: &Arc<dyn EntityBase>) -> bool {
        match self.kind {
            // Illusioner.java:264
            IllusionerSpell::Mirror => !caster
                .mob_entity
                .living_entity
                .has_effect(&StatusEffect::INVISIBILITY),
            // Illusioner.java:220-223: a new target, and a local difficulty above NORMAL (2.0).
            IllusionerSpell::Blindness => {
                if target.get_entity().entity_id == self.last_target_id {
                    return false;
                }
                let entity = &caster.mob_entity.living_entity.entity;
                let world = entity.world.load_full();
                RegionalDifficulty::at(&world, entity.block_pos.load().to_f64())
                    .effective_difficulty
                    > 2.0
            }
        }
    }

    /// `performSpellCasting`.
    fn perform_spell_casting(&self, caster: &IllusionerEntity) {
        match self.kind {
            // `addEffect(new MobEffectInstance(MobEffects.INVISIBILITY, 1200), Cause.ILLUSION)`, no source.
            IllusionerSpell::Mirror => {
                caster.mob_entity.living_entity.add_effect_for(
                    plain_effect(&StatusEffect::INVISIBILITY, 1200),
                    None,
                    "ILLUSION",
                );
            }
            // `getTarget().addEffect(new MobEffectInstance(MobEffects.BLINDNESS, 400), this, Cause.ATTACK)`.
            IllusionerSpell::Blindness => {
                if let Some(target) = caster.mob_entity.get_target()
                    && let Some(living) = target.get_living_entity()
                {
                    living.add_effect_for(
                        plain_effect(&StatusEffect::BLINDNESS, 400),
                        Some(caster),
                        "ATTACK",
                    );
                }
            }
        }
    }
}

/// `new MobEffectInstance(effect, duration)`: amplifier 0, not ambient, visible, with icon.
const fn plain_effect(effect_type: &'static StatusEffect, duration: i32) -> Effect {
    Effect {
        effect_type,
        duration,
        amplifier: 0,
        ambient: false,
        show_particles: true,
        show_icon: true,
        blend: false,
    }
}

impl Goal for IllusionerSpellGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        let Some(caster) = self.caster.upgrade() else {
            return false;
        };
        // SpellcasterIllager.java:182-186
        let Some(target) = caster.living_target() else {
            return false;
        };
        if caster.is_casting_spell()
            || caster
                .mob_entity
                .living_entity
                .entity
                .tick_count
                .load(Ordering::Relaxed)
                < self.next_attack_tick_count
        {
            return false;
        }
        self.spell_can_use(&caster, &target)
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        // SpellcasterIllager.java:191-192
        self.attack_warmup_delay > 0
            && self
                .caster
                .upgrade()
                .is_some_and(|caster| caster.living_target().is_some())
    }

    fn start(&mut self, mob: &dyn Mob) {
        let Some(caster) = self.caster.upgrade() else {
            return;
        };
        // SpellcasterIllager.java:197-205: `adjustedTickDelay(getCastWarmupTime())`, the goal ticks every other
        // game tick.
        self.attack_warmup_delay = self.get_tick_count(20);
        caster.set_spell_casting_time(self.kind.casting_time());
        self.next_attack_tick_count = caster
            .mob_entity
            .living_entity
            .entity
            .tick_count
            .load(Ordering::Relaxed)
            + self.kind.casting_interval();
        mob.play_entity_sound(self.kind.prepare_sound(), 1.0, 1.0);
        caster.set_is_casting_spell(self.kind.spell());
        // Illusioner.java:229-232
        if self.kind == IllusionerSpell::Blindness
            && let Some(target) = caster.mob_entity.get_target()
        {
            self.last_target_id = target.get_entity().entity_id;
        }
    }

    fn tick(&mut self, mob: &dyn Mob) {
        // SpellcasterIllager.java:209-218: the event, then the spell, then the cast sound.
        self.attack_warmup_delay -= 1;
        if self.attack_warmup_delay == 0 {
            let Some(caster) = self.caster.upgrade() else {
                return;
            };
            if !caster.may_cast_spell(self.kind.spell()) {
                return;
            }
            self.perform_spell_casting(&caster);
            mob.play_entity_sound(Sound::EntityIllusionerCastSpell, 1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod spell_cast_event_tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::effect::StatusEffect;
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::Difficulty;
    use pumpkin_util::math::vector3::Vector3;

    use super::{IllusionerEntity, IllusionerSpell, IllusionerSpellGoal};
    use crate::entity::ai::goal::Goal;
    use crate::entity::mob::evoker::IllagerSpell;
    use crate::entity::mob::zombie::zombie::ZombieEntity;
    use crate::entity::{Entity, EntityBase};
    use crate::plugin::api::events::EventPriority;
    use crate::plugin::api::events::entity::entity_spell_cast::EntitySpellCastEvent;
    use crate::plugin::{BoxFuture, EventRwHandler};
    use crate::server::Server;

    #[derive(Default)]
    struct Spells {
        seen: Mutex<Vec<(i32, String)>>,
        cancel: bool,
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
                // Paper ignores a changed spell; so must Pumpkin.
                event.spell = "FANGS".into();
                event.cancelled = self.cancel;
            })
        }
    }

    struct Cast {
        per_tick: Vec<Vec<(i32, String)>>,
        id: i32,
        invisible: bool,
        target_blind: bool,
        spell_while_casting: IllagerSpell,
        can_restart: bool,
        /// (duration, amplifier) of the effect the spell gave.
        effect: Option<(i32, u8)>,
        /// Without the spell's own block (invisible / same target): `can_start` one tick before
        /// the casting interval ends, and at its end.
        interval: (bool, bool),
        /// Blindness only, on Hard after the interval: `can_start` for the same target, then for
        /// another one.
        retarget: (bool, bool),
    }

    /// Starts `kind` against a zombie target and ticks the goal 15 times.
    #[expect(clippy::too_many_lines)]
    async fn cast(kind: IllusionerSpell, cancel: bool) -> Cast {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let spells = Arc::new(Spells {
            cancel,
            ..Spells::default()
        });
        server
            .plugin_manager
            .register_blocking::<EntitySpellCastEvent, _>(
                spells.clone(),
                EventPriority::Normal,
                None,
            );
        let illusioner = IllusionerEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::ILLUSIONER,
        ));
        let target = ZombieEntity::new(Entity::new(
            world.clone(),
            Vector3::new(3.5, 64.0, 0.5),
            &EntityType::ZOMBIE,
        ));
        let target_dyn: Arc<dyn EntityBase> = target.clone();
        illusioner.mob_entity.set_target(Some(target_dyn));
        let id = illusioner.mob_entity.living_entity.entity.entity_id;
        let mut goal = IllusionerSpellGoal::new(Arc::downgrade(&illusioner), kind);
        // The blindness difficulty gate is tested separately; here the cast itself is checked.
        if kind != IllusionerSpell::Blindness {
            assert!(goal.can_start(illusioner.as_ref()));
        }
        goal.start(illusioner.as_ref());
        let spell_while_casting = illusioner.get_current_spell();
        assert_eq!(illusioner.get_spell_casting_time(), 20);
        let mut per_tick = Vec::new();
        for _ in 0..15 {
            goal.tick(illusioner.as_ref());
            per_tick.push(std::mem::take(
                &mut *spells.seen.lock().unwrap_or_else(PoisonError::into_inner),
            ));
        }
        let invisible = illusioner
            .mob_entity
            .living_entity
            .has_effect(&StatusEffect::INVISIBILITY);
        let target_blind = target
            .get_living_entity()
            .expect("living")
            .has_effect(&StatusEffect::BLINDNESS);
        let effect = if kind == IllusionerSpell::Mirror {
            illusioner
                .mob_entity
                .living_entity
                .get_effect(&StatusEffect::INVISIBILITY)
        } else {
            target
                .get_living_entity()
                .expect("living")
                .get_effect(&StatusEffect::BLINDNESS)
        }
        .map(|effect| (effect.duration, effect.amplifier));
        // The casting time ran out: the interval still blocks a new cast.
        illusioner.set_spell_casting_time(0);
        let can_restart = goal.can_start(illusioner.as_ref());

        // SpellcasterIllager.java:186,199: `tickCount < nextAttackTickCount` blocks on its own.
        let tick_count = &illusioner.mob_entity.living_entity.entity.tick_count;
        let interval = kind.casting_interval();
        illusioner
            .mob_entity
            .living_entity
            .remove_effect(&StatusEffect::INVISIBILITY);
        let mut retarget = (false, false);
        let interval_checks = if kind == IllusionerSpell::Mirror {
            tick_count.store(interval - 1, std::sync::atomic::Ordering::Relaxed);
            let before = goal.can_start(illusioner.as_ref());
            tick_count.store(interval, std::sync::atomic::Ordering::Relaxed);
            (before, goal.can_start(illusioner.as_ref()))
        } else {
            // Illusioner.java:219-233: past the interval and on Hard, only `lastTargetId` blocks.
            world.set_difficulty(Difficulty::Hard);
            tick_count.store(interval, std::sync::atomic::Ordering::Relaxed);
            let same = goal.can_start(illusioner.as_ref());
            let other = ZombieEntity::new(Entity::new(
                world.clone(),
                Vector3::new(-2.5, 64.0, 0.5),
                &EntityType::ZOMBIE,
            ));
            // The mob may hold its target weakly: keep it alive while asking.
            let other_dyn: Arc<dyn EntityBase> = other.clone();
            illusioner.mob_entity.set_target(Some(other_dyn));
            retarget = (same, goal.can_start(illusioner.as_ref()));
            drop(other);
            (false, true)
        };
        server.shutdown().await;
        Cast {
            per_tick,
            id,
            invisible,
            target_blind,
            spell_while_casting,
            can_restart,
            effect,
            interval: interval_checks,
            retarget,
        }
    }

    /// Paper `SpellcasterUseSpellGoal.tick`: one `EntitySpellCastEvent(illusioner, DISAPPEAR)` on the 10th goal
    /// tick (`adjustedTickDelay(20)`), then the invisibility (1200 ticks).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_mirror_spell_fires_disappear_then_turns_invisible() {
        let cast = cast(IllusionerSpell::Mirror, false).await;
        assert_eq!(cast.spell_while_casting, IllagerSpell::Disappear);
        for (tick, seen) in cast.per_tick.iter().enumerate() {
            if tick == 9 {
                assert_eq!(seen, &vec![(cast.id, "DISAPPEAR".to_string())]);
            } else {
                assert!(seen.is_empty(), "tick {tick}: {seen:?}");
            }
        }
        assert!(cast.invisible);
        assert!(!cast.can_restart, "the casting interval (340) must block");
        // Illusioner.java:279: INVISIBILITY 1200, amplifier 0.
        assert_eq!(cast.effect, Some((1200, 0)));
        assert_eq!(
            cast.interval,
            (false, true),
            "visible again: blocked until tickCount reaches 340, then free"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_mirror_spell_leaves_the_illusioner_visible() {
        let cast = cast(IllusionerSpell::Mirror, true).await;
        assert_eq!(
            cast.per_tick.concat(),
            vec![(cast.id, "DISAPPEAR".to_string())]
        );
        assert!(!cast.invisible);
    }

    /// `IllusionerBlindnessSpellGoal`: BLINDNESS on the target, and never twice on the same target id.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_blindness_spell_fires_blindness_then_blinds_the_target() {
        let cast = cast(IllusionerSpell::Blindness, false).await;
        assert_eq!(cast.spell_while_casting, IllagerSpell::Blindness);
        assert_eq!(
            cast.per_tick.concat(),
            vec![(cast.id, "BLINDNESS".to_string())]
        );
        assert_eq!(cast.per_tick[9].len(), 1);
        assert!(cast.target_blind);
        assert!(!cast.can_restart);
        // Illusioner.java:247: BLINDNESS 400, amplifier 0.
        assert_eq!(cast.effect, Some((400, 0)));
        assert_eq!(
            cast.retarget,
            (false, true),
            "never twice on the same target id, but on another one"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_blindness_spell_does_not_blind() {
        let cast = cast(IllusionerSpell::Blindness, true).await;
        assert_eq!(
            cast.per_tick.concat(),
            vec![(cast.id, "BLINDNESS".to_string())]
        );
        assert!(!cast.target_blind);
    }

    /// Illusioner.java:223: the blindness spell needs a local difficulty above NORMAL (2.0): never on Easy (at
    /// most 1.5), always on Hard (at least 2.25); the mirror spell has no such gate.
    #[tokio::test(flavor = "multi_thread")]
    async fn blindness_needs_a_hard_local_difficulty() {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let illusioner = IllusionerEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::ILLUSIONER,
        ));
        let target = ZombieEntity::new(Entity::new(
            world.clone(),
            Vector3::new(3.5, 64.0, 0.5),
            &EntityType::ZOMBIE,
        ));
        let target_dyn: Arc<dyn EntityBase> = target.clone();
        illusioner.mob_entity.set_target(Some(target_dyn));
        let mut blindness =
            IllusionerSpellGoal::new(Arc::downgrade(&illusioner), IllusionerSpell::Blindness);
        world.set_difficulty(Difficulty::Easy);
        assert!(!blindness.can_start(illusioner.as_ref()));
        world.set_difficulty(Difficulty::Hard);
        assert!(blindness.can_start(illusioner.as_ref()));
        world.set_difficulty(Difficulty::Easy);
        let mut mirror =
            IllusionerSpellGoal::new(Arc::downgrade(&illusioner), IllusionerSpell::Mirror);
        assert!(mirror.can_start(illusioner.as_ref()));
        server.shutdown().await;
    }
}
