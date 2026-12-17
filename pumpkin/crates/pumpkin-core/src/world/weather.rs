use super::World;
use pumpkin_protocol::java::client::play::{CGameEvent, GameEvent};
use pumpkin_world::world_info::LevelData;
use rand::RngExt;

// Weather timing constants
const RAIN_DELAY_MIN: i32 = 12_000;
const RAIN_DELAY_MAX: i32 = 180_000;
const RAIN_DURATION_MIN: i32 = 12_000;
const RAIN_DURATION_MAX: i32 = 24_000;
const THUNDER_DELAY_MIN: i32 = 12_000;
const THUNDER_DELAY_MAX: i32 = 180_000;
const THUNDER_DURATION_MIN: i32 = 3_600;
const THUNDER_DURATION_MAX: i32 = 15_600;

const WEATHER_TRANSITION_SPEED: f32 = 0.01;

pub struct Weather {
    pub clear_weather_time: i32,
    pub raining: bool,
    pub rain_time: i32,
    pub thundering: bool,
    pub thunder_time: i32,

    pub rain_level: f32,
    pub old_rain_level: f32,
    pub thunder_level: f32,
    pub old_thunder_level: f32,

    pub weather_cycle_enabled: bool,
}

impl Default for Weather {
    fn default() -> Self {
        Self::new()
    }
}

impl Weather {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clear_weather_time: 0,
            raining: false,
            rain_time: 0,
            thundering: false,
            thunder_time: 0,
            rain_level: 0.0,
            old_rain_level: 0.0,
            thunder_level: 0.0,
            old_thunder_level: 0.0,
            weather_cycle_enabled: true,
        }
    }

    /// The saved weather, at full strength as after vanilla `Level.prepareWeather`.
    #[must_use]
    pub const fn from_level_info(level_info: &LevelData) -> Self {
        let mut weather = Self::new();
        weather.clear_weather_time = level_info.clear_weather_time;
        weather.rain_time = level_info.rain_time;
        weather.raining = level_info.raining;
        weather.thunder_time = level_info.thunder_time;
        weather.thundering = level_info.thundering;
        if weather.raining {
            weather.rain_level = 1.0;
            weather.old_rain_level = 1.0;
            if weather.thundering {
                weather.thunder_level = 1.0;
                weather.old_thunder_level = 1.0;
            }
        }
        weather
    }

    pub const fn write_level_info(&self, level_info: &mut LevelData) {
        level_info.clear_weather_time = self.clear_weather_time;
        level_info.rain_time = self.rain_time;
        level_info.raining = self.raining;
        level_info.thunder_time = self.thunder_time;
        level_info.thundering = self.thundering;
    }

    /// Returns the packet for the clients. Plugins may read the weather while they handle it, so it
    /// is sent after the weather is unlocked.
    #[must_use]
    pub fn set_weather_parameters(
        &mut self,
        clear_time: i32,
        rain_time: i32,
        raining: bool,
        thundering: bool,
    ) -> Option<CGameEvent> {
        let was_raining = self.raining;

        self.clear_weather_time = clear_time;
        self.rain_time = rain_time;
        self.thunder_time = rain_time;
        self.raining = raining;
        self.thundering = thundering;

        (was_raining != raining).then(|| {
            let event = if was_raining {
                GameEvent::EndRaining
            } else {
                GameEvent::BeginRaining
            };
            CGameEvent::new(event, 0.0)
        })
    }

    /// Returns the packets for the clients, see [`Self::set_weather_parameters`].
    #[must_use]
    pub fn tick_weather(&mut self, world: &World) -> [Option<CGameEvent>; 2] {
        if !world.can_have_weather() {
            return [None, None];
        }
        if self.should_advance_cycle(world) {
            self.advance_weather_cycle();
        }

        // Update visual transitions
        self.old_rain_level = self.rain_level;
        self.old_thunder_level = self.thunder_level;

        if self.raining {
            self.rain_level = (self.rain_level + WEATHER_TRANSITION_SPEED).min(1.0);
        } else {
            self.rain_level = (self.rain_level - WEATHER_TRANSITION_SPEED).max(0.0);
        }

        if self.thundering {
            self.thunder_level = (self.thunder_level + WEATHER_TRANSITION_SPEED).min(1.0);
        } else {
            self.thunder_level = (self.thunder_level - WEATHER_TRANSITION_SPEED).max(0.0);
        }

        // Broadcast level changes if needed
        [
            ((self.old_rain_level - self.rain_level).abs() > f32::EPSILON)
                .then(|| CGameEvent::new(GameEvent::RainLevelChange, self.rain_level)),
            ((self.old_thunder_level - self.thunder_level).abs() > f32::EPSILON)
                .then(|| CGameEvent::new(GameEvent::ThunderLevelChange, self.thunder_level)),
        ]
    }

    pub(super) fn should_advance_cycle(&self, world: &World) -> bool {
        self.weather_cycle_enabled && world.level_info.load().game_rules.advance_weather
    }

    fn advance_weather_cycle(&mut self) {
        // Removed async since there are no await calls
        if self.clear_weather_time > 0 {
            self.clear_weather_time -= 1;
            self.thunder_time = i32::from(!self.thundering);
            self.rain_time = i32::from(!self.raining);
            self.thundering = false;
            self.raining = false;
        } else {
            // Handle thunder timing
            if self.thunder_time > 0 {
                self.thunder_time -= 1;
                if self.thunder_time == 0 {
                    self.thundering = !self.thundering;
                }
            } else if self.thundering {
                self.thunder_time =
                    rand::rng().random_range(THUNDER_DURATION_MIN..=THUNDER_DURATION_MAX);
            } else {
                self.thunder_time = rand::rng().random_range(THUNDER_DELAY_MIN..=THUNDER_DELAY_MAX);
            }

            // Handle rain timing
            if self.rain_time > 0 {
                self.rain_time -= 1;
                if self.rain_time == 0 {
                    self.raining = !self.raining;
                }
            } else if self.raining {
                self.rain_time = rand::rng().random_range(RAIN_DURATION_MIN..=RAIN_DURATION_MAX);
            } else {
                self.rain_time = rand::rng().random_range(RAIN_DELAY_MIN..=RAIN_DELAY_MAX);
            }
        }
    }

    #[must_use]
    pub fn reset_weather_cycle(&mut self) -> Option<CGameEvent> {
        self.set_weather_parameters(0, 0, false, false)
    }
}

impl Clone for Weather {
    fn clone(&self) -> Self {
        Self {
            clear_weather_time: self.clear_weather_time,
            raining: self.raining,
            rain_time: self.rain_time,
            thundering: self.thundering,
            thunder_time: self.thunder_time,
            rain_level: self.rain_level,
            old_rain_level: self.old_rain_level,
            thunder_level: self.thunder_level,
            old_thunder_level: self.old_thunder_level,
            weather_cycle_enabled: self.weather_cycle_enabled,
        }
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::game_rules::{GameRule, GameRuleValue};

    use super::Weather;
    use crate::entity::ai::test_support::world;

    #[tokio::test]
    async fn countdowns_follow_advance_weather_rule() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let mut weather = Weather::new();
        assert!(weather.set_weather_parameters(0, 2, true, true).is_some());

        world.set_game_rule(&GameRule::AdvanceWeather, GameRuleValue::Bool(false));
        assert!(weather.tick_weather(&world).iter().all(Option::is_some));
        assert_eq!((weather.rain_time, weather.thunder_time), (2, 2));
        assert!(weather.rain_level > 0.0 && weather.thunder_level > 0.0);

        world.set_game_rule(&GameRule::AdvanceWeather, GameRuleValue::Bool(true));
        let _ = weather.tick_weather(&world);
        assert_eq!((weather.rain_time, weather.thunder_time), (1, 1));
        let _ = weather.tick_weather(&world);
        assert!(!weather.raining && !weather.thundering);

        world.level.shutdown().await;
        Ok(())
    }
}
