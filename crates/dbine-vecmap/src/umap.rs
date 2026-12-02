//! UMAP (McInnes, Healy & Melville, 2018) as umap-learn computes it with
//! its defaults, over the sample's exact neighbours:
//!
//! 1. Smooth kNN distances: per point, `rho` is the distance to its
//!    nearest other point and `sigma` is found by binary search so that
//!    `Σ exp(−(d − rho) / sigma)` over its neighbours is `log2(k)`.
//! 2. Fuzzy simplicial set: `w(i→j) = exp(−(d − rho_i) / sigma_i)`,
//!    symmetrized as `a + b − a·b` (fuzzy union).
//! 3. Layout: SGD on the cross-entropy between that graph and the curve
//!    `1 / (1 + a·d^(2b))` (min_dist 0.1, spread 1.0): each edge is sampled
//!    in proportion to its weight (epochs per sample), with 5 negative
//!    samples per positive one, the learning rate falling linearly to 0,
//!    from the PCA coordinates (umap-learn's `init="pca"`).
//!
//! Everything is sequential and seeded, so the same sample gives the same
//! map.

use crate::MapError;

/// umap-learn's `n_neighbors`, the point itself included.
const N_NEIGHBORS: usize = 15;
/// umap-learn's epochs below 10,000 points.
const N_EPOCHS: usize = 500;
const NEGATIVE_SAMPLE_RATE: f64 = 5.0;
/// umap-learn's `repulsion_strength` (gamma).
const REPULSION: f32 = 1.0;
/// `1 / (1 + a·d^(2b))` least-squares fitted to min_dist 0.1, spread 1.0,
/// as umap-learn's `find_ab_params` does (checked by a test below).
const A: f32 = 1.576_943_5;
const B: f32 = 0.895_060_9;
const SEED: u64 = 42;

/// How many neighbours the graph needs per point, the point itself
/// included (umap-learn counts it): `min(15, n − 1)`.
pub(crate) fn neighbours(n: usize) -> usize {
    N_NEIGHBORS.min(n - 1)
}

/// The layout: `near` holds each point's nearest others, closest first (at
/// least `neighbours(n) − 1` of them); `start` is the PCA projection.
pub(crate) fn umap(
    near: &[Vec<(usize, f32)>],
    start: &[Vec<f32>],
    dims: usize,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Vec<f32>>, MapError> {
    let n = near.len();
    let others = neighbours(n) - 1;
    let dists: Vec<&[(usize, f32)]> = near.iter().map(|r| &r[..others.min(r.len())]).collect();
    let edges = graph(&dists, neighbours(n));
    if stop() {
        return Err(MapError::Cancelled);
    }
    let mut rng = Rng(SEED);
    let mut y = init(start, dims, &mut rng);
    layout(&mut y, n, dims, &edges, &mut rng, stop)?;
    Ok(y.chunks(dims).map(|c| c.to_vec()).collect())
}

/// An edge of the symmetric graph (both directions are listed).
struct Edge {
    head: usize,
    tail: usize,
    weight: f64,
}

/// umap-learn's `smooth_knn_dist` (local_connectivity 1, bandwidth 1):
/// `(sigma, rho)` per point. `dists` leave the point itself out; `k`
/// counts it.
fn smooth(dists: &[&[(usize, f32)]], k: usize) -> Vec<(f64, f64)> {
    const TOLERANCE: f64 = 1e-5;
    const MIN_K_DIST_SCALE: f64 = 1e-3;
    let target = (k as f64).log2();
    let total: f64 = dists
        .iter()
        .flat_map(|r| r.iter())
        .map(|(_, d)| *d as f64)
        .sum();
    // umap-learn's mean includes each point's zero distance to itself.
    let mean_all = total / (dists.len() * k) as f64;
    dists
        .iter()
        .map(|row| {
            let rho = row
                .iter()
                .map(|(_, d)| *d as f64)
                .find(|d| *d > 0.0)
                .unwrap_or(0.0);
            let (mut lo, mut hi, mut mid) = (0.0f64, f64::INFINITY, 1.0f64);
            for _ in 0..64 {
                let psum: f64 = row
                    .iter()
                    .map(|(_, d)| {
                        let d = *d as f64 - rho;
                        if d > 0.0 {
                            (-d / mid).exp()
                        } else {
                            1.0
                        }
                    })
                    .sum();
                if (psum - target).abs() < TOLERANCE {
                    break;
                }
                if psum > target {
                    hi = mid;
                    mid = (lo + hi) / 2.0;
                } else {
                    lo = mid;
                    mid = if hi.is_infinite() {
                        mid * 2.0
                    } else {
                        (lo + hi) / 2.0
                    };
                }
            }
            let floor = if rho > 0.0 {
                let own: f64 = row.iter().map(|(_, d)| *d as f64).sum();
                MIN_K_DIST_SCALE * own / k as f64
            } else {
                MIN_K_DIST_SCALE * mean_all
            };
            (mid.max(floor), rho)
        })
        .collect()
}

/// The fuzzy simplicial set: memberships, their fuzzy union, edges too
/// weak to be sampled once in the run dropped (as umap-learn does).
fn graph(dists: &[&[(usize, f32)]], k: usize) -> Vec<Edge> {
    let scales = smooth(dists, k);
    // Directed memberships, each row sorted by target.
    let rows: Vec<Vec<(usize, f64)>> = dists
        .iter()
        .zip(&scales)
        .map(|(row, (sigma, rho))| {
            let mut out: Vec<(usize, f64)> = row
                .iter()
                .map(|(j, d)| {
                    let d = *d as f64 - rho;
                    let w = if d <= 0.0 || *sigma == 0.0 {
                        1.0
                    } else {
                        (-d / sigma).exp()
                    };
                    (*j, w)
                })
                .collect();
            out.sort_by_key(|(j, _)| *j);
            out
        })
        .collect();
    let back = |j: usize, i: usize| -> Option<f64> {
        rows[j]
            .binary_search_by_key(&i, |(t, _)| *t)
            .ok()
            .map(|at| rows[j][at].1)
    };
    let mut edges = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        for &(j, a) in row {
            let listed = back(j, i);
            let b = listed.unwrap_or(0.0);
            let weight = a + b - a * b;
            edges.push(Edge {
                head: i,
                tail: j,
                weight,
            });
            if listed.is_none() {
                // j doesn't list i: its direction comes from here.
                edges.push(Edge {
                    head: j,
                    tail: i,
                    weight,
                });
            }
        }
    }
    let max = edges.iter().fold(0f64, |m, e| m.max(e.weight));
    edges.retain(|e| e.weight > 0.0 && e.weight >= max / N_EPOCHS as f64);
    edges.sort_by_key(|e| (e.head, e.tail));
    edges
}

/// umap-learn's PCA start: scaled so the largest coordinate is 10, a touch
/// of noise, then each axis spread over 0…10. Flattened.
fn init(start: &[Vec<f32>], dims: usize, rng: &mut Rng) -> Vec<f32> {
    let m = start.iter().flatten().fold(0f32, |m, x| m.max(x.abs()));
    let f = if m > 0.0 { 10.0 / m } else { 0.0 };
    let mut y: Vec<f32> = start
        .iter()
        .flat_map(|p| p[..dims].iter())
        .map(|x| x * f + (rng.normal() * 1e-4) as f32)
        .collect();
    for a in 0..dims {
        let (lo, hi) = y
            .iter()
            .skip(a)
            .step_by(dims)
            .fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        let span = hi - lo;
        for x in y.iter_mut().skip(a).step_by(dims) {
            *x = if span > 0.0 {
                10.0 * (*x - lo) / span
            } else {
                0.0
            };
        }
    }
    y
}

fn clip(x: f32) -> f32 {
    x.clamp(-4.0, 4.0)
}

/// umap-learn's `optimize_layout_euclidean`, single-threaded.
fn layout(
    y: &mut [f32],
    n: usize,
    dims: usize,
    edges: &[Edge],
    rng: &mut Rng,
    stop: &dyn Fn() -> bool,
) -> Result<(), MapError> {
    let max = edges.iter().fold(0f64, |m, e| m.max(e.weight));
    // Epochs between samples: 1 for the strongest edge.
    let every: Vec<f64> = edges.iter().map(|e| max / e.weight).collect();
    let every_neg: Vec<f64> = every.iter().map(|e| e / NEGATIVE_SAMPLE_RATE).collect();
    let mut next = every.clone();
    let mut next_neg = every_neg.clone();
    let mut alpha = 1.0f32;
    for epoch in 0..N_EPOCHS {
        if stop() {
            return Err(MapError::Cancelled);
        }
        let now = epoch as f64;
        for (e, edge) in edges.iter().enumerate() {
            if next[e] > now {
                continue;
            }
            let (j, k) = (edge.head * dims, edge.tail * dims);
            let d2 = rdist(y, j, k, dims);
            let g = if d2 > 0.0 {
                let p = d2.powf(B);
                -2.0 * A * B * (p / d2) / (A * p + 1.0)
            } else {
                0.0
            };
            for d in 0..dims {
                let gd = clip(g * (y[j + d] - y[k + d])) * alpha;
                y[j + d] += gd;
                y[k + d] -= gd;
            }
            next[e] += every[e];
            let negatives = ((now - next_neg[e]) / every_neg[e]).max(0.0) as usize;
            for _ in 0..negatives {
                let other = rng.below(n);
                let k = other * dims;
                let d2 = rdist(y, j, k, dims);
                let g = if d2 > 0.0 {
                    2.0 * REPULSION * B / ((0.001 + d2) * (A * d2.powf(B) + 1.0))
                } else if other == edge.head {
                    continue;
                } else {
                    0.0
                };
                if g > 0.0 {
                    for d in 0..dims {
                        y[j + d] += clip(g * (y[j + d] - y[k + d])) * alpha;
                    }
                }
            }
            next_neg[e] += negatives as f64 * every_neg[e];
        }
        alpha = 1.0 - epoch as f32 / N_EPOCHS as f32;
    }
    Ok(())
}

fn rdist(y: &[f32], j: usize, k: usize, dims: usize) -> f32 {
    (0..dims).map(|d| (y[j + d] - y[k + d]).powi(2)).sum()
}

/// SplitMix64: small, seeded, good enough for negative sampling.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`.
    fn below(&mut self, n: usize) -> usize {
        (((self.next() >> 32) * n as u64) >> 32) as usize
    }

    /// Standard normal (Box–Muller).
    fn normal(&mut self) -> f64 {
        let u1 = ((self.next() >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
        let u2 = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `A` and `B` are the least-squares fit umap-learn's `find_ab_params`
    /// makes for min_dist 0.1, spread 1.0: moving either raises the error.
    #[test]
    fn the_curve_constants_fit_min_dist_and_spread() {
        let (min_dist, spread) = (0.1f64, 1.0f64);
        let sse = |a: f64, b: f64| -> f64 {
            (0..300)
                .map(|i| {
                    let x = 3.0 * spread * i as f64 / 299.0;
                    let want = if x < min_dist {
                        1.0
                    } else {
                        (-(x - min_dist) / spread).exp()
                    };
                    (1.0 / (1.0 + a * x.powf(2.0 * b)) - want).powi(2)
                })
                .sum()
        };
        let (a, b) = (A as f64, B as f64);
        let best = sse(a, b);
        for (da, db) in [(1e-3, 0.0), (-1e-3, 0.0), (0.0, 1e-3), (0.0, -1e-3)] {
            assert!(sse(a + da, b + db) > best, "({da}, {db})");
        }
    }

    #[test]
    fn sigma_meets_the_target_and_the_union_is_symmetric() {
        // Four points on a line: 0, 1, 3, 6.
        let xs = [0f32, 1.0, 3.0, 6.0];
        let near: Vec<Vec<(usize, f32)>> = (0..4)
            .map(|i| {
                let mut r: Vec<(usize, f32)> = (0..4)
                    .filter(|j| *j != i)
                    .map(|j| (j, (xs[i] - xs[j]).abs()))
                    .collect();
                r.sort_by(|a, b| a.1.total_cmp(&b.1));
                r
            })
            .collect();
        let rows: Vec<&[(usize, f32)]> = near.iter().map(|r| &r[..]).collect();
        let k = 4;
        for (row, (sigma, rho)) in rows.iter().zip(smooth(&rows, k)) {
            assert_eq!(rho, row[0].1 as f64);
            let psum: f64 = row
                .iter()
                .map(|(_, d)| (-((*d as f64 - rho).max(0.0)) / sigma).exp())
                .sum();
            assert!((psum - (k as f64).log2()).abs() < 1e-4, "{psum}");
        }
        let edges = graph(&rows, k);
        assert_eq!(edges.len(), 12);
        for e in &edges {
            let back = edges
                .iter()
                .find(|f| f.head == e.tail && f.tail == e.head)
                .unwrap();
            assert_eq!(e.weight, back.weight);
            assert!(e.weight > 0.0 && e.weight <= 1.0);
        }
    }

    /// The flag is looked at between epochs, not only before the layout.
    #[test]
    fn cancelling_stops_between_epochs() {
        let near: Vec<Vec<(usize, f32)>> = (0..20)
            .map(|i| {
                let mut r: Vec<(usize, f32)> = (0..20)
                    .filter(|j| *j != i)
                    .map(|j| (j, (i as f32 - j as f32).abs()))
                    .collect();
                r.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
                r
            })
            .collect();
        let start: Vec<Vec<f32>> = (0..20).map(|i| vec![i as f32, 0.0]).collect();
        let calls = std::cell::Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() > 10
        };
        assert_eq!(umap(&near, &start, 2, &stop), Err(MapError::Cancelled));
        assert_eq!(calls.get(), 11);
        let done = umap(&near, &start, 2, &|| false).unwrap();
        assert!(done.iter().flatten().all(|x| x.is_finite()));
    }

    #[test]
    fn the_random_numbers_are_uniform_enough() {
        let mut rng = Rng(SEED);
        let mut counts = [0usize; 10];
        for _ in 0..100_000 {
            counts[rng.below(10)] += 1;
        }
        assert!(
            counts.iter().all(|c| (9_000..11_000).contains(c)),
            "{counts:?}"
        );
        let xs: Vec<f64> = (0..100_000).map(|_| rng.normal()).collect();
        let mean = xs.iter().sum::<f64>() / xs.len() as f64;
        let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / xs.len() as f64;
        assert!(
            mean.abs() < 0.02 && (var - 1.0).abs() < 0.02,
            "{mean} {var}"
        );
    }
}
