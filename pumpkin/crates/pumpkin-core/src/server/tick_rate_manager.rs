use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use crossbeam::atomic::AtomicCell;
use pumpkin_data::translation;
use pumpkin_protocol::java::client::play::{CTickingState, CTickingStep};
use pumpkin_util::text::TextComponent;

use crate::command::CommandSender;
use crate::entity::player::Player;
use crate::server::Server;
const NANOSECONDS_PER_SECOND: i64 = 1_000_000_000;
/// Vanilla `TickRateManager.MIN_TICKRATE`.
const MIN_TICKRATE: f32 = 1.0;
/// Vanilla `TickCommand.MAX_TICKRATE`. Without this, `nanoseconds_per_tick` could truncates to 0.
const MAX_TICKRATE: f32 = 10000.0;

/// NaN falls back to the minimum.
const fn clamp_tickrate(rate: f32) -> f32 {
    if rate.is_nan() {
        return MIN_TICKRATE;
    }
    rate.clamp(MIN_TICKRATE, MAX_TICKRATE)
}

fn nanoseconds_for_rate(rate: f32) -> i64 {
    (NANOSECONDS_PER_SECOND as f64 / f64::from(rate)) as i64
}

/// `/tick step N` as one value, so a loop never sees a new budget with an old epoch: the epoch
/// in the high half and the step budget in the low half.
const fn pack_step(epoch: u32, budget: i32) -> u64 {
    ((epoch as u64) << 32) | (budget as u32 as u64)
}

const fn unpack_step(step: u64) -> (u32, i32) {
    ((step >> 32) as u32, step as u32 as i32)
}

/// What one tick loop has done of the current `/tick step` and whether its current tick runs
/// the game. Only its own loop writes it.
#[derive(Default)]
pub struct LoopStepState {
    epoch_seen: AtomicU32,
    steps_done: AtomicI32,
    run_game_elements: AtomicBool,
}

impl LoopStepState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            run_game_elements: AtomicBool::new(true),
            ..Self::default()
        }
    }

    pub fn runs_normally(&self) -> bool {
        self.run_game_elements.load(Ordering::Relaxed)
    }

    /// The state of a loop split off from `parent` (a new region): it goes on with the
    /// parent's count, so the split does not run steps again.
    #[must_use]
    pub fn split_from(parent: &Self) -> Self {
        Self {
            epoch_seen: AtomicU32::new(parent.epoch_seen.load(Ordering::Relaxed)),
            steps_done: AtomicI32::new(parent.steps_done.load(Ordering::Relaxed)),
            run_game_elements: AtomicBool::new(parent.runs_normally()),
        }
    }
}

/// The global part (rate, freeze, step budget, sprint) is written by commands. Each tick loop
/// keeps its own [`LoopStepState`]; today there is one loop, the `Server-Ticker`.
pub struct ServerTickRateManager {
    tickrate: AtomicCell<f32>,
    nanoseconds_per_tick: AtomicI64,
    /// See [`pack_step`].
    step: AtomicU64,
    is_frozen: AtomicBool,
    main_loop: LoopStepState,

    // Sprinting state
    remaining_sprint_ticks: AtomicI64,
    sprint_tick_start_time: AtomicCell<Instant>,
    sprint_time_spend: AtomicI64,
    scheduled_current_sprint_ticks: AtomicI64,
    previous_is_frozen: AtomicBool,
}

impl ServerTickRateManager {
    #[must_use]
    pub fn new(tickrate: f32) -> Self {
        let tickrate = clamp_tickrate(tickrate);
        Self {
            tickrate: AtomicCell::new(tickrate),
            nanoseconds_per_tick: AtomicI64::new(nanoseconds_for_rate(tickrate)),
            step: AtomicU64::new(pack_step(0, 0)),
            is_frozen: AtomicBool::new(false),
            main_loop: LoopStepState::new(),
            remaining_sprint_ticks: AtomicI64::new(0),
            sprint_tick_start_time: AtomicCell::new(Instant::now()),
            sprint_time_spend: AtomicI64::new(0),
            scheduled_current_sprint_ticks: AtomicI64::new(0),
            previous_is_frozen: AtomicBool::new(false),
        }
    }
}

impl ServerTickRateManager {
    /// The start of a tick of the `Server-Ticker`.
    pub fn tick(&self) {
        self.loop_tick(&self.main_loop);
    }

    /// The start of a tick of the loop that owns `state`: whether it runs the game, and one
    /// step of a `/tick step` used up.
    pub fn loop_tick(&self, state: &LoopStepState) {
        let frozen_ticks = self.steps_left(state);
        let run_game = !self.is_frozen.load(Ordering::Relaxed) || frozen_ticks > 0;
        state.run_game_elements.store(run_game, Ordering::Relaxed);

        if frozen_ticks > 0 {
            state.steps_done.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Steps of the current `/tick step` that the loop of `state` still has to run. A new
    /// step command starts its count again.
    fn steps_left(&self, state: &LoopStepState) -> i32 {
        let (epoch, budget) = unpack_step(self.step.load(Ordering::Acquire));
        if state.epoch_seen.load(Ordering::Relaxed) != epoch {
            state.epoch_seen.store(epoch, Ordering::Relaxed);
            state.steps_done.store(0, Ordering::Relaxed);
        }
        (budget - state.steps_done.load(Ordering::Relaxed)).max(0)
    }

    /// Steps the `Server-Ticker` still has to run, without starting a tick.
    fn main_steps_left(&self) -> i32 {
        let (epoch, budget) = unpack_step(self.step.load(Ordering::Acquire));
        let state = &self.main_loop;
        if state.epoch_seen.load(Ordering::Relaxed) == epoch {
            (budget - state.steps_done.load(Ordering::Relaxed)).max(0)
        } else {
            budget.max(0)
        }
    }

    /// A new step budget for every loop.
    fn set_step_budget(&self, ticks: i32) {
        // One update, so two commands at once get two epochs.
        let _ = self
            .step
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |step| {
                let (epoch, _) = unpack_step(step);
                Some(pack_step(epoch.wrapping_add(1), ticks))
            });
    }

    // Getters
    pub fn tickrate(&self) -> f32 {
        self.tickrate.load()
    }

    pub fn nanoseconds_per_tick(&self) -> i64 {
        self.nanoseconds_per_tick.load(Ordering::Relaxed)
    }

    pub fn is_frozen(&self) -> bool {
        self.is_frozen.load(Ordering::Relaxed)
    }

    /// Whether the current tick of the `Server-Ticker` runs the game.
    pub fn runs_normally(&self) -> bool {
        self.main_loop.runs_normally()
    }

    pub fn runs_game_elements(&self) -> bool {
        self.runs_normally() || self.is_sprinting()
    }

    pub fn is_sprinting(&self) -> bool {
        self.remaining_sprint_ticks.load(Ordering::Relaxed) > 0
    }

    pub fn is_stepping_forward(&self) -> bool {
        self.main_steps_left() > 0
    }

    pub fn set_tick_rate(&self, server: &Server, rate: f32) {
        let rate = clamp_tickrate(rate);
        self.tickrate.store(rate);
        self.nanoseconds_per_tick
            .store(nanoseconds_for_rate(rate), Ordering::Relaxed);
        // server.on_tick_rate_changed(); // Might need this hook if autosave interval depends on it
        self.update_state_to_clients(server);
    }

    pub fn set_frozen(&self, server: &Server, frozen: bool) {
        self.is_frozen.store(frozen, Ordering::Relaxed);
        self.update_state_to_clients(server);
    }

    pub fn step_game_if_paused(&self, server: &Server, ticks: i32) -> bool {
        if !self.is_frozen() {
            return false;
        }
        self.set_step_budget(ticks);
        self.update_step_ticks(server);
        true
    }

    pub fn stop_stepping(&self, server: &Server) -> bool {
        if self.is_stepping_forward() {
            self.set_step_budget(0);
            self.update_step_ticks(server);
            true
        } else {
            false
        }
    }

    pub fn request_game_to_sprint(&self, server: &Server, ticks: i64) -> bool {
        let was_sprinting = self.is_sprinting();
        self.sprint_time_spend.store(0, Ordering::Relaxed);
        self.scheduled_current_sprint_ticks
            .store(ticks, Ordering::Relaxed);
        self.remaining_sprint_ticks.store(ticks, Ordering::Relaxed);
        self.previous_is_frozen
            .store(self.is_frozen(), Ordering::Relaxed);
        self.set_frozen(server, false);
        was_sprinting
    }

    pub fn stop_sprinting(&self, server: &Arc<Server>) -> bool {
        if self.is_sprinting() {
            self.finish_tick_sprint(server);
            true
        } else {
            false
        }
    }

    /// Records the start time of a sprint tick's workload.
    pub fn start_sprint_tick_work(&self) {
        self.sprint_tick_start_time.store(Instant::now());
    }

    /// Records the time spent on the sprint tick's work and decrements the remaining sprint ticks.
    /// Returns `true` if the sprint has just finished.
    pub fn end_sprint_tick_work(&self) -> bool {
        let spent = Instant::now().duration_since(self.sprint_tick_start_time.load());
        self.sprint_time_spend
            .fetch_add(spent.as_nanos() as i64, Ordering::Relaxed);

        // fetch_sub returns the *previous* value. If it was 1, it is now 0, and the sprint is over.
        self.remaining_sprint_ticks.fetch_sub(1, Ordering::Relaxed) == 1
    }

    pub fn finish_tick_sprint(&self, server: &Arc<Server>) {
        let completed_ticks = self.scheduled_current_sprint_ticks.load(Ordering::Relaxed)
            - self.remaining_sprint_ticks.load(Ordering::Relaxed);
        let spent_millis =
            self.sprint_time_spend.load(Ordering::Relaxed).max(1) as f64 / 1_000_000.0;
        let ticks_per_second = (1000 * completed_ticks) as f64 / spent_millis;
        let millis_per_tick = if completed_ticks == 0 {
            self.nanoseconds_per_tick() as f64 / 1_000_000.0
        } else {
            spent_millis / completed_ticks as f64
        };
        CommandSender::Console.into_source(server).send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_TICK_SPRINT_REPORT,
                translation::java::COMMANDS_TICK_SPRINT_REPORT,
                [
                    TextComponent::text((ticks_per_second as i32).to_string()),
                    TextComponent::text(format!("{millis_per_tick:.2}")),
                ],
            ),
            true,
        );

        // Reset state after sending the report
        self.scheduled_current_sprint_ticks
            .store(0, Ordering::Relaxed);
        self.sprint_time_spend.store(0, Ordering::Relaxed);
        self.remaining_sprint_ticks.store(0, Ordering::Relaxed);
        self.set_frozen(server, self.previous_is_frozen.load(Ordering::Relaxed));
        // server.on_tick_rate_changed();
    }

    fn update_state_to_clients(&self, server: &Server) {
        server.broadcast_packet_all(&CTickingState::new(
            self.tickrate.load(),
            self.is_frozen.load(Ordering::Relaxed),
        ));
    }

    fn update_step_ticks(&self, server: &Server) {
        server.broadcast_packet_all(&CTickingStep::new(self.main_steps_left().into()));
    }
    pub async fn update_joining_player(&self, player: &Player) {
        if player.client.java_version() >= pumpkin_util::version::JavaMinecraftVersion::V_1_20_3 {
            player
                .send_client_packet(&CTickingState::new(self.tickrate(), self.is_frozen()))
                .await;
            player
                .send_client_packet(&CTickingStep::new(self.main_steps_left().into()))
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LoopStepState, MAX_TICKRATE, MIN_TICKRATE, ServerTickRateManager, clamp_tickrate,
        nanoseconds_for_rate,
    };

    /// `step_game_if_paused` and `stop_stepping` without the packets they send.
    fn step(manager: &ServerTickRateManager, ticks: i32) {
        manager
            .is_frozen
            .store(true, std::sync::atomic::Ordering::Relaxed);
        manager.set_step_budget(ticks);
    }

    #[test]
    fn a_step_runs_exactly_that_many_ticks() {
        let manager = ServerTickRateManager::new(20.0);
        manager.tick();
        assert!(manager.runs_normally() && !manager.is_stepping_forward());

        step(&manager, 3);
        assert!(manager.is_stepping_forward());
        let mut ran = 0;
        for _ in 0..10 {
            manager.tick();
            ran += i32::from(manager.runs_normally());
        }
        assert_eq!(ran, 3);
        assert!(!manager.is_stepping_forward());

        // A new step while one runs starts the count again; stopping ends it.
        step(&manager, 5);
        manager.tick();
        step(&manager, 2);
        manager.tick();
        manager.tick();
        manager.tick();
        assert!(!manager.runs_normally());
        step(&manager, 4);
        manager.tick();
        manager.set_step_budget(0);
        manager.tick();
        assert!(!manager.runs_normally() && !manager.is_stepping_forward());

        manager
            .is_frozen
            .store(false, std::sync::atomic::Ordering::Relaxed);
        manager.tick();
        assert!(manager.runs_normally());
    }

    #[test]
    fn every_loop_gets_the_whole_step() {
        let manager = ServerTickRateManager::new(20.0);
        let other = LoopStepState::new();
        step(&manager, 2);
        for _ in 0..4 {
            manager.tick();
            manager.loop_tick(&other);
        }
        // The main loop's count is not shared: both ran two ticks.
        assert!(!manager.runs_normally() && !other.runs_normally());
        // A loop split off after the step does not run it again.
        let split = LoopStepState::split_from(&other);
        manager.loop_tick(&split);
        assert!(!split.runs_normally());
        // Split in the middle of a step: it runs only what is left.
        step(&manager, 2);
        manager.loop_tick(&other);
        let split = LoopStepState::split_from(&other);
        let mut ran = 0;
        for _ in 0..4 {
            manager.loop_tick(&split);
            ran += i32::from(split.runs_normally());
        }
        assert_eq!(ran, 1);
    }

    #[test]
    fn clamp_tickrate_rejects_nan() {
        assert_eq!(clamp_tickrate(f32::NAN), MIN_TICKRATE);
        // NaN would cast to a 0ns tick.
        assert!(nanoseconds_for_rate(clamp_tickrate(f32::NAN)) > 0);
    }

    #[test]
    fn clamp_tickrate_bounds_finite_rates() {
        assert_eq!(clamp_tickrate(0.0), MIN_TICKRATE);
        assert_eq!(clamp_tickrate(-5.0), MIN_TICKRATE);
        assert_eq!(clamp_tickrate(f32::NEG_INFINITY), MIN_TICKRATE);
        assert_eq!(clamp_tickrate(f32::INFINITY), MAX_TICKRATE);
        assert_eq!(clamp_tickrate(20.0), 20.0);
    }
}
