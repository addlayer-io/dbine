//! Faiss: an index is a table of `id` (the int64 Faiss id), one vector
//! (`vector(n)`, float32, or `bit(n)` for a binary index, `n` a multiple of
//! 8) and the fields of its sidecar file, as the driver reads one
//! (`database_schema`) and writes one (`table_ddl`). Field types are what
//! their JSON values are: `bigint`, `double`, `text`, `boolean`, `json`.
//!
//! - **One vector per record.** The vector of the source's first vector
//!   index (or its first dense vector with a dimension) is the index's
//!   `vector`; other vectors stay in the fields as lists of numbers, said.
//!   A vector without a dimension, or a sparse one, can't be a Faiss
//!   vector: it stays a field (JSON or its text).
//! - **Elements.** Faiss stores float32: float64 and int32 lose precision,
//!   said; float16, bfloat16, int8 and uint8 keep their values. Bits stay
//!   bits (`bit(n)`) when `n` is a multiple of 8, else they become floats
//!   of 0 and 1.
//! - **The key** is the Faiss id when it is one integer column (renamed
//!   `id`; the index keeps it in an IDMap2, or an IVF's lists). Any other
//!   key stays a field, and Faiss numbers the vectors by position, said. A
//!   column `id` that isn't the key becomes `source_id`.
//! - **Vector indexes:** HNSW keeps `m`, `ef_construction` and `ef_search`;
//!   IVFFlat becomes IVF with its `lists`; the quantizations `int8` and
//!   `pq` become SQ8 and PQ; `flat` stays exact; another algorithm becomes
//!   HNSW, said. Distances: L2, inner product and L1 as they are; cosine
//!   becomes the inner product, which ranks the same on normalized
//!   vectors (DBine doesn't normalize them), said; Hamming on bits. A
//!   vector without an index gets Flat with L2: exact, untrained, and the
//!   values aren't normalized.
//! - No other indexes, defaults, auto-increment, foreign keys, checks or
//!   comments: Faiss keeps none.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{IndexDef, TableSchema, VectorElement as E, VectorIndex};

pub struct Faiss;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Faiss = Faiss;
    (driver_id == "faiss").then_some(&D as &dyn Dialect)
}

/// The type a vector takes that can't be the index's vector.
const AS_FIELD: &str = "json";

/// `vector(n)` / `bit(n)`.
fn own_vector(raw: &str) -> Option<L> {
    let t = raw.trim().to_ascii_lowercase();
    let (inner, element) = match t.strip_prefix("vector(") {
        Some(r) => (r, E::F32),
        None => (t.strip_prefix("bit(")?, E::Bit),
    };
    let dims: u32 = inner.strip_suffix(')')?.trim().parse().ok()?;
    Some(L::Vector {
        dims: Some(dims),
        element,
        sparse: false,
    })
}

fn rename(t: &mut TableSchema, from: &str, to: &str) {
    for c in &mut t.columns {
        if c.name == from {
            c.name = to.to_string();
        }
    }
    if let Some(pk) = &mut t.primary_key {
        for c in &mut pk.columns {
            if c == from {
                *c = to.to_string();
            }
        }
    }
    for i in &mut t.indexes {
        for c in &mut i.columns {
            if c == from {
                *c = to.to_string();
            }
        }
    }
}

impl Dialect for Faiss {
    fn id(&self) -> &'static str {
        "faiss"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        if let Some(v) = own_vector(&t.raw) {
            return v;
        }
        match t.name.as_str() {
            "bigint" => L::int(8),
            "double" => L::Float { bytes: 8 },
            "text" => L::Text { unicode: true },
            "boolean" => L::Bool,
            "json" => L::Json { binary: false },
            _ => L::Other {
                native: t.raw.clone(),
            },
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        let field = |native: &str| Rendered::exact(native);
        match t {
            L::Vector { sparse: true, .. } => field("text").with(
                Severity::Warning,
                IssueCode::TypeApproximated,
                "Faiss no guarda vectores dispersos: queda como campo de texto, con la notación del origen.",
            ),
            L::Vector { dims: None, .. } => field(AS_FIELD).with(
                Severity::Warning,
                IssueCode::TypeApproximated,
                "El vector no tiene dimensión fija y Faiss la pide: queda como campo, una lista de números.",
            ),
            L::Vector {
                dims: Some(n),
                element,
                ..
            } => match element {
                E::F32 => field(&format!("vector({n})")),
                E::Bit if n % 8 == 0 => field(&format!("bit({n})")),
                E::Bit => field(&format!("vector({n})")).with(
                    Severity::Info,
                    IssueCode::TypeApproximated,
                    "Un índice binario de Faiss pide un múltiplo de 8 bits: el vector queda de números, con 0 y 1.",
                ),
                E::F16 | E::Bf16 | E::I8 | E::U8 => field(&format!("vector({n})")).with(
                    Severity::Info,
                    IssueCode::TypeApproximated,
                    "Faiss guarda float32: los valores no cambian.",
                ),
                _ => field(&format!("vector({n})")).with(
                    Severity::Loss,
                    IssueCode::PrecisionLoss,
                    "Faiss guarda float32: los números de más precisión se redondean.",
                ),
            },
            L::Bool => field("boolean"),
            L::Int { bytes, unsigned } => {
                if *bytes == 8 && *unsigned {
                    field("bigint").with(
                        Severity::Loss,
                        IssueCode::RangeLoss,
                        "Los campos y los ids de Faiss son enteros con signo de 64 bits: los mayores que 9223372036854775807 no entran.",
                    )
                } else {
                    field("bigint")
                }
            }
            L::Decimal {
                scale: Some(0),
                precision,
            } if precision.is_none_or(|p| p <= 18) => field("bigint"),
            L::Decimal { .. } | L::Money => field("double").with(
                Severity::Loss,
                IssueCode::PrecisionLoss,
                "Un campo de Faiss guarda números JSON (de 64 bits): un decimal puede redondearse.",
            ),
            L::Float { .. } => field("double"),
            L::Json { .. } | L::Array { .. } | L::Map { .. } => field("json"),
            L::Date | L::Time { .. } | L::Timestamp { .. } | L::Interval | L::Year => field("text").with(
                Severity::Info,
                IssueCode::TypeApproximated,
                "Faiss no tiene fechas: el campo guarda su texto ISO 8601.",
            ),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob | L::Bit { .. } | L::RowVersion => field("text").with(
                Severity::Info,
                IssueCode::TypeApproximated,
                "Faiss no tiene binarios: el campo guarda su texto hexadecimal (0x…).",
            ),
            _ => field("text"),
        }
    }

    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            comments: false,
            max_identifier: 255,
            case: IdentCase::Preserve,
            vector_indexes: true,
            vectors: true,
        }
    }

    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        let binary = match ctx.column {
            Some(L::Vector { sparse: true, .. }) => {
                return Err(
                    "Faiss indexa vectores densos, y un vector disperso queda como campo".into(),
                )
            }
            Some(L::Vector { dims: None, .. }) => {
                return Err(
                    "Faiss indexa vectores de dimensión fija, y la columna queda como campo".into(),
                )
            }
            Some(L::Vector {
                element: E::Bit,
                dims: Some(n),
                ..
            }) => n % 8 == 0,
            Some(L::Vector { .. }) | None => false,
            Some(_) => return Err("Faiss indexa columnas vectoriales (vector(n) o bit(n))".into()),
        };
        let mut notes = Vec::new();
        let metric = if binary {
            match v.metric.as_deref() {
                None | Some(metric::HAMMING) => metric::HAMMING.to_string(),
                Some(m @ (metric::L2 | metric::L1)) => {
                    notes.push(format!("Sobre bits, Faiss busca con Hamming, que ordena igual que «{m}» (sobre 0 y 1 son la misma distancia)."));
                    metric::HAMMING.to_string()
                }
                Some(m) => {
                    return Err(format!(
                        "Faiss busca los vectores binarios con Hamming, y el índice usa «{m}»"
                    ))
                }
            }
        } else {
            match v.metric.as_deref() {
                None | Some(metric::L2) => metric::L2.to_string(),
                Some(metric::IP) => metric::IP.to_string(),
                Some(metric::L1) => metric::L1.to_string(),
                Some(metric::COSINE) => {
                    notes.push("Faiss no tiene la distancia coseno: queda el producto interno (ip), que ordena igual si los vectores están normalizados; DBine no los normaliza.".into());
                    metric::IP.to_string()
                }
                Some(m) => {
                    return Err(format!(
                        "Faiss mide L2, producto interno o L1, y el índice usa «{m}»"
                    ))
                }
            }
        };
        let source = v.algorithm.as_deref().unwrap_or("").to_ascii_lowercase();
        let num = |k: &str| {
            v.params
                .get(k)
                .map(|s| s.trim().to_string())
                .filter(|s| s.parse::<u32>().is_ok())
        };
        let mut params = std::collections::BTreeMap::new();
        let algorithm = match source.as_str() {
            "hnsw" | "" => {
                for k in [param::M, param::EF_CONSTRUCTION, "ef_search"] {
                    if let Some(x) = num(k) {
                        params.insert(k.to_string(), x);
                    }
                }
                "hnsw"
            }
            "ivf" | "ivfflat" | "ivf_flat" | "ivf_pq" | "ivf_sq" => {
                if let Some(x) = num(param::LISTS).or_else(|| num("num_partitions")) {
                    params.insert(param::LISTS.to_string(), x);
                }
                if metric == metric::L1 {
                    return Err(
                        "un IVF de Faiss mide L2 o producto interno, y el índice usa «l1»".into(),
                    );
                }
                "ivf"
            }
            "flat" => "flat",
            other => {
                notes.push(format!(
                    "«{other}» queda como HNSW, el índice de grafo de Faiss."
                ));
                for k in [param::M, param::EF_CONSTRUCTION] {
                    if let Some(x) = num(k) {
                        params.insert(k.to_string(), x);
                    }
                }
                "hnsw"
            }
        };
        let dims = match ctx.column {
            Some(L::Vector { dims: Some(n), .. }) => Some(*n),
            _ => None,
        };
        let quantization = v
            .params
            .get(param::QUANTIZATION)
            .map(|q| q.trim().to_ascii_lowercase())
            .or_else(|| (source == "ivf_pq").then(|| "pq".into()))
            .or_else(|| (source == "ivf_sq").then(|| "sq8".into()));
        if let (Some(q), false) = (quantization, binary) {
            let pq_m = num("num_sub_vectors").or_else(|| num("pq_m"));
            match q.as_str() {
                "" | "none" => {}
                "int8" | "sq8" | "scalar" => {
                    params.insert(param::QUANTIZATION.into(), "sq8".into());
                }
                "fp16" | "float16" => {
                    params.insert(param::QUANTIZATION.into(), "fp16".into());
                }
                q if q.starts_with("pq") => {
                    let m = q
                        .strip_prefix("pq")
                        .filter(|r| !r.is_empty())
                        .map(str::to_string)
                        .or(pq_m)
                        .or_else(|| dims.filter(|d| d % 4 == 0).map(|d| (d / 4).to_string()));
                    match m {
                        Some(m) if dims.is_none_or(|d| m.parse::<u32>().is_ok_and(|m| m > 0 && d % m == 0)) => {
                            params.insert(param::QUANTIZATION.into(), format!("pq{m}"));
                        }
                        _ => notes.push("La cuantización PQ necesita partes que dividan las dimensiones: el índice queda sin cuantizar.".into()),
                    }
                }
                other => notes.push(format!(
                    "Faiss no tiene la cuantización «{other}»: el índice queda sin cuantizar."
                )),
            }
        }
        let mut m = VectorIndexMapping::new(
            Some("faiss".into()),
            VectorIndex {
                algorithm: Some(algorithm.into()),
                metric: Some(metric),
                params,
            },
        );
        for n in notes {
            m = m.note(n);
        }
        Ok(m)
    }

    /// A Faiss index is already what Faiss takes, its factory string in
    /// the options.
    fn finalize_same_family(&self, t: &mut TableSchema, _report: &mut Report) {
        t.kind = dbine_driver::kinds::COLLECTION.into();
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        let table = t.name.clone();
        t.kind = dbine_driver::kinds::COLLECTION.into();
        let logical = |ty: &str| crate::convert::logical_of(self, &crate::parse::parse(ty));
        // The vector: the first one with a vector index, else the first.
        let dense: Vec<String> = t
            .columns
            .iter()
            .filter(|c| {
                matches!(
                    logical(&c.data_type),
                    L::Vector {
                        dims: Some(_),
                        sparse: false,
                        ..
                    }
                )
            })
            .map(|c| c.name.clone())
            .collect();
        let chosen = dense
            .iter()
            .find(|c| {
                t.indexes
                    .iter()
                    .any(|i| i.vector.is_some() && i.columns.first() == Some(*c))
            })
            .or(dense.first())
            .cloned();
        for c in dense.iter().filter(|c| Some(*c) != chosen.as_ref()) {
            if let Some(col) = t.columns.iter_mut().find(|x| &x.name == c) {
                col.data_type = AS_FIELD.into();
            }
            report.push(
                Severity::Warning,
                IssueCode::TypeChanged,
                &table,
                Some(c),
                format!("Un índice de Faiss guarda un vector por registro: «{c}» queda como campo, una lista de números, sin índice."),
            );
        }
        // Indexes: the chosen vector's, the rest left out.
        let mut kept: Option<IndexDef> = None;
        for ix in std::mem::take(&mut t.indexes) {
            let on_chosen = chosen.is_some() && ix.columns.first() == chosen.as_ref();
            if ix.vector.is_some() && on_chosen && kept.is_none() {
                kept = Some(ix);
                continue;
            }
            report.push(
                Severity::Info,
                IssueCode::IndexDropped,
                &table,
                Some(&ix.name),
                format!(
                    "Faiss no tiene índices aparte del de su vector: «{}» queda fuera.",
                    ix.name
                ),
            );
        }
        // The key: one integer column is the Faiss id.
        let key = t
            .primary_key
            .as_ref()
            .map(|k| k.columns.clone())
            .unwrap_or_default();
        let id = match key.as_slice() {
            [c] => t
                .columns
                .iter()
                .find(|x| &x.name == c && x.data_type == "bigint")
                .map(|x| x.name.clone()),
            _ => None,
        };
        if id.as_deref() != Some("id") && t.columns.iter().any(|c| c.name == "id") {
            rename(t, "id", "source_id");
            report.push(
                Severity::Info,
                IssueCode::IdentifierRenamed,
                &table,
                Some("id"),
                "«id» no es el id de Faiss: queda como el campo «source_id».",
            );
        }
        match id {
            Some(c) => {
                if c != "id" {
                    rename(t, &c, "id");
                    report.push(
                        Severity::Info,
                        IssueCode::IdentifierRenamed,
                        &table,
                        Some(&c),
                        format!("La clave «{c}» es el id de cada vector en Faiss: pasa a llamarse «id»."),
                    );
                }
                if let Some(col) = t.columns.iter_mut().find(|x| x.name == "id") {
                    col.nullable = false;
                }
            }
            None => {
                if let Some(pk) = t.primary_key.take() {
                    report.push(
                        Severity::Warning,
                        IssueCode::PrimaryKeyDropped,
                        &table,
                        None,
                        format!(
                            "Faiss identifica cada vector por un entero de 64 bits, y la clave ({}) no lo es: queda como campo, y Faiss numera los vectores por posición.",
                            pk.columns.join(", ")
                        ),
                    );
                } else {
                    report.push(
                        Severity::Info,
                        IssueCode::PrimaryKeyAdded,
                        &table,
                        None,
                        "Sin clave en el origen, Faiss numera los vectores por posición: copiar de nuevo los agrega otra vez.",
                    );
                }
            }
        }
        // The vector is `vector`.
        if let Some(c) = &chosen {
            if t.columns.iter().any(|x| &x.name == c && x.nullable) {
                report.push(
                    Severity::Warning,
                    IssueCode::NullabilityChanged,
                    &table,
                    Some(c),
                    format!("Faiss guarda un vector por registro: una fila sin «{c}» no se puede copiar, y la copia se detiene en ella."),
                );
            }
            if c != "vector" {
                if t.columns.iter().any(|x| x.name == "vector") {
                    rename(t, "vector", "source_vector");
                    report.push(
                        Severity::Info,
                        IssueCode::IdentifierRenamed,
                        &table,
                        Some("vector"),
                        "«vector» no es el vector del índice: queda como el campo «source_vector».",
                    );
                }
                rename(t, c, "vector");
                if let Some(k) = &mut kept {
                    for x in &mut k.columns {
                        if x == c {
                            *x = "vector".into();
                        }
                    }
                }
                report.push(
                    Severity::Info,
                    IssueCode::IdentifierRenamed,
                    &table,
                    Some(c),
                    format!("«{c}» es el vector del índice de Faiss: pasa a llamarse «vector»."),
                );
            }
            let ix = kept.take().unwrap_or_else(|| {
                report.push(
                    Severity::Warning,
                    IssueCode::IndexChanged,
                    &table,
                    Some(c),
                    format!("«{c}» no tiene índice vectorial: queda un índice Flat de Faiss con distancia L2, búsqueda exacta y sin entrenar, que no cambia los valores."),
                );
                let bits = matches!(logical(&t.columns.iter().find(|x| x.name == "vector").map(|x| x.data_type.clone()).unwrap_or_default()), L::Vector { element: E::Bit, .. });
                IndexDef {
                    name: format!("{}_faiss", t.name),
                    columns: vec!["vector".into()],
                    kind: Some("faiss".into()),
                    vector: Some(VectorIndex {
                        algorithm: Some("flat".into()),
                        metric: Some(if bits { metric::HAMMING } else { metric::L2 }.into()),
                        params: Default::default(),
                    }),
                    ..Default::default()
                }
            });
            t.indexes = vec![IndexDef {
                columns: vec!["vector".into()],
                ..ix
            }];
        } else {
            report.push(
                Severity::Dropped,
                IssueCode::TableChanged,
                &table,
                None,
                "Un índice de Faiss guarda vectores, y la tabla no tiene un vector de dimensión fija: no se puede crear.",
            );
        }
        t.checks.clear();
        t.foreign_keys.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::logical_of;
    use crate::parse::parse;

    fn lt(s: &str) -> L {
        logical_of(&Faiss, &parse(s))
    }

    #[test]
    fn its_own_types_read_back() {
        assert_eq!(
            lt("vector(768)"),
            L::Vector {
                dims: Some(768),
                element: E::F32,
                sparse: false
            }
        );
        assert_eq!(
            lt("bit(64)"),
            L::Vector {
                dims: Some(64),
                element: E::Bit,
                sparse: false
            }
        );
        for t in [
            "vector(8)",
            "bit(64)",
            "bigint",
            "double",
            "text",
            "boolean",
            "json",
        ] {
            assert_eq!(Faiss.render_type(&lt(t)).native, t, "{t}");
            assert!(Faiss.render_type(&lt(t)).notes.is_empty(), "{t}");
        }
    }
}
