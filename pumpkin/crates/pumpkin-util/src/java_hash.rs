//! Iteration order of `java.util.HashSet` / `java.util.HashMap` (`OpenJDK` 25).
//!
//! Vanilla iterates some `HashSet<BlockPos>` / `HashMap<BlockPos, _>` and the order shows in game:
//! redstone wire neighbour updates (`DefaultRedstoneWireEvaluator`), the blocks a piston leaves
//! behind (`PistonBaseBlock.moveBlocks`), tree decoration and leaf distances in world generation
//! (`TreeFeature`, `TreeDecorator.Context`). [`JavaHashSet`] keeps its entries exactly as
//! `java.util.HashMap` does: the same table size and growth (16, load factor 0.75, doubling), the
//! same split on resize, and the same tree bins (a bin with 8 entries that gets a 9th grows a
//! table smaller than 64 and turns into a red-black tree otherwise). Its iteration order is the
//! one vanilla sees.
//!
//! One case is not deterministic in Java itself: two different keys with the same hash in one
//! tree bin are ordered by `System.identityHashCode`. Here the later inserted key counts as the
//! smaller identity, one of the orders a JVM can produce.

use std::cmp::Ordering;

use crate::math::position::BlockPos;

/// A key with Java's `hashCode` (and `compareTo` when it is `Comparable` to its own class).
pub trait JavaKey: Copy + Eq {
    /// Java `hashCode()`.
    fn java_hash_code(&self) -> i32;

    /// `HashMap.compareComparables`: `Some` only for keys whose class implements
    /// `Comparable<ThatClass>` directly (`HashMap.comparableClassFor`).
    fn java_compare(&self, _other: &Self) -> Option<Ordering> {
        None
    }
}

/// `Vec3i.hashCode`. `BlockPos` does not implement `Comparable<BlockPos>` itself (only `Vec3i`
/// implements `Comparable<Vec3i>`), so `comparableClassFor` gives null and tree bins tie-break.
impl JavaKey for BlockPos {
    fn java_hash_code(&self) -> i32 {
        self.0
            .y
            .wrapping_add(self.0.z.wrapping_mul(31))
            .wrapping_mul(31)
            .wrapping_add(self.0.x)
    }
}

/// `Integer.hashCode`; `Integer` is `Comparable<Integer>`.
impl JavaKey for i32 {
    fn java_hash_code(&self) -> i32 {
        *self
    }

    fn java_compare(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `UUID.hashCode` (`hilo = msb ^ lsb; (int)(hilo >> 32) ^ (int)hilo`); `UUID` is
/// `Comparable<UUID>`, compared by the signed high then the signed low half.
impl JavaKey for uuid::Uuid {
    fn java_hash_code(&self) -> i32 {
        let (msb, lsb) = self.as_u64_pair();
        let hilo = msb ^ lsb;
        ((hilo >> 32) as i32) ^ (hilo as i32)
    }

    fn java_compare(&self, other: &Self) -> Option<Ordering> {
        let (a_msb, a_lsb) = self.as_u64_pair();
        let (b_msb, b_lsb) = other.as_u64_pair();
        Some(
            (a_msb as i64)
                .cmp(&(b_msb as i64))
                .then((a_lsb as i64).cmp(&(b_lsb as i64))),
        )
    }
}

const NIL: u32 = u32::MAX;
const DEFAULT_CAPACITY: usize = 16;
const TREEIFY_THRESHOLD: usize = 8;
const UNTREEIFY_THRESHOLD: usize = 6;
const MIN_TREEIFY_CAPACITY: usize = 64;

#[derive(Clone, Debug)]
struct Node<K> {
    key: K,
    /// `HashMap.hash(key)`: `h ^ (h >>> 16)`.
    hash: i32,
    next: u32,
    // Tree bin links (`HashMap.TreeNode`).
    tree: bool,
    prev: u32,
    parent: u32,
    left: u32,
    right: u32,
    red: bool,
    live: bool,
    /// Insertion number: the identity order of `tie_break` (node ids are reused).
    seq: u64,
}

/// `java.util.HashSet<K>` with the same iteration order.
#[derive(Clone, Debug)]
pub struct JavaHashSet<K: JavaKey> {
    nodes: Vec<Node<K>>,
    /// Ids of removed nodes, reused by the next insertions.
    free: Vec<u32>,
    next_seq: u64,
    table: Vec<u32>,
    len: usize,
    threshold: usize,
}

impl<K: JavaKey> Default for JavaHashSet<K> {
    fn default() -> Self {
        Self::new()
    }
}

const fn spread(h: i32) -> i32 {
    h ^ ((h as u32 >> 16) as i32)
}

impl<K: JavaKey> JavaHashSet<K> {
    /// `new HashSet<>()`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            next_seq: 0,
            table: Vec::new(),
            len: 0,
            threshold: 0,
        }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    const fn index(hash: i32, capacity: usize) -> usize {
        (hash as u32 as usize) & (capacity - 1)
    }

    fn find(&self, key: &K, hash: i32) -> u32 {
        if self.table.is_empty() {
            return NIL;
        }
        let mut e = self.table[Self::index(hash, self.table.len())];
        while e != NIL {
            let node = &self.nodes[e as usize];
            if node.hash == hash && node.key == *key {
                return e;
            }
            e = node.next;
        }
        NIL
    }

    #[must_use]
    pub fn contains(&self, key: &K) -> bool {
        self.find(key, spread(key.java_hash_code())) != NIL
    }

    /// `HashSet.add` (`HashMap.putVal`). False if the key was there already.
    pub fn insert(&mut self, key: K) -> bool {
        let hash = spread(key.java_hash_code());
        if self.find(&key, hash) != NIL {
            return false;
        }
        if self.table.is_empty() {
            self.resize();
        }
        let id = self.new_node(key, hash);
        let i = Self::index(hash, self.table.len());
        let head = self.table[i];
        if head == NIL {
            self.table[i] = id;
        } else if self.nodes[head as usize].tree {
            self.put_tree_node(head, id);
        } else {
            let mut p = head;
            let mut bin_count = 0;
            loop {
                let next = self.nodes[p as usize].next;
                if next == NIL {
                    self.nodes[p as usize].next = id;
                    if bin_count >= TREEIFY_THRESHOLD - 1 {
                        self.treeify_bin(hash);
                    }
                    break;
                }
                p = next;
                bin_count += 1;
            }
        }
        self.len += 1;
        if self.len > self.threshold {
            self.resize();
        }
        true
    }

    /// `HashSet.remove` (`HashMap.removeNode` with `movable = true`).
    pub fn remove(&mut self, key: &K) -> bool {
        let hash = spread(key.java_hash_code());
        let id = self.find(key, hash);
        if id == NIL {
            return false;
        }
        self.remove_node(id, true);
        true
    }

    /// `iterator().next()` then `iterator.remove()` (`removeNode` with `movable = false`).
    pub fn pop_first(&mut self) -> Option<K> {
        let id = self.table.iter().copied().find(|&head| head != NIL)?;
        let key = self.nodes[id as usize].key;
        self.remove_node(id, false);
        Some(key)
    }

    /// `HashSet.clear`: every entry goes, the table keeps its size.
    pub fn clear(&mut self) {
        self.table.fill(NIL);
        self.nodes.clear();
        self.free.clear();
        self.len = 0;
    }

    /// `HashSet.removeIf(key -> !keep(key))`: walks the set in Java order and removes through
    /// the iterator (`removeNode` with `movable = false`). True if anything was removed.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) -> bool {
        let doomed: Vec<K> = self.iter().copied().filter(|key| !keep(key)).collect();
        for key in &doomed {
            let id = self.find(key, spread(key.java_hash_code()));
            if id != NIL {
                self.remove_node(id, false);
            }
        }
        !doomed.is_empty()
    }

    /// The keys in Java iteration order.
    #[must_use]
    pub const fn iter(&self) -> Iter<'_, K> {
        Iter {
            set: self,
            bucket: 0,
            node: NIL,
        }
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<K> {
        self.iter().copied().collect()
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<K> {
        self.to_vec()
    }

    #[cfg(test)]
    fn has_tree_bin(&self) -> bool {
        self.table
            .iter()
            .any(|&head| head != NIL && self.nodes[head as usize].tree)
    }

    fn new_node(&mut self, key: K, hash: i32) -> u32 {
        let node = Node {
            key,
            hash,
            next: NIL,
            tree: false,
            prev: NIL,
            parent: NIL,
            left: NIL,
            right: NIL,
            red: false,
            live: true,
            seq: self.next_seq,
        };
        self.next_seq += 1;
        if let Some(id) = self.free.pop() {
            self.nodes[id as usize] = node;
            return id;
        }
        // Fewer than 2^32 - 1 live keys: a Java table could not hold more either.
        let id = self.nodes.len() as u32;
        self.nodes.push(node);
        id
    }

    fn remove_node(&mut self, id: u32, movable: bool) {
        let hash = self.nodes[id as usize].hash;
        let i = Self::index(hash, self.table.len());
        if self.nodes[id as usize].tree {
            self.remove_tree_node(id, movable);
        } else {
            let head = self.table[i];
            if head == id {
                self.table[i] = self.nodes[id as usize].next;
            } else {
                let mut p = head;
                while self.nodes[p as usize].next != id {
                    p = self.nodes[p as usize].next;
                }
                self.nodes[p as usize].next = self.nodes[id as usize].next;
            }
        }
        self.nodes[id as usize].live = false;
        self.free.push(id);
        self.len -= 1;
    }

    /// `HashMap.resize`.
    fn resize(&mut self) {
        let old_cap = self.table.len();
        if old_cap == 0 {
            self.table = vec![NIL; DEFAULT_CAPACITY];
            self.threshold = DEFAULT_CAPACITY * 3 / 4;
            return;
        }
        let new_cap = old_cap << 1;
        self.threshold <<= 1;
        let old = std::mem::replace(&mut self.table, vec![NIL; new_cap]);
        for (j, &head) in old.iter().enumerate() {
            if head == NIL {
                continue;
            }
            if self.nodes[head as usize].next == NIL {
                let hash = self.nodes[head as usize].hash;
                self.table[Self::index(hash, new_cap)] = head;
            } else if self.nodes[head as usize].tree {
                self.split(head, j, old_cap);
            } else {
                let (mut lo_head, mut lo_tail, mut hi_head, mut hi_tail) = (NIL, NIL, NIL, NIL);
                let mut e = head;
                while e != NIL {
                    let next = self.nodes[e as usize].next;
                    if (self.nodes[e as usize].hash as u32 as usize) & old_cap == 0 {
                        if lo_tail == NIL {
                            lo_head = e;
                        } else {
                            self.nodes[lo_tail as usize].next = e;
                        }
                        lo_tail = e;
                    } else {
                        if hi_tail == NIL {
                            hi_head = e;
                        } else {
                            self.nodes[hi_tail as usize].next = e;
                        }
                        hi_tail = e;
                    }
                    e = next;
                }
                if lo_tail != NIL {
                    self.nodes[lo_tail as usize].next = NIL;
                    self.table[j] = lo_head;
                }
                if hi_tail != NIL {
                    self.nodes[hi_tail as usize].next = NIL;
                    self.table[j + old_cap] = hi_head;
                }
            }
        }
    }

    /// `HashMap.treeifyBin`.
    fn treeify_bin(&mut self, hash: i32) {
        if self.table.len() < MIN_TREEIFY_CAPACITY {
            self.resize();
            return;
        }
        let i = Self::index(hash, self.table.len());
        let mut e = self.table[i];
        let mut tail = NIL;
        while e != NIL {
            let node = &mut self.nodes[e as usize];
            node.tree = true;
            node.prev = tail;
            tail = e;
            e = node.next;
        }
        let head = self.table[i];
        if head != NIL {
            self.treeify(head);
        }
    }

    /// `TreeNode.untreeify`: the bin becomes a plain list in the same order.
    fn untreeify(&mut self, head: u32) -> u32 {
        let mut q = head;
        while q != NIL {
            let node = &mut self.nodes[q as usize];
            node.tree = false;
            node.prev = NIL;
            node.parent = NIL;
            node.left = NIL;
            node.right = NIL;
            node.red = false;
            q = node.next;
        }
        head
    }

    /// `HashMap.tieBreakOrder` with the later inserted key as the smaller identity hash.
    ///
    /// Java orders two different keys with equal hashes in a tree bin by
    /// `System.identityHashCode`, which differs between JVM runs: vanilla itself has no fixed
    /// order there, and this is one order a JVM can produce (fixed, so runs repeat).
    fn tie_break(&self, a: u32, b: u32) -> i32 {
        if self.nodes[a as usize].seq >= self.nodes[b as usize].seq {
            -1
        } else {
            1
        }
    }

    /// The direction of `x` against tree node `p` (`treeify` / `putTreeVal`).
    fn direction(&self, x: u32, p: u32) -> i32 {
        let (xh, ph) = (self.nodes[x as usize].hash, self.nodes[p as usize].hash);
        match ph.cmp(&xh) {
            Ordering::Greater => -1,
            Ordering::Less => 1,
            Ordering::Equal => match self.nodes[x as usize]
                .key
                .java_compare(&self.nodes[p as usize].key)
            {
                Some(Ordering::Less) => -1,
                Some(Ordering::Greater) => 1,
                _ => self.tie_break(x, p),
            },
        }
    }

    /// `TreeNode.treeify` on the bin list starting at `head`.
    fn treeify(&mut self, head: u32) {
        let mut root = NIL;
        let mut x = head;
        while x != NIL {
            let next = self.nodes[x as usize].next;
            self.nodes[x as usize].left = NIL;
            self.nodes[x as usize].right = NIL;
            if root == NIL {
                self.nodes[x as usize].parent = NIL;
                self.nodes[x as usize].red = false;
                root = x;
            } else {
                let mut p = root;
                loop {
                    let dir = self.direction(x, p);
                    let xp = p;
                    p = if dir <= 0 {
                        self.nodes[p as usize].left
                    } else {
                        self.nodes[p as usize].right
                    };
                    if p == NIL {
                        self.nodes[x as usize].parent = xp;
                        if dir <= 0 {
                            self.nodes[xp as usize].left = x;
                        } else {
                            self.nodes[xp as usize].right = x;
                        }
                        root = self.balance_insertion(root, x);
                        break;
                    }
                }
            }
            x = next;
        }
        self.move_root_to_front(root);
    }

    /// `TreeNode.putTreeVal` for a key known to be absent; `head` is the bin's first node.
    fn put_tree_node(&mut self, head: u32, x: u32) {
        self.nodes[x as usize].tree = true;
        let root = self.root_of(head);
        let mut p = root;
        loop {
            let dir = self.direction(x, p);
            let xp = p;
            p = if dir <= 0 {
                self.nodes[p as usize].left
            } else {
                self.nodes[p as usize].right
            };
            if p == NIL {
                let xpn = self.nodes[xp as usize].next;
                self.nodes[x as usize].next = xpn;
                if dir <= 0 {
                    self.nodes[xp as usize].left = x;
                } else {
                    self.nodes[xp as usize].right = x;
                }
                self.nodes[xp as usize].next = x;
                self.nodes[x as usize].parent = xp;
                self.nodes[x as usize].prev = xp;
                if xpn != NIL {
                    self.nodes[xpn as usize].prev = x;
                }
                let root = self.balance_insertion(root, x);
                self.move_root_to_front(root);
                return;
            }
        }
    }

    fn root_of(&self, mut r: u32) -> u32 {
        while self.nodes[r as usize].parent != NIL {
            r = self.nodes[r as usize].parent;
        }
        r
    }

    /// `TreeNode.moveRootToFront`.
    fn move_root_to_front(&mut self, root: u32) {
        if root == NIL || self.table.is_empty() {
            return;
        }
        let i = Self::index(self.nodes[root as usize].hash, self.table.len());
        let first = self.table[i];
        if root != first {
            self.table[i] = root;
            let rp = self.nodes[root as usize].prev;
            let rn = self.nodes[root as usize].next;
            if rn != NIL {
                self.nodes[rn as usize].prev = rp;
            }
            if rp != NIL {
                self.nodes[rp as usize].next = rn;
            }
            if first != NIL {
                self.nodes[first as usize].prev = root;
            }
            self.nodes[root as usize].next = first;
            self.nodes[root as usize].prev = NIL;
        }
    }

    /// `TreeNode.split`, called from `resize` for the tree bin `head` at `index`.
    fn split(&mut self, head: u32, index: usize, bit: usize) {
        let (mut lo_head, mut lo_tail, mut hi_head, mut hi_tail) = (NIL, NIL, NIL, NIL);
        let (mut lc, mut hc) = (0, 0);
        let mut e = head;
        while e != NIL {
            let next = self.nodes[e as usize].next;
            self.nodes[e as usize].next = NIL;
            if (self.nodes[e as usize].hash as u32 as usize) & bit == 0 {
                self.nodes[e as usize].prev = lo_tail;
                if lo_tail == NIL {
                    lo_head = e;
                } else {
                    self.nodes[lo_tail as usize].next = e;
                }
                lo_tail = e;
                lc += 1;
            } else {
                self.nodes[e as usize].prev = hi_tail;
                if hi_tail == NIL {
                    hi_head = e;
                } else {
                    self.nodes[hi_tail as usize].next = e;
                }
                hi_tail = e;
                hc += 1;
            }
            e = next;
        }
        if lo_head != NIL {
            if lc <= UNTREEIFY_THRESHOLD {
                self.table[index] = self.untreeify(lo_head);
            } else {
                self.table[index] = lo_head;
                if hi_head != NIL {
                    self.treeify(lo_head);
                }
            }
        }
        if hi_head != NIL {
            if hc <= UNTREEIFY_THRESHOLD {
                self.table[index + bit] = self.untreeify(hi_head);
            } else {
                self.table[index + bit] = hi_head;
                if lo_head != NIL {
                    self.treeify(hi_head);
                }
            }
        }
    }

    fn rotate_left(&mut self, mut root: u32, p: u32) -> u32 {
        if p == NIL {
            return root;
        }
        let r = self.nodes[p as usize].right;
        if r == NIL {
            return root;
        }
        let rl = self.nodes[r as usize].left;
        self.nodes[p as usize].right = rl;
        if rl != NIL {
            self.nodes[rl as usize].parent = p;
        }
        let pp = self.nodes[p as usize].parent;
        self.nodes[r as usize].parent = pp;
        if pp == NIL {
            root = r;
            self.nodes[r as usize].red = false;
        } else if self.nodes[pp as usize].left == p {
            self.nodes[pp as usize].left = r;
        } else {
            self.nodes[pp as usize].right = r;
        }
        self.nodes[r as usize].left = p;
        self.nodes[p as usize].parent = r;
        root
    }

    fn rotate_right(&mut self, mut root: u32, p: u32) -> u32 {
        if p == NIL {
            return root;
        }
        let l = self.nodes[p as usize].left;
        if l == NIL {
            return root;
        }
        let lr = self.nodes[l as usize].right;
        self.nodes[p as usize].left = lr;
        if lr != NIL {
            self.nodes[lr as usize].parent = p;
        }
        let pp = self.nodes[p as usize].parent;
        self.nodes[l as usize].parent = pp;
        if pp == NIL {
            root = l;
            self.nodes[l as usize].red = false;
        } else if self.nodes[pp as usize].right == p {
            self.nodes[pp as usize].right = l;
        } else {
            self.nodes[pp as usize].left = l;
        }
        self.nodes[l as usize].right = p;
        self.nodes[p as usize].parent = l;
        root
    }

    fn is_red(&self, n: u32) -> bool {
        n != NIL && self.nodes[n as usize].red
    }

    fn set_red(&mut self, n: u32, red: bool) {
        if n != NIL {
            self.nodes[n as usize].red = red;
        }
    }

    fn parent(&self, n: u32) -> u32 {
        if n == NIL {
            NIL
        } else {
            self.nodes[n as usize].parent
        }
    }

    /// `TreeNode.balanceInsertion`.
    fn balance_insertion(&mut self, mut root: u32, mut x: u32) -> u32 {
        self.nodes[x as usize].red = true;
        loop {
            let mut xp = self.nodes[x as usize].parent;
            if xp == NIL {
                self.nodes[x as usize].red = false;
                return x;
            }
            if !self.nodes[xp as usize].red {
                return root;
            }
            let mut xpp = self.nodes[xp as usize].parent;
            if xpp == NIL {
                return root;
            }
            let xppl = self.nodes[xpp as usize].left;
            if xp == xppl {
                let xppr = self.nodes[xpp as usize].right;
                if self.is_red(xppr) {
                    self.set_red(xppr, false);
                    self.set_red(xp, false);
                    self.set_red(xpp, true);
                    x = xpp;
                } else {
                    if x == self.nodes[xp as usize].right {
                        x = xp;
                        root = self.rotate_left(root, x);
                        xp = self.parent(x);
                        xpp = self.parent(xp);
                    }
                    if xp != NIL {
                        self.set_red(xp, false);
                        if xpp != NIL {
                            self.set_red(xpp, true);
                            root = self.rotate_right(root, xpp);
                        }
                    }
                }
            } else if self.is_red(xppl) {
                self.set_red(xppl, false);
                self.set_red(xp, false);
                self.set_red(xpp, true);
                x = xpp;
            } else {
                if x == self.nodes[xp as usize].left {
                    x = xp;
                    root = self.rotate_right(root, x);
                    xp = self.parent(x);
                    xpp = self.parent(xp);
                }
                if xp != NIL {
                    self.set_red(xp, false);
                    if xpp != NIL {
                        self.set_red(xpp, true);
                        root = self.rotate_left(root, xpp);
                    }
                }
            }
        }
    }

    /// `TreeNode.balanceDeletion`.
    #[expect(clippy::too_many_lines)]
    fn balance_deletion(&mut self, mut root: u32, mut x: u32) -> u32 {
        loop {
            if x == NIL || x == root {
                return root;
            }
            let mut xp = self.nodes[x as usize].parent;
            if xp == NIL {
                self.nodes[x as usize].red = false;
                return x;
            }
            if self.nodes[x as usize].red {
                self.nodes[x as usize].red = false;
                return root;
            }
            let xpl = self.nodes[xp as usize].left;
            if xpl == x {
                let mut xpr = self.nodes[xp as usize].right;
                if self.is_red(xpr) {
                    self.set_red(xpr, false);
                    self.set_red(xp, true);
                    root = self.rotate_left(root, xp);
                    xp = self.parent(x);
                    xpr = if xp == NIL {
                        NIL
                    } else {
                        self.nodes[xp as usize].right
                    };
                }
                if xpr == NIL {
                    x = xp;
                } else {
                    let sl = self.nodes[xpr as usize].left;
                    let mut sr = self.nodes[xpr as usize].right;
                    if !self.is_red(sr) && !self.is_red(sl) {
                        self.set_red(xpr, true);
                        x = xp;
                    } else {
                        if !self.is_red(sr) {
                            self.set_red(sl, false);
                            self.set_red(xpr, true);
                            root = self.rotate_right(root, xpr);
                            xp = self.parent(x);
                            xpr = if xp == NIL {
                                NIL
                            } else {
                                self.nodes[xp as usize].right
                            };
                        }
                        if xpr != NIL {
                            let red = xp != NIL && self.nodes[xp as usize].red;
                            self.set_red(xpr, red);
                            sr = self.nodes[xpr as usize].right;
                            self.set_red(sr, false);
                        }
                        if xp != NIL {
                            self.set_red(xp, false);
                            root = self.rotate_left(root, xp);
                        }
                        x = root;
                    }
                }
            } else {
                let mut xpl = xpl;
                if self.is_red(xpl) {
                    self.set_red(xpl, false);
                    self.set_red(xp, true);
                    root = self.rotate_right(root, xp);
                    xp = self.parent(x);
                    xpl = if xp == NIL {
                        NIL
                    } else {
                        self.nodes[xp as usize].left
                    };
                }
                if xpl == NIL {
                    x = xp;
                } else {
                    let mut sl = self.nodes[xpl as usize].left;
                    let sr = self.nodes[xpl as usize].right;
                    if !self.is_red(sl) && !self.is_red(sr) {
                        self.set_red(xpl, true);
                        x = xp;
                    } else {
                        if !self.is_red(sl) {
                            self.set_red(sr, false);
                            self.set_red(xpl, true);
                            root = self.rotate_left(root, xpl);
                            xp = self.parent(x);
                            xpl = if xp == NIL {
                                NIL
                            } else {
                                self.nodes[xp as usize].left
                            };
                        }
                        if xpl != NIL {
                            let red = xp != NIL && self.nodes[xp as usize].red;
                            self.set_red(xpl, red);
                            sl = self.nodes[xpl as usize].left;
                            self.set_red(sl, false);
                        }
                        if xp != NIL {
                            self.set_red(xp, false);
                            root = self.rotate_right(root, xp);
                        }
                        x = root;
                    }
                }
            }
        }
    }

    /// `TreeNode.removeTreeNode` for tree node `p`.
    #[expect(clippy::too_many_lines)]
    fn remove_tree_node(&mut self, p: u32, movable: bool) {
        let n = self.table.len();
        let index = Self::index(self.nodes[p as usize].hash, n);
        let mut first = self.table[index];
        let mut root = first;
        let succ = self.nodes[p as usize].next;
        let pred = self.nodes[p as usize].prev;
        if pred == NIL {
            self.table[index] = succ;
            first = succ;
        } else {
            self.nodes[pred as usize].next = succ;
        }
        if succ != NIL {
            self.nodes[succ as usize].prev = pred;
        }
        if first == NIL {
            return;
        }
        if self.nodes[root as usize].parent != NIL {
            root = self.root_of(root);
        }
        if root == NIL
            || (movable && {
                let rr = self.nodes[root as usize].right;
                let rl = self.nodes[root as usize].left;
                rr == NIL || rl == NIL || self.nodes[rl as usize].left == NIL
            })
        {
            self.table[index] = self.untreeify(first);
            return;
        }
        let pl = self.nodes[p as usize].left;
        let pr = self.nodes[p as usize].right;
        let replacement = if pl != NIL && pr != NIL {
            let mut s = pr;
            loop {
                let sl = self.nodes[s as usize].left;
                if sl == NIL {
                    break;
                }
                s = sl;
            }
            let c = self.nodes[s as usize].red;
            self.nodes[s as usize].red = self.nodes[p as usize].red;
            self.nodes[p as usize].red = c;
            let sr = self.nodes[s as usize].right;
            let pp = self.nodes[p as usize].parent;
            if s == pr {
                self.nodes[p as usize].parent = s;
                self.nodes[s as usize].right = p;
            } else {
                let sp = self.nodes[s as usize].parent;
                self.nodes[p as usize].parent = sp;
                if sp != NIL {
                    if s == self.nodes[sp as usize].left {
                        self.nodes[sp as usize].left = p;
                    } else {
                        self.nodes[sp as usize].right = p;
                    }
                }
                self.nodes[s as usize].right = pr;
                if pr != NIL {
                    self.nodes[pr as usize].parent = s;
                }
            }
            self.nodes[p as usize].left = NIL;
            self.nodes[p as usize].right = sr;
            if sr != NIL {
                self.nodes[sr as usize].parent = p;
            }
            self.nodes[s as usize].left = pl;
            if pl != NIL {
                self.nodes[pl as usize].parent = s;
            }
            self.nodes[s as usize].parent = pp;
            if pp == NIL {
                root = s;
            } else if p == self.nodes[pp as usize].left {
                self.nodes[pp as usize].left = s;
            } else {
                self.nodes[pp as usize].right = s;
            }
            if sr == NIL { p } else { sr }
        } else if pl != NIL {
            pl
        } else if pr != NIL {
            pr
        } else {
            p
        };
        if replacement != p {
            let pp = self.nodes[p as usize].parent;
            self.nodes[replacement as usize].parent = pp;
            if pp == NIL {
                root = replacement;
                self.nodes[replacement as usize].red = false;
            } else if p == self.nodes[pp as usize].left {
                self.nodes[pp as usize].left = replacement;
            } else {
                self.nodes[pp as usize].right = replacement;
            }
            self.nodes[p as usize].left = NIL;
            self.nodes[p as usize].right = NIL;
            self.nodes[p as usize].parent = NIL;
        }
        let r = if self.nodes[p as usize].red {
            root
        } else {
            self.balance_deletion(root, replacement)
        };
        if replacement == p {
            let pp = self.nodes[p as usize].parent;
            self.nodes[p as usize].parent = NIL;
            if pp != NIL {
                if p == self.nodes[pp as usize].left {
                    self.nodes[pp as usize].left = NIL;
                } else if p == self.nodes[pp as usize].right {
                    self.nodes[pp as usize].right = NIL;
                }
            }
        }
        if movable {
            self.move_root_to_front(r);
        }
    }
}

/// The keys of a [`JavaHashSet`] in Java iteration order (`HashMap.HashIterator`).
pub struct Iter<'a, K: JavaKey> {
    set: &'a JavaHashSet<K>,
    bucket: usize,
    node: u32,
}

impl<'a, K: JavaKey> Iterator for Iter<'a, K> {
    type Item = &'a K;

    fn next(&mut self) -> Option<&'a K> {
        if self.node != NIL {
            self.node = self.set.nodes[self.node as usize].next;
        }
        while self.node == NIL {
            if self.bucket >= self.set.table.len() {
                return None;
            }
            self.node = self.set.table[self.bucket];
            self.bucket += 1;
        }
        let node = &self.set.nodes[self.node as usize];
        debug_assert!(node.live);
        Some(&node.key)
    }
}

impl<'a, K: JavaKey> IntoIterator for &'a JavaHashSet<K> {
    type Item = &'a K;
    type IntoIter = Iter<'a, K>;

    fn into_iter(self) -> Iter<'a, K> {
        self.iter()
    }
}

impl<K: JavaKey> IntoIterator for JavaHashSet<K> {
    type Item = K;
    type IntoIter = std::vec::IntoIter<K>;

    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

impl<K: JavaKey> FromIterator<K> for JavaHashSet<K> {
    fn from_iter<T: IntoIterator<Item = K>>(iter: T) -> Self {
        let mut set = Self::new();
        for key in iter {
            set.insert(key);
        }
        set
    }
}

impl<K: JavaKey> Extend<K> for JavaHashSet<K> {
    fn extend<T: IntoIterator<Item = K>>(&mut self, iter: T) {
        for key in iter {
            self.insert(key);
        }
    }
}

/// The order `java.util.HashSet` / the key set of a `java.util.HashMap` gives `keys`, added in
/// the order given (duplicates kept once, as `add` does).
#[must_use]
pub fn hash_set_order<K: JavaKey>(keys: &[K]) -> Vec<K> {
    keys.iter().copied().collect::<JavaHashSet<K>>().into_vec()
}

#[cfg(test)]
mod tests;
