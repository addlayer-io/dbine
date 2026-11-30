//! Faiss's HNSW (`faiss/impl/HNSW.cpp`): the search of `IndexHNSW::search`
//! and the insertion of `hnsw_add_vertices`, over the graph as the file
//! stores it. Distances here are "smaller is closer": callers negate a
//! similarity (inner product), as Faiss's own `NegativeDistanceComputer`
//! did, which gives the same graph and the same order.

use crate::format::model::Hnsw;
use std::collections::{BinaryHeap, HashSet};

#[derive(Clone, Copy, PartialEq)]
struct Cand {
    d: f32,
    id: usize,
}

impl Eq for Cand {}

impl Ord for Cand {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.d.total_cmp(&o.d).then_with(|| self.id.cmp(&o.id))
    }
}

impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

/// Faiss's `MinimaxHeap`: at most `n` candidates, the farthest dropped.
struct Minimax {
    n: usize,
    v: Vec<Cand>,
}

impl Minimax {
    fn push(&mut self, c: Cand) {
        if self.v.len() == self.n {
            let (imax, max) = self
                .v
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.d.total_cmp(&b.1.d))
                .map(|(i, c)| (i, *c))
                .expect("full heap");
            if c.d >= max.d {
                return;
            }
            self.v.swap_remove(imax);
        }
        self.v.push(c);
    }

    fn pop_min(&mut self) -> Option<Cand> {
        let (i, _) = self
            .v
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.d.total_cmp(&b.1.d))?;
        Some(self.v.swap_remove(i))
    }

    fn count_below(&self, d: f32) -> usize {
        self.v.iter().filter(|c| c.d < d).count()
    }
}

fn greedy(g: &Hnsw, level: usize, qdis: &dyn Fn(usize) -> f32, nearest: &mut usize, dn: &mut f32) {
    loop {
        let prev = *nearest;
        let (b, e) = g.neighbor_range(prev, level);
        for &v in &g.neighbors[b..e] {
            if v < 0 {
                break;
            }
            let d = qdis(v as usize);
            if d < *dn {
                *nearest = v as usize;
                *dn = d;
            }
        }
        if *nearest == prev {
            return;
        }
    }
}

/// The `k` nearest by the graph, with `ef_search` as Faiss's `efSearch`:
/// `(node, distance)`, closest first.
pub fn search(
    g: &Hnsw,
    k: usize,
    ef_search: usize,
    qdis: &dyn Fn(usize) -> f32,
) -> Vec<(usize, f32)> {
    if g.entry_point < 0 || k == 0 {
        return Vec::new();
    }
    let mut nearest = g.entry_point as usize;
    let mut dn = qdis(nearest);
    for level in (1..=g.max_level.max(0) as usize).rev() {
        greedy(g, level, qdis, &mut nearest, &mut dn);
    }
    let ef = ef_search.max(k);
    let mut cands = Minimax {
        n: ef,
        v: Vec::with_capacity(ef),
    };
    cands.push(Cand { d: dn, id: nearest });
    // The k best so far, the worst on top.
    let mut res: BinaryHeap<Cand> = BinaryHeap::with_capacity(k + 1);
    let add = |res: &mut BinaryHeap<Cand>, c: Cand| {
        if res.len() < k {
            res.push(c);
        } else if res.peek().is_some_and(|t| c.d < t.d) {
            res.pop();
            res.push(c);
        }
    };
    let mut visited = HashSet::new();
    for c in cands.v.clone() {
        add(&mut res, c);
        visited.insert(c.id);
    }
    while let Some(c0) = cands.pop_min() {
        // `check_relative_distance`: stop once efSearch better candidates
        // wait.
        if cands.count_below(c0.d) >= ef_search {
            break;
        }
        let (b, e) = g.neighbor_range(c0.id, 0);
        for &v in &g.neighbors[b..e] {
            if v < 0 {
                break;
            }
            let v = v as usize;
            if !visited.insert(v) {
                continue;
            }
            let c = Cand { d: qdis(v), id: v };
            add(&mut res, c);
            cands.push(c);
        }
    }
    let mut out: Vec<(usize, f32)> = res.into_iter().map(|c| (c.id, c.d)).collect();
    out.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    out
}

/// A small, seeded generator (levels and the insertion order).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn float(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

fn random_level(g: &Hnsw, rng: &mut Rng) -> usize {
    let mut f = rng.float();
    for (level, &p) in g.assign_probas.iter().enumerate() {
        if f < p {
            return level;
        }
        f -= p;
    }
    g.assign_probas.len().saturating_sub(1)
}

/// Faiss's `shrink_neighbor_list`: from the closest, keep a node only if no
/// kept one is closer to it than the new point is.
fn shrink(sym: &dyn Fn(usize, usize) -> f32, mut input: Vec<Cand>, max: usize) -> Vec<Cand> {
    if input.len() < max {
        return input;
    }
    input.sort();
    let mut out: Vec<Cand> = Vec::with_capacity(max);
    for v1 in input {
        let good = out.iter().all(|v2| sym(v2.id, v1.id) >= v1.d);
        if good {
            out.push(v1);
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

fn add_link(
    g: &mut Hnsw,
    sym: &dyn Fn(usize, usize) -> f32,
    src: usize,
    dest: usize,
    level: usize,
) {
    let (b, e) = g.neighbor_range(src, level);
    if b == e {
        return;
    }
    if g.neighbors[e - 1] == -1 {
        let mut i = e;
        while i > b && g.neighbors[i - 1] == -1 {
            i -= 1;
        }
        g.neighbors[i] = dest as i32;
        return;
    }
    let mut set = vec![Cand {
        d: sym(src, dest),
        id: dest,
    }];
    for &n in &g.neighbors[b..e] {
        set.push(Cand {
            d: sym(src, n as usize),
            id: n as usize,
        });
    }
    let kept = shrink(sym, set, e - b);
    let mut i = b;
    for c in kept {
        g.neighbors[i] = c.id as i32;
        i += 1;
    }
    while i < e {
        g.neighbors[i] = -1;
        i += 1;
    }
}

/// `search_neighbors_to_add`: an `efConstruction` beam at `level`.
fn neighbors_to_add(
    g: &Hnsw,
    qdis: &dyn Fn(usize) -> f32,
    entry: usize,
    d_entry: f32,
    level: usize,
) -> Vec<Cand> {
    let efc = g.ef_construction.max(1) as usize;
    let mut results: BinaryHeap<Cand> = BinaryHeap::new();
    let mut cands: BinaryHeap<std::cmp::Reverse<Cand>> = BinaryHeap::new();
    let mut visited = HashSet::new();
    let e = Cand {
        d: d_entry,
        id: entry,
    };
    results.push(e);
    cands.push(std::cmp::Reverse(e));
    visited.insert(entry);
    while let Some(std::cmp::Reverse(cur)) = cands.pop() {
        if results.peek().is_some_and(|t| cur.d > t.d) {
            break;
        }
        let (b, en) = g.neighbor_range(cur.id, level);
        for &v in &g.neighbors[b..en] {
            if v < 0 {
                break;
            }
            let v = v as usize;
            if !visited.insert(v) {
                continue;
            }
            let d = qdis(v);
            if results.len() < efc || results.peek().is_some_and(|t| d < t.d) {
                let c = Cand { d, id: v };
                results.push(c);
                cands.push(std::cmp::Reverse(c));
                if results.len() > efc {
                    results.pop();
                }
            }
        }
    }
    results.into_vec()
}

/// Add nodes `n0..n0 + n` (their vectors already in the storage): levels
/// drawn as Faiss draws them, higher levels first, each linked as
/// `HNSW::add_with_locks` links it.
pub fn add(g: &mut Hnsw, n0: usize, n: usize, sym: &dyn Fn(usize, usize) -> f32, rng: &mut Rng) {
    if n == 0 {
        return;
    }
    let mut new_levels = Vec::with_capacity(n);
    for _ in 0..n {
        let l = random_level(g, rng);
        new_levels.push(l);
        g.levels.push(l as i32 + 1);
        let last = *g.offsets.last().unwrap_or(&0);
        g.offsets.push(last + g.cum_nb_neighbors(l + 1) as u64);
    }
    g.neighbors
        .resize(*g.offsets.last().unwrap_or(&0) as usize, -1);
    // Highest level first; a random order within a level.
    let mut order: Vec<usize> = (n0..n0 + n).collect();
    order.sort_by(|a, b| new_levels[b - n0].cmp(&new_levels[a - n0]));
    let mut i = 0;
    while i < order.len() {
        let lvl = new_levels[order[i] - n0];
        let mut j = i;
        while j < order.len() && new_levels[order[j] - n0] == lvl {
            j += 1;
        }
        for k in i..j {
            let r = k + rng.below(j - k);
            order.swap(k, r);
        }
        i = j;
    }
    for pt in order {
        let pt_level = new_levels[pt - n0];
        if g.entry_point < 0 {
            g.max_level = pt_level as i32;
            g.entry_point = pt as i32;
            continue;
        }
        let qdis = |v: usize| sym(pt, v);
        let mut nearest = g.entry_point as usize;
        let mut dn = qdis(nearest);
        let mut level = g.max_level.max(0) as usize;
        while level > pt_level {
            greedy(g, level, &qdis, &mut nearest, &mut dn);
            level -= 1;
        }
        loop {
            let targets = neighbors_to_add(g, &qdis, nearest, dn, level);
            let m = (g.cum_nb_neighbors(level + 1) - g.cum_nb_neighbors(level)).max(1);
            let mut kept = shrink(sym, targets, m);
            // Faiss pops them from a max-heap: the farthest first.
            kept.sort_by(|a, b| b.cmp(a));
            for c in &kept {
                add_link(g, sym, pt, c.id, level);
            }
            for c in &kept {
                add_link(g, sym, c.id, pt, level);
            }
            if level == 0 {
                break;
            }
            level -= 1;
        }
        if pt_level as i32 > g.max_level {
            g.max_level = pt_level as i32;
            g.entry_point = pt as i32;
        }
    }
}
