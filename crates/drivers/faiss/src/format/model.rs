//! An index as Faiss serializes it: the classes DBine reads, with their
//! fields in the order and types of `faiss/impl/index_write.cpp`.

/// `faiss::MetricType`, by its number in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metric(pub i32);

impl Metric {
    pub const INNER_PRODUCT: Metric = Metric(0);
    pub const L2: Metric = Metric(1);
    pub const L1: Metric = Metric(2);
    pub const LINF: Metric = Metric(3);
    pub const LP: Metric = Metric(4);
    pub const CANBERRA: Metric = Metric(20);
    pub const BRAY_CURTIS: Metric = Metric(21);
    pub const JENSEN_SHANNON: Metric = Metric(22);
    pub const JACCARD: Metric = Metric(23);
    pub const NAN_EUCLIDEAN: Metric = Metric(24);
    pub const GOWER: Metric = Metric(25);

    pub fn valid(self) -> bool {
        (0..=4).contains(&self.0) || (20..=25).contains(&self.0)
    }

    /// Faiss's constant (`faiss.METRIC_L2`).
    pub fn faiss_name(self) -> &'static str {
        match self.0 {
            0 => "METRIC_INNER_PRODUCT",
            1 => "METRIC_L2",
            2 => "METRIC_L1",
            3 => "METRIC_Linf",
            4 => "METRIC_Lp",
            20 => "METRIC_Canberra",
            21 => "METRIC_BrayCurtis",
            22 => "METRIC_JensenShannon",
            23 => "METRIC_Jaccard",
            24 => "METRIC_NaNEuclidean",
            25 => "METRIC_GOWER",
            _ => "METRIC_?",
        }
    }

    /// The short name the console and the designer use.
    pub fn short(self) -> &'static str {
        match self.0 {
            0 => "ip",
            1 => "l2",
            2 => "l1",
            3 => "linf",
            4 => "lp",
            20 => "canberra",
            21 => "braycurtis",
            22 => "jensenshannon",
            23 => "jaccard",
            24 => "naneuclidean",
            25 => "gower",
            _ => "?",
        }
    }

    pub fn from_short(s: &str) -> Option<Metric> {
        let m = match s.trim().to_ascii_lowercase().as_str() {
            "ip" | "inner_product" | "dot" | "metric_inner_product" => 0,
            "l2" | "euclidean" | "metric_l2" => 1,
            "l1" | "manhattan" | "metric_l1" => 2,
            "linf" | "metric_linf" => 3,
            "lp" | "metric_lp" => 4,
            "canberra" | "metric_canberra" => 20,
            "braycurtis" | "metric_braycurtis" => 21,
            "jensenshannon" | "metric_jensenshannon" => 22,
            "jaccard" | "metric_jaccard" => 23,
            "naneuclidean" | "metric_naneuclidean" => 24,
            _ => return None,
        };
        Some(Metric(m))
    }

    /// Bigger is closer (inner product, Jaccard similarity).
    pub fn is_similarity(self) -> bool {
        self.0 == 0 || self.0 == 23
    }
}

/// `Index`'s own fields (`write_index_header`).
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub d: i32,
    pub ntotal: i64,
    pub is_trained: bool,
    pub metric: Metric,
    /// Written only for metrics past L2 (`metric_type > 1`).
    pub metric_arg: f32,
}

impl Header {
    pub fn new(d: i32, metric: Metric, is_trained: bool) -> Self {
        Header {
            d,
            ntotal: 0,
            is_trained,
            metric,
            metric_arg: 0.0,
        }
    }
}

/// `IndexBinary`'s fields (`write_index_binary_header`).
#[derive(Debug, Clone, PartialEq)]
pub struct BinHeader {
    /// In bits, a multiple of 8.
    pub d: i32,
    pub code_size: i32,
    pub ntotal: i64,
    pub is_trained: bool,
    pub metric: Metric,
}

/// `faiss::HNSW`, the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Hnsw {
    pub assign_probas: Vec<f64>,
    pub cum_nneighbor_per_level: Vec<i32>,
    /// Per vector, its level + 1.
    pub levels: Vec<i32>,
    pub offsets: Vec<u64>,
    pub neighbors: Vec<i32>,
    pub entry_point: i32,
    pub max_level: i32,
    pub ef_construction: i32,
    pub ef_search: i32,
    /// Deprecated `upper_beam`, written as 1.
    pub upper_beam: i32,
}

impl Hnsw {
    /// `HNSW(M)`: Faiss's level probabilities for `M` (`set_default_probas`).
    pub fn new(m: i32) -> Self {
        let level_mult = 1.0 / (m as f64).ln();
        let mut assign_probas = Vec::new();
        let mut cum = vec![0i32];
        let mut nn = 0;
        let mut level = 0;
        loop {
            // Faiss computes it in float (`levelMult` is a float).
            let lm = level_mult as f32 as f64;
            let proba = (-(level as f64) / lm).exp() * (1.0 - (-1.0 / lm).exp());
            if proba < 1e-9 {
                break;
            }
            assign_probas.push(proba);
            nn += if level == 0 { m * 2 } else { m };
            cum.push(nn);
            level += 1;
        }
        Hnsw {
            assign_probas,
            cum_nneighbor_per_level: cum,
            levels: Vec::new(),
            offsets: vec![0],
            neighbors: Vec::new(),
            entry_point: -1,
            max_level: -1,
            ef_construction: 40,
            ef_search: 16,
            upper_beam: 1,
        }
    }

    /// Faiss's `M`: the neighbors per node above level 0.
    pub fn m(&self) -> i32 {
        match self.cum_nneighbor_per_level.as_slice() {
            [_, a, b, ..] => b - a,
            [_, a] => a / 2,
            _ => 0,
        }
    }

    pub fn cum_nb_neighbors(&self, level: usize) -> usize {
        self.cum_nneighbor_per_level[level] as usize
    }

    pub fn neighbor_range(&self, node: usize, level: usize) -> (usize, usize) {
        let o = self.offsets[node] as usize;
        (
            o + self.cum_nb_neighbors(level),
            o + self.cum_nb_neighbors(level + 1),
        )
    }
}

/// `faiss::ProductQuantizer`.
#[derive(Debug, Clone, PartialEq)]
pub struct Pq {
    pub d: u64,
    pub m: u64,
    pub nbits: u64,
    /// `M * 2^nbits * dsub` floats, by sub-quantizer then centroid.
    pub centroids: Vec<f32>,
}

impl Pq {
    pub fn dsub(&self) -> usize {
        (self.d / self.m.max(1)) as usize
    }
    pub fn ksub(&self) -> usize {
        1usize << self.nbits
    }
    pub fn code_size(&self) -> usize {
        ((self.m * self.nbits).div_ceil(8)) as usize
    }
}

/// `faiss::ScalarQuantizer`.
#[derive(Debug, Clone, PartialEq)]
pub struct Sq {
    pub qtype: i32,
    pub rangestat: i32,
    pub rangestat_arg: f32,
    pub d: u64,
    pub code_size: u64,
    pub trained: Vec<f32>,
}

pub mod qtype {
    pub const Q8: i32 = 0;
    pub const Q4: i32 = 1;
    pub const Q8_UNIFORM: i32 = 2;
    pub const Q4_UNIFORM: i32 = 3;
    pub const FP16: i32 = 4;
    pub const Q8_DIRECT: i32 = 5;
    pub const Q6: i32 = 6;
    pub const BF16: i32 = 7;
    pub const Q8_DIRECT_SIGNED: i32 = 8;

    /// The factory's name (`SQ8`, `SQfp16`…), for the types DBine codes.
    pub fn factory(q: i32) -> Option<&'static str> {
        Some(match q {
            Q8 => "SQ8",
            Q4 => "SQ4",
            Q8_UNIFORM => "SQ8_uniform",
            Q4_UNIFORM => "SQ4_uniform",
            FP16 => "SQfp16",
            Q8_DIRECT => "SQ8_direct",
            Q6 => "SQ6",
            BF16 => "SQbf16",
            Q8_DIRECT_SIGNED => "SQ8_direct_signed",
            _ => return None,
        })
    }

    pub fn from_factory(s: &str) -> Option<i32> {
        Some(match s {
            "SQ8" => Q8,
            "SQ4" => Q4,
            "SQ8_uniform" => Q8_UNIFORM,
            "SQ4_uniform" => Q4_UNIFORM,
            "SQfp16" => FP16,
            "SQ8_direct" => Q8_DIRECT,
            "SQ6" => Q6,
            "SQbf16" => BF16,
            "SQ8_direct_signed" => Q8_DIRECT_SIGNED,
            _ => return None,
        })
    }

    /// Bytes per vector of `d` dimensions (`set_derived_sizes`).
    pub fn code_size(q: i32, d: usize) -> Option<usize> {
        Some(match q {
            Q8 | Q8_UNIFORM | Q8_DIRECT | Q8_DIRECT_SIGNED => d,
            Q4 | Q4_UNIFORM => d.div_ceil(2),
            Q6 => (d * 6).div_ceil(8),
            FP16 | BF16 => d * 2,
            _ => return None,
        })
    }
}

/// `faiss::DirectMap`: none, an array (sequential ids) or a hash table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DirectMap {
    pub kind: u8,
    pub array: Vec<i64>,
    pub hashtable: Vec<(i64, i64)>,
}

impl DirectMap {
    pub const NONE: u8 = 0;
    pub const ARRAY: u8 = 1;
    pub const HASHTABLE: u8 = 2;
}

/// One inverted list: its ids and its codes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct List {
    pub ids: Vec<i64>,
    pub codes: Vec<u8>,
}

/// `ArrayInvertedLists` (`ilar`).
#[derive(Debug, Clone, PartialEq)]
pub struct InvLists {
    // `sizes` follows `lists` after every change (`sync_sizes`).
    pub nlist: u64,
    pub code_size: u64,
    /// How many vectors each list has, as the file says (kept in a peek,
    /// when `lists` is empty).
    pub sizes: Vec<u64>,
    pub lists: Vec<List>,
}

impl InvLists {
    /// `sizes` from the lists, after they change.
    pub fn sync_sizes(&mut self) {
        self.sizes = self.lists.iter().map(|l| l.ids.len() as u64).collect();
    }
}

/// How an IVF index codes the vectors of its lists.
#[derive(Debug, Clone, PartialEq)]
pub enum IvfCodec {
    /// `IwFl`: the floats themselves.
    Flat,
    /// `IwPQ`: a product quantizer, of the residual by default.
    Pq {
        by_residual: bool,
        code_size: u64,
        pq: Pq,
    },
    /// `IwSq`: a scalar quantizer.
    Sq {
        sq: Sq,
        code_size: u64,
        by_residual: bool,
    },
}

/// The HNSW variants DBine reads: what the storage holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HnswKind {
    Flat,
    Pq,
    Sq,
}

impl HnswKind {
    pub fn fourcc(self) -> &'static [u8; 4] {
        match self {
            HnswKind::Flat => b"IHNf",
            HnswKind::Pq => b"IHNp",
            HnswKind::Sq => b"IHNs",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Index {
    /// `IndexFlat` (`IxF2` for L2, `IxFI` for inner product, `IxFl` for
    /// the others): `ntotal * d` floats.
    Flat { h: Header, codes: Vec<f32> },
    /// `IndexIDMap` (`IxMp`) or `IndexIDMap2` (`IxM2`): the ids of the
    /// vectors of the index inside.
    IdMap {
        h: Header,
        two: bool,
        inner: Box<Index>,
        ids: Vec<i64>,
    },
    Hnsw {
        h: Header,
        kind: HnswKind,
        graph: Hnsw,
        storage: Option<Box<Index>>,
    },
    Ivf {
        h: Header,
        nlist: u64,
        nprobe: u64,
        quantizer: Box<Index>,
        direct_map: DirectMap,
        codec: IvfCodec,
        invlists: Option<InvLists>,
    },
    /// `IndexPQ` (`IxPq`).
    Pq {
        h: Header,
        pq: Pq,
        codes: Vec<u8>,
        search_type: i32,
        encode_signs: bool,
        polysemous_ht: i32,
    },
    /// `IndexScalarQuantizer` (`IxSQ`).
    Sq { h: Header, sq: Sq, codes: Vec<u8> },
    /// `IndexBinaryFlat` (`IBxF`).
    BinFlat { h: BinHeader, xb: Vec<u8> },
    /// `IndexBinaryIDMap` (`IBMp`) or `IndexBinaryIDMap2` (`IBM2`).
    BinIdMap {
        h: BinHeader,
        two: bool,
        inner: Box<Index>,
        ids: Vec<i64>,
    },
    /// `IndexBinaryHNSW` (`IBHf`).
    BinHnsw {
        h: BinHeader,
        graph: Hnsw,
        storage: Box<Index>,
    },
    /// `IndexBinaryIVF` (`IBwF`).
    BinIvf {
        h: BinHeader,
        nlist: u64,
        nprobe: u64,
        quantizer: Box<Index>,
        direct_map: DirectMap,
        invlists: Option<InvLists>,
    },
}

impl Index {
    pub fn is_binary(&self) -> bool {
        matches!(
            self,
            Index::BinFlat { .. }
                | Index::BinIdMap { .. }
                | Index::BinHnsw { .. }
                | Index::BinIvf { .. }
        )
    }

    /// Dimensions: floats, or bits for a binary index.
    pub fn d(&self) -> usize {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.d.max(0) as usize,
            Index::BinFlat { h, .. }
            | Index::BinIdMap { h, .. }
            | Index::BinHnsw { h, .. }
            | Index::BinIvf { h, .. } => h.d.max(0) as usize,
        }
    }

    pub fn ntotal(&self) -> i64 {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.ntotal,
            Index::BinFlat { h, .. }
            | Index::BinIdMap { h, .. }
            | Index::BinHnsw { h, .. }
            | Index::BinIvf { h, .. } => h.ntotal,
        }
    }

    pub fn metric(&self) -> Metric {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.metric,
            Index::BinFlat { h, .. }
            | Index::BinIdMap { h, .. }
            | Index::BinHnsw { h, .. }
            | Index::BinIvf { h, .. } => h.metric,
        }
    }

    pub fn metric_arg(&self) -> f32 {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.metric_arg,
            _ => 0.0,
        }
    }

    pub fn is_trained(&self) -> bool {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.is_trained,
            Index::BinFlat { h, .. }
            | Index::BinIdMap { h, .. }
            | Index::BinHnsw { h, .. }
            | Index::BinIvf { h, .. } => h.is_trained,
        }
    }

    pub fn set_ntotal(&mut self, n: i64) {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.ntotal = n,
            Index::BinFlat { h, .. }
            | Index::BinIdMap { h, .. }
            | Index::BinHnsw { h, .. }
            | Index::BinIvf { h, .. } => h.ntotal = n,
        }
    }

    pub fn set_trained(&mut self, t: bool) {
        match self {
            Index::Flat { h, .. }
            | Index::IdMap { h, .. }
            | Index::Hnsw { h, .. }
            | Index::Ivf { h, .. }
            | Index::Pq { h, .. }
            | Index::Sq { h, .. } => h.is_trained = t,
            Index::BinFlat { h, .. }
            | Index::BinIdMap { h, .. }
            | Index::BinHnsw { h, .. }
            | Index::BinIvf { h, .. } => h.is_trained = t,
        }
    }

    /// The index the vectors live in, through ID maps.
    pub fn core(&self) -> &Index {
        match self {
            Index::IdMap { inner, .. } | Index::BinIdMap { inner, .. } => inner.core(),
            other => other,
        }
    }

    /// The ids of an ID map around the index, if any.
    pub fn id_map(&self) -> Option<&[i64]> {
        match self {
            Index::IdMap { ids, .. } | Index::BinIdMap { ids, .. } => Some(ids),
            _ => None,
        }
    }
}
