//! Orders checked against `java.util.HashSet<net.minecraft.core.BlockPos>` from the vanilla 26.3
//! server jar on `OpenJDK` 25 (harness `HashOrder.java`, recorded in `impl_vphash.md`).

use super::*;
use crate::math::vector3::Vector3;

struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn rnd(&mut self, bound: i32) -> i32 {
        ((self.next() >> 33) % bound as u64) as i32
    }
}

const P: u64 = 0x0100_0000_01b3;

fn fold(mut c: u64, set: &JavaHashSet<BlockPos>) -> u64 {
    for pos in set {
        c = (c ^ u64::from(pos.0.x as u32)).wrapping_mul(P);
        c = (c ^ u64::from(pos.0.y as u32)).wrapping_mul(P);
        c = (c ^ u64::from(pos.0.z as u32)).wrapping_mul(P);
    }
    (c ^ set.len() as u64).wrapping_mul(P)
}

fn pos(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos(Vector3::new(x, y, z))
}

/// `(family, seed, final size, checksum of the orders)` from `HashOrder.java`.
const REFERENCE: [(i32, i64, usize, u64); 60] = [
    (0, 1, 157, 0x46fb01305e052a1a),
    (0, 2, 423, 0x4f5891ed66dbfd79),
    (0, 3, 639, 0xa64496e8b63ed66e),
    (0, 4, 183, 0xc51a5d80b3d0de9a),
    (0, 5, 574, 0xd386b7109ffe184a),
    (0, 6, 425, 0x9d54b5fd52954355),
    (0, 7, 649, 0x76d98f199e37a5e9),
    (0, 8, 197, 0x208268ce630e7ec0),
    (0, 9, 480, 0x93c55a0cefa94492),
    (0, 10, 702, 0xd472cb63de980c38),
    (0, 11, 431, 0x87fe79ea8c0412d0),
    (0, 12, 111, 0x12208e61de6d1560),
    (0, 13, 946, 0x65c327d3f395cd92),
    (0, 14, 399, 0xdd38e51052098292),
    (0, 15, 414, 0xb0b0505cd0f4681b),
    (0, 16, 410, 0x13e7d506c40e7ed7),
    (0, 17, 729, 0x8df9c7acbd9c0d8),
    (0, 18, 458, 0xf24a36cf4415b982),
    (0, 19, 287, 0x562b57f13eadfcc0),
    (0, 20, 227, 0x4bcf14c713f36e20),
    (1, 1, 428, 0x515e64fb10746992),
    (1, 2, 256, 0xfeef9543bb3fa99a),
    (1, 3, 548, 0xc646048e6ae1918a),
    (1, 4, 231, 0x14f8a9303f63c58e),
    (1, 5, 850, 0xe9079592ffcd087e),
    (1, 6, 1105, 0x2690ea77013e82dd),
    (1, 7, 831, 0x69ef97c2f9cb8466),
    (1, 8, 763, 0x8b96b6bd7a053c3e),
    (1, 9, 1220, 0x4bd077aad136e9c1),
    (1, 10, 987, 0x12228ffaadada7f6),
    (1, 11, 624, 0xb956f541f472777),
    (1, 12, 1175, 0x33ab04ca6bca2f90),
    (1, 13, 525, 0x4836a98dcfcaaa2d),
    (1, 14, 808, 0xe0b4610a8f7157ec),
    (1, 15, 352, 0xd966bfd7c936528d),
    (1, 16, 338, 0x624bd2a2f360b5d5),
    (1, 17, 155, 0x70db44d4783f4ed4),
    (1, 18, 1319, 0xef2789e404459228),
    (1, 19, 919, 0xc70500910103f076),
    (1, 20, 189, 0xb870243afe318abe),
    (2, 1, 864, 0x3e203522006210b0),
    (2, 2, 1276, 0xf9894cf8c573219d),
    (2, 3, 931, 0x806e32ddcf754daf),
    (2, 4, 1341, 0xe08be0e8766c49a),
    (2, 5, 304, 0x9d22e24e82030838),
    (2, 6, 165, 0x9a0f334364028775),
    (2, 7, 562, 0xfcf50edb356fa0fd),
    (2, 8, 631, 0xc578ee121e69ea83),
    (2, 9, 283, 0xc1939fedf904b3a4),
    (2, 10, 784, 0x16bc0a6c081712f),
    (2, 11, 740, 0x175898218ef24aba),
    (2, 12, 661, 0x1dc72feee5587beb),
    (2, 13, 1134, 0xed0b25b4ac85a4),
    (2, 14, 1346, 0xee212b00869203d2),
    (2, 15, 1402, 0xd3208816f60fc6f8),
    (2, 16, 1450, 0x18abf6333df2b408),
    (2, 17, 519, 0x668f54c31077ce83),
    (2, 18, 226, 0x5717f8343221aeb0),
    (2, 19, 1206, 0x79d8befb2ba15954),
    (2, 20, 1122, 0xdbe019191191dea9),
];

/// Replays `HashOrder.java`: inserts, removes and `iterator().next(); remove()` on dense
/// (tree-like) boxes, sparse positions and keys forced into one bucket (tree bins, splits,
/// untreeify), folding the whole iteration order every 64 operations.
#[test]
fn orders_match_java_hash_set() {
    let mut saw_tree_bin = false;
    for &(family, seed, size, checksum) in &REFERENCE {
        let mut r = SplitMix((i64::from(family) * 1000 + seed) as u64);
        let bx = r.rnd(60_000_000) - 30_000_000;
        let by = r.rnd(384) - 64;
        let bz = r.rnd(60_000_000) - 30_000_000;
        let sx = 4 + r.rnd(20);
        let sy = 4 + r.rnd(30);
        let sz = 4 + r.rnd(20);
        let target = r.rnd(1024);
        let ops = 200 + r.rnd(3000);
        let mut set = JavaHashSet::new();
        let mut by_hash = std::collections::HashMap::new();
        let mut made = Vec::new();
        let mut c = 0xcbf2_9ce4_8422_2325u64;
        for op in 0..ops {
            let roll = r.rnd(100);
            if roll < 70 || made.is_empty() {
                let key = loop {
                    let key = match family {
                        0 => pos(bx + r.rnd(sx), by + r.rnd(sy), bz + r.rnd(sz)),
                        1 => pos(
                            r.rnd(60_000_000) - 30_000_000,
                            r.rnd(4096) - 2048,
                            r.rnd(60_000_000) - 30_000_000,
                        ),
                        _ => loop {
                            let key = pos(
                                r.rnd(60_000_000) - 30_000_000,
                                r.rnd(384) - 64,
                                r.rnd(60_000_000) - 30_000_000,
                            );
                            if spread(key.java_hash_code()) & 1023 == target {
                                break key;
                            }
                        },
                    };
                    match by_hash.get(&key.java_hash_code()) {
                        Some(same) if *same != key => {}
                        _ => break key,
                    }
                };
                by_hash.insert(key.java_hash_code(), key);
                made.push(key);
                set.insert(key);
            } else if roll < 85 {
                let key = made[r.rnd(made.len() as i32) as usize];
                set.remove(&key);
            } else {
                set.pop_first();
            }
            saw_tree_bin |= set.has_tree_bin();
            if op % 64 == 63 {
                c = fold(c, &set);
            }
        }
        c = fold(c, &set);
        assert_eq!(set.len(), size, "family {family} seed {seed}");
        assert_eq!(c, checksum, "family {family} seed {seed}");
    }
    assert!(saw_tree_bin, "the reference cases cover tree bins");
}

#[test]
fn small_sets_iterate_by_bucket_then_insertion() {
    // Buckets 13, 12 and 14 (the piston case of `java_hash_map_order`).
    let keys = [pos(0, 100, 1), pos(-1, 100, 1), pos(1, 100, 1)];
    assert_eq!(hash_set_order(&keys), [keys[1], keys[0], keys[2]]);
    // `(x - 31, y + 1, z)` has the same hash: one bucket, insertion order.
    let same = [pos(40, 7, 3), pos(9, 8, 3), pos(-22, 9, 3)];
    assert_eq!(
        same.map(|key| key.java_hash_code()),
        [same[0].java_hash_code(); 3]
    );
    assert_eq!(hash_set_order(&same), same);
    assert_eq!(hash_set_order(&[same[0], same[0]]), [same[0]]);
}

#[test]
fn ninth_entry_of_a_bin_grows_a_small_table() {
    // Nine keys whose hashes are 1024 apart share a bucket in tables of up to 1024 buckets:
    // the ninth grows 16 -> 32 instead of building a tree.
    let keys: Vec<BlockPos> = (0..9).map(|k| pos(k, 2 * k, k)).collect();
    let mut set = JavaHashSet::new();
    for key in &keys[..8] {
        set.insert(*key);
    }
    assert_eq!(set.table.len(), 16);
    set.insert(keys[8]);
    assert_eq!(set.table.len(), 32);
    assert!(!set.has_tree_bin());
    assert_eq!(set.to_vec(), keys);
}

#[test]
fn integers_order_like_java() {
    // `new HashSet<>(List.of(...))` built by `add`: 16 buckets, then 32 after the 13th key.
    let keys: Vec<i32> = vec![40, 7, 23, -1, 16, 0, 65_536, 100, 3, 19, 35, 51, 67];
    let mut expected = keys.clone();
    expected.sort_by_key(|k| (spread(*k) as u32 & 31, keys.iter().position(|x| x == k)));
    assert_eq!(hash_set_order(&keys), expected);
}

/// Keys with one equal `hashCode` in a tree bin: Java orders them by `identityHashCode`, which
/// changes between JVM runs, so the reference cases leave them out and only membership, size and
/// a repeatable order are checked here.
#[test]
fn equal_hash_codes_in_tree_bins_keep_membership_and_repeat() {
    // `(x - 31 k, y + k, z)` all have the hash of `(1000, 64, 5)`.
    let same: Vec<BlockPos> = (0..20).map(|k| pos(1000 - 31 * k, 64 + k, 5)).collect();
    assert!(
        same.iter()
            .all(|key| key.java_hash_code() == same[0].java_hash_code())
    );
    let fillers: Vec<BlockPos> = (0..60).map(|k| pos(7, -64 + k, 9_000 + k)).collect();
    let build = || {
        let mut set = JavaHashSet::new();
        set.extend(fillers.iter().copied());
        set.extend(same.iter().copied());
        set
    };
    let mut set = build();
    assert!(set.has_tree_bin());
    assert_eq!(set.len(), 80);
    assert!(same.iter().chain(&fillers).all(|key| set.contains(key)));
    assert_eq!(set.to_vec(), build().to_vec());
    for key in same.iter().step_by(2) {
        assert!(set.remove(key));
    }
    for key in same.iter().step_by(2) {
        assert!(set.insert(*key));
    }
    assert_eq!(set.len(), 80);
    assert!(same.iter().chain(&fillers).all(|key| set.contains(key)));
}

#[test]
fn removed_nodes_are_reused() {
    let mut set = JavaHashSet::new();
    for round in 0..1000 {
        set.insert(pos(round, 64, 0));
        set.insert(pos(round, 65, 0));
        set.pop_first();
        set.pop_first();
    }
    assert!(set.is_empty());
    assert!(set.nodes.len() <= 2);
}

/// `UUID.hashCode`: `(int)(hilo >> 32) ^ (int)hilo` with `hilo = msb ^ lsb`.
#[test]
fn uuid_hash_code_is_javas() {
    let uuid = uuid::Uuid::from_u64_pair(0x0000_0001_0000_0002, 0x0000_0003_0000_0004);
    assert_eq!(uuid.java_hash_code(), 4);
    let negative = uuid::Uuid::from_u64_pair(0x8000_0000_0000_0000, 0);
    assert_eq!(negative.java_hash_code(), i32::MIN);
    assert_eq!(
        negative.java_compare(&uuid),
        Some(Ordering::Less),
        "UUID.compareTo compares the signed halves"
    );
}

/// `HashSet.clear` keeps the table: after growing to 32 buckets, 1 and 17 land in two
/// buckets (1 first), where a new set of 16 buckets chains them in insertion order.
#[test]
fn clear_keeps_the_table_size() {
    let mut grown: JavaHashSet<i32> = (100..113).collect();
    grown.clear();
    assert!(grown.is_empty());
    grown.insert(17);
    grown.insert(1);
    assert_eq!(grown.to_vec(), [1, 17]);
    let fresh: JavaHashSet<i32> = [17, 1].into_iter().collect();
    assert_eq!(fresh.to_vec(), [17, 1]);
}

/// `removeIf` walks in Java order and keeps the rest in place.
#[test]
fn retain_removes_in_place() {
    let mut set: JavaHashSet<i32> = [17, 1, 2, 33].into_iter().collect();
    assert!(set.retain(|key| key % 2 == 1));
    assert_eq!(set.to_vec(), [17, 1, 33]);
    assert!(!set.retain(|_| true));
}
