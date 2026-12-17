use std::collections::BTreeMap;
use std::sync::Arc;

use pumpkin_data::environment_attribute::Activity;

use super::activity::{ALL_ACTIVITIES, ActivitySet};
use super::behavior::{ActivityBehaviors, Status};
use super::memory::{BehaviorMemoryBits, MemoryModuleId, MemoryStatus, MemoryStore};
use super::{Brain, BrainTick, Mob, World};

type Slots = u128;

#[derive(Clone, Copy, Default)]
pub(super) struct WalkOptions {
    pub(super) active: bool,
    pub(super) running: bool,
    pub(super) memory: bool,
}

impl WalkOptions {
    fn process() -> Self {
        let on = pumpkin_util::lith::BRAIN_INDEX.on();
        Self {
            active: on,
            running: on,
            memory: on,
        }
    }
}

#[derive(Default)]
pub(super) enum BehaviorWalkCache {
    #[default]
    Unbuilt,
    Slow,
    Ready(Box<BehaviorWalk>),
}

pub(super) enum WalkProgress {
    Unavailable,
    Done,
    Deferred(usize),
}

#[derive(Clone, Copy)]
struct Group {
    priority: i32,
    index_at_priority: usize,
    activity: Activity,
    first: usize,
    end: usize,
}

pub(super) struct BehaviorWalk {
    options: WalkOptions,
    // Use the exact slot numbering of the old deferred callbacks.
    slot_group: Vec<usize>,
    groups: Vec<Group>,
    by_activity: [Slots; ALL_ACTIVITIES.len()],
    last_active: ActivitySet,
    active_groups: Slots,
    local_status: Slots,
    running: Slots,
    gate: Option<GateIndex>,
}

fn suffix(first: usize) -> Slots {
    if first >= Slots::BITS as usize {
        0
    } else {
        Slots::MAX << first
    }
}

fn lowest(slots: Slots) -> Option<usize> {
    (slots != 0).then_some(slots.trailing_zeros() as usize)
}

#[derive(Clone, Copy, Default)]
struct Rule {
    registered: u128,
    present: u128,
    absent: u128,
}

impl Rule {
    fn compile(conditions: &[(MemoryModuleId, MemoryStatus)]) -> Option<Self> {
        let mut rule = Self::default();
        for (id, status) in conditions {
            let bit = 1u128.checked_shl(id.index() as u32)?;
            // MemoryStore::check returns false for ALL statuses on an
            // unregistered ID, including ValueAbsent.
            rule.registered |= bit;
            match status {
                MemoryStatus::Registered => {}
                MemoryStatus::ValuePresent => rule.present |= bit,
                MemoryStatus::ValueAbsent => rule.absent |= bit,
            }
        }
        Some(rule)
    }

    fn accepts(self, bits: BehaviorMemoryBits) -> bool {
        bits.registered & self.registered == self.registered
            && bits.present & self.present == self.present
            && bits.present & self.absent == 0
    }
}

struct GateIndex {
    rules: Vec<Rule>,
    by_memory: Box<[Slots; 128]>,
    seen: Option<BehaviorMemoryBits>,
    possible: Slots,
}

impl GateIndex {
    fn new(rules: Vec<Rule>) -> Option<Self> {
        if !rules.iter().any(|rule| rule.registered != 0) {
            return None;
        }
        let mut by_memory = Box::new([0; 128]);
        for (slot, rule) in rules.iter().enumerate() {
            let mut deps = rule.registered;
            while let Some(id) = lowest(deps) {
                by_memory[id] |= 1 << slot;
                deps &= deps - 1;
            }
        }
        Some(Self {
            rules,
            by_memory,
            seen: None,
            possible: 0,
        })
    }

    fn possible(&mut self, bits: BehaviorMemoryBits) -> Slots {
        let mut dirty = if let Some(old) = self.seen {
            let mut changed = (old.registered ^ bits.registered) | (old.present ^ bits.present);
            let mut affected = 0;
            while let Some(id) = lowest(changed) {
                affected |= self.by_memory[id];
                changed &= changed - 1;
            }
            affected
        } else {
            !suffix(self.rules.len())
        };
        self.seen = Some(bits);
        while let Some(slot) = lowest(dirty) {
            let bit = 1 << slot;
            if self.rules[slot].accepts(bits) {
                self.possible |= bit;
            } else {
                self.possible &= !bit;
            }
            dirty &= dirty - 1;
        }
        self.possible
    }
}

impl BehaviorWalk {
    fn build(
        behaviors: &BTreeMap<i32, Vec<ActivityBehaviors>>,
        options: WalkOptions,
    ) -> Option<Self> {
        if !options.active && !options.running && !options.memory {
            return None;
        }
        let count: usize = behaviors.values().flatten().map(|g| g.behaviors.len()).sum();
        if count > Slots::BITS as usize {
            return None;
        }

        let mut walk = Self {
            options,
            slot_group: Vec::with_capacity(count),
            groups: Vec::new(),
            by_activity: [0; ALL_ACTIVITIES.len()],
            last_active: ActivitySet::default(),
            active_groups: 0,
            local_status: 0,
            running: 0,
            gate: None,
        };
        let mut rules = if options.memory {
            Vec::with_capacity(count)
        } else {
            Vec::new()
        };
        for (&priority, groups) in behaviors {
            for (index_at_priority, group) in groups.iter().enumerate() {
                if group.behaviors.is_empty() {
                    continue;
                }
                let group_index = walk.groups.len();
                let first = walk.slot_group.len();
                for behavior in &group.behaviors {
                    let slot = walk.slot_group.len();
                    walk.slot_group.push(group_index);
                    let local = (options.running || options.memory) && behavior.can_index_status();
                    if local {
                        walk.local_status |= 1 << slot;
                        walk.record_status(slot, behavior.status());
                    }
                    if options.memory {
                        let rule = if local {
                            behavior
                                .fixed_start_memory_conditions()
                                .and_then(Rule::compile)
                                .unwrap_or_default()
                        } else {
                            Rule::default()
                        };
                        rules.push(rule);
                    }
                }
                walk.groups.push(Group {
                    priority,
                    index_at_priority,
                    activity: group.activity,
                    first,
                    end: walk.slot_group.len(),
                });
                walk.by_activity[group.activity as usize] |= 1 << group_index;
            }
        }
        walk.gate = GateIndex::new(rules);
        Some(walk)
    }

    fn record_status(&mut self, slot: usize, status: Status) {
        let bit = 1 << slot;
        if status == Status::Running {
            self.running |= bit;
        } else {
            self.running &= !bit;
        }
    }

    fn groups_for(&mut self, active: ActivitySet) -> Slots {
        if active != self.last_active {
            self.last_active = active;
            self.active_groups = active
                .iter()
                .fold(0, |mask, activity| mask | self.by_activity[activity as usize]);
        }
        self.active_groups
    }

    fn passes_memory(&mut self, memories: &mut MemoryStore) -> Slots {
        self.gate.as_mut().map_or(Slots::MAX, |gate| {
            gate.possible(memories.behavior_memory_bits())
        })
    }
}

impl Brain {
    pub(super) fn init_behavior_walk(&mut self, options: WalkOptions) {
        self.behavior_walk = match BehaviorWalk::build(&self.behaviors, options) {
            Some(walk) => BehaviorWalkCache::Ready(Box::new(walk)),
            None => BehaviorWalkCache::Slow,
        };
    }

    fn ensure_behavior_walk(&mut self) {
        if matches!(&self.behavior_walk, BehaviorWalkCache::Unbuilt) {
            self.init_behavior_walk(WalkOptions::process());
        }
    }

    pub(super) fn start_indexed_behaviors(
        &mut self,
        world: &Arc<World>,
        mob: &dyn Mob,
        time: i64,
        mut first: usize,
    ) -> WalkProgress {
        self.ensure_behavior_walk();
        let BehaviorWalkCache::Ready(walk) = &mut self.behavior_walk else {
            return WalkProgress::Unavailable;
        };
        let state = &mut self.state;
        let behaviors = &mut self.behaviors;

        while let Some(&group_id) = walk.slot_group.get(first) {
            let mut group = walk.groups[group_id];
            // Resuming inside a group must NOT recheck activity. Legacy walk
            // checks when crossing the group's beginning, not after an effect.
            if first == group.first {
                if walk.options.active {
                    let active = walk.groups_for(state.active_activities()) & suffix(group_id);
                    let Some(next_group) = lowest(active) else {
                        break;
                    };
                    group = walk.groups[next_group];
                    first = group.first;
                } else if !state.is_active(group.activity) {
                    first = group.end;
                    continue;
                }
            }

            let mut remaining = suffix(first) & !suffix(group.end);
            'in_group: while remaining != 0 {
                let possible = walk.passes_memory(&mut state.memories);
                let stopped_or_unknown = if walk.options.running {
                    !walk.running
                } else {
                    Slots::MAX
                };
                let candidate = lowest(remaining & stopped_or_unknown & possible);

                // A pure rejected try_start still used to poll pending memory
                // clear. Preserve those poll positions and recompute only if an
                // actual clear happened. Do not call status()/try_start here.
                let mut rejected = remaining
                    & !suffix(candidate.unwrap_or(group.end))
                    & !possible
                    & !walk.running;
                while let Some(slot) = lowest(rejected) {
                    if Self::apply_pending_memory_clear(state, mob) {
                        remaining &= suffix(slot + 1);
                        continue 'in_group;
                    }
                    rejected &= rejected - 1;
                }

                let Some(slot) = candidate else {
                    break;
                };
                remaining &= suffix(slot + 1);
                let local = walk.local_status & (1 << slot) != 0;
                let behavior = &mut behaviors
                    .get_mut(&group.priority)
                    .expect("priorities are rebuilt after add_activity")[group.index_at_priority]
                    .behaviors[slot - group.first];
                if (!walk.options.running || !local) && behavior.status() != Status::Stopped {
                    continue;
                }
                #[cfg(test)]
                let _p =
                    crate::world::probe::span_named(|| format!("b.{}", behavior.debug_string()));
                behavior.try_start(&mut BrainTick {
                    state: &mut *state,
                    world,
                    mob,
                    time,
                });
                if local {
                    walk.record_status(slot, behavior.status());
                }
                if !state.effects.is_empty() {
                    return WalkProgress::Deferred(slot + 1);
                }
                Self::apply_pending_memory_clear(state, mob);
            }
            first = group.end;
        }
        WalkProgress::Done
    }

    pub(super) fn advance_indexed_behaviors(
        &mut self,
        world: &Arc<World>,
        mob: &dyn Mob,
        time: i64,
        first: usize,
        stop: bool,
    ) -> WalkProgress {
        self.ensure_behavior_walk();
        let BehaviorWalkCache::Ready(walk) = &mut self.behavior_walk else {
            return WalkProgress::Unavailable;
        };
        let state = &mut self.state;
        let behaviors = &mut self.behaviors;

        let mut remaining = suffix(first) & !suffix(walk.slot_group.len());
        while remaining != 0 {
            // Unknown implementations keep the legacy per-call status check.
            // In particular, an inactive activity may still own running slots.
            let maybe_running = if walk.options.running {
                walk.running | !walk.local_status
            } else {
                Slots::MAX
            };
            let Some(slot) = lowest(remaining & maybe_running) else {
                break;
            };
            remaining &= suffix(slot + 1);
            let group = walk.groups[walk.slot_group[slot]];
            let local = walk.local_status & (1 << slot) != 0;
            let behavior = &mut behaviors
                .get_mut(&group.priority)
                .expect("priorities are rebuilt after add_activity")[group.index_at_priority]
                .behaviors[slot - group.first];
            if (!walk.options.running || !local) && behavior.status() != Status::Running {
                continue;
            }
            let mut tick = BrainTick {
                state: &mut *state,
                world,
                mob,
                time,
            };
            if stop {
                behavior.do_stop(&mut tick);
            } else {
                behavior.tick_or_stop(&mut tick);
            }
            if local {
                walk.record_status(slot, behavior.status());
            }
            if !state.effects.is_empty() {
                return WalkProgress::Deferred(slot + 1);
            }
            Self::apply_pending_memory_clear(state, mob);
        }
        WalkProgress::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::ai::brain::memory::types;

    #[test]
    fn mask_limit_and_unregistered_absence() {
        assert_eq!(suffix(127), 1u128 << 127);
        assert_eq!(suffix(128), 0);
        let id = types::PACIFIED.id();
        let mut gates = GateIndex::new(vec![
            Rule::compile(&[(id, MemoryStatus::ValueAbsent)]).unwrap(),
            Rule::compile(&[(id, MemoryStatus::ValuePresent)]).unwrap(),
            Rule::compile(&[(id, MemoryStatus::Registered)]).unwrap(),
            Rule::default(),
        ])
        .unwrap();
        let mut memory = MemoryStore::default();
        memory.enable_behavior_memory_bits();
        assert_eq!(gates.possible(memory.behavior_memory_bits()), 0b1000);
        memory.register(id);
        assert_eq!(gates.possible(memory.behavior_memory_bits()), 0b1101);
        memory.set_with_expiry(types::PACIFIED, true, 1);
        assert_eq!(gates.possible(memory.behavior_memory_bits()), 0b1110);
        memory.tick(); // Reaching zero still leaves the value in this store.
        assert_eq!(gates.possible(memory.behavior_memory_bits()), 0b1110);
        memory.tick(); // The next memory tick removes it.
        assert_eq!(gates.possible(memory.behavior_memory_bits()), 0b1101);
        memory.set(types::PACIFIED, true);
        memory.clear_all();
        assert_eq!(gates.possible(memory.behavior_memory_bits()), 0b1101);
    }
}
