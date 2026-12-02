//! Faiss's codecs: the product quantizer (`ProductQuantizer`, codes packed
//! least significant bit first), the scalar quantizer
//! (`scalar_quantizer/codecs.h`, `quantizers.h`) and the k-means that
//! trains them and the IVF centroids (`Clustering`).

use super::distance::{ip, l2sq};
use super::hnsw::Rng;
use crate::format::model::{qtype, Pq, Sq};

/// Faiss's `PQEncoderGeneric` / `PQDecoderGeneric`: `nbits` per code, least
/// significant bit first.
pub fn pack(codes: &[usize], nbits: usize, out: &mut [u8]) {
    let mut bit = 0usize;
    for &c in codes {
        for b in 0..nbits {
            if (c >> b) & 1 == 1 {
                out[bit / 8] |= 1 << (bit % 8);
            }
            bit += 1;
        }
    }
}

pub fn unpack(code: &[u8], nbits: usize, m: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(m);
    let mut bit = 0usize;
    for _ in 0..m {
        let mut c = 0usize;
        for b in 0..nbits {
            if (code[bit / 8] >> (bit % 8)) & 1 == 1 {
                c |= 1 << b;
            }
            bit += 1;
        }
        out.push(c);
    }
    out
}

pub fn pq_decode(pq: &Pq, code: &[u8]) -> Vec<f32> {
    let (m, dsub, ksub) = (pq.m as usize, pq.dsub(), pq.ksub());
    let mut x = Vec::with_capacity(pq.d as usize);
    for (sub, c) in unpack(code, pq.nbits as usize, m).into_iter().enumerate() {
        let start = (sub * ksub + c) * dsub;
        x.extend_from_slice(&pq.centroids[start..start + dsub]);
    }
    x
}

pub fn pq_encode(pq: &Pq, x: &[f32]) -> Vec<u8> {
    let (m, dsub, ksub) = (pq.m as usize, pq.dsub(), pq.ksub());
    let mut codes = Vec::with_capacity(m);
    for sub in 0..m {
        let xs = &x[sub * dsub..(sub + 1) * dsub];
        let mut best = (f32::INFINITY, 0usize);
        for k in 0..ksub {
            let start = (sub * ksub + k) * dsub;
            let d = l2sq(xs, &pq.centroids[start..start + dsub]);
            if d < best.0 {
                best = (d, k);
            }
        }
        codes.push(best.1);
    }
    let mut out = vec![0u8; pq.code_size()];
    pack(&codes, pq.nbits as usize, &mut out);
    out
}

/// Train each sub-quantizer with k-means (Faiss's 25 iterations).
pub fn pq_train(pq: &mut Pq, xs: &[f32], n: usize, seed: u64) -> Result<(), usize> {
    let (m, dsub, ksub) = (pq.m as usize, pq.dsub(), pq.ksub());
    if n < ksub {
        return Err(ksub);
    }
    let d = pq.d as usize;
    let mut centroids = vec![0f32; m * ksub * dsub];
    for sub in 0..m {
        let mut part = Vec::with_capacity(n * dsub);
        for i in 0..n {
            part.extend_from_slice(&xs[i * d + sub * dsub..i * d + (sub + 1) * dsub]);
        }
        let c = kmeans(&part, n, dsub, ksub, 25, false, seed + sub as u64);
        centroids[sub * ksub * dsub..(sub + 1) * ksub * dsub].copy_from_slice(&c);
    }
    pq.centroids = centroids;
    Ok(())
}

fn sq_component(q: i32, code: &[u8], i: usize) -> f32 {
    match q {
        qtype::Q8 | qtype::Q8_UNIFORM => (code[i] as f32 + 0.5) / 255.0,
        qtype::Q4 | qtype::Q4_UNIFORM => {
            (((code[i / 2] >> ((i & 1) << 2)) & 0xf) as f32 + 0.5) / 15.0
        }
        qtype::Q6 => {
            let c = &code[(i >> 2) * 3..];
            let bits = match i & 3 {
                0 => c[0] & 0x3f,
                1 => (c[0] >> 6) | ((c[1] & 0xf) << 2),
                2 => (c[1] >> 4) | ((c[2] & 3) << 4),
                _ => c[2] >> 2,
            };
            (bits as f32 + 0.5) / 63.0
        }
        _ => 0.0,
    }
}

fn sq_put(q: i32, x: f32, code: &mut [u8], i: usize) {
    match q {
        qtype::Q8 | qtype::Q8_UNIFORM => code[i] = (255.0 * x) as i32 as u8,
        qtype::Q4 | qtype::Q4_UNIFORM => code[i / 2] |= ((x * 15.0) as i32 as u8) << ((i & 1) << 2),
        qtype::Q6 => {
            let bits = (x * 63.0) as i32 as u8;
            let c = &mut code[(i >> 2) * 3..];
            match i & 3 {
                0 => c[0] |= bits,
                1 => {
                    c[0] |= bits << 6;
                    c[1] |= bits >> 2;
                }
                2 => {
                    c[1] |= bits << 4;
                    c[2] |= bits >> 4;
                }
                _ => c[2] |= bits << 2,
            }
        }
        _ => {}
    }
}

/// `(vmin, vdiff)` of dimension `i`.
fn sq_range(sq: &Sq, i: usize) -> (f32, f32) {
    let d = sq.d as usize;
    match sq.qtype {
        qtype::Q8_UNIFORM | qtype::Q4_UNIFORM => (
            sq.trained.first().copied().unwrap_or(0.0),
            sq.trained.get(1).copied().unwrap_or(0.0),
        ),
        _ => (
            sq.trained.get(i).copied().unwrap_or(0.0),
            sq.trained.get(d + i).copied().unwrap_or(0.0),
        ),
    }
}

pub fn sq_decode(sq: &Sq, code: &[u8]) -> Vec<f32> {
    let d = sq.d as usize;
    match sq.qtype {
        qtype::FP16 => (0..d)
            .map(|i| {
                dbine_driver::vector::f16_to_f32(u16::from_le_bytes([code[2 * i], code[2 * i + 1]]))
            })
            .collect(),
        qtype::BF16 => (0..d)
            .map(|i| {
                f32::from_bits((u16::from_le_bytes([code[2 * i], code[2 * i + 1]]) as u32) << 16)
            })
            .collect(),
        qtype::Q8_DIRECT => code[..d].iter().map(|&c| c as f32).collect(),
        qtype::Q8_DIRECT_SIGNED => code[..d].iter().map(|&c| c as f32 - 128.0).collect(),
        q => (0..d)
            .map(|i| {
                let (vmin, vdiff) = sq_range(sq, i);
                vmin + sq_component(q, code, i) * vdiff
            })
            .collect(),
    }
}

pub fn sq_encode(sq: &Sq, x: &[f32]) -> Vec<u8> {
    let d = sq.d as usize;
    let mut code = vec![0u8; sq.code_size as usize];
    match sq.qtype {
        qtype::FP16 => {
            for i in 0..d {
                code[2 * i..2 * i + 2]
                    .copy_from_slice(&dbine_driver::vector::f32_to_f16(x[i]).to_le_bytes());
            }
        }
        qtype::BF16 => {
            for i in 0..d {
                code[2 * i..2 * i + 2]
                    .copy_from_slice(&dbine_driver::vector::f32_to_bf16(x[i]).to_le_bytes());
            }
        }
        qtype::Q8_DIRECT => {
            for i in 0..d {
                code[i] = x[i] as u8;
            }
        }
        qtype::Q8_DIRECT_SIGNED => {
            for i in 0..d {
                code[i] = (x[i] + 128.0) as u8;
            }
        }
        q => {
            for (i, &xv) in x.iter().enumerate().take(d) {
                let (vmin, vdiff) = sq_range(sq, i);
                let mut xi = 0.0;
                if vdiff != 0.0 {
                    xi = ((xv - vmin) / vdiff).clamp(0.0, 1.0);
                }
                sq_put(q, xi, &mut code, i);
            }
        }
    }
    code
}

/// The quantizer types that learn ranges from data.
pub fn sq_needs_training(q: i32) -> bool {
    matches!(
        q,
        qtype::Q8 | qtype::Q4 | qtype::Q6 | qtype::Q8_UNIFORM | qtype::Q4_UNIFORM
    )
}

/// Faiss's `RS_minmax` training (the default range statistic), with its
/// `rangestat_arg` margin. Other range statistics aren't trained here.
pub fn sq_train(sq: &mut Sq, xs: &[f32], n: usize) -> bool {
    let d = sq.d as usize;
    if sq.rangestat != 0 {
        return false;
    }
    let range = |vals: &mut dyn Iterator<Item = f32>| {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for v in vals {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        let exp = (hi - lo) * sq.rangestat_arg;
        (lo - exp, hi + exp - (lo - exp))
    };
    match sq.qtype {
        qtype::Q8_UNIFORM | qtype::Q4_UNIFORM => {
            let (vmin, vdiff) = range(&mut xs[..n * d].iter().copied());
            sq.trained = vec![vmin, vdiff];
        }
        q if sq_needs_training(q) => {
            let mut trained = vec![0f32; 2 * d];
            for j in 0..d {
                let (vmin, vdiff) = range(&mut (0..n).map(|i| xs[i * d + j]));
                trained[j] = vmin;
                trained[d + j] = vdiff;
            }
            sq.trained = trained;
        }
        _ => {}
    }
    true
}

/// Lloyd's k-means as Faiss's `Clustering` runs it: at most 256 points per
/// centroid (a sample), centroids started on distinct sample points,
/// `niter` rounds, an empty cluster split off the biggest one. `similarity`:
/// points go to the centroid of largest inner product.
pub fn kmeans(
    xs: &[f32],
    n: usize,
    d: usize,
    k: usize,
    niter: usize,
    similarity: bool,
    seed: u64,
) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let mut perm: Vec<usize> = (0..n).collect();
    for i in 0..n {
        let j = i + rng.below(n - i);
        perm.swap(i, j);
    }
    let sample: Vec<usize> = perm.iter().copied().take((256 * k).min(n)).collect();
    let ns = sample.len();
    let point = |i: usize| &xs[sample[i] * d..sample[i] * d + d];
    let mut cent = vec![0f32; k * d];
    for c in 0..k {
        cent[c * d..c * d + d].copy_from_slice(point(c % ns));
    }
    let mut assign = vec![0usize; ns];
    for _ in 0..niter.max(1) {
        for (i, a) in assign.iter_mut().enumerate() {
            let x = point(i);
            let mut best = (f32::INFINITY, 0usize);
            for c in 0..k {
                let cv = &cent[c * d..c * d + d];
                let v = if similarity { -ip(x, cv) } else { l2sq(x, cv) };
                if v < best.0 {
                    best = (v, c);
                }
            }
            *a = best.1;
        }
        let mut sums = vec![0f64; k * d];
        let mut counts = vec![0usize; k];
        for (i, &a) in assign.iter().enumerate() {
            counts[a] += 1;
            for (s, &v) in sums[a * d..a * d + d].iter_mut().zip(point(i)) {
                *s += v as f64;
            }
        }
        for c in 0..k {
            if counts[c] > 0 {
                for j in 0..d {
                    cent[c * d + j] = (sums[c * d + j] / counts[c] as f64) as f32;
                }
            }
        }
        // Faiss's split_clusters: an empty centroid takes a big one's place,
        // both nudged apart by 1/1024.
        const EPS: f32 = 1.0 / 1024.0;
        for ci in 0..k {
            if counts[ci] != 0 {
                continue;
            }
            let cj = (0..k).max_by_key(|&c| counts[c]).unwrap_or(0);
            if counts[cj] < 2 {
                continue;
            }
            for j in 0..d {
                let v = cent[cj * d + j];
                if j % 2 == 0 {
                    cent[ci * d + j] = v * (1.0 + EPS);
                    cent[cj * d + j] = v * (1.0 - EPS);
                } else {
                    cent[ci * d + j] = v * (1.0 - EPS);
                    cent[cj * d + j] = v * (1.0 + EPS);
                }
            }
            counts[ci] = counts[cj] / 2;
            counts[cj] -= counts[ci];
        }
    }
    cent
}
