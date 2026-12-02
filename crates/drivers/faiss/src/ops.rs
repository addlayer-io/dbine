//! Operations that make sense for index files:
//!
//! - **Properties** of the folder: each index's class, factory string,
//!   vectors and file; what can change is each index's `nprobe` (IVF) and
//!   `efSearch` (HNSW), which Faiss stores in the file (`set`).
//! - **Health:** an untrained index, one without its own ids, one whose
//!   vectors can't be read back, an HNSW saved without its vectors, an IVF
//!   with empty or lopsided lists or a search that probes one list, files
//!   DBine can't read, sidecars that aren't JSON or whose ids aren't in the
//!   index, and LangChain pickles DBine doesn't open.
//! - **Index usage:** Faiss counts no searches; the tab shows the index's
//!   own figures (vectors, lists, graph levels) and its size.
//! - **Rename:** an index is its file (and its sidecar); nothing names it.

use crate::describe;
use crate::engine;
use crate::factory;
use crate::format::model::{Index, IvfCodec};
use crate::FaissSession;
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver::rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{
    kinds, DatabaseProperties, Error, Field, FieldKind, FunctionInfo, FunctionKind, IndexUsage,
    IndexUsageReport, ObjectRef, PropertyInfo, Result, SyncScript,
};
use std::collections::{BTreeMap, HashSet};

const NPROBE: &str = "nprobe:";
const EF_SEARCH: &str = "efSearch:";

/// The `set` commands of the properties form's changes.
pub fn alter_script(changes: &BTreeMap<String, String>) -> Result<String> {
    let mut by_index: BTreeMap<&str, serde_json::Map<String, serde_json::Value>> = BTreeMap::new();
    for (key, value) in changes {
        let (k, name) = if let Some(n) = key.strip_prefix(NPROBE) {
            ("nprobe", n)
        } else if let Some(n) = key.strip_prefix(EF_SEARCH) {
            ("efSearch", n)
        } else {
            return Err(Error::Query(format!(
                "«{key}» no es una propiedad que Faiss cambie: se cambian nprobe y efSearch de cada índice."
            )));
        };
        let v: u64 = value.trim().parse().map_err(|_| {
            Error::Query(format!(
                "«{key}» tiene que ser un número entero mayor que cero."
            ))
        })?;
        by_index.entry(name).or_default().insert(k.into(), v.into());
    }
    Ok(by_index
        .into_iter()
        .map(|(n, m)| {
            format!(
                "set {} {}",
                crate::console::quote(n),
                serde_json::Value::Object(m)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

pub fn rename_spec() -> RenameSpec {
    RenameSpec {
        kinds: vec![kinds::COLLECTION.into()],
        columns: false,
        indexes: false,
        constraints: false,
        schemas: false,
        tracked: Vec::new(),
        references: ReferenceStyle::None,
        fold: Fold::None,
        transactional: false,
        note: Some(RENAME_NOTE.into()),
        ..Default::default()
    }
}

pub const RENAME_NOTE: &str = "Un índice de Faiss es su archivo: renombrarlo renombra el archivo y su archivo de campos.\nNingún objeto lo nombra, pero los programas que abren el archivo viejo dejan de encontrarlo.";

pub fn rename_script(req: &RenameRequest) -> Result<SyncScript> {
    match &req.target {
        RenameTarget::Object { object, .. } => {
            crate::store::check_name(&req.new_name)?;
            Ok(SyncScript {
                statements: vec![format!(
                    "rename {} {}",
                    crate::console::quote(&object.name),
                    serde_json::json!({ "to": req.new_name })
                )],
                warnings: vec![format!(
                    "Los programas que abren el archivo de «{}» dejan de encontrarlo hasta que usen «{}».",
                    object.name, req.new_name
                )],
            })
        }
        RenameTarget::Column { .. } => Err(Error::Unsupported(
            "Faiss no tiene columnas que renombrar: id y vector son fijos, y los campos se renombran en el archivo de campos.".into(),
        )),
        _ => Err(Error::Unsupported(
            "Faiss renombra índices (sus archivos), nada más.".into(),
        )),
    }
}

/// The console's commands, for the editor's completion.
pub fn function_catalog() -> Vec<FunctionInfo> {
    let c = |n: &str, args: &str| FunctionInfo::new(n, FunctionKind::Command).args(args);
    vec![
        c("list", ""),
        c("info", "<índice>"),
        c("search", "<índice> {\"vector\": [...], \"k\": 10, \"nprobe\": 1, \"efSearch\": 16, \"exact\": false}"),
        c("range_search", "<índice> {\"vector\": [...], \"radius\": 0.5, \"k\": 10}"),
        c("reconstruct", "<índice> {\"ids\": [...]}"),
        c("reconstruct_n", "<índice> {\"start\": 0, \"n\": 100}"),
        c("add", "<índice> {\"vectors\": [[...]], \"ids\": [...], \"fields\": [{...}]}"),
        c("add_with_ids", "<índice> {\"vectors\": [[...]], \"ids\": [...]}"),
        c("update", "<índice> {\"ids\": [...], \"vectors\": [[...]], \"fields\": [{...}]}"),
        c("remove_ids", "<índice> {\"ids\": [...]}"),
        c("drop_field", "<índice> {\"field\": \"...\"}"),
        c("train", "<índice> {\"vectors\": [[...]]}"),
        c("create", "<índice> {\"factory\": \"IDMap2,HNSW32,Flat\", \"d\": 768, \"metric\": \"l2\"}"),
        c("set", "<índice> {\"nprobe\": 16, \"efSearch\": 64}"),
        c("rename", "<índice> {\"to\": \"...\"}"),
        c("drop", "<índice>"),
        c("backup", "[<índice>]"),
        c("restore", "{\"backup\": \"...\"}"),
        c("delete_backup", "{\"backup\": \"...\"}"),
    ]
}

impl FaissSession {
    pub(crate) fn properties(&mut self) -> Result<DatabaseProperties> {
        let mut p = DatabaseProperties::default();
        p.info.push(PropertyInfo {
            group: String::new(),
            label: "Carpeta".into(),
            value: self.store.root.display().to_string(),
        });
        let entries = self.store.entries()?;
        p.info.push(PropertyInfo {
            group: String::new(),
            label: "Índices".into(),
            value: entries.len().to_string(),
        });
        for e in entries {
            let Ok(idx) = self.store.peek(&e.path) else {
                continue;
            };
            let sc = self.fields(&e);
            for (k, v) in describe::properties(&idx, &e.path, sc.as_deref()) {
                p.info.push(PropertyInfo {
                    group: e.name.clone(),
                    label: k,
                    value: v,
                });
            }
            if self.read_only {
                continue;
            }
            let core = idx.core();
            // Fields take static texts: each distinct one is kept once.
            let intern = dbine_driver::serde_static::intern;
            let group = intern(&e.name);
            if let Index::Ivf { nprobe, .. } | Index::BinIvf { nprobe, .. } = core {
                let key = intern(&format!("{NPROBE}{}", e.name));
                p.fields.push(
                    Field::new(key, "nprobe", FieldKind::Number)
                        .help("Las listas que revisa una búsqueda de este IVF: más listas, más exacta y más lenta.")
                        .group(group),
                );
                p.values.insert(key.into(), nprobe.to_string());
            }
            if let Index::Hnsw { graph, .. } | Index::BinHnsw { graph, .. } = core {
                let key = intern(&format!("{EF_SEARCH}{}", e.name));
                p.fields.push(
                    Field::new(key, "efSearch", FieldKind::Number)
                        .help("Los candidatos que sigue una búsqueda de este HNSW: más candidatos, más exacta y más lenta.")
                        .group(group),
                );
                p.values.insert(key.into(), graph.ef_search.to_string());
            }
        }
        Ok(p)
    }

    pub(crate) fn health(&mut self) -> Result<Vec<HealthCheck>> {
        let mut out = Vec::new();
        let entries = self.store.entries()?;
        let (mut unreadable, mut untrained, mut positional, mut no_storage) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut empty_lists, mut lopsided, mut one_probe, mut lossy) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut bad_sidecar, mut orphans, mut pickles, mut no_remove) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for e in &entries {
            if crate::sidecar::pickle(&e.path).is_some() {
                pickles.push(e.name.clone());
            }
            let idx = match self.store.peek(&e.path) {
                Ok(i) => i,
                Err(err) => {
                    unreadable.push(format!("{}: {err}", e.name));
                    continue;
                }
            };
            if !idx.is_trained() {
                untrained.push(e.name.clone());
            }
            if describe::positional(&idx) {
                positional.push(e.name.clone());
            }
            if engine::remove_refusal(&idx).is_some() {
                no_remove.push(e.name.clone());
            }
            match idx.core() {
                Index::Hnsw { storage: None, .. } => no_storage.push(e.name.clone()),
                Index::Hnsw {
                    storage: Some(s), ..
                } if matches!(s.as_ref(), Index::Pq { .. } | Index::Sq { .. }) => {
                    lossy.push(e.name.clone())
                }
                Index::Pq { .. } | Index::Sq { .. } => lossy.push(e.name.clone()),
                Index::Ivf {
                    nprobe,
                    invlists,
                    nlist,
                    codec,
                    ..
                } => {
                    if !matches!(codec, IvfCodec::Flat) {
                        lossy.push(e.name.clone());
                    }
                    lists_health(
                        &e.name,
                        *nlist,
                        *nprobe,
                        invlists.as_ref().map(|l| &l.sizes),
                        idx.ntotal(),
                        &mut empty_lists,
                        &mut lopsided,
                        &mut one_probe,
                    );
                }
                Index::BinIvf {
                    nprobe,
                    invlists,
                    nlist,
                    ..
                } => lists_health(
                    &e.name,
                    *nlist,
                    *nprobe,
                    invlists.as_ref().map(|l| &l.sizes),
                    idx.ntotal(),
                    &mut empty_lists,
                    &mut lopsided,
                    &mut one_probe,
                ),
                _ => {}
            }
            match self.store.sidecar(&e.path) {
                Err(err) => bad_sidecar.push(format!("{}: {err}", e.name)),
                Ok(Some(sc)) if !sc.rows.is_empty() => {
                    if let Ok(full) = self.store.load(&e.path) {
                        if let Ok(ids) = engine::ids(&full) {
                            let ids: HashSet<i64> = ids.into_iter().collect();
                            let missing = sc.rows.keys().filter(|id| !ids.contains(id)).count();
                            if missing > 0 {
                                orphans.push(format!("{} ({missing})", e.name));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let check = |id: &str,
                     title: &str,
                     sev: Severity,
                     objs: Vec<String>,
                     detail: &str,
                     fix: Option<&str>| {
            let mut h = HealthCheck::new(
                id,
                "faiss",
                title,
                if objs.is_empty() { Severity::Ok } else { sev },
            )
            .objects(objs);
            if !detail.is_empty() {
                h = h.detail(detail);
            }
            if let Some(f) = fix {
                h = h.fix(f);
            }
            h
        };
        out.push(check(
            "faiss.unreadable",
            "Índices que DBine no lee",
            Severity::Warning,
            unreadable,
            "Tipos de índice de Faiss que DBine no lee, o archivos dañados: se ven en el árbol pero no se abren.",
            None,
        ));
        out.push(check(
            "faiss.untrained",
            "Índices sin entrenar",
            Severity::Warning,
            untrained,
            "Un IVF, un PQ o un SQ8 sin entrenar no recibe vectores ni busca.",
            Some("train <índice> {\"vectors\": [[…], …]}"),
        ));
        out.push(check(
            "faiss.no_storage",
            "HNSW guardados sin sus vectores",
            Severity::Critical,
            no_storage,
            "Se escribieron con IO_FLAG_SKIP_STORAGE: el grafo está, pero no hay vectores que leer ni dónde buscar.",
            None,
        ));
        out.push(check(
            "faiss.positional",
            "Índices sin ids propios",
            Severity::Info,
            positional,
            "Sin un IDMap, el id de cada vector es su posición: borrar uno renumera los que siguen, y los datos de otro sistema no se pueden enlazar por id.",
            Some("Crear el índice con la fábrica IDMap2,… y volver a agregar los vectores con sus ids."),
        ));
        out.push(check(
            "faiss.no_remove",
            "Índices que no borran vectores",
            Severity::Info,
            no_remove,
            "Faiss no borra vectores de un HNSW, de un IVF con mapa directo de tipo arreglo ni de un IDMap alrededor de un IVF.",
            None,
        ));
        out.push(check(
            "faiss.lossy",
            "Índices que no guardan el vector exacto",
            Severity::Info,
            lossy,
            "PQ y SQ guardan un código del vector: lo que se lee de vuelta (reconstruct) es una aproximación, y la exportación lleva esa aproximación.",
            None,
        ));
        out.push(check(
            "faiss.empty_lists",
            "IVF con listas vacías",
            Severity::Warning,
            empty_lists,
            "Una lista vacía es un centroide que no recibe vectores: el índice se entrenó con datos distintos de los que guarda, o tiene más listas que las que pide su cantidad de vectores.",
            None,
        ));
        out.push(check(
            "faiss.lopsided",
            "IVF con listas desparejas",
            Severity::Warning,
            lopsided,
            "La lista más grande tiene más de diez veces el promedio: las búsquedas que caen en ella recorren mucho más.",
            None,
        ));
        out.push(check(
            "faiss.one_probe",
            "IVF que buscan en una sola lista",
            Severity::Info,
            one_probe,
            "Con nprobe = 1 (lo de Faiss por omisión) la búsqueda solo revisa la lista más cercana y pierde vecinos cerca de los bordes.",
            Some("set <índice> {\"nprobe\": 16}"),
        ));
        out.push(check(
            "faiss.sidecar",
            "Archivos de campos que no son JSON",
            Severity::Warning,
            bad_sidecar,
            "El archivo .jsonl o .json con el nombre del índice no se pudo leer: las filas se ven sin sus campos.",
            None,
        ));
        out.push(check(
            "faiss.orphans",
            "Campos de ids que no están en el índice",
            Severity::Info,
            orphans,
            "El archivo de campos tiene registros cuyo id no está en el índice (entre paréntesis, cuántos).",
            None,
        ));
        out.push(check(
            "faiss.pickle",
            "Pickles al lado de un índice",
            Severity::Info,
            pickles,
            "Un .pkl con el nombre del índice (el docstore de LangChain) no se abre: leer un pickle ejecuta código.\nLos campos se leen de un .jsonl o .json.",
            None,
        ));
        Ok(out)
    }

    pub(crate) fn index_report(&mut self, table: &ObjectRef) -> Result<IndexUsageReport> {
        let e = self.entry(&table.name)?;
        let idx = self.store.peek(&e.path)?;
        let size_kb = std::fs::metadata(&e.path)
            .map(|m| m.len().div_ceil(1024))
            .ok();
        let usage = IndexUsage {
            name: format!("{}_faiss", e.name),
            kind: factory::classes(&idx),
            key_columns: vec!["vector".into()],
            size_kb,
            vector: Some(describe::vector_index(&idx)),
            ..Default::default()
        };
        let mut note = vec![format!(
            "Faiss no cuenta las búsquedas: {} tiene {} vectores de {} dimensiones ({}).",
            e.name,
            idx.ntotal(),
            idx.d(),
            factory::describe(&idx)
        )];
        match idx.core() {
            Index::Ivf {
                nlist,
                nprobe,
                invlists,
                ..
            }
            | Index::BinIvf {
                nlist,
                nprobe,
                invlists,
                ..
            } => {
                if let Some(il) = invlists {
                    let max = il.sizes.iter().copied().max().unwrap_or(0);
                    let empty = il.sizes.iter().filter(|&&s| s == 0).count();
                    note.push(format!(
                        "Listas: {nlist}, revisa {nprobe} por búsqueda; la más grande tiene {max} vectores y {empty} están vacías."
                    ));
                }
            }
            Index::Hnsw { graph, .. } | Index::BinHnsw { graph, .. } => {
                note.push(format!(
                    "Grafo HNSW de M = {}, {} niveles; una búsqueda sigue {} candidatos (efSearch).",
                    graph.m(),
                    graph.max_level + 1,
                    graph.ef_search
                ));
            }
            _ => {}
        }
        Ok(IndexUsageReport {
            stats_available: false,
            note: Some(note.join("\n")),
            indexes: vec![usage],
            seek_scan_split: false,
            writes_counted: false,
            ..Default::default()
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn lists_health(
    name: &str,
    nlist: u64,
    nprobe: u64,
    sizes: Option<&Vec<u64>>,
    ntotal: i64,
    empty: &mut Vec<String>,
    lopsided: &mut Vec<String>,
    one_probe: &mut Vec<String>,
) {
    if nprobe <= 1 && nlist > 1 {
        one_probe.push(name.to_string());
    }
    let Some(sizes) = sizes else { return };
    if ntotal <= 0 || sizes.is_empty() {
        return;
    }
    let n_empty = sizes.iter().filter(|&&s| s == 0).count();
    if n_empty > 0 && (ntotal as u64) >= nlist {
        empty.push(format!("{name} ({n_empty})"));
    }
    let mean = ntotal as f64 / sizes.len() as f64;
    let max = sizes.iter().copied().max().unwrap_or(0) as f64;
    if sizes.len() > 1 && max > 10.0 * mean && max >= 100.0 {
        lopsided.push(name.to_string());
    }
}
