use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use tracing::warn;

use crate::data::datapack::DatapackManager;
use crate::server::Server;

#[derive(Default)]
struct Events {
    /// The functions by their time and the order in which they were scheduled.
    queue: BTreeMap<(i64, u64), String>,
    last_sequence: u64,
}

impl Events {
    fn schedule(&mut self, id: String, time: i64) {
        if self
            .queue
            .range((time, 0)..=(time, u64::MAX))
            .any(|(_, event)| *event == id)
        {
            return;
        }
        self.last_sequence += 1;
        self.queue.insert((time, self.last_sequence), id);
    }

    fn remove(&mut self, id: &str) -> usize {
        let before = self.queue.len();
        self.queue.retain(|_, event| event != id);
        before - self.queue.len()
    }
}

/// Vanilla's `TimerQueue`: the functions, and the tags as `#id`, that run at a game time.
#[derive(Default)]
pub struct ScheduledFunctionQueue {
    events: Mutex<Events>,
}

impl ScheduledFunctionQueue {
    pub const FILE: &str = "scheduled_events.dat";

    /// Schedules a function unless it already is for that time. With `replace`, its other
    /// events are removed.
    pub fn schedule(&self, id: String, time: i64, replace: bool) {
        let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        if replace {
            events.remove(&id);
        }
        events.schedule(id, time);
    }

    /// Removes the events of a function and returns how many there were.
    pub fn remove(&self, id: &str) -> usize {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }

    #[must_use]
    pub fn get_event_ids(&self) -> Vec<String> {
        let events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ids: Vec<String> = events.queue.values().cloned().collect();
        ids.sort();
        ids.dedup();
        ids
    }

    fn pop_due(&self, time: i64) -> Option<String> {
        let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = events.queue.first_entry()?;
        (entry.key().0 <= time).then(|| entry.remove())
    }

    /// Runs what is due. A function that no longer exists is skipped.
    pub fn tick(&self, server: &Arc<Server>, time: i64) {
        while let Some(id) = self.pop_due(time) {
            let _ = DatapackManager::execute_function_from_console(server, &id);
        }
    }

    #[must_use]
    pub fn from_nbt(data: &NbtCompound) -> Self {
        let mut events = Events::default();
        for event in data.get_list("events").into_iter().flatten() {
            let event = event.extract_compound();
            if let Some(event) = event
                && let Some(time) = event.get_long("trigger_time")
                && let Some(id) = event.get_string("id")
            {
                events.schedule(id.to_owned(), time);
            } else {
                warn!("Skipped a scheduled event that cannot be read");
            }
        }
        Self {
            events: Mutex::new(events),
        }
    }

    pub fn write_nbt(&self, data: &mut NbtCompound) {
        let events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let list = events.queue.iter().map(|((time, _), id)| {
            let (kind, function) = id
                .strip_prefix('#')
                .map_or(("minecraft:function", id.as_str()), |tag| {
                    ("minecraft:function_tag", tag)
                });
            let mut callback = NbtCompound::new();
            callback.put_string("type", kind.to_owned());
            callback.put_string("id", function.to_owned());
            let mut event = NbtCompound::new();
            event.put_long("trigger_time", *time);
            event.put_string("id", id.clone());
            event.put_compound("callback", callback);
            NbtTag::Compound(event)
        });
        data.put_list("events", list.collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_run_in_order_and_are_saved() {
        let queue = ScheduledFunctionQueue::default();
        queue.schedule("a:late".to_owned(), 9, false);
        queue.schedule("a:z".to_owned(), 5, false);
        queue.schedule("#a:a".to_owned(), 5, false);
        queue.schedule("a:z".to_owned(), 5, false);
        queue.schedule("a:z".to_owned(), 7, false);
        assert_eq!(queue.get_event_ids(), ["#a:a", "a:late", "a:z"]);

        let mut data = NbtCompound::new();
        queue.write_nbt(&mut data);
        let queue = ScheduledFunctionQueue::from_nbt(&data);
        assert_eq!(queue.pop_due(4), None);
        assert_eq!(queue.pop_due(5).as_deref(), Some("a:z"));
        assert_eq!(queue.pop_due(5).as_deref(), Some("#a:a"));
        assert_eq!(queue.pop_due(5), None);

        queue.schedule("a:z".to_owned(), 8, true);
        assert_eq!(queue.remove("a:z"), 1);
        assert_eq!(queue.remove("#a:a"), 0);
        assert_eq!(queue.pop_due(9).as_deref(), Some("a:late"));
    }
}
