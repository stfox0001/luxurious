//! Vanilla `DragonFlightHistory`: the last 64 `(y, yRot)` samples.

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Sample {
    pub y: f64,
    pub y_rot: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct DragonFlightHistory {
    samples: [Sample; 64],
    head: i32,
}

impl Default for DragonFlightHistory {
    fn default() -> Self {
        Self {
            samples: [Sample::default(); 64],
            head: -1,
        }
    }
}

impl DragonFlightHistory {
    /// The first sample fills the whole history, as in vanilla.
    pub const fn record(&mut self, y: f64, y_rot: f32) {
        let sample = Sample { y, y_rot };
        if self.head < 0 {
            self.samples = [sample; 64];
        }
        self.head += 1;
        if self.head == 64 {
            self.head = 0;
        }
        self.samples[self.head as usize] = sample;
    }

    /// Vanilla `get(delay)`: `samples[head - delay & 63]`.
    #[must_use]
    pub const fn get(&self, delay: i32) -> Sample {
        self.samples[((self.head - delay) & 63) as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_record_fills_the_history() {
        let mut history = DragonFlightHistory::default();
        history.record(70.0, 5.0);
        for delay in 0..64 {
            assert_eq!(history.get(delay).y, 70.0);
        }
        history.record(71.0, 6.0);
        assert_eq!(history.get(0).y, 71.0);
        assert_eq!(history.get(1).y, 70.0);
        assert_eq!(history.get(63).y, 70.0);
    }
}
