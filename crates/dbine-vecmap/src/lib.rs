//! The embeddings map: a sample of a vector column projected to 2D or 3D
//! (PCA, t-SNE or UMAP), clustered on the original vectors (k-means or
//! DBSCAN), with each point's nearest neighbours in the sample. Pure
//! functions over the vectors: the app reads the sample and draws the map.
//!
//! - The sample is what the app read (at most [`MAX_POINTS`] rows); every
//!   number here is about that sample, never the whole table.
//! - Distances are cosine when `normalize` (vectors scaled to unit length,
//!   where Euclidean distance orders as cosine does), else Euclidean.
//! - Seeds are fixed: the same sample gives the same map.
//! - PCA is our own power iteration; t-SNE is bhtsne (exact below 50
//!   points, Barnes-Hut above), started from the PCA coordinates.
//! - UMAP is our own (`umap.rs`): umap-learn's algorithm and defaults (15
//!   neighbours, min_dist 0.1, 500 epochs, PCA start) over the exact
//!   neighbours. umap-rs 0.4.5 was tried first and spread groups of
//!   near-identical vectors over the whole map. The bar every projection
//!   has to meet: three tight groups stay apart (the test below), and real
//!   product embeddings keep their categories by k-NN accuracy
//!   (`tests/products.rs`).

use std::sync::atomic::{AtomicBool, Ordering};

mod umap;

/// The most points a map takes: exact neighbours are O(n²·d).
pub const MAX_POINTS: usize = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Projection {
    Pca,
    Tsne,
    Umap,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Clustering {
    KMeans {
        k: usize,
    },
    /// `eps`: the largest distance between neighbours (cosine distance when
    /// normalized); `min_points`: how many make a dense region.
    Dbscan {
        eps: f32,
        min_points: usize,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MapRequest {
    pub projection: Projection,
    /// 2 or 3.
    pub dims: usize,
    #[serde(default)]
    pub clustering: Option<Clustering>,
    /// Neighbours per point to report (0: none).
    #[serde(default)]
    pub neighbors: usize,
    /// Cosine distances (vectors scaled to unit length).
    #[serde(default = "yes")]
    pub normalize: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MapResult {
    /// One per vector, in order; each axis scaled to −1…1. `z` is 0 in 2D.
    pub points: Vec<[f32; 3]>,
    /// Cluster per point (`-1`: DBSCAN noise); absent without clustering.
    pub clusters: Option<Vec<i32>>,
    /// Each point's nearest points in the sample, closest first.
    pub neighbors: Vec<Vec<u32>>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum MapError {
    #[error("hacen falta al menos 3 vectores para dibujar un mapa")]
    TooFew,
    #[error("el mapa toma hasta {} vectores", MAX_POINTS)]
    TooMany,
    #[error("los vectores tienen dimensiones distintas ({0} y {1})")]
    Mixed(usize, usize),
    #[error("un vector tiene un valor que no es un número")]
    NotFinite,
    #[error("el mapa es de 2 o 3 dimensiones")]
    Dims,
    #[error("se canceló")]
    Cancelled,
}

pub fn map(
    vectors: &[Vec<f32>],
    req: &MapRequest,
    cancel: &AtomicBool,
) -> Result<MapResult, MapError> {
    let n = vectors.len();
    if n < 3 {
        return Err(MapError::TooFew);
    }
    if n > MAX_POINTS {
        return Err(MapError::TooMany);
    }
    if !(2..=3).contains(&req.dims) {
        return Err(MapError::Dims);
    }
    let d = vectors[0].len();
    if let Some(v) = vectors.iter().find(|v| v.len() != d) {
        return Err(MapError::Mixed(d, v.len()));
    }
    if vectors.iter().flatten().any(|x| !x.is_finite()) || d == 0 {
        return Err(MapError::NotFinite);
    }
    let rows: Vec<Vec<f32>> = if req.normalize {
        vectors.iter().map(|v| unit(v)).collect()
    } else {
        vectors.to_vec()
    };
    let stop = || cancel.load(Ordering::Relaxed);
    let k_out = req.neighbors.min(n - 1);
    // UMAP's graph needs its own neighbours; one pass serves both.
    let k_graph = match req.projection {
        Projection::Umap => umap::neighbours(n) - 1,
        _ => 0,
    };
    let near = knn(&rows, k_out.max(k_graph));
    if stop() {
        return Err(MapError::Cancelled);
    }
    let start = pca(&rows, req.dims);
    let low = match req.projection {
        Projection::Pca => start,
        Projection::Tsne => tsne(&rows, req.dims, &start, &stop)?,
        Projection::Umap => umap::umap(&near, &start, req.dims, &stop)?,
    };
    if stop() {
        return Err(MapError::Cancelled);
    }
    let clusters = req.clustering.map(|c| match c {
        Clustering::KMeans { k } => kmeans(&rows, k.clamp(1, n)),
        Clustering::Dbscan { eps, min_points } => dbscan(&rows, eps, min_points.max(1)),
    });
    Ok(MapResult {
        points: scaled(&low, req.dims),
        clusters,
        neighbors: near
            .iter()
            .map(|row| row.iter().take(k_out).map(|(j, _)| *j as u32).collect())
            .collect(),
    })
}

fn unit(v: &[f32]) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter().map(|x| x / n).collect()
    } else {
        v.to_vec()
    }
}

fn dist2(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum()
}

/// Each point's `k` nearest others (index, distance), closest first.
fn knn(rows: &[Vec<f32>], k: usize) -> Vec<Vec<(usize, f32)>> {
    use rayon::prelude::*;
    (0..rows.len())
        .into_par_iter()
        .map(|i| {
            let mut d: Vec<(usize, f32)> = (0..rows.len())
                .filter(|j| *j != i)
                .map(|j| (j, dist2(&rows[i], &rows[j]).sqrt()))
                .collect();
            let k = k.min(d.len());
            if k < d.len() {
                d.select_nth_unstable_by(k, |a, b| a.1.total_cmp(&b.1));
                d.truncate(k);
            }
            d.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
            d
        })
        .collect()
}

/// The first `c` principal components (power iteration with deflation,
/// fixed start): the coordinates of each row on them.
fn pca(rows: &[Vec<f32>], c: usize) -> Vec<Vec<f32>> {
    let d = rows[0].len();
    let n = rows.len() as f32;
    let mean: Vec<f32> = (0..d)
        .map(|j| rows.iter().map(|r| r[j]).sum::<f32>() / n)
        .collect();
    let x: Vec<Vec<f32>> = rows
        .iter()
        .map(|r| r.iter().zip(&mean).map(|(a, m)| a - m).collect())
        .collect();
    let mut comps: Vec<Vec<f32>> = Vec::new();
    for ci in 0..c.min(d) {
        // A fixed, non-degenerate start.
        let mut v: Vec<f32> = (0..d)
            .map(|j| (((j * 7919 + ci * 104_729) % 997) as f32 / 997.0) - 0.5)
            .collect();
        for _ in 0..60 {
            let xv: Vec<f32> = x
                .iter()
                .map(|r| r.iter().zip(&v).map(|(a, b)| a * b).sum())
                .collect();
            let mut w = vec![0f32; d];
            for (r, s) in x.iter().zip(&xv) {
                for (wj, rj) in w.iter_mut().zip(r) {
                    *wj += rj * s;
                }
            }
            for p in &comps {
                let dot: f32 = w.iter().zip(p).map(|(a, b)| a * b).sum();
                for (wj, pj) in w.iter_mut().zip(p) {
                    *wj -= dot * pj;
                }
            }
            let norm = w.iter().map(|a| a * a).sum::<f32>().sqrt();
            if norm == 0.0 {
                break;
            }
            v = w.iter().map(|a| a / norm).collect();
        }
        comps.push(v);
    }
    x.iter()
        .map(|r| {
            let mut p: Vec<f32> = comps
                .iter()
                .map(|c| r.iter().zip(c).map(|(a, b)| a * b).sum())
                .collect();
            p.resize(c, 0.0);
            p
        })
        .collect()
}

fn tsne(
    rows: &[Vec<f32>],
    dims: usize,
    start: &[Vec<f32>],
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Vec<f32>>, MapError> {
    // Perplexity needs 3·perplexity < n.
    let perplexity = 30f32
        .min(((rows.len() - 1) as f32 / 3.0).max(1.0) - 0.01)
        .max(1.0);
    let init: Vec<f32> = scaled_vec(start, 1e-2);
    let cancelled = std::cell::Cell::new(false);
    let mut t = bhtsne::tSNE::new(rows);
    t.embedding_dim(dims as u8)
        .perplexity(perplexity)
        .epochs(750)
        .initial_embedding(init)
        .epoch_callback(|_, _| {
            if stop() {
                cancelled.set(true);
            }
        });
    let flat = if rows.len() < 50 {
        t.exact(|a, b| dist2(a, b).sqrt()).embedding()
    } else {
        t.barnes_hut(0.5, |a, b| dist2(a, b).sqrt()).embedding()
    };
    if cancelled.get() {
        return Err(MapError::Cancelled);
    }
    Ok(flat.chunks(dims).map(|c| c.to_vec()).collect())
}

/// `points` flattened, the largest absolute value made `to`.
fn scaled_vec(points: &[Vec<f32>], to: f32) -> Vec<f32> {
    let m = points.iter().flatten().fold(0f32, |m, x| m.max(x.abs()));
    let f = if m > 0.0 { to / m } else { 1.0 };
    points.iter().flatten().map(|x| x * f).collect()
}

/// Each axis centred and scaled to −1…1.
fn scaled(points: &[Vec<f32>], dims: usize) -> Vec<[f32; 3]> {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in points {
        for a in 0..dims {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    points
        .iter()
        .map(|p| {
            let mut out = [0f32; 3];
            for a in 0..dims {
                let span = hi[a] - lo[a];
                out[a] = if span > 0.0 {
                    (p[a] - lo[a]) / span * 2.0 - 1.0
                } else {
                    0.0
                };
            }
            out
        })
        .collect()
}

/// k-means++ seeded deterministically (the farthest-first picks are by
/// distance, ties by index), at most 50 rounds.
fn kmeans(rows: &[Vec<f32>], k: usize) -> Vec<i32> {
    let n = rows.len();
    let mut centers: Vec<Vec<f32>> = vec![rows[0].clone()];
    let mut best = vec![f32::MAX; n];
    while centers.len() < k {
        let last = centers.last().unwrap();
        for (b, r) in best.iter_mut().zip(rows) {
            *b = b.min(dist2(r, last));
        }
        let (far, _) = best
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1).then(b.0.cmp(&a.0)))
            .unwrap();
        centers.push(rows[far].clone());
    }
    let mut labels = vec![0i32; n];
    for _ in 0..50 {
        let mut changed = false;
        for (i, r) in rows.iter().enumerate() {
            let c = (0..k)
                .min_by(|a, b| dist2(r, &centers[*a]).total_cmp(&dist2(r, &centers[*b])))
                .unwrap() as i32;
            if labels[i] != c {
                labels[i] = c;
                changed = true;
            }
        }
        let d = rows[0].len();
        let mut sums = vec![vec![0f32; d]; k];
        let mut counts = vec![0usize; k];
        for (r, l) in rows.iter().zip(&labels) {
            counts[*l as usize] += 1;
            for (s, x) in sums[*l as usize].iter_mut().zip(r) {
                *s += x;
            }
        }
        for c in 0..k {
            if counts[c] > 0 {
                centers[c] = sums[c].iter().map(|s| s / counts[c] as f32).collect();
            }
        }
        if !changed {
            break;
        }
    }
    labels
}

/// DBSCAN over exact distances; `-1` is noise.
fn dbscan(rows: &[Vec<f32>], eps: f32, min_points: usize) -> Vec<i32> {
    let n = rows.len();
    let eps2 = eps * eps;
    let neighbours = |i: usize| -> Vec<usize> {
        (0..n)
            .filter(|j| dist2(&rows[i], &rows[*j]) <= eps2)
            .collect()
    };
    let mut labels = vec![i32::MIN; n];
    let mut cluster = -1;
    for i in 0..n {
        if labels[i] != i32::MIN {
            continue;
        }
        let near = neighbours(i);
        if near.len() < min_points {
            labels[i] = -1;
            continue;
        }
        cluster += 1;
        labels[i] = cluster;
        let mut queue = near;
        let mut at = 0;
        while at < queue.len() {
            let j = queue[at];
            at += 1;
            if labels[j] == -1 {
                labels[j] = cluster;
            }
            if labels[j] != i32::MIN {
                continue;
            }
            labels[j] = cluster;
            let more = neighbours(j);
            if more.len() >= min_points {
                queue.extend(more);
            }
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three tight groups of 20 in 16 dimensions.
    fn groups() -> Vec<Vec<f32>> {
        let mut out = Vec::new();
        for g in 0..3 {
            for i in 0..20 {
                let mut v = vec![0.01f32; 16];
                v[g * 5] = 1.0;
                v[g * 5 + 1] = 0.5 + (i as f32) * 0.01;
                v[15] = (i % 5) as f32 * 0.02;
                out.push(v);
            }
        }
        out
    }

    fn req(p: Projection, clustering: Option<Clustering>) -> MapRequest {
        MapRequest {
            projection: p,
            dims: 2,
            clustering,
            neighbors: 3,
            normalize: true,
        }
    }

    /// Points of one group sit nearer each other than to the other groups.
    fn separated(points: &[[f32; 3]], what: &str) {
        let centre = |g: usize| {
            let s = points[g * 20..g * 20 + 20]
                .iter()
                .fold([0f32; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
            [s[0] / 20.0, s[1] / 20.0, s[2] / 20.0]
        };
        let c: Vec<[f32; 3]> = (0..3).map(centre).collect();
        for (i, p) in points.iter().enumerate() {
            let own = i / 20;
            let d = |q: &[f32; 3]| {
                (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)
            };
            for (g, q) in c.iter().enumerate() {
                if g != own {
                    assert!(d(&c[own]) < d(q), "{what}: point {i} nearer group {g}");
                }
            }
        }
    }

    #[test]
    fn every_projection_keeps_the_groups_apart() {
        let v = groups();
        let stop = AtomicBool::new(false);
        for p in [Projection::Pca, Projection::Tsne, Projection::Umap] {
            let r = map(&v, &req(p, None), &stop).unwrap();
            assert_eq!(r.points.len(), 60);
            assert!(
                r.points
                    .iter()
                    .all(|q| q.iter().all(|x| (-1.0..=1.0).contains(x)) && q[2] == 0.0),
                "{p:?}"
            );
            separated(&r.points, &format!("{p:?}"));
        }
        // 3D has a third axis.
        let mut r3 = req(Projection::Pca, None);
        r3.dims = 3;
        let r = map(&v, &r3, &stop).unwrap();
        assert!(r.points.iter().any(|q| q[2] != 0.0));
    }

    #[test]
    fn clusters_are_found_on_the_original_vectors() {
        let v = groups();
        let stop = AtomicBool::new(false);
        let r = map(
            &v,
            &req(Projection::Pca, Some(Clustering::KMeans { k: 3 })),
            &stop,
        )
        .unwrap();
        let c = r.clusters.unwrap();
        for g in 0..3 {
            assert!(
                c[g * 20..g * 20 + 20].iter().all(|x| *x == c[g * 20]),
                "group {g}: {c:?}"
            );
        }
        assert_ne!(c[0], c[20]);
        assert_ne!(c[20], c[40]);
        let r = map(
            &v,
            &req(
                Projection::Pca,
                Some(Clustering::Dbscan {
                    eps: 0.2,
                    min_points: 3,
                }),
            ),
            &stop,
        )
        .unwrap();
        let c = r.clusters.unwrap();
        let mut ids: Vec<i32> = c.iter().copied().filter(|x| *x >= 0).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3, "{c:?}");
    }

    #[test]
    fn neighbours_are_the_nearest_in_the_sample() {
        let v = groups();
        let r = map(&v, &req(Projection::Pca, None), &AtomicBool::new(false)).unwrap();
        for (i, near) in r.neighbors.iter().enumerate() {
            assert_eq!(near.len(), 3);
            assert!(near
                .iter()
                .all(|j| *j as usize / 20 == i / 20 && *j as usize != i));
        }
    }

    #[test]
    fn bad_samples_are_refused_with_the_reason() {
        let stop = AtomicBool::new(false);
        let r = req(Projection::Pca, None);
        assert_eq!(
            map(&[vec![1.0], vec![2.0]], &r, &stop),
            Err(MapError::TooFew)
        );
        assert_eq!(
            map(&[vec![1.0], vec![2.0], vec![1.0, 2.0]], &r, &stop),
            Err(MapError::Mixed(1, 2))
        );
        assert_eq!(
            map(&[vec![1.0], vec![f32::NAN], vec![2.0]], &r, &stop),
            Err(MapError::NotFinite)
        );
        let mut bad = r.clone();
        bad.dims = 4;
        assert_eq!(map(&groups(), &bad, &stop), Err(MapError::Dims));
        assert_eq!(
            map(&vec![vec![1.0]; MAX_POINTS + 1], &r, &stop),
            Err(MapError::TooMany)
        );
        assert_eq!(
            map(&groups(), &r, &AtomicBool::new(true)),
            Err(MapError::Cancelled)
        );
    }
}
