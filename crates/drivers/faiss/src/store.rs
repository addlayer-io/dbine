//! The index files of a connection: a folder's `.faiss` / `.index` files,
//! or one file. An index's name is its file name without the extension
//! (the whole file name when two files share it). Files are read whole or
//! peeked, cached while their size and modification time don't change.

use crate::config::EXTENSIONS;
use crate::format::model::Index;
use crate::format::{read, write};
use crate::sidecar::Sidecar;
use dbine_driver::{Error, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
}

type Stamp = (Option<SystemTime>, u64);

/// Whole indexes a session keeps read.
const MAX_FULL: usize = 4;

fn stamp(path: &Path) -> Stamp {
    match std::fs::metadata(path) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    }
}

#[derive(Default)]
struct Cache {
    full: HashMap<PathBuf, (Stamp, Arc<Index>)>,
    peek: HashMap<PathBuf, (Stamp, Arc<Index>)>,
    sidecar: HashMap<PathBuf, (Stamp, Option<Arc<Sidecar>>)>,
}

pub struct Store {
    /// The folder of the indexes.
    pub root: PathBuf,
    /// The connection is this one file.
    pub single: Option<PathBuf>,
    cache: Mutex<Cache>,
}

pub fn is_index_file(p: &Path) -> bool {
    p.is_file()
        && p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

pub fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A name the user gives a new index: a file name, without folders.
pub fn check_name(name: &str) -> Result<()> {
    let bad = name.trim().is_empty()
        || name != name.trim()
        || name.starts_with('.')
        || name.chars().any(|c| {
            matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
        });
    if bad {
        return Err(Error::Query(format!(
            "«{name}» no sirve como nombre de índice: es el nombre de su archivo, sin carpetas, sin un punto al principio y sin / \\ : * ? \" < > |."
        )));
    }
    Ok(())
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Store> {
        if path.is_dir() {
            return Ok(Store {
                root: path,
                single: None,
                cache: Mutex::default(),
            });
        }
        if path.is_file() {
            let root = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            return Ok(Store {
                root,
                single: Some(path),
                cache: Mutex::default(),
            });
        }
        Err(Error::Connect(format!(
            "No existe «{}»: la conexión necesita una carpeta con índices de Faiss o un archivo de índice.",
            path.display()
        )))
    }

    /// The indexes, by name (ignoring case).
    pub fn entries(&self) -> Result<Vec<Entry>> {
        if let Some(f) = &self.single {
            return Ok(vec![Entry {
                name: stem(f),
                path: f.clone(),
            }]);
        }
        let dir = std::fs::read_dir(&self.root).map_err(|e| {
            Error::Query(format!(
                "No se pudo leer la carpeta «{}»: {e}",
                self.root.display()
            ))
        })?;
        let mut files: Vec<PathBuf> = dir
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| is_index_file(p))
            .collect();
        files.sort();
        let mut count: HashMap<String, usize> = HashMap::new();
        for f in &files {
            *count.entry(stem(f).to_lowercase()).or_default() += 1;
        }
        let mut out: Vec<Entry> = files
            .into_iter()
            .map(|p| {
                let s = stem(&p);
                let name = if count[&s.to_lowercase()] > 1 {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or(s)
                } else {
                    s
                };
                Entry { name, path: p }
            })
            .collect();
        out.sort_by_key(|e| e.name.to_lowercase());
        Ok(out)
    }

    /// An index by its name or its file name.
    pub fn find(&self, name: &str) -> Result<Entry> {
        let all = self.entries()?;
        let file_name = |e: &Entry| {
            e.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        all.iter()
            .find(|e| e.name == name || file_name(e) == name)
            .or_else(|| all.iter().find(|e| e.name.eq_ignore_ascii_case(name)))
            .cloned()
            .ok_or_else(|| Error::Query(format!("No existe el índice «{name}».")))
    }

    pub fn exists(&self, name: &str) -> bool {
        self.find(name).is_ok()
    }

    /// Where a new index called `name` goes.
    pub fn new_path(&self, name: &str) -> Result<PathBuf> {
        if self.single.is_some() {
            return Err(Error::Query(
                "Esta conexión es un solo índice: para crear otros, conectá la carpeta.".into(),
            ));
        }
        check_name(name)?;
        let has_ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)));
        Ok(if has_ext {
            self.root.join(name)
        } else {
            self.root.join(format!("{name}.faiss"))
        })
    }

    /// The whole index.
    pub fn load(&self, path: &Path) -> Result<Arc<Index>> {
        let st = stamp(path);
        if let Some((s, idx)) = self.cache.lock().expect("cache").full.get(path) {
            if *s == st {
                return Ok(idx.clone());
            }
        }
        let idx = Arc::new(read::read_file(path, false)?);
        let mut c = self.cache.lock().expect("cache");
        // A session keeps a few whole indexes, not every one it read.
        if c.full.len() >= MAX_FULL {
            c.full.clear();
        }
        c.full.insert(path.to_path_buf(), (st, idx.clone()));
        Ok(idx)
    }

    /// The index without its bulk data (its settings and sizes).
    pub fn peek(&self, path: &Path) -> Result<Arc<Index>> {
        let st = stamp(path);
        {
            let c = self.cache.lock().expect("cache");
            if let Some((s, idx)) = c.full.get(path).or_else(|| c.peek.get(path)) {
                if *s == st {
                    return Ok(idx.clone());
                }
            }
        }
        let idx = Arc::new(read::read_file(path, true)?);
        self.cache
            .lock()
            .expect("cache")
            .peek
            .insert(path.to_path_buf(), (st, idx.clone()));
        Ok(idx)
    }

    pub fn sidecar(&self, index: &Path) -> Result<Option<Arc<Sidecar>>> {
        let paths = crate::sidecar::candidates(index);
        let st = paths
            .iter()
            .map(|(p, _)| stamp(p))
            .fold((None, 0u64), |a, b| if b.0.is_some() { b } else { a });
        if let Some((s, sc)) = self.cache.lock().expect("cache").sidecar.get(index) {
            if *s == st {
                return Ok(sc.clone());
            }
        }
        let sc = Sidecar::load(index)?.map(Arc::new);
        self.cache
            .lock()
            .expect("cache")
            .sidecar
            .insert(index.to_path_buf(), (st, sc.clone()));
        Ok(sc)
    }

    /// Write the index, and remember it as read.
    pub fn save(&self, path: &Path, idx: Index) -> Result<Arc<Index>> {
        write::write_file(path, &idx)?;
        let idx = Arc::new(idx);
        let mut c = self.cache.lock().expect("cache");
        if c.full.len() >= MAX_FULL {
            c.full.clear();
        }
        c.full
            .insert(path.to_path_buf(), (stamp(path), idx.clone()));
        c.peek.remove(path);
        Ok(idx)
    }

    pub fn save_sidecar(&self, index: &Path, sc: Sidecar) -> Result<()> {
        sc.save()?;
        self.cache.lock().expect("cache").sidecar.remove(index);
        Ok(())
    }

    pub fn forget(&self, path: &Path) {
        let mut c = self.cache.lock().expect("cache");
        c.full.remove(path);
        c.peek.remove(path);
        c.sidecar.remove(path);
    }
}
