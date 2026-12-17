//! The ender dragon's node graph: vanilla `EnderDragon.findClosestNode` / `findPath` with the
//! pathfinder's `Node`, `BinaryHeap` and `Path`, ported with their float math and tie order.

// The heap compares like vanilla (`!(a < b)`), which differs from `a >= b` only for NaN.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

/// Number of graph nodes: 12 outer (around the pillars), 8 middle, 4 inner.
pub const NODE_COUNT: usize = 24;

/// Vanilla `nodeAdjacency`: bit `i` of entry `n` links node `n` to node `i`.
pub const NODE_ADJACENCY: [i32; NODE_COUNT] = [
    6146, 8197, 8202, 16404, 32808, 32848, 65696, 131392, 131712, 263424, 526848, 525313, 1581057,
    3166214, 2138120, 6373424, 4358208, 12910976, 9044480, 9706496, 15216640, 13688832, 11763712,
    8257536,
];

/// A pathfinder `Node` position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodePos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl NodePos {
    #[must_use]
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// Vanilla `Node.distanceTo(Node)`: float differences, `Mth.sqrt`.
    #[must_use]
    pub fn distance_to(self, to: Self) -> f32 {
        let xd = (to.x - self.x) as f32;
        let yd = (to.y - self.y) as f32;
        let zd = (to.z - self.z) as f32;
        (f64::from(xd * xd + yd * yd + zd * zd)).sqrt() as f32
    }

    /// Vanilla `Node.distanceToSqr(Node)`.
    #[must_use]
    pub fn distance_to_sqr(self, to: Self) -> f32 {
        let xd = (to.x - self.x) as f32;
        let yd = (to.y - self.y) as f32;
        let zd = (to.z - self.z) as f32;
        xd * xd + yd * yd + zd * zd
    }
}

/// Vanilla `Path` as the dragon uses it: the nodes and the index of the next one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragonPath {
    pub nodes: Vec<NodePos>,
    pub next: usize,
}

impl DragonPath {
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.next >= self.nodes.len()
    }

    pub const fn advance(&mut self) {
        self.next += 1;
    }

    /// Vanilla `getNextNodePos`. Only called while the path is not done.
    #[must_use]
    pub fn next_node_pos(&self) -> NodePos {
        self.nodes[self.next]
    }
}

/// Search state of one node (vanilla keeps it on the `Node` objects).
#[derive(Clone, Copy)]
struct Search {
    pos: NodePos,
    g: f32,
    h: f32,
    f: f32,
    came_from: Option<usize>,
    closed: bool,
    heap_idx: i32,
}

impl Search {
    const fn new(pos: NodePos) -> Self {
        Self {
            pos,
            g: 0.0,
            h: 0.0,
            f: 0.0,
            came_from: None,
            closed: false,
            heap_idx: -1,
        }
    }
}

/// Vanilla `BinaryHeap` over node indices.
#[derive(Default)]
struct Heap {
    heap: Vec<usize>,
}

impl Heap {
    fn insert(&mut self, nodes: &mut [Search], node: usize) {
        let idx = self.heap.len();
        self.heap.push(node);
        nodes[node].heap_idx = idx as i32;
        self.up_heap(nodes, idx);
    }

    fn pop(&mut self, nodes: &mut [Search]) -> usize {
        let popped = self.heap[0];
        let last = self.heap.pop().unwrap_or(popped);
        if !self.heap.is_empty() {
            self.heap[0] = last;
            self.down_heap(nodes, 0);
        }
        nodes[popped].heap_idx = -1;
        popped
    }

    fn change_cost(&mut self, nodes: &mut [Search], node: usize, new_cost: f32) {
        let old_cost = nodes[node].f;
        nodes[node].f = new_cost;
        let idx = nodes[node].heap_idx as usize;
        if new_cost < old_cost {
            self.up_heap(nodes, idx);
        } else {
            self.down_heap(nodes, idx);
        }
    }

    fn up_heap(&mut self, nodes: &mut [Search], mut idx: usize) {
        let node = self.heap[idx];
        let cost = nodes[node].f;
        while idx > 0 {
            let parent_idx = (idx - 1) >> 1;
            let parent = self.heap[parent_idx];
            if !(cost < nodes[parent].f) {
                break;
            }
            self.heap[idx] = parent;
            nodes[parent].heap_idx = idx as i32;
            idx = parent_idx;
        }
        self.heap[idx] = node;
        nodes[node].heap_idx = idx as i32;
    }

    fn down_heap(&mut self, nodes: &mut [Search], mut idx: usize) {
        let node = self.heap[idx];
        let cost = nodes[node].f;
        let size = self.heap.len();
        loop {
            let left_idx = 1 + (idx << 1);
            let right_idx = left_idx + 1;
            if left_idx >= size {
                break;
            }
            let left = self.heap[left_idx];
            let left_cost = nodes[left].f;
            let (right, right_cost) = if right_idx >= size {
                (None, f32::INFINITY)
            } else {
                let right = self.heap[right_idx];
                (Some(right), nodes[right].f)
            };
            if left_cost < right_cost {
                if !(left_cost < cost) {
                    break;
                }
                self.heap[idx] = left;
                nodes[left].heap_idx = idx as i32;
                idx = left_idx;
            } else {
                if !(right_cost < cost) {
                    break;
                }
                let Some(right) = right else { break };
                self.heap[idx] = right;
                nodes[right].heap_idx = idx as i32;
                idx = right_idx;
            }
        }
        self.heap[idx] = node;
        nodes[node].heap_idx = idx as i32;
    }
}

/// The 24 nodes once `findClosestNode` placed them (vanilla `nodes[0] == null` before).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragonNodes {
    pub nodes: [NodePos; NODE_COUNT],
}

impl DragonNodes {
    /// Vanilla node placement: `height(x, z)` is the `MOTION_BLOCKING_NO_LEAVES` heightmap Y at
    /// the column.
    pub fn place(mut height: impl FnMut(i32, i32) -> i32) -> Self {
        let neg_pi = -std::f32::consts::PI;
        let nodes = std::array::from_fn(|i| {
            let mut y_adjustment = 5;
            let mut multiplier = i as i32;
            let (radius, step) = if i < 12 {
                (60.0f32, std::f64::consts::PI / 12.0)
            } else if i < 20 {
                multiplier -= 12;
                y_adjustment += 10;
                (40.0f32, std::f64::consts::PI / 8.0)
            } else {
                multiplier -= 20;
                (20.0f32, std::f64::consts::PI / 4.0)
            };
            let angle = 2.0f32 * (neg_pi + step as f32 * multiplier as f32);
            let x = (radius * pumpkin_util::math::cos(angle)).floor() as i32;
            let z = (radius * pumpkin_util::math::sin(angle)).floor() as i32;
            let y = 73.max(height(x, z) + y_adjustment);
            NodePos::new(x, y, z)
        });
        Self { nodes }
    }

    /// Vanilla `findClosestNode(double, double, double)`. `crystals_alive` is
    /// `dragonFight != null && aliveCrystals() != 0`.
    #[must_use]
    pub fn closest(&self, x: f64, y: f64, z: f64, crystals_alive: bool) -> usize {
        let mut closest_dist = 10000.0f32;
        let mut closest_index = 0;
        let current = NodePos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let start = if crystals_alive { 0 } else { 12 };
        for (i, node) in self.nodes.iter().enumerate().skip(start) {
            let dist = node.distance_to_sqr(current);
            if dist < closest_dist {
                closest_dist = dist;
                closest_index = i;
            }
        }
        closest_index
    }

    /// Vanilla `findPath`, `None` where vanilla returns null.
    #[must_use]
    pub fn find_path(
        &self,
        start: usize,
        end: usize,
        final_node: Option<NodePos>,
        crystals_alive: bool,
    ) -> Option<DragonPath> {
        // Index NODE_COUNT is the final node, which is not part of the graph.
        let mut nodes: Vec<Search> = self.nodes.iter().map(|p| Search::new(*p)).collect();
        if let Some(final_node) = final_node {
            nodes.push(Search::new(final_node));
        }
        let from = start;
        let mut to = end;
        nodes[from].g = 0.0;
        nodes[from].h = nodes[from].pos.distance_to(nodes[to].pos);
        nodes[from].f = nodes[from].h;
        let mut heap = Heap::default();
        heap.insert(&mut nodes, from);
        let mut closest = from;
        let minimum_node_index = if crystals_alive { 0 } else { 12 };

        while !heap.heap.is_empty() {
            let open = heap.pop(&mut nodes);
            if nodes[open].pos == nodes[to].pos {
                if final_node.is_some() {
                    nodes[NODE_COUNT].came_from = Some(to);
                    to = NODE_COUNT;
                }
                return Some(Self::reconstruct(&nodes, to));
            }

            let to_pos = nodes[to].pos;
            if nodes[open].pos.distance_to(to_pos) < nodes[closest].pos.distance_to(to_pos) {
                closest = open;
            }
            nodes[open].closed = true;
            // Vanilla finds the index by identity; the open node is always a graph node.
            let x_index = open;

            for i in minimum_node_index..NODE_COUNT {
                if NODE_ADJACENCY[x_index] & (1 << i) > 0 {
                    if nodes[i].closed {
                        continue;
                    }
                    let tentative = nodes[open].g + nodes[open].pos.distance_to(nodes[i].pos);
                    let in_open = nodes[i].heap_idx >= 0;
                    if !in_open || tentative < nodes[i].g {
                        nodes[i].came_from = Some(open);
                        nodes[i].g = tentative;
                        nodes[i].h = nodes[i].pos.distance_to(to_pos);
                        if in_open {
                            let cost = nodes[i].g + nodes[i].h;
                            heap.change_cost(&mut nodes, i, cost);
                        } else {
                            nodes[i].f = nodes[i].g + nodes[i].h;
                            heap.insert(&mut nodes, i);
                        }
                    }
                }
            }
        }

        if closest == from {
            return None;
        }
        if final_node.is_some() {
            nodes[NODE_COUNT].came_from = Some(closest);
            closest = NODE_COUNT;
        }
        Some(Self::reconstruct(&nodes, closest))
    }

    fn reconstruct(nodes: &[Search], to: usize) -> DragonPath {
        let mut path = vec![nodes[to].pos];
        let mut node = to;
        while let Some(previous) = nodes[node].came_from {
            node = previous;
            path.push(nodes[node].pos);
        }
        path.reverse();
        DragonPath {
            nodes: path,
            next: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nodes_sit_where_vanilla_puts_them_over_flat_ground() {
        let nodes = DragonNodes::place(|_, _| -63);
        // Vanilla's formula: the first node of each ring lies on +X (cos(-2 pi) = 1 and sin = 0 in
        // the sine table) and the minimum height 73 holds over the flat world. The replays in
        // `replay_tests` fly along these nodes bit for bit.
        assert_eq!(nodes.nodes[0], NodePos::new(60, 73, 0));
        assert_eq!(nodes.nodes[12], NodePos::new(40, 73, 0));
        assert_eq!(nodes.nodes[20], NodePos::new(20, 73, 0));
        for node in &nodes.nodes {
            assert_eq!(node.y, 73);
        }
    }

    #[test]
    fn a_path_ends_on_its_final_node() {
        let nodes = DragonNodes::place(|_, _| 60);
        let path = nodes
            .find_path(12, 16, Some(NodePos::new(0, 64, 0)), false)
            .expect("a path");
        assert_eq!(path.nodes.first(), Some(&nodes.nodes[12]));
        assert_eq!(path.nodes.last(), Some(&NodePos::new(0, 64, 0)));
    }
}
