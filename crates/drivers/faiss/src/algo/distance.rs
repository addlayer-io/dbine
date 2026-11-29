//! Faiss's distances, as its search returns them: L2 is the squared
//! Euclidean distance, inner product and Jaccard are similarities (bigger
//! is closer), the others distances (`faiss/utils/extra_distances`).

use crate::format::model::Metric;

pub fn l2sq(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let d = x - y;
            d * d
        })
        .sum()
}

pub fn ip(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The value Faiss reports between `a` and `b` for `metric`.
pub fn faiss(metric: Metric, arg: f32, a: &[f32], b: &[f32]) -> f32 {
    match metric {
        Metric::INNER_PRODUCT => ip(a, b),
        Metric::L2 => l2sq(a, b),
        Metric::L1 => a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum(),
        Metric::LINF => a
            .iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f32::max),
        Metric::LP => a.iter().zip(b).map(|(x, y)| (x - y).abs().powf(arg)).sum(),
        Metric::CANBERRA => a
            .iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs() / (x.abs() + y.abs()))
            .sum(),
        Metric::BRAY_CURTIS => {
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for (x, y) in a.iter().zip(b) {
                num += (x - y).abs();
                den += (x + y).abs();
            }
            num / den
        }
        Metric::JENSEN_SHANNON => {
            let mut acc = 0.0f32;
            for (&x, &y) in a.iter().zip(b) {
                let m = 0.5 * (x + y);
                let kl1 = -x * (m / x).ln();
                let kl2 = -y * (m / y).ln();
                acc += kl1 + kl2;
            }
            0.5 * acc
        }
        Metric::JACCARD => {
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for (&x, &y) in a.iter().zip(b) {
                num += x.min(y);
                den += x.max(y);
            }
            num / den
        }
        Metric::NAN_EUCLIDEAN => {
            let (mut acc, mut present) = (0.0f32, 0usize);
            for (&x, &y) in a.iter().zip(b) {
                if x.is_nan() || y.is_nan() {
                    continue;
                }
                acc += (x - y) * (x - y);
                present += 1;
            }
            if present == 0 {
                f32::NAN
            } else {
                a.len() as f32 / present as f32 * acc
            }
        }
        _ => f32::NAN,
    }
}

/// The metrics DBine computes (Gower needs per-column kinds Faiss keeps
/// outside the index).
pub fn computes(metric: Metric) -> bool {
    metric.valid() && metric != Metric::GOWER
}

pub fn hamming(a: &[u8], b: &[u8]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// A value to sort by, smaller first, whatever the metric's direction.
pub fn rank_key(metric: Metric, v: f32) -> f32 {
    if metric.is_similarity() {
        -v
    } else {
        v
    }
}
