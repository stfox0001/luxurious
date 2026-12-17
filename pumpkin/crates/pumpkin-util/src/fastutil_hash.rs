//! Iteration order of fastutil's `Int2ObjectOpenHashMap` (8.5, as in the vanilla 26.3 server).
//!
//! Vanilla keeps raids in an `Int2ObjectOpenHashMap<Raid>` (`Raids.raidMap`): raids tick in its
//! order and `Raids.getNearbyRaid` keeps the first of equally near raids. [`IntKeyOrder`] keeps
//! the keys as fastutil does: linear probing over `HashCommon.mix`, the default table (32
//! slots for 16 expected entries, load factor 0.75), growth on insert, shrinking on `remove`,
//! and the backward-shift deletion with the "wrapped" list of an iterator that removes while it
//! iterates. Its order is the one vanilla sees.

/// `Hash.DEFAULT_INITIAL_SIZE`.
const DEFAULT_INITIAL_SIZE: usize = 16;
/// `Hash.DEFAULT_LOAD_FACTOR`.
const LOAD_FACTOR: f32 = 0.75;

/// `HashCommon.mix(int)`.
const fn mix(x: i32) -> i32 {
    let h = x.wrapping_mul(0x9E37_79B9u32 as i32);
    h ^ ((h as u32) >> 16) as i32
}

/// `HashCommon.arraySize(expected, f)`.
fn array_size(expected: usize) -> usize {
    let needed = (expected as f32 / LOAD_FACTOR).ceil() as usize;
    needed.next_power_of_two().max(2)
}

/// `HashCommon.maxFill(n, f)`.
fn max_fill(n: usize) -> usize {
    ((n as f32 * LOAD_FACTOR).ceil() as usize).min(n - 1)
}

/// The key table of a fastutil `Int2ObjectOpenHashMap` (`new Int2ObjectOpenHashMap<>()`).
#[derive(Clone, Debug)]
pub struct IntKeyOrder {
    /// `key[0..n]`; 0 marks a free slot (key 0 itself is the "null key", kept apart).
    key: Vec<i32>,
    contains_null_key: bool,
    n: usize,
    min_n: usize,
    max_fill: usize,
    size: usize,
}

impl Default for IntKeyOrder {
    fn default() -> Self {
        Self::new()
    }
}

impl IntKeyOrder {
    #[must_use]
    pub fn new() -> Self {
        let n = array_size(DEFAULT_INITIAL_SIZE);
        Self {
            key: vec![0; n],
            contains_null_key: false,
            n,
            min_n: n,
            max_fill: max_fill(n),
            size: 0,
        }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.size
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.size == 0
    }

    const fn mask(&self) -> usize {
        self.n - 1
    }

    const fn slot(&self, k: i32) -> usize {
        (mix(k) as u32 as usize) & self.mask()
    }

    /// `find`: `Ok(slot)` of `k`, else `Err(free slot)` (`n` for the null key).
    fn find(&self, k: i32) -> Result<usize, usize> {
        if k == 0 {
            return if self.contains_null_key {
                Ok(self.n)
            } else {
                Err(self.n)
            };
        }
        let mut pos = self.slot(k);
        loop {
            match self.key[pos] {
                0 => return Err(pos),
                curr if curr == k => return Ok(pos),
                _ => pos = (pos + 1) & self.mask(),
            }
        }
    }

    #[must_use]
    pub fn contains(&self, k: i32) -> bool {
        self.find(k).is_ok()
    }

    /// `put` of a new key (`insert`); `false` if `k` is already there.
    pub fn insert(&mut self, k: i32) -> bool {
        let Err(pos) = self.find(k) else {
            return false;
        };
        if pos == self.n {
            self.contains_null_key = true;
        } else {
            self.key[pos] = k;
        }
        // `if (size++ >= maxFill)`.
        self.size += 1;
        if self.size > self.max_fill {
            self.rehash(array_size(self.size + 1));
        }
        true
    }

    /// `remove(k)` (`removeEntry` / `removeNullEntry`, which may shrink the table).
    pub fn remove(&mut self, k: i32) -> bool {
        let Ok(pos) = self.find(k) else {
            return false;
        };
        if pos == self.n {
            self.contains_null_key = false;
        } else {
            self.shift_keys(pos, None);
        }
        self.size -= 1;
        self.maybe_shrink();
        true
    }

    fn maybe_shrink(&mut self) {
        if self.n > self.min_n && self.size < self.max_fill / 4 && self.n > DEFAULT_INITIAL_SIZE {
            self.rehash(self.n / 2);
        }
    }

    /// `shiftKeys`: backward-shift deletion of slot `pos`. The iterator's own copy records the
    /// entries that move from past the table end to before it in `wrapped`.
    fn shift_keys(&mut self, mut pos: usize, mut wrapped: Option<&mut Vec<i32>>) {
        let mask = self.mask();
        loop {
            let last = pos;
            pos = (last + 1) & mask;
            let curr = loop {
                let curr = self.key[pos];
                if curr == 0 {
                    self.key[last] = 0;
                    return;
                }
                let slot = self.slot(curr);
                let moves = if last <= pos {
                    last >= slot || slot > pos
                } else {
                    last >= slot && slot > pos
                };
                if moves {
                    break curr;
                }
                pos = (pos + 1) & mask;
            };
            if pos < last
                && let Some(wrapped) = wrapped.as_deref_mut()
            {
                wrapped.push(curr);
            }
            self.key[last] = curr;
        }
    }

    /// `rehash(newN)`: the old table is walked from its end.
    fn rehash(&mut self, new_n: usize) {
        let mask = new_n - 1;
        let mut new_key = vec![0; new_n];
        let real_size = self.size - usize::from(self.contains_null_key);
        let mut i = self.n;
        for _ in 0..real_size {
            i -= 1;
            while self.key[i] == 0 {
                i -= 1;
            }
            let mut pos = (mix(self.key[i]) as u32 as usize) & mask;
            while new_key[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            new_key[pos] = self.key[i];
        }
        self.n = new_n;
        self.max_fill = max_fill(new_n);
        self.key = new_key;
    }

    /// The keys in iteration order (`keySet().iterator()`, `values().iterator()`): the null key
    /// first, then the table from its end.
    pub fn iter(&self) -> impl Iterator<Item = i32> + '_ {
        self.contains_null_key
            .then_some(0)
            .into_iter()
            .chain(self.key.iter().rev().copied().filter(|&k| k != 0))
    }

    /// Walks the keys as an iterator of the map does and calls `iterator.remove()` on each key
    /// for which `remove` returns `true` (`Raids.tick`). Returns the keys in the order visited.
    pub fn iterate_removing(&mut self, mut remove: impl FnMut(i32) -> bool) -> Vec<i32> {
        let mut visited = Vec::with_capacity(self.size);
        let mut pos = self.n as isize;
        let mut left = self.size;
        let mut must_return_null_key = self.contains_null_key;
        let mut wrapped: Vec<i32> = Vec::new();
        while left != 0 {
            left -= 1;
            // `last`: `Some(slot)`, or `None` for an entry of the wrapped list.
            let (k, last) = if must_return_null_key {
                must_return_null_key = false;
                (0, Some(self.n))
            } else {
                loop {
                    pos -= 1;
                    if pos < 0 {
                        break (wrapped[(-pos - 1) as usize], None);
                    }
                    let k = self.key[pos as usize];
                    if k != 0 {
                        break (k, Some(pos as usize));
                    }
                }
            };
            visited.push(k);
            if !remove(k) {
                continue;
            }
            match last {
                Some(slot) if slot == self.n => {
                    self.contains_null_key = false;
                    self.size -= 1;
                }
                Some(slot) => {
                    self.shift_keys(slot, Some(&mut wrapped));
                    self.size -= 1;
                }
                // A wrapped entry goes through the map's own `remove`.
                None => {
                    self.remove(k);
                }
            }
        }
        visited
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SplitMix(u64);

    impl SplitMix {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn rnd(&mut self, bound: usize) -> usize {
            ((self.next() >> 33) % bound as u64) as usize
        }
    }

    const P: u64 = 0x0100_0000_01b3;

    /// `(seed, final size, checksum)` from `IntMapOrder.java` (fastutil 8.5.18 of the vanilla
    /// 26.3 server): puts, removes, iterator removals and plain walks; seeds above 20 grow the
    /// table past 100 keys and shrink it again.
    const REFERENCE: [(u64, usize, u64); 40] = [
        (1, 3, 0x3a14_5d46_808d_5163),
        (2, 0, 0x83b1_fb5a_e0be_57e0),
        (3, 10, 0x1178_36ea_00af_3939),
        (4, 6, 0x6906_1385_9159_a4c4),
        (5, 6, 0x33fa_cda0_b782_4217),
        (6, 2, 0x959f_8d98_4b53_c7c0),
        (7, 5, 0xe2f2_cd0d_93bf_f9db),
        (8, 5, 0x0380_1809_7e30_59c4),
        (9, 2, 0xfdad_fb48_ac87_2db7),
        (10, 6, 0x43fb_febe_11f7_4281),
        (11, 4, 0x3ec3_15b5_62ed_a8c6),
        (12, 7, 0xf697_974d_2fbd_6f8e),
        (13, 5, 0x869b_28ca_1faf_26f6),
        (14, 6, 0x6f97_1abb_61fc_95e1),
        (15, 7, 0x49cb_3452_18c5_49e6),
        (16, 11, 0x3ace_35f7_b1d2_b2c9),
        (17, 3, 0xe637_5371_87a7_b8e3),
        (18, 1, 0x4628_876e_c424_3706),
        (19, 7, 0xf3f4_5141_37d0_3ec4),
        (20, 5, 0x1b58_2495_9a51_5e6d),
        (21, 15, 0x882c_b0d3_c2ca_dc23),
        (22, 14, 0x89e7_f858_7edf_f948),
        (23, 32, 0xbb6e_b1d2_11c8_82cb),
        (24, 12, 0x119b_7a49_d728_91e7),
        (25, 47, 0x73b9_ff21_5e2a_0c83),
        (26, 8, 0xa235_7fac_cb2c_d257),
        (27, 25, 0x6764_2520_5bae_a866),
        (28, 19, 0x6817_483c_c8ff_22f2),
        (29, 14, 0xea92_7b85_eaf6_aec4),
        (30, 14, 0xaf4f_f0fc_b6d3_ff60),
        (31, 11, 0xd574_7267_4143_275f),
        (32, 7, 0xe607_7743_83b1_46f2),
        (33, 11, 0x3cbb_651f_c231_e47c),
        (34, 11, 0x2102_45cf_5e21_b186),
        (35, 26, 0xa3a1_3520_0c68_ff41),
        (36, 6, 0x625d_23c5_b1ce_160e),
        (37, 16, 0xe6ee_f53f_9a15_10df),
        (38, 16, 0x29b6_98cc_bb9a_eebb),
        (39, 27, 0xe641_e897_24dc_1eef),
        (40, 23, 0x0738_0c48_c67b_1a8c),
    ];

    #[test]
    fn orders_match_fastutil() {
        for &(seed, size, checksum) in &REFERENCE {
            let mut r = SplitMix(7000 + seed);
            let mut keys = IntKeyOrder::new();
            let mut next_id = 1;
            let sequential = seed % 2 == 0;
            let steps = 50 + r.rnd(600);
            let growing = seed > 20;
            let mut c = 0xcbf2_9ce4_8422_2325u64;
            let fold = |c: &mut u64, v: i32| *c = (*c ^ u64::from(v as u32)).wrapping_mul(P);
            for step in 0..steps {
                let roll = r.rnd(10);
                if roll < if growing { 7 } else { 5 } {
                    let key = if sequential {
                        next_id += 1;
                        next_id
                    } else if r.rnd(40) == 0 {
                        0
                    } else {
                        r.next() as i32
                    };
                    keys.insert(key);
                } else if roll < if growing { 8 } else { 7 } {
                    if !keys.is_empty() {
                        let index = r.rnd(keys.len());
                        let key = keys.iter().nth(index).unwrap();
                        assert!(keys.remove(key));
                    }
                } else if roll < 9 {
                    let modulus = if growing && step < steps / 2 {
                        20 + r.rnd(20)
                    } else {
                        2 + r.rnd(4)
                    } as i32;
                    keys.iterate_removing(|key| {
                        fold(&mut c, key);
                        (key ^ step as i32).rem_euclid(modulus) == 0
                    });
                } else {
                    for key in keys.iter() {
                        fold(&mut c, key);
                    }
                }
                fold(&mut c, keys.len() as i32);
            }
            for key in keys.iter() {
                fold(&mut c, key);
            }
            assert_eq!((keys.len(), c), (size, checksum), "seed {seed}");
        }
    }

    #[test]
    fn sequential_ids_follow_the_mixed_slots() {
        let mut keys = IntKeyOrder::new();
        for id in 2..=6 {
            keys.insert(id);
        }
        let mut expected: Vec<i32> = (2..=6).collect();
        expected.sort_by_key(|&k| std::cmp::Reverse(mix(k) as u32 & 31));
        assert_eq!(keys.iter().collect::<Vec<_>>(), expected);
        assert!(!keys.insert(4));
        assert!(keys.remove(4));
        assert!(!keys.contains(4));
        assert_eq!(keys.len(), 4);
    }
}
