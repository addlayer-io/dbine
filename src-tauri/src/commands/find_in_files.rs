//! "Buscar en archivos" (docs/find-in-files.md): a text or a regular
//! expression over every linked project's files on disk, the Library's
//! scripts and every connection's saved queries, one line at a time.
//!
//! Its work is bounded: each line is scanned once (a regex's matches are
//! taken as the `regex` crate finds them, never re-scanned), and a search
//! stops at MAX_HITS, at MAX_TIME, or when it's cancelled (a new search from
//! the same window, or `find_in_files_cancel` when the panel closes).

use super::git_cli::{self, RunOpts};
use super::projects::{decode_text, root_of, READ_MAX};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::StateStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::State;

/// Hits a search returns at most (over every source).
pub const MAX_HITS: usize = 5_000;
/// Characters of a line kept in a hit's preview.
pub const PREVIEW_MAX: usize = 200;
/// A search stops after this long, with the hits it found (`timed_out`).
pub const MAX_TIME: Duration = Duration::from_secs(20);
/// Folders skipped where git can't say what's ignored (a folder that isn't
/// a repository, or no git): dependencies, virtual environments, build output.
pub const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "dist",
    "build",
    "__pycache__",
    ".tox",
    ".gradle",
    ".next",
];
/// The first bytes of a file, where a NUL means binary (as `decode_text`
/// reads it): checked before reading the rest.
const SNIFF: u64 = 8192;
/// Matches looked at in a line between two checks of the time and the cancel.
const CHECK_EVERY: u32 = 1024;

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
    /// The search stopped before the end (MAX_HITS or MAX_TIME): there may be more.
    pub truncated: bool,
    /// It stopped at MAX_TIME.
    pub timed_out: bool,
}

/// Why a search stopped before the end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    Hits,
    Time,
    Cancelled,
}

/// What a search may still spend: hits, time, and a cancel.
pub struct Budget {
    /// Hits still allowed.
    pub hits: usize,
    deadline: Option<Instant>,
    cancel: Option<Arc<AtomicBool>>,
    stop: Option<Stop>,
}

impl Budget {
    pub fn new(hits: usize) -> Budget {
        Budget {
            hits,
            deadline: None,
            cancel: None,
            stop: None,
        }
    }

    /// Stop at `deadline`.
    pub fn until(mut self, deadline: Instant) -> Budget {
        self.deadline = Some(deadline);
        self
    }

    /// Stop when `flag` turns true.
    pub fn cancelled_by(mut self, flag: Arc<AtomicBool>) -> Budget {
        self.cancel = Some(flag);
        self
    }

    /// Why the search stopped, once it did.
    pub fn stop(&self) -> Option<Stop> {
        self.stop
    }

    /// Whether the search must stop now (`stop` then says why).
    fn over(&mut self) -> bool {
        if self.stop.is_none() {
            self.stop = if self.hits == 0 {
                Some(Stop::Hits)
            } else if self
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                Some(Stop::Cancelled)
            } else if self.deadline.is_some_and(|d| Instant::now() >= d) {
                Some(Stop::Time)
            } else {
                None
            };
        }
        self.stop.is_some()
    }
}

pub struct Matcher {
    re: regex::Regex,
    whole_word: bool,
    /// Plain text (not a regular expression).
    literal: bool,
}

/// A letter, a digit or `_`: what a whole word can't touch.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The byte after the character at `i`, if there's one.
fn next_char(line: &str, i: usize) -> Option<usize> {
    line[i..].chars().next().map(|c| i + c.len_utf8())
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
            literal: !args.regex,
        })
    }

    /// Whether `line[start..end]` stands as a word of its own.
    fn bounded(&self, line: &str, start: usize, end: usize) -> bool {
        !self.whole_word
            || (!line[..start].chars().next_back().is_some_and(is_word)
                && !line[end..].chars().next().is_some_and(is_word))
    }

    /// The hits in `text`, line by line, while `budget` lasts (each one
    /// spends a hit). Empty matches are never hits.
    pub fn hits_in(&self, text: &str, budget: &mut Budget) -> Vec<FindHit> {
        let mut out = Vec::new();
        for (n, raw) in text.split('\n').enumerate() {
            if budget.over() {
                break;
            }
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            // UTF-16 units up to `byte`, counted once along the line.
            let (mut byte, mut units) = (0usize, 0usize);
            let mut at = 0;
            let mut steps = 0u32;
            while let Some(m) = self.re.find_at(line, at) {
                steps += 1;
                if steps.is_multiple_of(CHECK_EVERY) && budget.over() {
                    return out;
                }
                if m.start() == m.end() || !self.bounded(line, m.start(), m.end()) {
                    // An empty match, or one that isn't a whole word. Plain
                    // text goes on from the next character, so an occurrence
                    // starting inside this one isn't missed (a literal search
                    // stays linear); a regular expression from the match's
                    // end, as it finds them: restarting inside a long match
                    // would scan it again and again.
                    let next = if m.start() == m.end() || self.literal {
                        next_char(line, m.start())
                    } else {
                        Some(m.end())
                    };
                    match next {
                        Some(i) => at = i,
                        None => break,
                    }
                    continue;
                }
                if budget.over() {
                    return out;
                }
                budget.hits -= 1;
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

/// `.git` and DBine's own temporary files are never searched.
fn hidden(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.contains(".dbine-tmp-")
}

/// A file's text, when it's one to search: a regular file (not a link) up
/// to READ_MAX, UTF-8 text with no NUL in its first SNIFF bytes (read
/// before the rest, so a big binary file isn't read whole).
fn read_text(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > READ_MAX {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    f.by_ref().take(SNIFF).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    f.take(READ_MAX + 1 - bytes.len() as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > READ_MAX {
        return None;
    }
    decode_text(&bytes).map(|(t, _, _)| t)
}

fn search_file(
    abs: &Path,
    rel: String,
    m: &Matcher,
    budget: &mut Budget,
    out: &mut Vec<(String, Vec<FindHit>)>,
) {
    if let Some(text) = read_text(abs) {
        let hits = m.hits_in(&text, budget);
        if !hits.is_empty() {
            out.push((rel, hits));
        }
    }
}

/// The files under `root` with hits, by their path relative to it (`/`
/// separated), depth-first with each folder's entries by name: for a folder
/// git can't list. Skipped: `.git`, SKIPPED_DIRS, symbolic links (no loops,
/// nothing outside the root), DBine's own temporary files, files over
/// READ_MAX and files that aren't UTF-8 text.
pub fn search_tree(root: &Path, m: &Matcher, budget: &mut Budget) -> Vec<(String, Vec<FindHit>)> {
    let mut out = Vec::new();
    walk(root, "", m, budget, &mut out);
    out
}

fn walk(
    dir: &Path,
    rel: &str,
    m: &Matcher,
    budget: &mut Budget,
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
        if budget.over() {
            return;
        }
        if hidden(&name) {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if ft.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_str()) {
                walk(&e.path(), &path, m, budget, out);
            }
        } else if ft.is_file() {
            search_file(&e.path(), path, m, budget, out);
        }
    }
}

/// The files git listed (`git_files`), in its order (by path).
pub fn search_listed(
    root: &Path,
    files: &[String],
    m: &Matcher,
    budget: &mut Budget,
) -> Vec<(String, Vec<FindHit>)> {
    let mut out = Vec::new();
    for rel in files {
        if budget.over() {
            break;
        }
        if rel.split('/').any(hidden) {
            continue;
        }
        search_file(&root.join(rel), rel.clone(), m, budget, &mut out);
    }
    out
}

/// A project's files as git sees them: the tracked ones and the new ones,
/// without what `.gitignore` (and git's other exclude files) leave out.
/// None when the folder isn't in a repository or git is missing: the folder
/// is walked then, skipping SKIPPED_DIRS.
pub async fn git_files(root: &Path) -> Option<Vec<String>> {
    git_cli::git_path().ok()?;
    let o = git_cli::output(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        RunOpts::default(),
    )
    .await
    .ok()?;
    if !o.ok() {
        return None;
    }
    let mut files: Vec<String> = o
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| String::from_utf8(s.to_vec()).ok())
        .collect();
    files.sort();
    files.dedup();
    Some(files)
}

/// A linked project: its id, its folder, and its files as git lists them
/// (None: walk the folder).
type ProjectFiles = (String, PathBuf, Option<Vec<String>>);

/// Every linked project whose folder is there.
async fn projects_of(store: &StateStore) -> CommandResult<Vec<ProjectFiles>> {
    let mut out = Vec::new();
    for p in store.list_projects()? {
        // A project whose folder is gone has nothing to search.
        let Ok((_, root)) = root_of(store, &p.id) else {
            continue;
        };
        let files = git_files(&root).await;
        out.push((p.id, root, files));
    }
    Ok(out)
}

/// The search itself, on a blocking thread: the projects' files, then the
/// Library's scripts, then the saved queries, with one budget for all.
fn search(
    store: &StateStore,
    m: &Matcher,
    projects: &[ProjectFiles],
    mut budget: Budget,
) -> CommandResult<FindOut> {
    let mut groups = Vec::new();
    for (id, root, files) in projects {
        if budget.over() {
            break;
        }
        let found = match files {
            Some(files) => search_listed(root, files, m, &mut budget),
            None => search_tree(root, m, &mut budget),
        };
        groups.extend(found.into_iter().map(|(path, hits)| FindGroup {
            source: FindSource::Project {
                project_id: id.clone(),
                path,
            },
            hits,
        }));
    }
    if !budget.over() {
        for s in store.list_library()? {
            if budget.over() {
                break;
            }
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
        }
    }
    if !budget.over() {
        for q in store.list_all_queries()? {
            if budget.over() {
                break;
            }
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
        }
    }
    if budget.stop() == Some(Stop::Cancelled) {
        return Err(CommandError::Cancelled);
    }
    Ok(FindOut {
        hits: groups.iter().map(|g| g.hits.len()).sum(),
        groups,
        truncated: budget.stop().is_some(),
        timed_out: budget.stop() == Some(Stop::Time),
    })
}

/// Every project's files, then the Library's scripts, then the saved
/// queries, within `budget` (the app's: MAX_HITS, MAX_TIME and the window's
/// cancel). A cancelled search is `CommandError::Cancelled`.
pub async fn find(
    store: Arc<StateStore>,
    args: FindArgs,
    budget: Budget,
) -> CommandResult<FindOut> {
    if args.text.is_empty() {
        return Ok(FindOut::default());
    }
    let m = Matcher::new(&args)?;
    let projects = projects_of(&store).await?;
    tokio::task::spawn_blocking(move || search(&store, &m, &projects, budget))
        .await
        .map_err(|e| CommandError::Internal(e.to_string()))?
}

/// Each window's running search, to cancel it.
fn running() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static RUNNING: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    RUNNING.get_or_init(Default::default)
}

/// A search; a new one from the same window stops the one it had running.
#[tauri::command(rename_all = "camelCase")]
pub async fn find_in_files(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: FindArgs,
) -> CommandResult<FindOut> {
    let label = window.label().to_string();
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(old) = running()
        .lock()
        .unwrap()
        .insert(label.clone(), cancel.clone())
    {
        old.store(true, Ordering::Relaxed);
    }
    let budget = Budget::new(MAX_HITS)
        .until(Instant::now() + MAX_TIME)
        .cancelled_by(cancel.clone());
    let out = find(state.store.clone(), args, budget).await;
    let mut r = running().lock().unwrap();
    if r.get(&label).is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
        r.remove(&label);
    }
    out
}

/// Stop the window's running search (its panel closed).
#[tauri::command(rename_all = "camelCase")]
pub fn find_in_files_cancel(window: tauri::WebviewWindow) {
    if let Some(c) = running().lock().unwrap().remove(window.label()) {
        c.store(true, Ordering::Relaxed);
    }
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

    fn budget() -> Budget {
        Budget::new(MAX_HITS)
    }

    fn project(store: &StateStore, id: &str, root: &Path) {
        store
            .save_project(&Project {
                id: id.into(),
                name: id.into(),
                path: root.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .unwrap();
    }

    fn paths(out: &FindOut) -> Vec<&str> {
        out.groups
            .iter()
            .filter_map(|g| match &g.source {
                FindSource::Project { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plain_text_case_and_whole_word() {
        let src = "SELECT Total FROM totals\nselect total_x, total";
        let at = |a: FindArgs| {
            Matcher::new(&a)
                .unwrap()
                .hits_in(src, &mut budget())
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
        // Plain text finds a whole word that starts inside a rejected occurrence.
        let h = Matcher::new(&args("a-a", false, false, true))
            .unwrap()
            .hits_in("xa-a-a", &mut budget());
        assert_eq!(h.iter().map(|h| h.column).collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn regex_and_its_errors() {
        let h = Matcher::new(&args(r"FROM\s+\w+", true, true, false))
            .unwrap()
            .hits_in("SELECT Total FROM totals", &mut Budget::new(10));
        assert_eq!((h[0].line, h[0].column, h[0].length), (1, 14, 11));
        assert!(
            matches!(Matcher::new(&args("(", true, false, false)), Err(CommandError::BadRequest(m)) if m.contains("expresión regular"))
        );
    }

    #[test]
    fn empty_matches_are_never_hits() {
        for p in ["^", "$", r"\b", "q*"] {
            let mut b = budget();
            assert!(
                Matcher::new(&args(p, true, false, false))
                    .unwrap()
                    .hits_in("abc\n\nxyz", &mut b)
                    .is_empty(),
                "{p}"
            );
            assert_eq!(b.hits, MAX_HITS);
        }
    }

    /// A whole-word regex over a long run of word characters stays linear.
    #[test]
    fn whole_word_regex_on_a_long_hex_line_is_fast() {
        let line = format!("0x{} cafe", "deadbeef".repeat(20_000));
        let m = Matcher::new(&args("[0-9a-f]+", true, false, true)).unwrap();
        let t = Instant::now();
        let h = m.hits_in(&line, &mut budget());
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert_eq!(
            h.iter().map(|h| (h.line, h.column)).collect::<Vec<_>>(),
            [(1, 160_004)]
        );
    }

    #[test]
    fn columns_count_utf16_units_as_the_editor() {
        let h = &Matcher::new(&args("total", false, false, false))
            .unwrap()
            .hits_in("-- ñandú 🦤 total", &mut Budget::new(10))[0];
        assert_eq!((h.column, h.length, h.preview_at), (13, 5, 12));
        assert_eq!(h.preview, "-- ñandú 🦤 total");
    }

    #[test]
    fn long_lines_keep_a_window_around_the_match() {
        let m = Matcher::new(&args("needle", false, false, false)).unwrap();
        let h = &m.hits_in(
            &format!("{}needle", "-".repeat(9_000)),
            &mut Budget::new(10),
        )[0];
        assert_eq!((h.column, h.preview_at), (9_001, 40));
        assert!(h.preview.ends_with("needle") && h.preview.chars().count() <= PREVIEW_MAX);
        let h = &m.hits_in("    select needle", &mut Budget::new(10))[0];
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
        // A NUL in the first 8 KB, text after it: binary.
        let mut late = vec![0u8; 10];
        late.extend("needle\n".repeat(2_000).bytes());
        std::fs::write(root.join("late.sql"), late).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
            std::os::unix::fs::symlink(root.join("sql/a.sql"), root.join("link.sql")).unwrap();
        }
        let m = Matcher::new(&args("needle", false, false, false)).unwrap();
        let found = search_tree(&root, &m, &mut budget());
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

    /// Outside a repository, dependencies and build output are skipped.
    #[test]
    fn a_folder_walk_skips_dependencies_and_build_output() {
        let root = temp_dir("find-skip");
        for d in [
            "sql",
            "node_modules/pkg",
            "target/debug",
            ".venv/lib",
            "dist",
            "build",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("a.sql"), "needle").unwrap();
        }
        let m = Matcher::new(&args("needle", false, false, false)).unwrap();
        let found = search_tree(&root, &m, &mut budget());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            found.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(),
            ["sql/a.sql"]
        );
    }

    /// In a repository, git's ignore rules decide what's searched.
    #[tokio::test]
    async fn a_repository_is_searched_as_git_lists_it() {
        let Ok(git) = git_cli::git_path() else {
            return;
        };
        let root = temp_dir("find-git");
        std::process::Command::new(git)
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap();
        std::fs::write(root.join(".gitignore"), "out/\n*.log\n").unwrap();
        for f in ["out/a.sql", "b.log", "build/c.sql", "d.sql"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "needle").unwrap();
        }
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        project(&store, "p1", &root);
        let out = find(store, args("needle", false, false, false), budget()).await;
        std::fs::remove_dir_all(&root).unwrap();
        // Not ignored by the repo, `build/` is searched there.
        assert_eq!(paths(&out.unwrap()), ["build/c.sql", "d.sql"]);
    }

    #[tokio::test]
    async fn the_hit_cap_stops_the_search() {
        let root = temp_dir("find-cap");
        std::fs::write(root.join("a.sql"), "needle\n".repeat(6_000)).unwrap();
        std::fs::write(root.join("b.sql"), "needle").unwrap();
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        project(&store, "p1", &root);
        let out = find(store.clone(), args("needle", false, false, false), budget()).await;
        let empty = find(store, FindArgs::default(), budget()).await;
        std::fs::remove_dir_all(&root).unwrap();
        let out = out.unwrap();
        assert_eq!(
            (out.hits, out.truncated, out.timed_out, out.groups.len()),
            (MAX_HITS, true, false, 1)
        );
        assert_eq!(paths(&out), ["a.sql"]);
        assert_eq!(empty.unwrap().hits, 0);
    }

    #[tokio::test]
    async fn a_search_stops_at_its_time_limit_and_when_cancelled() {
        let m = Matcher::new(&args("needle", false, false, false)).unwrap();
        let mut late = budget().until(Instant::now());
        assert!(m.hits_in("needle", &mut late).is_empty());
        assert_eq!(late.stop(), Some(Stop::Time));
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        store
            .save_library_script(&LibraryScript {
                id: "s1".into(),
                name: "x".into(),
                text: "needle".into(),
                ..Default::default()
            })
            .unwrap();
        let a = || args("needle", false, false, false);
        let out = find(store.clone(), a(), budget().until(Instant::now()))
            .await
            .unwrap();
        assert!(out.timed_out && out.truncated && out.groups.is_empty());
        let stopped = Arc::new(AtomicBool::new(true));
        assert!(matches!(
            find(store.clone(), a(), budget().cancelled_by(stopped)).await,
            Err(CommandError::Cancelled)
        ));
        assert_eq!(find(store, a(), budget()).await.unwrap().hits, 1);
    }

    #[tokio::test]
    async fn library_scripts_and_saved_queries_are_searched() {
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        // A project whose folder is gone is skipped.
        project(
            &store,
            "p1",
            &std::env::temp_dir().join(format!("dbine-find-gone-{}", uuid::Uuid::new_v4())),
        );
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
        let out = find(store, args("needle", false, false, false), budget())
            .await
            .unwrap();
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
