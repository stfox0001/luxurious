use std::sync::atomic::AtomicI32;

use pumpkin_util::math::vector3::Vector3;

use crate::entity::ai::goal::{Controls, Goal};
use crate::entity::ai::pathfinder::NavigatorGoal;
use crate::entity::ai::util::default_random_pos;
use crate::entity::mob::Mob;

pub struct PathfindToRaidGoal {
    recruitment_tick: AtomicI32,
    speed_modifier: f64,
}

impl Default for PathfindToRaidGoal {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl PathfindToRaidGoal {
    #[must_use]
    pub const fn new(speed_modifier: f64) -> Self {
        Self {
            recruitment_tick: AtomicI32::new(0),
            speed_modifier,
        }
    }
}

impl PathfindToRaidGoal {
    /// An active raid that is still running, with the raider outside a village.
    fn raid_is_calling(mob: &dyn Mob) -> bool {
        let Some(raider) = mob.as_raider() else {
            return false;
        };
        if !raider.has_active_raid() {
            return false;
        }
        let Some(raid_id) = raider.get_raider_data().raid_id.load() else {
            return false;
        };

        let pos = mob.get_entity().block_pos.load();
        let world = mob.get_entity().world.load();
        {
            let raids = world
                .raids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(raid) = raids.get(raid_id) else {
                return false;
            };
            if raid.is_over() {
                return false;
            }
        }

        !world.is_village(&pos)
    }
}

impl Goal for PathfindToRaidGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        mob.get_mob_entity().get_target().is_none()
            && !mob.get_entity().has_passengers()
            && Self::raid_is_calling(mob)
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        // Keep pathing to the raid even once a target appears.
        Self::raid_is_calling(mob)
    }

    fn controls(&self) -> Controls {
        Controls::MOVE
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(raider) = mob.as_raider() else {
            return;
        };

        let Some(raid_id) = raider.get_raider_data().raid_id.load() else {
            return;
        };

        let entity = mob.get_entity();
        let world = entity.world.load();
        let current_age = entity.tick_count.load(std::sync::atomic::Ordering::Relaxed);

        let raid_center = {
            let raids = world
                .raids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(raid) = raids.get(raid_id) else {
                return;
            };
            if raid.is_over() {
                return;
            }
            raid.center
        };

        // Periodic recruitment of nearby raiders
        let next_recruit = self
            .recruitment_tick
            .load(std::sync::atomic::Ordering::Relaxed);
        if current_age >= next_recruit {
            self.recruitment_tick
                .store(current_age + 20, std::sync::atomic::Ordering::Relaxed);

            let bb = entity.bounding_box.load().expand(16.0, 16.0, 16.0);
            // Vanilla `recruitNearby`: `!hasActiveRaid() && Raids.canJoinRaid(raider)`, and each
            // joins the raid (`joinRaid(level, getGroupsSpawned(), raider, null, true)`).
            let recruits: Vec<_> = world
                .get_entities_at_box(&bb)
                .into_iter()
                .filter(|cand| {
                    cand.get_entity().entity_id != entity.entity_id
                        && cand.get_mob().and_then(|m| m.as_raider()).is_some_and(|r| {
                            !r.has_active_raid()
                                && r.can_join_raid()
                                && r.get_mob_entity().living_entity.health.load() > 0.0
                                && r.get_mob_entity()
                                    .living_entity
                                    .no_action_time
                                    .load(std::sync::atomic::Ordering::Relaxed)
                                    <= 2400
                        })
                })
                .collect();
            if !recruits.is_empty() {
                let mut raids = world
                    .raids
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(raid) = raids.get_mut(raid_id)
                    && raid.is_active()
                {
                    for cand in &recruits {
                        if let Some(cand_mob) = cand.get_mob() {
                            raid.join_raid_existing(&world, cand_mob);
                        }
                    }
                }
            }
        }

        // Pathfind towards raid center if idle
        let is_idle = mob.is_navigator_idle();

        if is_idle {
            let raid_center = Vector3::new(
                f64::from(raid_center.0.x) + 0.5,
                f64::from(raid_center.0.y),
                f64::from(raid_center.0.z) + 0.5,
            );
            if let Some(dest) = default_random_pos::get_pos_towards(
                mob,
                15,
                4,
                raid_center,
                std::f64::consts::FRAC_PI_2,
            ) {
                mob.get_mob_entity()
                    .steered()
                    .navigator()
                    .set_progress(NavigatorGoal::new(
                        mob.get_entity().pos.load(),
                        dest,
                        self.speed_modifier,
                    ));
            }
        }
    }
}
