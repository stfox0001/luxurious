use std::{collections::BTreeMap, sync::Mutex};

use pumpkin_util::math::position::BlockPos;
use rustc_hash::FxHashSet;

use crate::tick::{OrderedTick, ScheduledTick};

pub struct ChunkTickScheduler<T> {
    inner: Mutex<Option<Box<ChunkTickSchedulerInner<T>>>>,
}

struct ChunkTickSchedulerInner<T> {
    /// Ticks this chunk has run; a tick is due in the step with its number in `tick_queue`.
    next_step: i64,
    tick_queue: BTreeMap<i64, Vec<OrderedTick<T>>>,
    queued_ticks: FxHashSet<(BlockPos, T)>,
}

impl<T> Default for ChunkTickSchedulerInner<T> {
    fn default() -> Self {
        Self {
            next_step: 0,
            tick_queue: BTreeMap::new(),
            queued_ticks: FxHashSet::default(),
        }
    }
}

impl<'a, T: std::hash::Hash + Eq> ChunkTickScheduler<&'a T> {
    pub fn step_tick(&self) -> Vec<OrderedTick<&'a T>> {
        let mut inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(inner) = inner_guard.as_mut() else {
            return Vec::new();
        };

        let step = inner.next_step;
        inner.next_step += 1;
        let res = inner.tick_queue.remove(&step).unwrap_or_default();

        for next_tick in &res {
            inner
                .queued_ticks
                .remove(&(next_tick.position, next_tick.value));
        }
        if inner.queued_ticks.is_empty() {
            *inner_guard = None;
        }
        res
    }

    /// A delay of 1 (or less) runs in the next step, like `ScheduledTick.triggerTick`, which is
    /// compared with a game time that the next tick has already advanced.
    pub fn schedule_tick(&self, tick: &ScheduledTick<&'a T>, sub_tick_order: u64) {
        let mut inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = inner_guard.get_or_insert_default();

        if inner.queued_ticks.insert((tick.position, tick.value)) {
            let step = inner.next_step + i64::from(tick.delay.max(1)) - 1;
            inner.tick_queue.entry(step).or_default().push(OrderedTick {
                priority: tick.priority,
                sub_tick_order,
                position: tick.position,
                value: tick.value,
            });
        }
    }

    pub fn is_scheduled(&self, pos: BlockPos, value: &T) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|inner| inner.queued_ticks.contains(&(pos, value)))
    }

    pub fn clear_area(&self, min: &BlockPos, max: &BlockPos) {
        let mut inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(inner) = inner_guard.as_mut() else {
            return;
        };

        let contains = |position: &BlockPos| {
            position.0.x >= min.0.x
                && position.0.x < max.0.x
                && position.0.y >= min.0.y
                && position.0.y < max.0.y
                && position.0.z >= min.0.z
                && position.0.z < max.0.z
        };

        inner.tick_queue.retain(|_, queue| {
            queue.retain(|tick| !contains(&tick.position));
            !queue.is_empty()
        });
        inner
            .queued_ticks
            .retain(|(position, _)| !contains(position));
        let became_empty = inner.queued_ticks.is_empty();

        if became_empty {
            *inner_guard = None;
        }
    }

    pub fn has_ticks(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|inner| !inner.queued_ticks.is_empty())
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<ScheduledTick<&'a T>> {
        let inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(inner) = inner_guard.as_ref() else {
            return Vec::new();
        };

        let mut res = Vec::with_capacity(inner.queued_ticks.len());
        for (step, ticks) in &inner.tick_queue {
            let mut ticks: Vec<_> = ticks.iter().collect();
            ticks.sort_unstable();
            res.extend(ticks.into_iter().map(|tick| ScheduledTick {
                delay: i32::try_from(step - inner.next_step + 1).unwrap_or(i32::MAX),
                priority: tick.priority,
                position: tick.position,
                value: tick.value,
            }));
        }
        res
    }
}

impl<'a, T: std::hash::Hash + Eq + 'static> FromIterator<ScheduledTick<&'a T>>
    for ChunkTickScheduler<&'a T>
{
    fn from_iter<I: IntoIterator<Item = ScheduledTick<&'a T>>>(iter: I) -> Self {
        let scheduler = Self::default();
        let mut ticks: Vec<_> = iter.into_iter().collect();
        // Overdue ticks all run in the first step, the longest overdue first.
        ticks.sort_by_key(|tick| tick.delay.min(1));
        for (order, tick) in (0..).zip(&ticks) {
            scheduler.schedule_tick(tick, order);
        }
        scheduler
    }
}

impl<T> Default for ChunkTickScheduler<T> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tick::TickPriority;

    fn tick(x: i32, delay: i32) -> ScheduledTick<&'static u8> {
        ScheduledTick {
            delay,
            priority: TickPriority::Normal,
            position: BlockPos::new(x, 0, 0),
            value: &0,
        }
    }

    #[test]
    fn a_tick_runs_after_its_delay() {
        let scheduler = ChunkTickScheduler::default();
        scheduler.schedule_tick(&tick(0, 2), 0);
        assert!(scheduler.step_tick().is_empty());
        assert_eq!(scheduler.to_vec()[0].delay, 1);
        assert_eq!(scheduler.step_tick().len(), 1);
        assert!(!scheduler.has_ticks());
    }

    #[test]
    fn overdue_ticks_run_first() {
        let ticks = [tick(0, 1), tick(1, -1), tick(2, 2), tick(3, -20)];
        let scheduler = ChunkTickScheduler::from_iter(ticks);
        let mut first = scheduler.step_tick();
        first.sort();
        let order: Vec<_> = first.iter().map(|tick| tick.position.0.x).collect();
        assert_eq!(order, [3, 1, 0]);
        assert_eq!(scheduler.step_tick().len(), 1);
    }

    #[test]
    fn long_delays_survive_saving() {
        let scheduler = ChunkTickScheduler::default();
        scheduler.schedule_tick(&tick(0, 12_000), 0);
        scheduler.step_tick();
        let loaded = ChunkTickScheduler::from_iter(scheduler.to_vec());
        for _ in 0..11_998 {
            assert!(loaded.step_tick().is_empty());
        }
        assert_eq!(loaded.step_tick().len(), 1);
    }
}
