use pumpkin_macros::{Event, cancellable};

/// An event that occurs when a villager changes its profession.
///
/// Paper `CraftEventFactory.callVillagerCareerChangeEvent` from `AssignProfessionFromJobSite`
/// (`EMPLOYED`) and `ResetProfession` (`LOSING_JOB`): cancelled, nothing changes; otherwise the
/// villager takes the profession the listeners left.
#[cancellable]
#[derive(Event, Clone)]
pub struct VillagerCareerChangeEvent {
    /// The ID of the villager entity.
    pub entity_id: i32,

    /// The new profession, a registry key such as `minecraft:farmer`.
    pub profession: String,

    /// The reason for the change: `EMPLOYED` or `LOSING_JOB`.
    pub reason: String,
}

impl VillagerCareerChangeEvent {
    #[must_use]
    pub fn new(
        entity_id: i32,
        profession: pumpkin_data::villager::VillagerProfession,
        reason: &str,
    ) -> Self {
        Self {
            entity_id,
            profession: format!("minecraft:{}", profession.to_name()),
            reason: reason.to_string(),
            cancelled: false,
        }
    }

    /// The profession the listeners left, or `None` for a name that is no profession.
    #[must_use]
    pub fn new_profession(&self) -> Option<pumpkin_data::villager::VillagerProfession> {
        pumpkin_data::villager::VillagerProfession::from_name(&self.profession)
    }
}
