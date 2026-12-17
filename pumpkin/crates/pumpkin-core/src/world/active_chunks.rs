use pumpkin_util::math::vector2::Vector2;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ActivePlayerArea {
    pub center: Vector2<i32>,
    pub simulation_distance: i32,
}

#[derive(Default)]
pub(super) struct ActiveChunkTracker {
    pub players: FxHashMap<Uuid, ActivePlayerArea>,
    pub loaded_active_chunks: FxHashSet<Vector2<i32>>,
    watcher_counts: FxHashMap<Vector2<i32>, u32>,
    forced_chunks: FxHashSet<Vector2<i32>>,
    /// Region scope (FINAL §3.6, AX H3): the region that added each player's area. A region
    /// removes only the players it tagged, so it never drops another region's players.
    player_tags: FxHashMap<Uuid, u64>,
    /// Region scope: the forced chunks each region synced.
    region_forced: FxHashMap<u64, FxHashSet<Vector2<i32>>>,
    /// Region scope: while `Some`, collects the chunks that stop being active.
    pub removed_log: Option<Vec<Vector2<i32>>>,
}

impl ActiveChunkTracker {
    fn add_chunk(
        &mut self,
        pos: Vector2<i32>,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
        newly_active: &mut Vec<Vector2<i32>>,
    ) {
        let count = self.watcher_counts.entry(pos).or_default();
        *count += 1;
        if *count == 1 {
            active_chunks.insert(pos);
            newly_active.push(pos);
        }
    }

    fn remove_chunk(&mut self, pos: Vector2<i32>, active_chunks: &mut FxHashSet<Vector2<i32>>) {
        let Some(count) = self.watcher_counts.get_mut(&pos) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.watcher_counts.remove(&pos);
            self.loaded_active_chunks.remove(&pos);
            active_chunks.remove(&pos);
            if let Some(log) = &mut self.removed_log {
                log.push(pos);
            }
        }
    }

    fn add_area(
        &mut self,
        area: ActivePlayerArea,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
        newly_active: &mut Vec<Vector2<i32>>,
    ) {
        let offsets = pumpkin_data::chunk_view_lut::get_chebyshev_square(
            area.simulation_distance.max(0) as u8,
        );
        for &(dx, dz) in offsets {
            self.add_chunk(
                area.center.add_raw(dx as i32, dz as i32),
                active_chunks,
                newly_active,
            );
        }
    }

    fn remove_area(&mut self, area: ActivePlayerArea, active_chunks: &mut FxHashSet<Vector2<i32>>) {
        let offsets = pumpkin_data::chunk_view_lut::get_chebyshev_square(
            area.simulation_distance.max(0) as u8,
        );
        for &(dx, dz) in offsets {
            self.remove_chunk(area.center.add_raw(dx as i32, dz as i32), active_chunks);
        }
    }

    pub fn update_player(
        &mut self,
        id: Uuid,
        area: ActivePlayerArea,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
        newly_active: &mut Vec<Vector2<i32>>,
    ) {
        let previous = self.players.insert(id, area);
        match previous {
            None => self.add_area(area, active_chunks, newly_active),
            Some(previous) if previous != area => {
                let prev_offsets = pumpkin_data::chunk_view_lut::get_chebyshev_square(
                    previous.simulation_distance.max(0) as u8,
                );
                for &(dx, dz) in prev_offsets {
                    let pos = previous.center.add_raw(dx as i32, dz as i32);
                    if (pos.x - area.center.x).abs() > area.simulation_distance
                        || (pos.y - area.center.y).abs() > area.simulation_distance
                    {
                        self.remove_chunk(pos, active_chunks);
                    }
                }
                let curr_offsets = pumpkin_data::chunk_view_lut::get_chebyshev_square(
                    area.simulation_distance.max(0) as u8,
                );
                for &(dx, dz) in curr_offsets {
                    let pos = area.center.add_raw(dx as i32, dz as i32);
                    if (pos.x - previous.center.x).abs() > previous.simulation_distance
                        || (pos.y - previous.center.y).abs() > previous.simulation_distance
                    {
                        self.add_chunk(pos, active_chunks, newly_active);
                    }
                }
            }
            Some(_) => {}
        }
    }

    pub fn remove_player(&mut self, id: Uuid, active_chunks: &mut FxHashSet<Vector2<i32>>) {
        if let Some(area) = self.players.remove(&id) {
            self.remove_area(area, active_chunks);
        }
    }

    pub fn sync_forced_chunks(
        &mut self,
        forced_chunks: &FxHashSet<Vector2<i32>>,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
        newly_active: &mut Vec<Vector2<i32>>,
    ) {
        let removed: Vec<_> = self
            .forced_chunks
            .difference(forced_chunks)
            .copied()
            .collect();
        let added: Vec<_> = forced_chunks
            .difference(&self.forced_chunks)
            .copied()
            .collect();
        for pos in removed {
            self.remove_chunk(pos, active_chunks);
        }
        for pos in added {
            self.add_chunk(pos, active_chunks, newly_active);
        }
        self.forced_chunks.clone_from(forced_chunks);
    }

    /// [`Self::update_player`] for a player of region `tag`, which takes over the player's entry.
    pub fn update_region_player(
        &mut self,
        tag: u64,
        id: Uuid,
        area: ActivePlayerArea,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
        newly_active: &mut Vec<Vector2<i32>>,
    ) {
        self.player_tags.insert(id, tag);
        self.update_player(id, area, active_chunks, newly_active);
    }

    /// Removes the players tagged with region `tag` that are not in `current`. Players of other
    /// regions stay.
    pub fn remove_region_players_except(
        &mut self,
        tag: u64,
        current: &FxHashSet<Uuid>,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
    ) {
        let gone: Vec<_> = self
            .player_tags
            .iter()
            .filter(|(id, owner)| **owner == tag && !current.contains(id))
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            self.player_tags.remove(&id);
            self.remove_player(id, active_chunks);
        }
    }

    /// [`Self::sync_forced_chunks`] for the forced chunks that region `tag` owns.
    pub fn sync_region_forced(
        &mut self,
        tag: u64,
        forced_chunks: &FxHashSet<Vector2<i32>>,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
        newly_active: &mut Vec<Vector2<i32>>,
    ) {
        let previous = self.region_forced.remove(&tag).unwrap_or_default();
        for pos in previous.difference(forced_chunks) {
            self.remove_chunk(*pos, active_chunks);
        }
        for pos in forced_chunks.difference(&previous) {
            self.add_chunk(*pos, active_chunks, newly_active);
        }
        if !forced_chunks.is_empty() {
            self.region_forced.insert(tag, forced_chunks.clone());
        }
    }

    /// Region scope, merge (S7): every entry tagged `from` now belongs to `into`. A forced
    /// chunk both regions synced (impossible while ownership is disjoint) keeps one count.
    pub fn retag_region(
        &mut self,
        from: u64,
        into: u64,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
    ) {
        for tag in self.player_tags.values_mut() {
            if *tag == from {
                *tag = into;
            }
        }
        if let Some(forced) = self.region_forced.remove(&from) {
            let mut doubled = Vec::new();
            let target = self.region_forced.entry(into).or_default();
            for pos in forced {
                if !target.insert(pos) {
                    doubled.push(pos);
                }
            }
            for pos in doubled {
                self.remove_chunk(pos, active_chunks);
            }
        }
    }

    /// Region scope, split (S7): entries of `parent` whose chunk `owner` maps to another region
    /// are retagged to it (players by the centre of their area). With `removed` (the parent
    /// lost every section) entries without another owner are dropped.
    pub fn split_region(
        &mut self,
        parent: u64,
        owner: impl Fn(Vector2<i32>) -> Option<u64>,
        removed: bool,
        active_chunks: &mut FxHashSet<Vector2<i32>>,
    ) {
        let mut ids: Vec<Uuid> = self
            .player_tags
            .iter()
            .filter(|(_, tag)| **tag == parent)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            match self.players.get(&id).and_then(|area| owner(area.center)) {
                Some(other) if other != parent => {
                    self.player_tags.insert(id, other);
                }
                None if removed => {
                    self.player_tags.remove(&id);
                    self.remove_player(id, active_chunks);
                }
                _ => {}
            }
        }
        let Some(forced) = self.region_forced.remove(&parent) else {
            return;
        };
        let mut forced: Vec<_> = forced.into_iter().collect();
        forced.sort_unstable_by_key(|pos| (pos.x, pos.y));
        let mut keep = FxHashSet::default();
        for pos in forced {
            match owner(pos) {
                Some(other) if other != parent => {
                    if !self.region_forced.entry(other).or_default().insert(pos) {
                        self.remove_chunk(pos, active_chunks);
                    }
                }
                None if removed => self.remove_chunk(pos, active_chunks),
                _ => {
                    keep.insert(pos);
                }
            }
        }
        if !keep.is_empty() {
            self.region_forced.insert(parent, keep);
        }
    }

    /// The region tag of a player's entry (tests).
    #[cfg(test)]
    #[must_use]
    pub fn player_tag(&self, id: Uuid) -> Option<u64> {
        self.player_tags.get(&id).copied()
    }

    /// The forced chunks region `tag` synced (tests).
    #[cfg(test)]
    #[must_use]
    pub fn region_forced_of(&self, tag: u64) -> Option<&FxHashSet<Vector2<i32>>> {
        self.region_forced.get(&tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, z: i32, simulation_distance: i32) -> ActivePlayerArea {
        ActivePlayerArea {
            center: Vector2::new(x, z),
            simulation_distance,
        }
    }

    #[test]
    fn follows_player_boundary_crossing() {
        let id = Uuid::from_u128(1);
        let mut tracker = ActiveChunkTracker::default();
        let mut active = FxHashSet::default();
        let mut newly_active = Vec::new();

        tracker.update_player(id, area(0, 0, 1), &mut active, &mut newly_active);
        assert_eq!(active.len(), 9);
        newly_active.clear();

        tracker.update_player(id, area(1, 0, 1), &mut active, &mut newly_active);

        assert_eq!(active.len(), 9);
        assert_eq!(newly_active.len(), 3);
        assert!(!active.contains(&Vector2::new(-1, 0)));
        assert!(active.contains(&Vector2::new(2, 0)));
    }

    #[test]
    fn removes_chunks_when_player_leaves() {
        let id = Uuid::from_u128(1);
        let mut tracker = ActiveChunkTracker::default();
        let mut active = FxHashSet::default();
        let mut newly_active = Vec::new();

        tracker.update_player(id, area(0, 0, 1), &mut active, &mut newly_active);
        tracker.remove_player(id, &mut active);

        assert!(active.is_empty());
        assert!(tracker.watcher_counts.is_empty());
    }

    #[test]
    fn a_region_removes_only_its_own_players() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let mut tracker = ActiveChunkTracker::default();
        let mut active = FxHashSet::default();
        let mut newly_active = Vec::new();

        tracker.update_region_player(7, first, area(0, 0, 1), &mut active, &mut newly_active);
        tracker.update_region_player(9, second, area(10, 0, 1), &mut active, &mut newly_active);
        // Region 7 ticks without the player of region 9 in its list.
        tracker.remove_region_players_except(7, &std::iter::once(first).collect(), &mut active);
        assert_eq!(active.len(), 18);
        // The player walked to region 9: its entry moves with it and region 7 leaves it alone.
        tracker.update_region_player(9, first, area(1, 0, 1), &mut active, &mut newly_active);
        tracker.remove_region_players_except(7, &FxHashSet::default(), &mut active);
        assert_eq!(active.len(), 18);
        tracker.removed_log = Some(Vec::new());
        tracker.remove_region_players_except(9, &std::iter::once(second).collect(), &mut active);
        assert_eq!(active.len(), 9);
        assert_eq!(tracker.removed_log.take().map(|log| log.len()), Some(9));
    }

    #[test]
    fn region_forced_chunks_are_separate() {
        let mut tracker = ActiveChunkTracker::default();
        let mut active = FxHashSet::default();
        let mut newly_active = Vec::new();
        let a: FxHashSet<_> = std::iter::once(Vector2::new(0, 0)).collect();
        let b: FxHashSet<_> = std::iter::once(Vector2::new(50, 0)).collect();
        tracker.sync_region_forced(1, &a, &mut active, &mut newly_active);
        tracker.sync_region_forced(2, &b, &mut active, &mut newly_active);
        assert_eq!(active.len(), 2);
        tracker.sync_region_forced(1, &FxHashSet::default(), &mut active, &mut newly_active);
        assert_eq!(
            active.iter().copied().collect::<Vec<_>>(),
            vec![Vector2::new(50, 0)]
        );
    }

    #[test]
    fn merges_and_splits_retag_entries_without_changing_the_active_set() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let mut tracker = ActiveChunkTracker::default();
        let mut active = FxHashSet::default();
        let mut newly_active = Vec::new();
        tracker.update_region_player(7, first, area(0, 0, 1), &mut active, &mut newly_active);
        tracker.update_region_player(9, second, area(100, 0, 1), &mut active, &mut newly_active);
        let forced_a: FxHashSet<_> = std::iter::once(Vector2::new(5, 5)).collect();
        let forced_b: FxHashSet<_> = std::iter::once(Vector2::new(105, 5)).collect();
        tracker.sync_region_forced(7, &forced_a, &mut active, &mut newly_active);
        tracker.sync_region_forced(9, &forced_b, &mut active, &mut newly_active);
        let before = active.clone();

        // 9 is absorbed by 7: one region holds everything, nothing is (de)activated.
        tracker.retag_region(9, 7, &mut active);
        assert_eq!(active, before);
        assert_eq!(tracker.player_tag(second), Some(7));
        assert_eq!(tracker.region_forced_of(7).map(FxHashSet::len), Some(2));
        // A region pass of 7 that sees both players keeps the set.
        tracker.remove_region_players_except(
            7,
            &[first, second].into_iter().collect(),
            &mut active,
        );
        assert_eq!(active, before);

        // Split: x >= 50 becomes region 11.
        let owner = |pos: Vector2<i32>| Some(if pos.x >= 50 { 11 } else { 7 });
        tracker.split_region(7, owner, false, &mut active);
        assert_eq!(active, before);
        assert_eq!(tracker.player_tag(first), Some(7));
        assert_eq!(tracker.player_tag(second), Some(11));
        assert_eq!(tracker.region_forced_of(11).map(FxHashSet::len), Some(1));
        // Region 7 alone no longer drops region 11's player.
        tracker.remove_region_players_except(7, &std::iter::once(first).collect(), &mut active);
        assert_eq!(active, before);

        // A removed region drops what nobody owns.
        tracker.split_region(11, |_| None, true, &mut active);
        assert_eq!(active.len(), 10);
        assert!(tracker.player_tag(second).is_none());
        assert_eq!(tracker.watcher_counts.len(), active.len());
    }

    #[test]
    fn keeps_overlaps_active_until_both_players_leave() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let mut tracker = ActiveChunkTracker::default();
        let mut active = FxHashSet::default();
        let mut newly_active = Vec::new();

        tracker.update_player(first, area(0, 0, 1), &mut active, &mut newly_active);
        tracker.update_player(second, area(0, 0, 1), &mut active, &mut newly_active);
        tracker.remove_player(first, &mut active);

        assert_eq!(active.len(), 9);
        assert!(tracker.watcher_counts.values().all(|count| *count == 1));

        tracker.remove_player(second, &mut active);
        assert!(active.is_empty());
    }
}
