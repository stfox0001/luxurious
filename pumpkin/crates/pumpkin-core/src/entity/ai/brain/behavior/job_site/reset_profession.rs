use std::sync::atomic::Ordering;

use pumpkin_data::villager::VillagerProfession;

use super::super::super::memory::{MemoryStatus, types};
use super::super::OneShot;
use crate::entity::mob::Mob;
use crate::entity::passive::villager::{VillagerData, VillagerEntity};
use crate::plugin::api::events::entity::villager_career_change::VillagerCareerChangeEvent;

#[must_use]
pub fn create() -> OneShot {
    OneShot::new(
        "ResetProfession",
        vec![(types::JOB_SITE.id(), MemoryStatus::ValueAbsent)],
        move |tick| {
            let Some(villager) = tick.mob.cast_any().downcast_ref::<VillagerEntity>() else {
                return false;
            };
            let data = *villager
                .villager_data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let profession = data.profession_enum();
            let can_be_fired =
                profession != VillagerProfession::None && profession != VillagerProfession::Nitwit;
            if can_be_fired && villager.xp.load(Ordering::Relaxed) == 0 && data.level.0 <= 1 {
                // Paper fires VillagerCareerChangeEvent(NONE, LOSING_JOB) here; it runs outside the
                // brain lock, before the next behavior, like the change itself.
                let world = tick.world.clone();
                tick.defer_with_update(
                    move |mob| lose_job(&world, mob),
                    |tick, changed| {
                        if changed {
                            tick.mob.get_mob_entity().request_refresh_brain();
                        }
                    },
                );
                true
            } else {
                false
            }
        },
    )
}

/// Paper `ResetProfession`: a cancelled event keeps the job, otherwise the villager takes the
/// profession the listeners left.
fn lose_job(world: &crate::world::World, mob: &dyn Mob) -> bool {
    let Some(villager) = mob.cast_any().downcast_ref::<VillagerEntity>() else {
        return false;
    };
    let profession = match world.plugin_event(|| {
        VillagerCareerChangeEvent::new(
            mob.get_entity().entity_id,
            VillagerProfession::None,
            "LOSING_JOB",
        )
    }) {
        Some(event) if event.cancelled => return false,
        Some(event) => event.new_profession().unwrap_or(VillagerProfession::None),
        None => VillagerProfession::None,
    };
    let data = *villager
        .villager_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    villager.set_villager_data(VillagerData::new(
        data.type_enum(),
        profession,
        data.level.0,
    ));
    true
}
