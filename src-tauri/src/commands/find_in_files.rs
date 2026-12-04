//! "Buscar en archivos" (docs/find-in-files.md): a text or a regular
//! expression over every linked project's files on disk, the Library's
//! scripts and every connection's saved queries, one line at a time.

use super::projects::{decode_text, root_of, READ_MAX};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::StateStore;
use serde::{Deserialize, Serialize};
use std::path::Path;
use tauri::State;

/// Hits a search returns at most (over every source).
pub const MAX_HITS: usize = 5_000;
/// Characters of a line kept in a hit's preview.
pub const PREVIEW_MAX: usize = 200;

#[derive(Debug, Default, Deserialize)]
pub struct FindArgs {
    pub text: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
}

/// Where a group of hits is.
#[derive(Debug, Serialize, PartialEq)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum FindSource {
    /// A project's file, by its path relative to the project's folder.
    Project { project_id: String, path: String },
    Library {
        script_id: String,
        name: String,
        folder: String,
    },
    Query {
        query_id: String,
        connection_id: String,
        database: String,
        name: String,
    },
}

/// `line` and `column` 1-based; `column`, `length` and `preview_at` in UTF-16 units (CodeMirror's).
#[derive(Debug, Serialize, PartialEq)]
pub struct FindHit {
    pub line: u32,
    pub column: u32,
    pub length: u32,
    pub preview: String,
    pub preview_at: u32,
}

#[derive(Debug, Serialize)]
pub struct FindGroup {
    #[serde(flatten)]
    pub source: FindSource,
    pub hits: Vec<FindHit>,
}

#[derive(Debug, Default, Serialize)]
pub struct FindOut {
    pub groups: Vec<FindGroup>,
    /// Every hit returned.
    pub hits: usize,
    /// MAX_HITS was reached: there may be more.
    pub truncated: bool,
}

pub struct Matcher {
    re: regex::Regex,
    whole_word: bool,
}

/// A letter, a digit or `_`: what a whole word can't touch.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Matcher {
    pub fn new(args: &FindArgs) -> CommandResult<Matcher> {
        let pattern = if args.regex {
            args.text.clone()
        } else {
            regex::escape(&args.text)
        };
        let re = regex::RegexBuilder::new(&pattern)
            .case_insensitive(!args.case_sensitive)
            .build()
            .map_err(|e| {
                CommandError::BadRequest(format!("la expresión regular no es válida: {e}"))
            })?;
        Ok(Matcher {
            re,
            whole_word: args.whole_word,
        })
    }

    /// Whether `line[start..end]` stands as a word of its own.
    fn bounded(&self, line: &str, start: usize, end: usize) -> bool {
        !self.whole_word
            || (!line[..start].chars().next_back().is_some_and(is_word)
                && !line[end..].chars().next().is_some_and(is_word))
    }

    /// The hits in `text`, line by line, while `budget` lasts (each one
    /// spends one). Empty matches are never hits.
    pub fn hits_in(&self, text: &str, budget: &mut usize) -> Vec<FindHit> {
        let mut out = Vec::new();
        for (n, raw) in text.split('\n').enumerate() {
            if *budget == 0 {
                break;
            }
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            // UTF-16 units up to `byte`, counted once along the line.
            let (mut byte, mut units) = (0usize, 0usize);
            let mut at = 0;
            while let Some(m) = self.re.find_at(line, at) {
                if m.start() == m.end() || !self.bounded(line, m.start(), m.end()) {
                    // Retried from the next character: a whole word may
                    // start inside a match that wasn't one.
                    match line[m.start()..].chars().next() {
                        Some(c) => at = m.start() + c.len_utf8(),
                        None => break,
                    }
                    continue;
                }
                if *budget == 0 {
                    break;
                }
                *budget -= 1;
                units += line[byte..m.start()].encode_utf16().count();
                byte = m.start();
                out.push(hit(line, n, m.start(), m.end(), units));
                at = m.end();
            }
        }
        out
    }
}

/// A hit at `line[start..end]` (`units` = UTF-16 units before `start`): its
/// preview is the line without its indentation, from at most 40 characters
/// before the match, PREVIEW_MAX characters long.
fn hit(line: &str, n: usize, start: usize, end: usize, units: usize) -> FindHit {
    let indent = line.len() - line.trim_start().len();
    let back = line[..start]
        .char_indices()
        .rev()
        .take(40)
        .last()
        .map_or(start, |(i, _)| i);
    let from = back.max(indent).min(start);
    let to = line[from..]
        .char_indices()
        .nth(PREVIEW_MAX)
        .map_or(line.len(), |(i, _)| from + i);
    FindHit {
        line: (n + 1) as u32,
        column: (units + 1) as u32,
        length: line[start..end].encode_utf16().count() as u32,
        preview: line[from..to].to_string(),
        preview_at: line[from..start].encode_utf16().count() as u32,
    }
}

/// The files under `root` with hits, by their path relative to it (`/`
/// separated), depth-first with each folder's entries by name. Skipped:
/// `.git`, symbolic links (no loops, nothing outside the root), DBine's own
/// temporary files, files over READ_MAX and files that aren't UTF-8 text.
pub fn search_tree(root: &Path, m: &Matcher, budget: &mut usize) -> Vec<(String, Vec<FindHit>)> {
    let mut out = Vec::new();
    walk(root, "", m, budget, &mut out);
    out
}

fn walk(
    dir: &Path,
    rel: &str,
    m: &Matcher,
    budget: &mut usize,
    out: &mut Vec<(String, Vec<FindHit>)>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, std::fs::DirEntry)> = rd
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e)))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, e) in entries {
        if *budget == 0 {
            return;
        }
        if name.eq_ignore_ascii_case(".git") || name.contains(".dbine-tmp-") {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if ft.is_dir() {
            walk(&e.path(), &path, m, budget, out);
        } else if ft.is_file() {
            if e.metadata().map_or(true, |md| md.len() > READ_MAX) {
                continue;
            }
            let Ok(bytes) = std::fs::read(e.path()) else {
                continue;
            };
            let Some((text, _, _)) = decode_text(&bytes) else {
                continue;
            };
            let hits = m.hits_in(&text, budget);
            if !hits.is_empty() {
                out.push((path, hits));
            }
        }
    }
}

/// Every project's files, then the Library's scripts, then the saved
/// queries, with one MAX_HITS budget for all.
pub fn find(store: &StateStore, args: &FindArgs) -> CommandResult<FindOut> {
    if args.text.is_empty() {
        return Ok(FindOut::default());
    }
    let m = Matcher::new(args)?;
    let mut budget = MAX_HITS;
    let mut groups = Vec::new();
    for p in store.list_projects()? {
        if budget == 0 {
            break;
        }
        // A project whose folder is gone has nothing to search.
        let Ok((_, root)) = root_of(store, &p.id) else {
            continue;
        };
        for (path, hits) in search_tree(&root, &m, &mut budget) {
            groups.push(FindGroup {
                source: FindSource::Project {
                    project_id: p.id.clone(),
                    path,
                },
                hits,
            });
        }
    }
    if budget > 0 {
        for s in store.list_library()? {
            let hits = m.hits_in(&s.text, &mut budget);
            if !hits.is_empty() {
                groups.push(FindGroup {
                    source: FindSource::Library {
                        script_id: s.id,
                        name: s.name,
                        folder: s.folder,
                    },
                    hits,
                });
            }
            if budget == 0 {
                break;
            }
        }
    }
    if budget > 0 {
        for q in store.list_all_queries()? {
            let hits = m.hits_in(&q.sql, &mut budget);
            if !hits.is_empty() {
                groups.push(FindGroup {
                    source: FindSource::Query {
                        query_id: q.id,
                        connection_id: q.connection_id,
                        database: q.database,
                        name: q.name,
                    },
                    hits,
                });
            }
            if budget == 0 {
                break;
            }
        }
    }
    Ok(FindOut {
        groups,
        hits: MAX_HITS - budget,
        truncated: budget == 0,
    })
}

#[tauri::command(rename_all = "camelCase")]
pub async fn find_in_files(state: State<'_, AppState>, args: FindArgs) -> CommandResult<FindOut> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || find(&store, &args))
        .await
        .map_err(|e| CommandError::Internal(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::projects::tests::temp_dir;
    use dbine_core::{LibraryScript, Project, SavedConnection, SavedQuery};

    fn args(text: &str, regex: bool, case: bool, word: bool) -> FindArgs {
        FindArgs {
            text: text.into(),
            regex,
            case_sensitive: case,
            whole_word: word,
        }
    }

    #[test]
    fn plain_text_case_and_whole_word() {
        let src = "SELECT Total FROM totals\nselect total_x, total";
        let at = |a: FindArgs| {
            let mut b = MAX_HITS;
            Matcher::new(&a)
                .unwrap()
                .hits_in(src, &mut b)
                .iter()
                .map(|h| (h.line, h.column))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            at(args("total", false, false, false)),
            [(1, 8), (1, 19), (2, 8), (2, 17)]
        );
        assert_eq!(
            at(args("total", false, true, false)),
            [(1, 19), (2, 8), (2, 17)]
        );
        assert_eq!(at(args("total", false, false, true)), [(1, 8), (2, 17)]);
    }

    #[test]
    fn regex_and_its_errors() {
        let h = Matcher::new(&args(r"FROM\s+\w+", true, true, false))
            .unwrap()
            .hits_in("SELECT Total FROM totals", &mut 10);
        assert_eq!((h[0].line, h[0].column, h[0].length), (1, 14, 11));
        assert!(
            matches!(Matcher::new(&args("(", true, false, false)), Err(CommandError::BadRequest(m)) if m.contains("expresión regular"))
        );
    }

    #[test]
    fn empty_matches_are_never_hits() {
        for p in ["^", "$", r"\b", "q*"] {
            let mut budget = MAX_HITS;
            assert!(
                Matcher::new(&args(p, true, false, false))
                    .unwrap()
                    .hits_in("abc\n\nxyz", &mut budget)
                    .is_empty(),
                "{p}"
            );
            assert_eq!(budget, MAX_HITS);
        }
    }

    #[test]
    fn columns_count_utf16_units_as_the_editor() {
        let h = &Matcher::new(&args("total", false, false, false))
            .unwrap()
            .hits_in("-- ñandú 🦤 total", &mut 10)[0];
        assert_eq!((h.column, h.length, h.preview_at), (13, 5, 12));
        assert_eq!(h.preview, "-- ñandú 🦤 total");
    }

    #[test]
    fn long_lines_keep_a_window_around_the_match() {
        let m = Matcher::new(&args("needle", false, false, false)).unwrap();
        let h = &m.hits_in(&format!("{}needle", "-".repeat(9_000)), &mut 10)[0];
        assert_eq!((h.column, h.preview_at), (9_001, 40));
        assert!(h.preview.ends_with("needle") && h.preview.chars().count() <= PREVIEW_MAX);
        let h = &m.hits_in("    select needle", &mut 10)[0];
        assert_eq!(
            (h.column, h.preview.as_str(), h.preview_at),
            (12, "select needle", 7)
        );
    }

    #[test]
    fn files_on_disk_skip_git_binary_big_and_links() {
        let root = temp_dir("find-tree");
        std::fs::create_dir_all(root.join("sql")).unwrap();
        std::fs::write(
            root.join("sql/a.sql"),
            "\u{FEFF}-- needle\r\nselect needle\r\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/HEAD"), "needle").unwrap();
        std::fs::write(root.join("bin.dat"), b"needle\0").unwrap();
        let mut big = "x".repeat(6 * 1024 * 1024);
        big.push_str("needle");
        std::fs::write(root.join("big.sql"), big).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
            std::os::unix::fs::symlink(root.join("sql/a.sql"), root.join("link.sql")).unwrap();
        }
        let m = Matcher::new(&args("needle", false, false, false)).unwrap();
        let mut budget = MAX_HITS;
        let found = search_tree(&root, &m, &mut budget);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "sql/a.sql");
        assert_eq!(
            found[0]
                .1
                .iter()
                .map(|h| (h.line, h.column))
                .collect::<Vec<_>>(),
            [(1, 4), (2, 8)]
        );
        assert!(found[0].1.iter().all(|h| !h.preview.contains('\r')));
    }

    #[test]
    fn the_hit_cap_stops_the_search() {
        let root = temp_dir("find-cap");
        std::fs::write(root.join("a.sql"), "needle\n".repeat(6_000)).unwrap();
        std::fs::write(root.join("b.sql"), "needle").unwrap();
        let store = StateStore::open_in_memory().unwrap();
        store
            .save_project(&Project {
                id: "p1".into(),
                name: "Ventas".into(),
                path: root.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .unwrap();
        let out = find(&store, &args("needle", false, false, false));
        let empty = find(&store, &FindArgs::default());
        std::fs::remove_dir_all(&root).unwrap();
        let out = out.unwrap();
        assert_eq!(
            (out.hits, out.truncated, out.groups.len()),
            (MAX_HITS, true, 1)
        );
        assert!(
            matches!(&out.groups[0].source, FindSource::Project { path, .. } if path == "a.sql")
        );
        assert_eq!(empty.unwrap().hits, 0);
    }

    #[test]
    fn library_scripts_and_saved_queries_are_searched() {
        let store = StateStore::open_in_memory().unwrap();
        // A project whose folder is gone is skipped.
        store
            .save_project(&Project {
                id: "p1".into(),
                name: "Gone".into(),
                path: std::env::temp_dir()
                    .join(format!("dbine-find-gone-{}", uuid::Uuid::new_v4()))
                    .to_string_lossy()
                    .into_owned(),
                ..Default::default()
            })
            .unwrap();
        store
            .save_library_script(&LibraryScript {
                id: "s1".into(),
                name: "Bloqueos".into(),
                folder: "DBA".into(),
                text: "select needle".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .save_connection(&SavedConnection {
                id: "c1".into(),
                name: "Ventas prod".into(),
                color: None,
                config: Default::default(),
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        store
            .save_query(&SavedQuery {
                id: "q1".into(),
                connection_id: "c1".into(),
                database: "ventas".into(),
                name: "Informe".into(),
                sql: "-- x\nwhere needle = 1".into(),
                updated_at: String::new(),
                last_run_at: None,
            })
            .unwrap();
        let out = find(&store, &args("needle", false, false, false)).unwrap();
        assert_eq!(
            out.groups.iter().map(|g| &g.source).collect::<Vec<_>>(),
            [
                &FindSource::Library {
                    script_id: "s1".into(),
                    name: "Bloqueos".into(),
                    folder: "DBA".into()
                },
                &FindSource::Query {
                    query_id: "q1".into(),
                    connection_id: "c1".into(),
                    database: "ventas".into(),
                    name: "Informe".into()
                },
            ]
        );
        assert_eq!(
            (out.groups[0].hits[0].line, out.groups[0].hits[0].column),
            (1, 8)
        );
        assert_eq!(
            (out.groups[1].hits[0].line, out.groups[1].hits[0].column),
            (2, 7)
        );
    }
}
