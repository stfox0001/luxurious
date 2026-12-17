//! Vanilla `AngerManagement` and `AngerLevel` of the warden.
//!
//! The suspects are kept by entity id with their UUID and whether they are players; the world is
//! read through the closures the warden passes in. The quirks stay: a new suspect gets the anger
//! it had saved by UUID on top of the capped value, and the highest anger is the side effect of
//! the sort's comparisons (the highest anger of all suspects once there are two or more).

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use uuid::Uuid;

/// Vanilla `AngerManagement.MAX_ANGER`.
pub const MAX_ANGER: i32 = 150;
/// Vanilla `AngerManagement.CONVERSION_DELAY`.
pub const CONVERSION_DELAY: i32 = 2;

/// Vanilla `AngerLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AngerLevel {
    Calm,
    Agitated,
    Angry,
}

impl AngerLevel {
    #[must_use]
    pub const fn minimum_anger(self) -> i32 {
        match self {
            Self::Calm => 0,
            Self::Agitated => 40,
            Self::Angry => 80,
        }
    }

    /// Vanilla `AngerLevel.byAnger`.
    #[must_use]
    pub const fn by_anger(anger: i32) -> Self {
        if anger >= 80 {
            Self::Angry
        } else if anger >= 40 {
            Self::Agitated
        } else {
            Self::Calm
        }
    }

    #[must_use]
    pub fn is_angry(self) -> bool {
        self == Self::Angry
    }
}

/// A suspect the warden knows as an entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suspect {
    pub id: i32,
    pub uuid: Uuid,
    pub is_player: bool,
}

/// Why a suspect left the world, as vanilla's `RemovalReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// Still in the world.
    No,
    /// Killed or discarded: the anger is forgotten.
    Gone,
    /// Unloaded or moved to another dimension: the anger stays by UUID.
    Unloaded,
}

impl Removal {
    /// Vanilla's switch over the suspect's `getRemovalReason()`.
    #[must_use]
    pub const fn of(reason: Option<crate::entity::RemovalReason>) -> Self {
        use crate::entity::RemovalReason;
        match reason {
            None => Self::No,
            Some(
                RemovalReason::ChangedDimension
                | RemovalReason::UnloadedToChunk
                | RemovalReason::UnloadedWithPlayer,
            ) => Self::Unloaded,
            Some(RemovalReason::Killed | RemovalReason::Discarded) => Self::Gone,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AngerManagement {
    conversion_delay: i32,
    highest_anger: i32,
    /// Vanilla `suspects`, sorted after each change.
    suspects: Vec<Suspect>,
    /// Vanilla `angerBySuspect`.
    anger_by_suspect: Vec<(Suspect, i32)>,
    /// Vanilla `angerByUuid`: anger of suspects that are not loaded.
    anger_by_uuid: Vec<(Uuid, i32)>,
}

impl AngerManagement {
    /// A new anger management; `conversion_delay` is vanilla's
    /// `randomBetweenInclusive(threadLocalRandom, 0, 2)`.
    #[must_use]
    pub fn new(conversion_delay: i32, anger_by_uuid: Vec<(Uuid, i32)>) -> Self {
        Self {
            conversion_delay,
            anger_by_uuid,
            ..Self::default()
        }
    }

    /// A new anger management with vanilla's random conversion delay.
    #[must_use]
    pub fn with_random_delay(anger_by_uuid: Vec<(Uuid, i32)>) -> Self {
        Self::new(rand::random_range(0..=2), anger_by_uuid)
    }

    /// Whether `id` is a suspect (vanilla `angerBySuspect.containsKey`).
    #[must_use]
    pub fn is_suspect(&self, id: i32) -> bool {
        self.anger_by_suspect.iter().any(|(s, _)| s.id == id)
    }

    fn anger_of(&self, id: i32) -> Option<i32> {
        self.anger_by_suspect
            .iter()
            .find(|(suspect, _)| suspect.id == id)
            .map(|(_, anger)| *anger)
    }

    /// Vanilla `tick`, every 20 ticks of the warden. `find` is `level.getEntity(uuid)`,
    /// `valid` the warden's `canTargetEntity`, `removal` the suspect's removal reason.
    pub fn tick(
        &mut self,
        find: impl Fn(Uuid) -> Option<Suspect>,
        valid: impl Fn(&Suspect) -> bool,
        removal: impl Fn(&Suspect) -> Removal,
    ) {
        self.conversion_delay -= 1;
        if self.conversion_delay <= 0 {
            self.convert_from_uuids(&find);
            self.conversion_delay = CONVERSION_DELAY;
        }

        self.anger_by_uuid.retain_mut(|(_, anger)| {
            if *anger <= 1 {
                false
            } else {
                *anger -= 1;
                true
            }
        });

        let mut kept = Vec::with_capacity(self.anger_by_suspect.len());
        for (suspect, anger) in std::mem::take(&mut self.anger_by_suspect) {
            let removed = removal(&suspect);
            if anger > 1 && removed == Removal::No && valid(&suspect) {
                kept.push((suspect, anger - 1));
            } else {
                self.suspects.retain(|s| s.id != suspect.id);
                if anger > 1 && removed == Removal::Unloaded {
                    self.put_uuid(suspect.uuid, anger - 1);
                }
            }
        }
        self.anger_by_suspect = kept;
        self.sort_and_update_highest_anger();
    }

    fn put_uuid(&mut self, uuid: Uuid, anger: i32) {
        if let Some(entry) = self.anger_by_uuid.iter_mut().find(|(u, _)| *u == uuid) {
            entry.1 = anger;
        } else {
            self.anger_by_uuid.push((uuid, anger));
        }
    }

    fn convert_from_uuids(&mut self, find: &impl Fn(Uuid) -> Option<Suspect>) {
        let mut left = Vec::with_capacity(self.anger_by_uuid.len());
        for (uuid, anger) in std::mem::take(&mut self.anger_by_uuid) {
            if let Some(suspect) = find(uuid) {
                self.set_anger(suspect, anger);
                self.suspects.push(suspect);
            } else {
                left.push((uuid, anger));
            }
        }
        self.anger_by_uuid = left;
    }

    fn set_anger(&mut self, suspect: Suspect, anger: i32) {
        if let Some(entry) = self
            .anger_by_suspect
            .iter_mut()
            .find(|(s, _)| s.id == suspect.id)
        {
            entry.1 = anger;
        } else {
            self.anger_by_suspect.push((suspect, anger));
        }
    }

    /// Vanilla `sortAndUpdateHighestAnger`. `List.sort` is a stable merge sort that compares
    /// every element when there are two or more, so the comparator's side effect leaves the
    /// highest anger of all suspects.
    fn sort_and_update_highest_anger(&mut self) {
        let angers: Vec<(i32, i32)> = self
            .suspects
            .iter()
            .map(|s| (s.id, self.anger_of(s.id).unwrap_or(0)))
            .collect();
        let anger = |id: i32| {
            angers
                .iter()
                .find(|(i, _)| *i == id)
                .map_or(0, |(_, anger)| *anger)
        };
        self.highest_anger = if self.suspects.len() >= 2 {
            angers.iter().map(|(_, anger)| *anger).max().unwrap_or(0)
        } else {
            0
        };
        self.suspects.sort_by(|a, b| {
            let (anger1, anger2) = (anger(a.id), anger(b.id));
            let (angry1, angry2) = (
                AngerLevel::by_anger(anger1).is_angry(),
                AngerLevel::by_anger(anger2).is_angry(),
            );
            angry2
                .cmp(&angry1)
                .then(b.is_player.cmp(&a.is_player))
                .then(anger2.cmp(&anger1))
        });
        if self.suspects.len() == 1 {
            self.highest_anger = anger(self.suspects[0].id);
        }
    }

    /// Vanilla `increaseAnger`: the new anger of the suspect.
    pub fn increase_anger(&mut self, suspect: Suspect, increment: i32) -> i32 {
        let current = self.anger_of(suspect.id);
        let new_suspect = current.is_none();
        let mut anger = MAX_ANGER.min(current.unwrap_or(0) + increment);
        self.set_anger(suspect, anger);
        if new_suspect {
            let serialized = self
                .anger_by_uuid
                .iter()
                .position(|(uuid, _)| *uuid == suspect.uuid)
                .map_or(0, |index| self.anger_by_uuid.remove(index).1);
            anger += serialized;
            self.set_anger(suspect, anger);
            self.suspects.push(suspect);
        }
        self.sort_and_update_highest_anger();
        anger
    }

    /// Vanilla `clearAnger`.
    pub fn clear_anger(&mut self, id: i32) {
        self.anger_by_suspect.retain(|(s, _)| s.id != id);
        self.suspects.retain(|s| s.id != id);
        self.sort_and_update_highest_anger();
    }

    /// Vanilla `getActiveAnger`: the highest anger without a target, else the target's.
    #[must_use]
    pub fn active_anger(&self, target: Option<i32>) -> i32 {
        target.map_or(self.highest_anger, |id| self.anger_of(id).unwrap_or(0))
    }

    /// Vanilla `getTopSuspect`: the first suspect the filter accepts.
    #[must_use]
    pub fn top_suspect(&self, filter: impl Fn(&Suspect) -> bool) -> Option<Suspect> {
        self.suspects.iter().copied().find(|s| filter(s))
    }

    /// The suspects in their order, with their anger.
    #[must_use]
    pub fn suspects(&self) -> Vec<(Suspect, i32)> {
        self.suspects
            .iter()
            .map(|s| (*s, self.anger_of(s.id).unwrap_or(0)))
            .collect()
    }

    /// Vanilla's codec: `{suspects: [{uuid, anger}]}`, the loaded suspects first.
    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut list = Vec::new();
        let pairs = self
            .suspects()
            .into_iter()
            .map(|(s, anger)| (s.uuid, anger))
            .chain(self.anger_by_uuid.iter().copied());
        for (uuid, anger) in pairs {
            let mut entry = NbtCompound::new();
            let (most, least) = uuid.as_u64_pair();
            entry.put(
                "uuid",
                NbtTag::IntArray(vec![
                    (most >> 32) as i32,
                    most as i32,
                    (least >> 32) as i32,
                    least as i32,
                ]),
            );
            entry.put_int("anger", anger);
            list.push(NbtTag::Compound(entry));
        }
        let mut nbt = NbtCompound::new();
        nbt.put("suspects", NbtTag::List(list));
        nbt
    }

    /// Reads vanilla's codec; every suspect starts as a UUID.
    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Vec<(Uuid, i32)> {
        let Some(list) = nbt.get_list("suspects") else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|tag| {
                let NbtTag::Compound(entry) = tag else {
                    return None;
                };
                let ints = entry.get_int_array("uuid")?;
                if ints.len() != 4 {
                    return None;
                }
                let most = (u64::from(ints[0] as u32) << 32) | u64::from(ints[1] as u32);
                let least = (u64::from(ints[2] as u32) << 32) | u64::from(ints[3] as u32);
                let anger = entry.get_int("anger")?;
                (anger >= 0).then(|| (Uuid::from_u64_pair(most, least), anger))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suspect(id: i32, is_player: bool) -> Suspect {
        Suspect {
            id,
            uuid: Uuid::from_u64_pair(0, id as u64),
            is_player,
        }
    }

    fn order(anger: &AngerManagement) -> Vec<(i32, i32)> {
        anger
            .suspects()
            .into_iter()
            .map(|(s, anger)| (s.id, anger))
            .collect()
    }

    /// Vanilla's switch: unloaded and dimension-changed suspects keep their anger by UUID,
    /// killed and discarded ones lose it.
    #[test]
    fn removal_reasons_map_like_vanilla() {
        use crate::entity::RemovalReason;
        assert_eq!(Removal::of(None), Removal::No);
        for reason in [
            RemovalReason::UnloadedToChunk,
            RemovalReason::UnloadedWithPlayer,
            RemovalReason::ChangedDimension,
        ] {
            assert_eq!(Removal::of(Some(reason)), Removal::Unloaded);
        }
        for reason in [RemovalReason::Killed, RemovalReason::Discarded] {
            assert_eq!(Removal::of(Some(reason)), Removal::Gone);
        }

        // An unloaded mob suspect goes back to UUID anger and returns when found again; a
        // discarded one is forgotten.
        let mut anger = AngerManagement::new(100, Vec::new());
        let unloaded = suspect(1, false);
        let discarded = suspect(2, false);
        anger.increase_anger(unloaded, 50);
        anger.increase_anger(discarded, 60);
        anger.tick(
            |_| None,
            |_| true,
            |s| {
                Removal::of(Some(if s.id == 1 {
                    RemovalReason::UnloadedToChunk
                } else {
                    RemovalReason::Discarded
                }))
            },
        );
        assert!(anger.suspects().is_empty());
        assert_eq!(
            AngerManagement::from_nbt(&anger.to_nbt()),
            [(unloaded.uuid, 49)]
        );
    }

    #[test]
    fn levels_are_vanilla() {
        assert_eq!(AngerLevel::by_anger(0), AngerLevel::Calm);
        assert_eq!(AngerLevel::by_anger(39), AngerLevel::Calm);
        assert_eq!(AngerLevel::by_anger(40), AngerLevel::Agitated);
        assert_eq!(AngerLevel::by_anger(79), AngerLevel::Agitated);
        assert_eq!(AngerLevel::by_anger(80), AngerLevel::Angry);
        assert_eq!(AngerLevel::by_anger(150), AngerLevel::Angry);
    }

    /// The values follow vanilla 26.3 `AngerManagement` step by step: a zombie (1) and a
    /// player (2), with the increases and ticks below.
    #[test]
    fn anger_changes_like_vanilla() {
        let mut anger = AngerManagement::new(2, Vec::new());
        let zombie = suspect(1, false);
        let player = suspect(2, true);
        let all = [zombie, player];
        let find = |uuid: Uuid| all.iter().copied().find(|s| s.uuid == uuid);

        assert_eq!(anger.increase_anger(zombie, 35), 35);
        assert_eq!(anger.active_anger(None), 35);
        assert_eq!(anger.increase_anger(player, 35), 35);
        // Same anger: the player goes first, the highest anger is the side effect of the sort.
        assert_eq!(order(&anger), [(2, 35), (1, 35)]);
        assert_eq!(anger.active_anger(None), 35);
        assert_eq!(anger.increase_anger(zombie, 100), 135);
        // Angry before calm, even before players.
        assert_eq!(order(&anger), [(1, 135), (2, 35)]);
        assert_eq!(anger.active_anger(None), 135);
        assert_eq!(anger.active_anger(Some(2)), 35);
        assert_eq!(anger.increase_anger(zombie, 100), 150);

        anger.tick(find, |_| true, |_| Removal::No);
        assert_eq!(order(&anger), [(1, 149), (2, 34)]);
        // A suspect that is no longer valid is dropped.
        anger.tick(find, |s| s.id != 1, |_| Removal::No);
        assert_eq!(order(&anger), [(2, 33)]);
        assert_eq!(anger.active_anger(None), 33);
        // Unloaded: the anger stays by UUID and comes back on top of a new increase, uncapped.
        anger.increase_anger(player, 117);
        assert_eq!(anger.active_anger(None), 150);
        anger.tick(find, |_| true, |_| Removal::Unloaded);
        assert!(order(&anger).is_empty());
        assert_eq!(anger.active_anger(None), 0);
        assert_eq!(anger.increase_anger(player, 10), 159);
        anger.clear_anger(2);
        assert_eq!(anger.active_anger(None), 0);
    }

    #[test]
    fn saved_anger_converts_on_the_delay() {
        let player = suspect(7, true);
        let mut anger = AngerManagement::new(2, vec![(player.uuid, 90)]);
        let find = |uuid: Uuid| (uuid == player.uuid).then_some(player);
        // The first tick only counts the delay down; the saved anger decays.
        anger.tick(find, |_| true, |_| Removal::No);
        assert!(order(&anger).is_empty());
        // The second converts it, then it decays as a suspect.
        anger.tick(find, |_| true, |_| Removal::No);
        assert_eq!(order(&anger), [(7, 88)]);
        let nbt = anger.to_nbt();
        assert_eq!(AngerManagement::from_nbt(&nbt), vec![(player.uuid, 88)]);
    }
}
