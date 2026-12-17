//! Property tests for the regionizer (FINAL S3 gate). Deterministic seeds; 10^5 random cases in
//! the normal run, a heavier variant behind `#[ignore]`.

#![allow(clippy::too_many_lines)]

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use rustc_hash::{FxHashMap, FxHashSet};

use super::regionizer::{
    ChunkPos, FootprintChange, FootprintKind, MergeError, PinError, RegionId, RegionLifecycle,
    Regionizer, RegionizerConfig, SectionPos, SplitError, SplitPlan,
};

// ------------------------------------------------------------------------------------ rng

/// `SplitMix64`: tiny, deterministic, independent of crate versions.
struct Rng(u64);

impl Rng {
    fn new(tag: u64, case: u64) -> Self {
        let mut r = Self(tag.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ case);
        r.next();
        r
    }

    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    const fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Inclusive range.
    const fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as u64) as i32
    }

    /// True with probability `num / den`.
    const fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
}

// ------------------------------------------------------------------------------------ helpers

const fn cheb(a: ChunkPos, b: ChunkPos) -> u32 {
    let dx = a.x.abs_diff(b.x);
    let dz = a.y.abs_diff(b.y);
    if dx > dz { dx } else { dz }
}

fn random_config(rng: &mut Rng) -> RegionizerConfig {
    if rng.chance(1, 3) {
        return RegionizerConfig::default();
    }
    let merge = 1 + rng.below(3) as u32;
    RegionizerConfig {
        section_shift: 1 + rng.below(3) as u32,
        merge_link_sections: merge,
        split_link_sections: merge + 1 + rng.below(3) as u32,
        dead_section_ttl: [0, 1, 4, 20, 100][rng.below(5) as usize],
        split_check_interval: 20,
    }
}

fn new_regionizer(cfg: RegionizerConfig) -> Regionizer {
    Regionizer::with_id_source(cfg, Arc::new(AtomicU64::new(1))).unwrap()
}

/// Partition of the owned sections, independent of region ids.
fn partition(rz: &Regionizer) -> Vec<Vec<SectionPos>> {
    let mut by_region: FxHashMap<RegionId, Vec<SectionPos>> = FxHashMap::default();
    for (s, r) in rz.owner_map().snapshot() {
        by_region.entry(r).or_default().push(s);
    }
    let mut parts: Vec<Vec<SectionPos>> = by_region
        .into_values()
        .map(|mut v| {
            v.sort_unstable();
            v
        })
        .collect();
    parts.sort_unstable();
    parts
}

fn find(p: &mut [usize], mut i: usize) -> usize {
    while p[i] != i {
        p[i] = p[p[i]];
        i = p[i];
    }
    i
}

/// Brute-force O(n²) components of `sections` where two sections are linked when at most `link`
/// sections apart. Sorted like a split plan: by size descending, then smallest section.
fn brute_components(sections: &[SectionPos], link: u32) -> Vec<Vec<SectionPos>> {
    let n = sections.len();
    let mut parent: Vec<usize> = (0..n).collect();
    for i in 0..n {
        for j in i + 1..n {
            if sections[i].chebyshev(sections[j]) <= link {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                if a != b {
                    parent[a] = b;
                }
            }
        }
    }
    let mut comps: FxHashMap<usize, Vec<SectionPos>> = FxHashMap::default();
    for (i, &s) in sections.iter().enumerate() {
        let root = find(&mut parent, i);
        comps.entry(root).or_default().push(s);
    }
    let mut out: Vec<Vec<SectionPos>> = comps
        .into_values()
        .map(|mut v| {
            v.sort_unstable();
            v
        })
        .collect();
    out.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));
    out
}

/// Inclusive chunk rectangle of a square area.
#[derive(Clone, Copy)]
struct Area {
    center: ChunkPos,
    radius: i32,
}

impl Area {
    const fn contains(self, c: ChunkPos) -> bool {
        (c.x - self.center.x).abs() <= self.radius && (c.y - self.center.y).abs() <= self.radius
    }

    fn chunks(self) -> impl Iterator<Item = ChunkPos> {
        let r = self.radius;
        let c = self.center;
        (-r..=r).flat_map(move |dx| (-r..=r).map(move |dz| ChunkPos::new(c.x + dx, c.y + dz)))
    }

    /// Chebyshev distance in sections between the section rectangles of two areas.
    const fn section_distance(self, other: Self, shift: u32) -> u32 {
        let (a0x, a1x) = (
            (self.center.x - self.radius) >> shift,
            (self.center.x + self.radius) >> shift,
        );
        let (a0z, a1z) = (
            (self.center.y - self.radius) >> shift,
            (self.center.y + self.radius) >> shift,
        );
        let (b0x, b1x) = (
            (other.center.x - other.radius) >> shift,
            (other.center.x + other.radius) >> shift,
        );
        let (b0z, b1z) = (
            (other.center.y - other.radius) >> shift,
            (other.center.y + other.radius) >> shift,
        );
        let mut dx = b0x - a1x;
        if a0x - b1x > dx {
            dx = a0x - b1x;
        }
        let mut dz = b0z - a1z;
        if a0z - b1z > dz {
            dz = a0z - b1z;
        }
        let d = if dx > dz { dx } else { dz };
        if d < 0 { 0 } else { d as u32 }
    }
}

// ------------------------------------------------------------------------------------ simulation

#[derive(Default)]
struct Counters {
    detections: u64,
    gap_checks: u64,
    merges: u64,
    splits: u64,
    refused_merges: u64,
    stale_splits: u64,
    component_checks: u64,
}

struct Sim {
    rz: Regionizer,
    cfg: RegionizerConfig,
    rng: Rng,
    tickets: FxHashMap<ChunkPos, u32>,
    loaded: FxHashSet<ChunkPos>,
    to_load: Vec<ChunkPos>,
    to_unload: Vec<ChunkPos>,
    players: Vec<Area>,
    forced: Vec<ChunkPos>,
    now: u64,
    simulate_loads: bool,
    full_check_every_op: bool,
    c: Counters,
}

impl Sim {
    fn new(cfg: RegionizerConfig, rng: Rng) -> Self {
        Self {
            rz: new_regionizer(cfg),
            cfg,
            rng,
            tickets: FxHashMap::default(),
            loaded: FxHashSet::default(),
            to_load: Vec::new(),
            to_unload: Vec::new(),
            players: Vec::new(),
            forced: Vec::new(),
            now: 0,
            simulate_loads: false,
            full_check_every_op: false,
            c: Counters::default(),
        }
    }

    fn in_footprint(&self, c: ChunkPos) -> bool {
        self.tickets.contains_key(&c) || self.loaded.contains(&c)
    }

    /// The pending group of `r`, or `r` alone.
    fn group_of(&self, r: RegionId) -> Vec<RegionId> {
        self.rz.merge_group(r).unwrap_or_else(|| vec![r])
    }

    /// RI around one section (the only one an add/remove touches).
    fn check_local(&self, s: SectionPos) {
        let Some(r) = self.rz.region_of_section(s) else {
            return;
        };
        let m = self.cfg.merge_link_sections as i32;
        for dx in -m..=m {
            for dz in -m..=m {
                let t = SectionPos::new(s.x + dx, s.z + dz);
                if let Some(o) = self.rz.region_of_section(t)
                    && o != r
                {
                    let g = self.rz.merge_group(r);
                    assert!(
                        g.is_some_and(|g| g.contains(&o)),
                        "RI broken after op: {s:?} in {r}, {t:?} in {o}"
                    );
                }
            }
        }
    }

    /// RI can only change when a section becomes live or dead; then check around it.
    fn after_op(&self, s: SectionPos, change: &FootprintChange) {
        if matches!(
            change,
            FootprintChange::SectionLive { .. } | FootprintChange::SectionDead { .. }
        ) {
            self.check_local(s);
        }
        if self.full_check_every_op {
            self.rz.check_invariants().unwrap();
        }
    }

    fn add(&mut self, c: ChunkPos, kind: FootprintKind) {
        let s = self.rz.section_of(c);
        // Groups adjacent (chunk distance 1) to a chunk whose section is about to be born.
        let mut adjacent: FxHashSet<RegionId> = FxHashSet::default();
        if self.rz.region_of_section(s).is_none() {
            let mut groups: Vec<Vec<RegionId>> = Vec::new();
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let n = ChunkPos::new(c.x + dx, c.y + dz);
                    if n != c
                        && self.in_footprint(n)
                        && let Some(r) = self.rz.region_of_chunk(n)
                    {
                        let g = self.group_of(r);
                        if !groups.contains(&g) {
                            groups.push(g);
                        }
                    }
                }
            }
            assert!(
                groups.len() <= 1,
                "a chunk touches two separate groups: {groups:?}"
            );
            adjacent.extend(groups.into_iter().flatten());
        }
        let grouped_before: FxHashSet<RegionId> = if adjacent.is_empty() {
            FxHashSet::default()
        } else {
            self.rz
                .pending_merge_groups()
                .into_iter()
                .flatten()
                .collect()
        };
        let change = self.rz.add_chunk(c, kind);
        if let FootprintChange::SectionLive {
            region,
            merge: Some(merge),
            ..
        } = &change
        {
            self.c.detections += 1;
            if !adjacent.is_empty() && self.cfg.merge_link_sections >= 2 {
                // Contiguous growth joins the region it grew from (it is strictly nearest).
                assert!(
                    adjacent.contains(region),
                    "section grown from {adjacent:?} joined {region}"
                );
                // A fresh group: the gap the merge wait reads is the detection gap.
                if merge.group.iter().all(|r| !grouped_before.contains(r)) {
                    let gap = self.rz.pending_merge_gap(*region).unwrap();
                    assert!(
                        gap >= self.cfg.detection_gap_chunks(),
                        "pending_merge_gap {gap} at detection < {} ({:?})",
                        self.cfg.detection_gap_chunks(),
                        self.cfg
                    );
                }
            }
            if !adjacent.is_empty() {
                // Contiguous growth: the gap to the other partners is still at least
                // (merge_link - 1) << shift chunks.
                let others: FxHashSet<RegionId> = merge
                    .group
                    .iter()
                    .copied()
                    .filter(|r| !adjacent.contains(r))
                    .collect();
                let limit = self.cfg.detection_gap_chunks();
                let mut gap = u32::MAX;
                for &x in self.tickets.keys().chain(self.loaded.iter()) {
                    // Only chunks that could violate the bound need an owner lookup.
                    if x != c
                        && cheb(c, x) <= limit
                        && self
                            .rz
                            .region_of_chunk(x)
                            .is_some_and(|r| others.contains(&r))
                    {
                        gap = gap.min(cheb(c, x) - 1);
                    }
                }
                assert!(
                    gap >= self.cfg.detection_gap_chunks(),
                    "gap {gap} at detection < {} ({:?})",
                    self.cfg.detection_gap_chunks(),
                    self.cfg
                );
                self.c.gap_checks += 1;
            }
        }
        assert_ne!(self.rz.chunk_flags(c) & kind as u8, 0);
        self.after_op(s, &change);
    }

    fn remove(&mut self, c: ChunkPos, kind: FootprintKind) {
        let change = self.rz.remove_chunk(c, kind, self.now);
        assert_eq!(self.rz.chunk_flags(c) & kind as u8, 0);
        self.after_op(self.rz.section_of(c), &change);
    }

    fn add_ticket(&mut self, c: ChunkPos) {
        let n = self.tickets.entry(c).or_insert(0);
        *n += 1;
        if *n == 1 {
            self.add(c, FootprintKind::Ticket);
            if self.simulate_loads && !self.loaded.contains(&c) {
                self.to_load.push(c);
            }
        }
    }

    fn remove_ticket(&mut self, c: ChunkPos) {
        let n = self.tickets.get_mut(&c).unwrap();
        *n -= 1;
        if *n == 0 {
            self.tickets.remove(&c);
            self.remove(c, FootprintKind::Ticket);
            if self.loaded.contains(&c) {
                self.to_unload.push(c);
            }
        }
    }

    fn add_player(&mut self, area: Area) {
        for c in area.chunks() {
            self.add_ticket(c);
        }
        self.players.push(area);
    }

    fn move_player(&mut self, i: usize, to: ChunkPos) {
        let old = self.players[i];
        let new = Area {
            center: to,
            radius: old.radius,
        };
        // Tickets are placed before the old ones go away, like the ticket system does.
        for c in new.chunks() {
            if !old.contains(c) {
                self.add_ticket(c);
            }
        }
        for c in old.chunks() {
            if !new.contains(c) {
                self.remove_ticket(c);
            }
        }
        self.players[i] = new;
    }

    fn remove_player(&mut self, i: usize) {
        let area = self.players.swap_remove(i);
        for c in area.chunks() {
            self.remove_ticket(c);
        }
    }

    fn process_loads(&mut self) {
        let pending = std::mem::take(&mut self.to_load);
        for c in pending {
            if !self.tickets.contains_key(&c) || self.loaded.contains(&c) {
                continue;
            }
            if self.rng.chance(1, 2) {
                self.loaded.insert(c);
                self.add(c, FootprintKind::Loaded);
            } else {
                self.to_load.push(c);
            }
        }
        let pending = std::mem::take(&mut self.to_unload);
        for c in pending {
            if self.tickets.contains_key(&c) || !self.loaded.contains(&c) {
                continue;
            }
            if self.rng.chance(1, 3) {
                self.loaded.remove(&c);
                self.remove(c, FootprintKind::Loaded);
            } else {
                self.to_unload.push(c);
            }
        }
    }

    /// What a driver would do: apply some pending merges, plan and apply some splits.
    fn driver_actions(&mut self, stash: &mut Vec<SplitPlan>) {
        for plan in std::mem::take(stash) {
            match self.rz.apply_split(&plan) {
                Ok(out) => self.c.splits += out.children.len() as u64,
                Err(
                    SplitError::Stale(_)
                    | SplitError::UnknownRegion(_)
                    | SplitError::PendingMerge(_),
                ) => {
                    self.c.stale_splits += 1;
                }
            }
        }
        for group in self.rz.pending_merge_groups() {
            if !self.rng.chance(1, 2) {
                continue;
            }
            let into = group[self.rng.below(group.len() as u64) as usize];
            let member = group[self.rng.below(group.len() as u64) as usize];
            if self.rng.chance(1, 5) {
                let held: Vec<RegionId> = group
                    .iter()
                    .copied()
                    .filter(|_| self.rng.chance(1, 2))
                    .collect();
                let regions_before = self.rz.region_count();
                match self
                    .rz
                    .apply_merge(member, into, &|r: RegionId| held.contains(&r))
                {
                    Ok(_) => self.c.merges += 1,
                    Err(MergeError::NotHeld(_)) => {
                        assert_eq!(self.rz.merge_group(member).as_ref(), Some(&group));
                        assert_eq!(self.rz.region_count(), regions_before);
                        self.c.refused_merges += 1;
                    }
                    Err(e) => panic!("unexpected merge error {e:?}"),
                }
            } else {
                let out = self
                    .rz
                    .apply_merge(member, into, &|_: RegionId| true)
                    .unwrap();
                assert_eq!(out.into, into);
                assert_eq!(out.absorbed.len(), group.len() - 1);
                self.c.merges += 1;
            }
        }
        let regions: Vec<RegionId> = {
            let mut v: Vec<RegionId> = self.rz.regions().collect();
            v.sort_unstable();
            v
        };
        for r in regions {
            if !self.rz.contains_region(r)
                || !(self.rz.wants_split_check(r) || self.rng.chance(1, 4))
            {
                continue;
            }
            if let Some(plan) = self.rz.plan_split(r, self.now) {
                if self.rng.chance(1, 4) {
                    stash.push(plan);
                } else {
                    let out = self.rz.apply_split(&plan).unwrap();
                    self.c.splits += out.children.len() as u64;
                }
            }
        }
    }

    /// Split plans equal the brute-force O(n²) partition of the region's remaining sections.
    fn check_split_components(&mut self) {
        let ttl = self.cfg.dead_section_ttl;
        let link = self.cfg.split_link_sections - 1;
        let regions: Vec<RegionId> = self.rz.regions().collect();
        for r in regions {
            let plan = self.rz.plan_split(r, self.now);
            if self.rz.merge_group(r).is_some() {
                assert!(plan.is_none());
                continue;
            }
            let mut prune = Vec::new();
            let mut rest = Vec::new();
            for s in self.rz.sections(r) {
                match self.rz.dead_since(s) {
                    Some(since) if self.now.saturating_sub(since) >= ttl => prune.push(s),
                    _ => rest.push(s),
                }
            }
            prune.sort_unstable();
            let comps = brute_components(&rest, link);
            match plan {
                None => assert!(prune.is_empty() && comps.len() <= 1),
                Some(p) => {
                    assert_eq!(p.region(), r);
                    assert_eq!(p.prune(), &prune[..]);
                    assert_eq!(p.components(), &comps[..]);
                }
            }
            self.c.component_checks += 1;
        }
    }

    /// `pending_merge_gap` of every group equals a brute force over the footprint chunks of
    /// different members, capped at the steady gap.
    fn check_merge_gaps(&self) {
        let shift = self.cfg.section_shift;
        let cap = self.cfg.steady_gap_chunks();
        let mut by_section: FxHashMap<SectionPos, Vec<ChunkPos>> = FxHashMap::default();
        let only_loaded = self.loaded.iter().filter(|c| !self.tickets.contains_key(c));
        for &c in self.tickets.keys().chain(only_loaded) {
            by_section
                .entry(SectionPos::of_chunk(c, shift))
                .or_default()
                .push(c);
        }
        let m = self.cfg.merge_link_sections as i32;
        for group in self.rz.pending_merge_groups() {
            let mut best = cap;
            for &a in &group {
                for s in self.rz.sections(a) {
                    let Some(ca) = by_section.get(&s) else {
                        continue;
                    };
                    for dx in -m..=m {
                        for dz in -m..=m {
                            let t = SectionPos::new(s.x + dx, s.z + dz);
                            let Some(b) = self.rz.region_of_section(t) else {
                                continue;
                            };
                            if b == a || !group.contains(&b) {
                                continue;
                            }
                            for &p in ca {
                                for &q in by_section.get(&t).into_iter().flatten() {
                                    best = best.min(cheb(p, q).saturating_sub(1));
                                }
                            }
                        }
                    }
                }
            }
            assert_eq!(
                self.rz.pending_merge_gap(group[0]),
                Some(best),
                "pending_merge_gap differs from brute force for {group:?}"
            );
            // Per pair (the debug check of `WorldRegions`): the group's gap is their minimum.
            let pairs: Vec<u32> = self
                .rz
                .pending_merge_pair_gaps()
                .into_iter()
                .filter(|((a, b), _)| group.contains(a) && group.contains(b))
                .map(|(_, gap)| gap)
                .collect();
            assert_eq!(
                pairs.iter().copied().min().unwrap_or(cap),
                best,
                "pending_merge_pair_gaps differs from brute force for {group:?}"
            );
        }
        // The recomputed pair gaps (the hold checker's) agree with the maintained ones.
        assert_eq!(
            self.rz.pending_merge_pair_gaps_without(|_| false),
            self.rz.pending_merge_pair_gaps(),
            "pending_merge_pair_gaps_without differs from pending_merge_pair_gaps"
        );
    }

    fn check_model(&self) {
        self.rz.check_invariants().unwrap();
        self.check_merge_gaps();
        let mut n = 0;
        for &c in self.tickets.keys() {
            assert_ne!(self.rz.chunk_flags(c) & FootprintKind::Ticket as u8, 0);
            n += 1;
        }
        for &c in &self.loaded {
            assert_ne!(self.rz.chunk_flags(c) & FootprintKind::Loaded as u8, 0);
            if !self.tickets.contains_key(&c) {
                n += 1;
            }
        }
        assert_eq!(self.rz.footprint_chunk_count(), n);
    }

    /// Applies every pending merge, then lets every dead section expire and splits every region.
    fn settle(&mut self) {
        self.now += self.cfg.dead_section_ttl + 1;
        for group in self.rz.pending_merge_groups() {
            let into = group[self.rng.below(group.len() as u64) as usize];
            self.rz
                .apply_merge(group[0], into, &|_: RegionId| true)
                .unwrap();
            self.c.merges += 1;
        }
        let mut regions: Vec<RegionId> = self.rz.regions().collect();
        regions.sort_unstable();
        for r in regions {
            if let Some(plan) = self.rz.plan_split(r, self.now) {
                let out = self.rz.apply_split(&plan).unwrap();
                self.c.splits += out.children.len() as u64;
            }
        }
        self.check_model();
        assert!(self.rz.pending_merge_groups().is_empty());
        self.check_settled_partition();
    }

    /// After `settle`: brute-force O(n²) checks of the region partition.
    fn check_settled_partition(&self) {
        let owners = self.rz.owner_map().snapshot();
        let mut sections: Vec<SectionPos> = owners.keys().copied().collect();
        sections.sort_unstable();
        for s in &sections {
            assert!(
                self.rz.live_chunk_count(*s) > 0,
                "dead section {s:?} survived settle"
            );
        }
        let m = self.cfg.merge_link_sections;
        let split = self.cfg.split_link_sections;
        // RI between all regions (no pending merges remain).
        for (i, a) in sections.iter().enumerate() {
            for b in &sections[i + 1..] {
                if owners[a] != owners[b] {
                    assert!(a.chebyshev(*b) > m, "RI broken after settle: {a:?} {b:?}");
                }
            }
        }
        // Every region is one component under the split link.
        let parts = partition(&self.rz);
        for part in &parts {
            assert_eq!(
                brute_components(part, split - 1).len(),
                1,
                "region not split: {part:?}"
            );
        }
        // Without hysteresis the partition is exactly the brute-force components.
        if split == m + 1 {
            let mut comps = brute_components(&sections, m);
            comps.sort_unstable();
            assert_eq!(comps, parts);
        }
    }

    /// Removes the whole footprint; afterwards nothing may remain.
    fn remove_everything(&mut self) {
        while !self.players.is_empty() {
            self.remove_player(self.players.len() - 1);
        }
        for c in std::mem::take(&mut self.forced) {
            self.remove_ticket(c);
        }
        self.now += 1;
        let mut loaded: Vec<ChunkPos> = self.loaded.drain().collect();
        loaded.sort_unstable_by_key(|c| (c.x, c.y));
        for c in loaded {
            self.remove(c, FootprintKind::Loaded);
        }
        self.to_load.clear();
        self.to_unload.clear();
        assert!(self.tickets.is_empty());
        assert_eq!(self.rz.footprint_chunk_count(), 0);
        self.settle();
        assert_eq!(self.rz.region_count(), 0);
        assert!(self.rz.owner_map().is_empty());
        assert!(self.rz.pending_merge_groups().is_empty());
        self.rz.check_invariants().unwrap();
    }
}

// ------------------------------------------------------------------------------------ cases

/// One random case: 1-50 players walking (and, with `extras`, teleports, forced chunks and
/// delayed loads/unloads), driver merges/splits interleaved, RI after every op.
fn walk_case(tag: u64, case: u64, extras: bool, heavy: bool) -> Counters {
    let mut rng = Rng::new(tag, case);
    let cfg = random_config(&mut rng);
    let mut sim = Sim::new(cfg, rng);
    sim.simulate_loads = extras;
    sim.full_check_every_op = heavy;
    // 1-50 players, log-uniform: every size is covered, small worlds are cheap.
    let u = sim.rng.below(1 << 20) as f64 / f64::from(1 << 20);
    let players = (51f64.powf(u) as usize).clamp(1, 50);
    let extent = sim.rng.range(8, 160 + 8 * players as i32);
    let max_radius = if heavy {
        4
    } else if players > 20 {
        1
    } else {
        3
    };
    for _ in 0..players {
        let center = ChunkPos::new(
            sim.rng.range(-extent, extent),
            sim.rng.range(-extent, extent),
        );
        let radius = sim.rng.range(0, max_radius);
        sim.add_player(Area { center, radius });
    }
    let steps = if heavy { 40 } else { 3 + sim.rng.below(6) };
    let mut stash = Vec::new();
    for _ in 0..steps {
        sim.now += 1 + sim.rng.below(3);
        for i in 0..sim.players.len() {
            if sim.rng.chance(1, 4) {
                continue;
            }
            let p = sim.players[i].center;
            let to = if extras && sim.rng.chance(1, 40) {
                ChunkPos::new(
                    sim.rng.range(-extent, extent),
                    sim.rng.range(-extent, extent),
                )
            } else {
                ChunkPos::new(p.x + sim.rng.range(-1, 1), p.y + sim.rng.range(-1, 1))
            };
            sim.move_player(i, to);
        }
        if extras {
            if sim.rng.chance(1, 3) {
                let c = ChunkPos::new(
                    sim.rng.range(-extent, extent),
                    sim.rng.range(-extent, extent),
                );
                sim.forced.push(c);
                sim.add_ticket(c);
            }
            if !sim.forced.is_empty() && sim.rng.chance(1, 4) {
                let i = sim.rng.below(sim.forced.len() as u64) as usize;
                let c = sim.forced.swap_remove(i);
                sim.remove_ticket(c);
            }
            if sim.players.len() > 1 && sim.rng.chance(1, 20) {
                let i = sim.rng.below(sim.players.len() as u64) as usize;
                sim.remove_player(i);
            }
            if sim.rng.chance(1, 20) {
                let center = ChunkPos::new(
                    sim.rng.range(-extent, extent),
                    sim.rng.range(-extent, extent),
                );
                let radius = sim.rng.range(0, max_radius);
                sim.add_player(Area { center, radius });
            }
            sim.process_loads();
        }
        sim.driver_actions(&mut stash);
        if heavy || sim.rng.chance(1, 8) {
            sim.check_model();
            sim.check_split_components();
        }
    }
    sim.driver_actions(&mut stash);
    sim.check_model();
    sim.check_split_components();
    sim.settle();
    sim.remove_everything();
    sim.c
}

fn run_walks(tag: u64, cases: std::ops::Range<u64>, extras: bool) {
    let mut total = Counters::default();
    for case in cases.clone() {
        let c = walk_case(tag, case, extras, false);
        total.detections += c.detections;
        total.gap_checks += c.gap_checks;
        total.merges += c.merges;
        total.splits += c.splits;
        total.refused_merges += c.refused_merges;
        total.stale_splits += c.stale_splits;
        total.component_checks += c.component_checks;
    }
    let n = cases.end - cases.start;
    // The random cases must actually exercise every path.
    assert!(
        total.detections > n / 20,
        "too few merge detections: {}",
        total.detections
    );
    assert!(
        total.gap_checks > n / 50,
        "too few gap checks: {}",
        total.gap_checks
    );
    assert!(total.merges > n / 20, "too few merges: {}", total.merges);
    assert!(total.splits > n / 50, "too few splits: {}", total.splits);
    assert!(total.refused_merges > 0, "no refused merge");
    assert!(total.stale_splits > 0, "no stale split plan");
    assert!(total.component_checks > n, "too few component checks");
}

#[test]
fn walks_0() {
    run_walks(1, 0..10_000, false);
}

#[test]
fn walks_1() {
    run_walks(1, 10_000..20_000, false);
}

#[test]
fn walks_2() {
    run_walks(1, 20_000..30_000, false);
}

#[test]
fn walks_3() {
    run_walks(1, 30_000..40_000, false);
}

#[test]
fn walks_with_forced_loads_teleports_0() {
    run_walks(2, 0..10_000, true);
}

#[test]
fn walks_with_forced_loads_teleports_1() {
    run_walks(2, 10_000..20_000, true);
}

#[test]
fn walks_with_forced_loads_teleports_2() {
    run_walks(2, 20_000..30_000, true);
}

/// Heavier variant: 2·10^3 long walks (40 steps, larger areas), every invariant checked after
/// every single op and the split plans after every step. Best run with `--release`.
#[test]
#[ignore = "heavy: run with --ignored"]
fn walks_heavy() {
    for case in 0..2_000 {
        walk_case(3, case, case % 2 == 0, true);
    }
}

/// Two players oscillate at section distance `merge_link + 1`: no merge while apart, no split
/// while merged (as long as the distance stays below `split_link`). Exactly one merge and one
/// split over the whole walk.
fn hysteresis_case(case: u64) {
    let mut rng = Rng::new(4, case);
    let merge = 1 + rng.below(3) as u32;
    let cfg = RegionizerConfig {
        section_shift: 1 + rng.below(3) as u32,
        merge_link_sections: merge,
        split_link_sections: merge + 2 + rng.below(2) as u32,
        dead_section_ttl: rng.below(4) * 3,
        split_check_interval: 20,
    };
    let radius = rng.range(0, 4);
    let shift = cfg.section_shift;
    let size = 1i32 << shift;
    let m = cfg.merge_link_sections;
    let split = cfg.split_link_sections;
    let mut sim = Sim::new(cfg, rng);
    let a = Area {
        center: ChunkPos::new(sim.rng.range(0, size - 1), sim.rng.range(0, size - 1)),
        radius,
    };
    sim.add_player(a);
    let bz = sim.rng.range(-size, size);
    let b_at = |x: i32, z: i32| Area {
        center: ChunkPos::new(x, z),
        radius,
    };
    // Start just beyond split_link, then walk towards A.
    let mut start_x = a.center.x;
    while b_at(start_x, bz).section_distance(a, shift) <= split {
        start_x += 1;
    }
    assert!(b_at(start_x, bz).section_distance(a, shift) >= split);
    sim.add_player(b_at(start_x, bz));
    sim.settle();
    assert_eq!(sim.rz.region_count(), 2);
    let dist = |x: i32, z: i32| b_at(x, z).section_distance(a, shift);

    let try_split = |sim: &mut Sim| {
        let mut regions: Vec<RegionId> = sim.rz.regions().collect();
        regions.sort_unstable();
        for r in regions {
            if let Some(plan) = sim.rz.plan_split(r, sim.now) {
                let out = sim.rz.apply_split(&plan).unwrap();
                sim.c.splits += out.children.len() as u64;
            }
        }
    };

    // Phase 1: approach to distance m + 1 and oscillate there.
    let (mut x, mut z) = (start_x, bz);
    while dist(x - 1, z) > m {
        x -= 1;
        sim.now += 1;
        sim.move_player(1, ChunkPos::new(x, z));
    }
    assert_eq!(dist(x, z), m + 1);
    let anchor = x;
    for _ in 0..30 {
        let (nx, nz) = (x + sim.rng.range(-1, 1), z + sim.rng.range(-1, 1));
        if dist(nx, nz) > m && (nx - anchor).abs() <= 2 && (nz - bz).abs() <= 2 {
            (x, z) = (nx, nz);
            sim.now += 1 + sim.rng.below(4);
            sim.move_player(1, ChunkPos::new(x, z));
            try_split(&mut sim);
        }
        assert_eq!(
            sim.c.detections, 0,
            "merge while apart at distance > merge_link"
        );
        assert_eq!(sim.rz.region_count(), 2);
    }

    sim.rz.check_invariants().unwrap();

    // Phase 2: come closer until the merge is detected, apply it.
    while sim.c.detections == 0 {
        // Back to the start row first, so the z distance never keeps the players apart.
        if z == bz {
            x -= 1;
        } else {
            z += (bz - z).signum();
        }
        assert!(x > a.center.x, "walked past A without a merge");
        sim.now += 1;
        sim.move_player(1, ChunkPos::new(x, z));
        assert!(dist(x, z) >= m);
    }
    let group = sim.rz.pending_merge_groups();
    assert_eq!(group.len(), 1);
    sim.rz
        .apply_merge(group[0][0], group[0][1], &|_: RegionId| true)
        .unwrap();
    assert_eq!(sim.rz.region_count(), 1);

    // Phase 3: back to distance m + 1, oscillate inside [m + 1, split - 1]: no split.
    while dist(x, z) <= m {
        x += 1;
        sim.now += 1;
        sim.move_player(1, ChunkPos::new(x, z));
    }
    let anchor = x;
    for _ in 0..30 {
        let (nx, nz) = (x + sim.rng.range(-1, 1), z + sim.rng.range(-1, 1));
        let d = dist(nx, nz);
        if d > m && d < split && (nx - anchor).abs() <= 2 && (nz - bz).abs() <= 2 {
            (x, z) = (nx, nz);
            sim.now += 1 + sim.rng.below(8);
            sim.move_player(1, ChunkPos::new(x, z));
        }
        try_split(&mut sim);
        assert_eq!(sim.c.splits, 0, "split while closer than split_link");
        assert_eq!(sim.rz.region_count(), 1);
    }

    sim.rz.check_invariants().unwrap();

    // Phase 4: far enough apart, the split happens once.
    while dist(x, z) < split {
        x += 1;
        sim.now += 1;
        sim.move_player(1, ChunkPos::new(x, z));
    }
    sim.now += cfg.dead_section_ttl + 1;
    try_split(&mut sim);
    assert_eq!(sim.rz.region_count(), 2);
    assert_eq!((sim.c.detections, sim.c.splits), (1, 1));
    sim.remove_everything();
}

#[test]
fn hysteresis_no_flapping_0() {
    for case in 0..5_000 {
        hysteresis_case(case);
    }
}

#[test]
fn hysteresis_no_flapping_1() {
    for case in 5_000..10_000 {
        hysteresis_case(case);
    }
}

/// Merge two settled regions that are at least `split_link` apart through a short-lived bridge,
/// then split again: the owner map partition is the one before.
fn split_merge_case(case: u64) -> bool {
    let mut rng = Rng::new(5, case);
    let cfg = random_config(&mut rng);
    let mut sim = Sim::new(cfg, rng);
    let size = 1i32 << cfg.section_shift;
    let players = 2 + sim.rng.below(7) as usize;
    let extent = (cfg.split_link_sections as i32 + 2) * size * 2;
    for _ in 0..players {
        let center = ChunkPos::new(
            sim.rng.range(-extent, extent),
            sim.rng.range(-extent, extent),
        );
        let radius = sim.rng.range(0, 3);
        sim.add_player(Area { center, radius });
    }
    sim.settle();
    let before = partition(&sim.rz);
    let owners = sim.rz.owner_map().snapshot();
    let m = cfg.merge_link_sections as i32;

    // Find an unowned section within merge_link of ≥ 2 regions that are pairwise ≥ split_link
    // apart.
    let region_distance = |a: RegionId, b: RegionId| {
        let mut best = u32::MAX;
        for s in sim.rz.sections(a) {
            for t in sim.rz.sections(b) {
                best = best.min(s.chebyshev(t));
            }
        }
        best
    };
    let mut candidates: Vec<SectionPos> = Vec::new();
    for s in owners.keys() {
        for dx in -m..=m {
            for dz in -m..=m {
                let t = SectionPos::new(s.x + dx, s.z + dz);
                if !owners.contains_key(&t) && !candidates.contains(&t) {
                    candidates.push(t);
                }
            }
        }
    }
    candidates.sort_unstable();
    let bridge = candidates.into_iter().find(|&t| {
        let mut near: Vec<RegionId> = Vec::new();
        for dx in -m..=m {
            for dz in -m..=m {
                if let Some(&r) = owners.get(&SectionPos::new(t.x + dx, t.z + dz))
                    && !near.contains(&r)
                {
                    near.push(r);
                }
            }
        }
        near.len() >= 2
            && near.iter().enumerate().all(|(i, &a)| {
                near[i + 1..]
                    .iter()
                    .all(|&b| region_distance(a, b) >= cfg.split_link_sections)
            })
    });
    let Some(bridge) = bridge else {
        sim.remove_everything();
        return false;
    };
    let chunk = ChunkPos::new(
        (bridge.x << cfg.section_shift) + sim.rng.range(0, size - 1),
        (bridge.z << cfg.section_shift) + sim.rng.range(0, size - 1),
    );
    sim.now += 1;
    sim.forced.push(chunk);
    sim.add_ticket(chunk);
    let group = sim.rz.pending_merge_groups();
    assert_eq!(group.len(), 1, "bridge did not start a merge");
    let group = group.into_iter().next().unwrap_or_default();
    if sim.rng.chance(1, 2) {
        // The bridge goes away before the merge is applied.
        sim.forced.clear();
        sim.now += 1;
        sim.remove_ticket(chunk);
    }
    let into = group[sim.rng.below(group.len() as u64) as usize];
    let out = sim
        .rz
        .apply_merge(group[0], into, &|_: RegionId| true)
        .unwrap();
    assert_eq!(out.into, into);
    assert_eq!(sim.rz.region_count(), before.len() - group.len() + 1);
    if let Some(c) = sim.forced.pop() {
        sim.now += 1;
        sim.remove_ticket(c);
    }
    sim.settle();
    assert_eq!(
        partition(&sim.rz),
        before,
        "split ∘ merge is not the identity"
    );
    sim.remove_everything();
    true
}

#[test]
fn split_after_merge_is_identity() {
    let mut executed = 0;
    for case in 0..10_000 {
        if split_merge_case(case) {
            executed += 1;
        }
    }
    assert!(
        executed > 2_000,
        "only {executed} identity cases had a bridge"
    );
}

/// Plans for random regions equal the brute-force partition, including dead-section pruning.
fn components_case(case: u64) -> u64 {
    let mut rng = Rng::new(6, case);
    let cfg = random_config(&mut rng);
    let mut sim = Sim::new(cfg, rng);
    let size = 1i32 << cfg.section_shift;
    let extent = sim.rng.range(size, size * 12);
    for _ in 0..=sim.rng.below(12) {
        let center = ChunkPos::new(
            sim.rng.range(-extent, extent),
            sim.rng.range(-extent, extent),
        );
        let radius = sim.rng.range(0, 3);
        sim.add_player(Area { center, radius });
    }
    // Everything merged into few regions first, so splits have work to do.
    for group in sim.rz.pending_merge_groups() {
        sim.rz
            .apply_merge(group[0], group[0], &|_: RegionId| true)
            .unwrap();
    }
    for _ in 0..4 {
        sim.now += sim.rng.below(cfg.dead_section_ttl + 2);
        for i in 0..sim.players.len() {
            let p = sim.players[i].center;
            let to = ChunkPos::new(
                p.x + sim.rng.range(-size, size),
                p.y + sim.rng.range(-size, size),
            );
            sim.move_player(i, to);
        }
        for group in sim.rz.pending_merge_groups() {
            sim.rz
                .apply_merge(group[0], group[0], &|_: RegionId| true)
                .unwrap();
        }
        sim.check_split_components();
        sim.check_model();
    }
    sim.settle();
    sim.remove_everything();
    sim.c.component_checks
}

#[test]
fn split_plan_equals_brute_force_0() {
    let checks: u64 = (0..5_000).map(components_case).sum();
    assert!(checks > 5_000);
}

#[test]
fn split_plan_equals_brute_force_1() {
    let checks: u64 = (5_000..10_000).map(components_case).sum();
    assert!(checks > 5_000);
}

// ------------------------------------------------------------------------------------ unit cases

#[test]
fn config_validation() {
    assert!(RegionizerConfig::default().validate().is_ok());
    let cfg = RegionizerConfig::default();
    assert_eq!(cfg.detection_gap_chunks(), 8);
    assert_eq!(cfg.steady_gap_chunks(), 16);
    let bad = RegionizerConfig {
        merge_link_sections: 0,
        ..cfg
    };
    assert!(Regionizer::new(bad).is_err());
    let bad = RegionizerConfig {
        split_link_sections: 2,
        ..cfg
    };
    assert!(bad.validate().is_err());
    // Section sizes are capped: shift 16 used to make every gap query probe 2^32 positions.
    let big = RegionizerConfig {
        section_shift: 7,
        ..cfg
    };
    assert!(big.validate().is_err());
    let max = RegionizerConfig {
        section_shift: 6,
        ..cfg
    };
    assert!(max.validate().is_ok());
}

#[test]
fn birth_join_merge_and_gap() {
    let cfg = RegionizerConfig::default();
    let mut rz = new_regionizer(cfg);
    let a = rz.add_chunk(ChunkPos::new(0, 0), FootprintKind::Ticket);
    let FootprintChange::SectionLive {
        region: ra,
        created: true,
        merge: None,
        ..
    } = a
    else {
        panic!("{a:?}")
    };
    // Same flag again and another flag on the same chunk: no footprint change.
    assert_eq!(
        rz.add_chunk(ChunkPos::new(0, 0), FootprintKind::Ticket),
        FootprintChange::None
    );
    assert_eq!(
        rz.add_chunk(ChunkPos::new(0, 0), FootprintKind::Loaded),
        FootprintChange::None
    );
    // Section (3, 0) is 3 sections away: a second region.
    let b = rz.add_chunk(ChunkPos::new(24, 0), FootprintKind::Ticket);
    let FootprintChange::SectionLive {
        region: rb,
        created: true,
        ..
    } = b
    else {
        panic!("{b:?}")
    };
    assert_ne!(ra, rb);
    // Chunk 16 is in section 2: within merge_link of both.
    let c = rz.add_chunk(ChunkPos::new(16, 0), FootprintKind::Ticket);
    let FootprintChange::SectionLive {
        region,
        merge: Some(merge),
        ..
    } = c
    else {
        panic!("{c:?}")
    };
    // Section 2 is nearer to B's section 3 than to A's section 0: it joins B.
    assert_eq!(region, rb);
    assert_eq!(merge.group, vec![ra.min(rb), ra.max(rb)]);
    // The gap between A's chunk 0 and B's chunks 16 and 24: 15 chunks between 0 and 16.
    assert_eq!(rz.pending_merge_gap(ra), Some(15));
    rz.check_invariants().unwrap();
    // A split is refused while the merge is pending; a merge needs every partner held.
    assert!(rz.plan_split(ra, 0).is_none());
    assert_eq!(
        rz.apply_merge(ra, rb, &|r: RegionId| r == ra),
        Err(MergeError::NotHeld(rb))
    );
    let out = rz.apply_merge(rb, rb, &|_: RegionId| true).unwrap();
    assert_eq!(out.absorbed, vec![ra]);
    assert_eq!(rz.region_of_chunk(ChunkPos::new(0, 0)), Some(rb));
    assert_eq!(
        rz.owner_map().owner_of_chunk(ChunkPos::new(17, 3)),
        Some(rb)
    );
    rz.check_invariants().unwrap();
}

#[test]
fn stale_split_plan_is_refused() {
    let cfg = RegionizerConfig {
        dead_section_ttl: 0,
        ..RegionizerConfig::default()
    };
    let mut rz = new_regionizer(cfg);
    rz.add_chunk(ChunkPos::new(0, 0), FootprintKind::Ticket);
    rz.add_chunk(ChunkPos::new(8, 0), FootprintKind::Ticket);
    let r = rz.region_of_chunk(ChunkPos::new(0, 0)).unwrap();
    rz.remove_chunk(ChunkPos::new(8, 0), FootprintKind::Ticket, 5);
    assert_eq!(rz.dead_since(SectionPos::new(1, 0)), Some(5));
    let plan = rz.plan_split(r, 5).unwrap();
    assert_eq!(plan.prune(), &[SectionPos::new(1, 0)]);
    // The section revives: the plan is stale.
    rz.add_chunk(ChunkPos::new(9, 0), FootprintKind::Loaded);
    assert_eq!(rz.apply_split(&plan), Err(SplitError::Stale(r)));
    rz.check_invariants().unwrap();
}

/// Regression: the region with the larger id grows contiguously toward the smaller one. The born
/// section used to join the smallest id, so B's own edge chunk went to A and the pending gap was 0
/// at detection.
#[test]
fn growth_from_larger_id_keeps_detection_gap() {
    let cfg = RegionizerConfig::default();
    let mut rz = new_regionizer(cfg);
    let sa = section_live(&mut rz, ChunkPos::new(0, 0));
    let sb = section_live(&mut rz, ChunkPos::new(24, 0));
    let (ra, rb) = (
        rz.region_of_section(sa).unwrap(),
        rz.region_of_section(sb).unwrap(),
    );
    assert!(ra < rb);
    // B's ticket ring reaches chunk 23 (section 2): within merge_link of both.
    let c = rz.add_chunk(ChunkPos::new(23, 0), FootprintKind::Ticket);
    let FootprintChange::SectionLive {
        region,
        merge: Some(merge),
        ..
    } = c
    else {
        panic!("{c:?}")
    };
    assert_eq!(region, rb, "the section grew from B");
    assert_eq!(merge.group, vec![ra, rb]);
    let gap = rz.pending_merge_gap(ra).unwrap();
    assert!(gap >= cfg.detection_gap_chunks(), "gap {gap} at detection");
    // The real gap is 22 chunks; gaps from the steady gap up are reported as the steady gap.
    assert_eq!(gap, cfg.steady_gap_chunks());
    // The tracked gap follows further growth and shrinking.
    for x in (16..23).rev() {
        rz.add_chunk(ChunkPos::new(x, 0), FootprintKind::Ticket);
    }
    assert_eq!(rz.pending_merge_gap(rb), Some(15));
    // Chunk 15 (section 1) is one section from both: the tie goes to the smaller id.
    let c = rz.add_chunk(ChunkPos::new(15, 0), FootprintKind::Ticket);
    assert!(matches!(c, FootprintChange::SectionLive { region, .. } if region == ra));
    assert_eq!(rz.pending_merge_gap(rb), Some(0));
    assert_eq!(rz.pending_merge_pair_gaps(), vec![((ra, rb), 0)]);
    // Chunk 15 is right next to B's chunk 16, and the other way round; A's chunk 0 is far.
    assert_eq!(rz.close_foreign_regions(ChunkPos::new(15, 0), 3), vec![rb]);
    assert_eq!(rz.close_foreign_regions(ChunkPos::new(16, 0), 3), vec![ra]);
    assert!(rz.close_foreign_regions(ChunkPos::new(0, 0), 3).is_empty());
    // Without chunk 15 the pair is as far apart as before it came.
    assert_eq!(
        rz.pending_merge_pair_gaps_without(|c| c == ChunkPos::new(15, 0)),
        vec![((ra, rb), 15)]
    );
    rz.check_invariants().unwrap();
    rz.remove_chunk(ChunkPos::new(15, 0), FootprintKind::Ticket, 1);
    assert_eq!(rz.pending_merge_gap(rb), Some(15));
    rz.remove_chunk(ChunkPos::new(16, 0), FootprintKind::Ticket, 2);
    assert_eq!(
        rz.pending_merge_gap(rb),
        Some(16),
        "capped at the steady gap"
    );
    rz.check_invariants().unwrap();
}

fn section_live(rz: &mut Regionizer, c: ChunkPos) -> SectionPos {
    rz.add_chunk(c, FootprintKind::Ticket);
    rz.section_of(c)
}

/// A birth prefers a region with a live section nearby over one that is only near through dead
/// sections; the dead-only neighbour still joins the pending merge (dead sections count for RI).
#[test]
fn birth_prefers_live_neighbour_over_dead() {
    let cfg = RegionizerConfig::default();
    let mut rz = new_regionizer(cfg);
    rz.add_chunk(ChunkPos::new(0, 0), FootprintKind::Ticket);
    rz.add_chunk(ChunkPos::new(8, 0), FootprintKind::Ticket);
    let ra = rz.region_of_chunk(ChunkPos::new(0, 0)).unwrap();
    rz.remove_chunk(ChunkPos::new(8, 0), FootprintKind::Ticket, 1);
    rz.add_chunk(ChunkPos::new(40, 0), FootprintKind::Ticket);
    let rb = rz.region_of_chunk(ChunkPos::new(40, 0)).unwrap();
    // Section 3: two sections from A's dead section 1 and from B's live section 5.
    let c = rz.add_chunk(ChunkPos::new(24, 0), FootprintKind::Ticket);
    let FootprintChange::SectionLive {
        region,
        merge: Some(merge),
        ..
    } = c
    else {
        panic!("{c:?}")
    };
    assert_eq!(region, rb);
    assert_eq!(merge.group, vec![ra, rb]);
    // The only close pair has a dead side: the gap is the steady cap.
    assert_eq!(rz.pending_merge_gap(ra), Some(cfg.steady_gap_chunks()));
    rz.check_invariants().unwrap();
}

/// A region with a pending merge never asks for a split check (the plan would be refused).
#[test]
fn no_split_check_while_merge_pending() {
    let cfg = RegionizerConfig::default();
    let mut rz = new_regionizer(cfg);
    for x in 0..6 {
        rz.add_chunk(ChunkPos::new(x * 8, 0), FootprintKind::Ticket);
    }
    for x in 1..6 {
        rz.remove_chunk(ChunkPos::new(x * 8, 0), FootprintKind::Ticket, 1);
    }
    let ra = rz.region_of_chunk(ChunkPos::new(0, 0)).unwrap();
    assert!(rz.wants_split_check(ra));
    rz.add_chunk(ChunkPos::new(0, 32), FootprintKind::Ticket);
    rz.add_chunk(ChunkPos::new(0, 16), FootprintKind::Ticket);
    assert!(rz.is_pending_merge(ra));
    assert!(!rz.wants_split_check(ra));
    assert!(rz.plan_split(ra, 1_000).is_none());
    rz.check_invariants().unwrap();
}

/// The dragon arena: a pinned unit is one region, whatever the link distances say.
#[test]
fn pinned_unit_is_one_region() {
    let cfg = RegionizerConfig {
        merge_link_sections: 1,
        split_link_sections: 2,
        dead_section_ttl: 0,
        ..RegionizerConfig::default()
    };
    let mut rz = new_regionizer(cfg);
    let arena: Vec<SectionPos> = (-2..=1)
        .flat_map(|x| (-2..=1).map(move |z| SectionPos::new(x, z)))
        .collect();
    let (unit, merge) = rz.pin_unit(&arena).unwrap();
    assert_eq!(merge, None);
    assert_eq!(
        rz.pin_unit(&[SectionPos::new(0, 0)]),
        Err(PinError::Overlap(SectionPos::new(0, 0)))
    );
    // Opposite corners, three sections apart (merge_link 1): still one region.
    rz.add_chunk(ChunkPos::new(-16, -16), FootprintKind::Ticket);
    let c = rz.add_chunk(ChunkPos::new(8, 8), FootprintKind::Ticket);
    assert!(matches!(
        c,
        FootprintChange::SectionLive { created: false, .. }
    ));
    let r = rz.region_of_chunk(ChunkPos::new(8, 8)).unwrap();
    assert_eq!(rz.region_count(), 1);
    assert!(rz.plan_split(r, 1).is_none(), "split inside the arena");
    rz.check_invariants().unwrap();
    // Unpinned, the corners are split_link apart and separate.
    assert!(rz.unpin_unit(unit));
    let plan = rz.plan_split(r, 1).unwrap();
    assert_eq!(plan.components().len(), 2);
    rz.apply_split(&plan).unwrap();
    // Pinning over two regions starts their merge.
    let (_, merge) = rz.pin_unit(&arena).unwrap();
    assert_eq!(merge.map(|m| m.group.len()), Some(2));
    rz.check_invariants().unwrap();
}

#[derive(Default)]
struct Events {
    log: Vec<String>,
    early: bool,
}

struct Hook {
    events: Arc<std::sync::Mutex<Events>>,
    owners: Arc<super::regionizer::OwnerMap>,
}

impl RegionLifecycle for Hook {
    fn on_created(&mut self, region: RegionId, parent: Option<RegionId>) {
        let mut e = self.events.lock().unwrap();
        // The id must not be visible to owner-map readers before its record exists.
        if self.owners.snapshot().values().any(|&r| r == region) {
            e.early = true;
        }
        e.log.push(format!("created {region} {parent:?}"));
    }

    fn on_absorbed(&mut self, region: RegionId, into: RegionId) {
        self.events
            .lock()
            .unwrap()
            .log
            .push(format!("absorbed {region} {into}"));
    }

    fn on_removed(&mut self, region: RegionId) {
        self.events
            .lock()
            .unwrap()
            .log
            .push(format!("removed {region}"));
    }
}

/// Lifecycle hooks run before the owner map shows a new id; merge and split outcomes carry the
/// moved and pruned sections; the owner-map epoch brackets multi-section rewrites.
#[test]
fn lifecycle_hooks_and_outcomes() {
    let cfg = RegionizerConfig {
        dead_section_ttl: 0,
        ..RegionizerConfig::default()
    };
    let mut rz = new_regionizer(cfg);
    let events = Arc::new(std::sync::Mutex::new(Events::default()));
    let owners = rz.owner_map();
    rz.set_lifecycle(Box::new(Hook {
        events: events.clone(),
        owners: owners.clone(),
    }));
    rz.add_chunk(ChunkPos::new(0, 0), FootprintKind::Ticket);
    rz.add_chunk(ChunkPos::new(32, 0), FootprintKind::Ticket);
    rz.add_chunk(ChunkPos::new(16, 0), FootprintKind::Ticket);
    let (ra, rb) = (1, 2);
    let epoch = owners.epoch();
    let out = rz.apply_merge(ra, ra, &|_: RegionId| true).unwrap();
    assert!(owners.unchanged_since(owners.epoch()));
    assert!(!owners.unchanged_since(epoch), "a merge bumps the epoch");
    assert_eq!(out.absorbed, vec![rb]);
    let mut moved = out.moved[0].1.clone();
    moved.sort_unstable();
    assert_eq!(out.moved[0].0, rb);
    assert_eq!(moved.len(), out.moved_sections);
    // Remove the bridge: section 2 dies and is pruned, A and the far part split.
    rz.remove_chunk(ChunkPos::new(16, 0), FootprintKind::Ticket, 3);
    let plan = rz.plan_split(ra, 3).unwrap();
    let out = rz.apply_split(&plan).unwrap();
    assert_eq!(out.pruned, vec![SectionPos::new(2, 0)]);
    assert_eq!(out.children.len(), 1);
    let child = out.children[0];
    // Remove everything of the child: it disappears.
    let far = rz.region_of_chunk(ChunkPos::new(32, 0)).unwrap();
    rz.remove_chunk(ChunkPos::new(32, 0), FootprintKind::Ticket, 4);
    rz.remove_chunk(ChunkPos::new(0, 0), FootprintKind::Ticket, 4);
    for r in [ra, child] {
        let plan = rz.plan_split(r, 4).unwrap();
        assert!(rz.apply_split(&plan).unwrap().removed);
    }
    assert!(rz.owner_map().is_empty());
    rz.check_invariants().unwrap();
    let e = events.lock().unwrap();
    assert!(!e.early, "an id reached the owner map before on_created");
    assert_eq!(
        e.log,
        vec![
            format!("created {ra} None"),
            format!("created {rb} None"),
            format!("absorbed {rb} {ra}"),
            format!("created {child} Some({ra})"),
            format!("removed {}", if far == ra { child } else { ra }),
            format!("removed {}", if far == ra { ra } else { child }),
        ]
    );
}
