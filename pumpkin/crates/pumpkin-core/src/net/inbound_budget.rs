use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The time the players of one region (or world) tick may together spend on inbound packets
/// before each of them is held to the normal number of packets.
#[derive(Debug, Default)]
pub struct InboundBudget {
    spent_nanos: AtomicU64,
}

impl InboundBudget {
    const TIME: Duration = Duration::from_millis(5);

    pub fn spend(&self, time: Duration) {
        let nanos = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX / 2);
        self.spent_nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    #[must_use]
    pub fn has_time_left(&self) -> bool {
        u128::from(self.spent_nanos.load(Ordering::Relaxed)) < Self::TIME.as_nanos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn players_share_the_time() {
        let budget = InboundBudget::default();
        for _ in 0..4 {
            budget.spend(Duration::from_millis(1));
            assert!(budget.has_time_left());
        }
        budget.spend(Duration::from_millis(1));
        assert!(!budget.has_time_left());
    }
}
