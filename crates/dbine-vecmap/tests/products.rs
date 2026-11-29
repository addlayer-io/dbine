//! The map on real embeddings: 240 product descriptions (bge-m3, 1,024
//! dimensions), 40 in each of 6 categories. A projection is as good as the
//! share of points whose k nearest on the map mostly share their category
//! (k-NN accuracy, leave one out): 5 nearest, and 15 to see past the
//! closest few.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use dbine_vecmap::{map, MapRequest, Projection};

/// Per product: its category (0…5), then its 1,024 components as `i8`,
/// each vector scaled so its largest component is ±127. The map compares
/// by cosine, so the scale doesn't matter; the rounding leaves the
/// original 5-NN accuracy (100 %) unchanged.
const DATA: &[u8] = include_bytes!("data/products.bin");
const DIMS: usize = 1024;
const CATEGORIES: [&str; 6] = [
    "Calzado deportivo",
    "Electrónica",
    "Cocina",
    "Libros",
    "Jardín",
    "Mascotas",
];

fn products() -> (Vec<Vec<f32>>, Vec<u8>) {
    assert_eq!(DATA.len(), 240 * (DIMS + 1));
    DATA.chunks(DIMS + 1)
        .map(|r| {
            assert!((r[0] as usize) < CATEGORIES.len());
            (r[1..].iter().map(|b| *b as i8 as f32).collect(), r[0])
        })
        .unzip()
}

fn req(projection: Projection, dims: usize) -> MapRequest {
    MapRequest {
        projection,
        dims,
        clustering: None,
        neighbors: 5,
        normalize: true,
    }
}

/// The category most of `near` (closest first) have; a tie goes to the
/// tied category met first.
fn vote(near: impl Iterator<Item = usize>, labels: &[u8]) -> u8 {
    let mut count = [0usize; CATEGORIES.len()];
    let mut first = [usize::MAX; CATEGORIES.len()];
    for (rank, j) in near.enumerate() {
        let c = labels[j] as usize;
        count[c] += 1;
        first[c] = first[c].min(rank);
    }
    (0..CATEGORIES.len())
        .max_by(|a, b| count[*a].cmp(&count[*b]).then(first[*b].cmp(&first[*a])))
        .unwrap() as u8
}

/// k-NN category accuracy of the points on the map (leave one out).
fn accuracy(points: &[[f32; 3]], labels: &[u8], k: usize) -> f64 {
    let d = |a: &[f32; 3], b: &[f32; 3]| -> f32 { (0..3).map(|i| (a[i] - b[i]).powi(2)).sum() };
    let right = (0..points.len())
        .filter(|i| {
            let mut near: Vec<usize> = (0..points.len()).filter(|j| j != i).collect();
            near.sort_by(|a, b| {
                d(&points[*i], &points[*a])
                    .total_cmp(&d(&points[*i], &points[*b]))
                    .then(a.cmp(b))
            });
            vote(near.into_iter().take(k), labels) == labels[*i]
        })
        .count();
    right as f64 / points.len() as f64
}

#[test]
fn umap_groups_real_embeddings_at_least_as_well_as_tsne() {
    let (vectors, labels) = products();
    let stop = AtomicBool::new(false);
    let mut scores = Vec::new();
    for p in [Projection::Pca, Projection::Tsne, Projection::Umap] {
        let r = map(&vectors, &req(p, 2), &stop).unwrap();
        if p == Projection::Pca {
            // The ceiling: the same measure over the original vectors.
            let right = r
                .neighbors
                .iter()
                .enumerate()
                .filter(|(i, near)| vote(near.iter().map(|j| *j as usize), &labels) == labels[*i])
                .count();
            eprintln!("original 1,024 dims: {:.3}", right as f64 / 240.0);
        }
        let score = [
            accuracy(&r.points, &labels, 5),
            accuracy(&r.points, &labels, 15),
        ];
        eprintln!("{p:?} 2D: 5-NN {:.3}, 15-NN {:.3}", score[0], score[1]);
        scores.push(score);
    }
    let (pca, tsne, umap) = (scores[0], scores[1], scores[2]);
    for k in 0..2 {
        assert!(umap[k] >= tsne[k], "UMAP {umap:?} < t-SNE {tsne:?}");
    }
    assert!(
        umap[0] >= 0.95 && tsne[0] >= 0.9 && pca[0] >= 0.5,
        "{scores:?}"
    );
    // In 3D too.
    let r = map(&vectors, &req(Projection::Umap, 3), &stop).unwrap();
    let score = accuracy(&r.points, &labels, 5);
    eprintln!("Umap 3D: 5-NN {score:.3}");
    assert!(score >= 0.95 && r.points.iter().any(|q| q[2] != 0.0));
}

/// The same map twice is the same map.
#[test]
fn umap_is_deterministic() {
    let (vectors, _) = products();
    let stop = AtomicBool::new(false);
    let a = map(&vectors, &req(Projection::Umap, 2), &stop).unwrap();
    let b = map(&vectors, &req(Projection::Umap, 2), &stop).unwrap();
    assert_eq!(a, b);
}

/// From 3 points up: tiny samples, duplicates and all-equal vectors still
/// give a finite map.
#[test]
fn umap_takes_tiny_and_degenerate_samples() {
    let stop = AtomicBool::new(false);
    let (vectors, _) = products();
    let samples: Vec<Vec<Vec<f32>>> = vec![
        vectors[..3].to_vec(),
        vectors[..4].to_vec(),
        vectors[..16].to_vec(),
        vec![vectors[0].clone(); 5],
        [vec![vectors[0].clone(); 10], vec![vectors[100].clone(); 10]].concat(),
        [vec![vectors[0].clone(); 20], vec![vectors[100].clone(); 20]].concat(),
        vec![vec![1.0], vec![2.0], vec![4.0]],
    ];
    for (s, v) in samples.iter().enumerate() {
        for dims in [2, 3] {
            let r = map(v, &req(Projection::Umap, dims), &stop).unwrap();
            assert_eq!(r.points.len(), v.len());
            assert!(
                r.points
                    .iter()
                    .all(|q| q.iter().all(|x| x.is_finite() && (-1.0..=1.0).contains(x))),
                "sample {s}, {dims}D: {:?}",
                r.points
            );
        }
    }
    // Two sets of 20 duplicates (more than the 15 neighbours, so the graph
    // doesn't join them) land on the two ends of the first axis.
    let r = map(&samples[5], &req(Projection::Umap, 2), &stop).unwrap();
    let span = |ps: &[[f32; 3]]| {
        ps.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| {
            (lo.min(p[0]), hi.max(p[0]))
        })
    };
    let (a, b) = (span(&r.points[..20]), span(&r.points[20..]));
    assert!(a.1 < b.0 - 1.0 || b.1 < a.0 - 1.0, "{a:?} {b:?}");
}

/// 2,000 points of 1,024 dimensions: the products with noise. Run with
/// `cargo test -p dbine-vecmap --release -- --ignored --nocapture`.
#[test]
#[ignore = "timing; run in release"]
fn umap_maps_2000_points_in_seconds() {
    let (vectors, _) = products();
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut noise = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let big: Vec<Vec<f32>> = (0..2000)
        .map(|i| {
            vectors[i % 240]
                .iter()
                .map(|x| x + 40.0 * noise())
                .collect()
        })
        .collect();
    let stop = AtomicBool::new(false);
    for dims in [2, 3] {
        let at = Instant::now();
        map(&big, &req(Projection::Umap, dims), &stop).unwrap();
        let took = at.elapsed();
        eprintln!("UMAP, 2,000 × 1,024 → {dims}D: {took:?}");
        if !cfg!(debug_assertions) {
            assert!(took < Duration::from_secs(10), "{took:?}");
        }
    }
}
