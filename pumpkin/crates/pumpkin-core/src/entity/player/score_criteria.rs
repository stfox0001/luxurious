use super::Player;
use super::experience;
use super::statistics::{StatisticCategory, scoreboard_criterion};
use crate::entity::EntityBase;
use crate::world::scoreboard::Scoreboard;
use pumpkin_data::attributes::Attributes;
use std::sync::atomic::Ordering;

/// The values the scoreboard last got from a player. Vanilla `ServerPlayer.lastRecorded…`.
#[derive(Default)]
pub struct RecordedScores([Option<i32>; 6]);

const RECORDED_CRITERIA: [&str; 6] = ["health", "food", "air", "armor", "xp", "level"];

impl Player {
    fn with_objectives(
        &self,
        criterion: &str,
        change: impl Fn(&mut Scoreboard, &crate::world::World, &str),
    ) {
        let world = self.world();
        let lock = || {
            world
                .scoreboard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let mut scoreboard = lock();
        let objectives = scoreboard.objectives_with_criterion(criterion);
        let mut wants_name = false;
        for objective in &objectives {
            change(&mut scoreboard, &world, objective);
            wants_name |= scoreboard
                .get_objective(objective)
                .is_some_and(|objective| objective.display_auto_update);
        }
        drop(scoreboard);
        if wants_name {
            let name = self.get_display_name();
            let mut scoreboard = lock();
            for objective in &objectives {
                scoreboard.auto_update_display(&world, &self.gameprofile.name, objective, &name);
            }
        }
    }

    pub(crate) fn add_criterion_score(&self, criterion: &str, amount: i32) {
        self.add_score_of(&self.gameprofile.name, criterion, amount);
    }

    fn add_score_of(&self, holder: &str, criterion: &str, amount: i32) {
        self.with_objectives(criterion, |scoreboard, world, objective| {
            scoreboard.add_score(world, holder, objective, amount);
        });
    }

    fn follows_statistics(&self) -> bool {
        self.world()
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_statistic_objective()
    }

    /// Adds to the objectives that count a statistic.
    pub(super) fn add_stat_score(&self, category: StatisticCategory, stat: i32, amount: i32) {
        if self.follows_statistics()
            && let Some(criterion) = scoreboard_criterion(category, stat)
        {
            self.add_criterion_score(&criterion, amount);
        }
    }

    /// Vanilla `ServerPlayer.resetStat`.
    pub(crate) fn reset_stat(&self, category: StatisticCategory, stat: i32) {
        self.set_stat(category, stat, 0);
        if self.follows_statistics()
            && let Some(criterion) = scoreboard_criterion(category, stat)
        {
            self.with_objectives(&criterion, |scoreboard, world, objective| {
                scoreboard.remove_score(world, &self.gameprofile.name, objective);
            });
        }
    }

    /// Tells the scoreboard about values that changed since the last tick.
    pub(super) fn record_scores(&self) {
        let level = self.experience_level.load(Ordering::Relaxed);
        let values = [
            (self.living_entity.health.load() + self.living_entity.get_absorption()).ceil() as i32,
            i32::from(self.hunger_manager.level.load()),
            self.breath_manager.air_supply.load(Ordering::Relaxed),
            self.living_entity
                .get_attribute_value(&Attributes::ARMOR)
                .floor() as i32,
            experience::points_to_level(level) + self.experience_points.load(Ordering::Relaxed),
            level,
        ];
        let mut recorded = self
            .recorded_scores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (index, value) in values.into_iter().enumerate() {
            if recorded.0[index].replace(value) != Some(value) {
                self.with_objectives(RECORDED_CRITERIA[index], |scoreboard, world, objective| {
                    scoreboard.set_score_value(
                        world,
                        self.gameprofile.name.clone(),
                        objective,
                        value,
                    );
                });
            }
        }
    }

    /// Counts the kill of `victim` for the objectives that follow kills. Vanilla
    /// `ServerPlayer.awardKillScore`.
    pub(crate) fn add_kill_scores(&self, victim: &dyn EntityBase) {
        self.add_criterion_score("totalKillCount", 1);
        let victim_player = victim.get_player();
        let victim_name = victim_player.map_or_else(
            || victim.get_entity().entity_uuid.to_string(),
            |player| player.gameprofile.name.clone(),
        );
        if victim_player.is_some() {
            self.add_criterion_score("playerKillCount", 1);
        }
        let team_color = |name: &str| {
            self.world()
                .scoreboard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_entity_team(name)
                .and_then(|team| team.color)
                .map(|color| color.name())
        };
        if let Some(color) = team_color(&victim_name) {
            self.add_criterion_score(&format!("teamkill.{color}"), 1);
        }
        if let Some(color) = team_color(&self.gameprofile.name) {
            self.add_score_of(&victim_name, &format!("killedByTeam.{color}"), 1);
        }
    }
}
