//! The weather a plugin shows to one player (Bukkit `setPlayerWeather`).

use super::player::PlayerWeather;

/// Vanilla's and Paper's change of the rain level per tick.
const LEVEL_STEP: f32 = 0.01;

/// Ticks until the state is sent once more. Plugins may send their own begin or end packet a
/// little later, which puts the client's rain level back to none or full.
const RESEND_TICKS: u8 = 10;

/// The rain a player with an own weather sees.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerRain {
    pub level: f32,
    /// Ticks until everything is sent again; 0 when nothing is due.
    resend_in: u8,
}

/// What to send to the client this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RainUpdate {
    Nothing,
    Level,
    Everything,
}

impl PlayerRain {
    /// The state right after a plugin changed the weather, from the level seen until now.
    #[must_use]
    pub const fn changed(level: f32) -> Self {
        Self {
            level,
            resend_in: RESEND_TICKS,
        }
    }

    /// Sends everything again in the next tick, after the client dropped its world.
    #[must_use]
    pub const fn resend_soon(mut self) -> Self {
        self.resend_in = 1;
        self
    }

    /// Sends everything again once late packets of a plugin have arrived.
    #[must_use]
    pub const fn resend_later(mut self) -> Self {
        self.resend_in = RESEND_TICKS;
        self
    }

    #[must_use]
    pub const fn is_idle(&self) -> bool {
        self.resend_in == 0
    }

    /// One tick towards the player's own weather, if there is one.
    pub fn tick(&mut self, weather: Option<PlayerWeather>) -> RainUpdate {
        let before = self.level;
        match weather {
            Some(PlayerWeather::Downfall) => self.level = (before + LEVEL_STEP).min(1.0),
            Some(PlayerWeather::Clear) => self.level = (before - LEVEL_STEP).max(0.0),
            None => {}
        }
        if self.resend_in > 0 {
            self.resend_in -= 1;
            if self.resend_in == 0 {
                return RainUpdate::Everything;
            }
        }
        if (before - self.level).abs() > f32::EPSILON {
            RainUpdate::Level
        } else {
            RainUpdate::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_rain_rises_and_falls_and_is_sent_once_more() {
        let mut rain = PlayerRain::changed(0.0);
        let updates: Vec<_> = (0..120)
            .map(|_| rain.tick(Some(PlayerWeather::Downfall)))
            .collect();
        assert_eq!(updates[0], RainUpdate::Level);
        assert_eq!(updates[9], RainUpdate::Everything);
        assert_eq!(updates[10], RainUpdate::Level);
        assert_eq!(updates[119], RainUpdate::Nothing);
        assert!((rain.level - 1.0).abs() < f32::EPSILON);

        rain = PlayerRain::changed(rain.level);
        for _ in 0..120 {
            rain.tick(Some(PlayerWeather::Clear));
        }
        assert!(rain.level.abs() < f32::EPSILON);
    }

    #[test]
    fn a_reset_only_sends_the_worlds_weather_again() {
        let mut rain = PlayerRain::changed(0.5);
        for _ in 0..9 {
            assert_eq!(rain.tick(None), RainUpdate::Nothing);
        }
        assert_eq!(rain.tick(None), RainUpdate::Everything);
        assert!(rain.is_idle());
        assert_eq!(rain.resend_soon().tick(None), RainUpdate::Everything);
    }
}
