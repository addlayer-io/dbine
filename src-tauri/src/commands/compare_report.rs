//! "Exportar reporte": a schema comparison as a self-contained HTML page (no
//! external resource, no script) or as Markdown for a pull request. It lists
//! what was added, removed and changed, with each object's DDL diff, and
//! says where each side came from and what it covers. Schema only, never
//! data.
//!
//! It reads left → right, expected → actual: "added" is only on the right,
//! "removed" only on the left, and diff lines are `-` left and `+` right.
//! Every text that comes from a model, a side or the labels is escaped, so
//! an object's name or code can't add markup.

use crate::commands::compare_sources::{write_atomic, SideKind, SideOrigin};
use crate::dbdocs::html::esc;
use crate::dbdocs::Labels;
use crate::error::{CommandError, CommandResult};
use dbine_driver::{DdlParts, TableSchema};
use dbine_schema::compare::{compare, CompareOptions, DbModel, ItemDiff, Status, TableDiff};
use dbine_schema::scope::{Pick, Scope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

/// The Spanish texts, the source of every language's.
fn spanish() -> &'static BTreeMap<String, String> {
    static ES: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    ES.get_or_init(|| {
        let all: serde_json::Value =
            serde_json::from_str(include_str!("../../../web/src/locales/es/compare.json"))
                .unwrap_or_default();
        let mut out = BTreeMap::new();
        crate::dbdocs::flatten(&all["report"], "", &mut out);
        out
    })
}

pub(crate) fn labels_of(given: &BTreeMap<String, String>) -> Labels {
    Labels::with_defaults(spanish(), given)
}

// -- line diff ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DiffLine {
    Same(String),
    Left(String),
    Right(String),
}

/// Above this many cells (lines × lines) the diff is the whole left, then the
/// whole right.
const MAX_CELLS: usize = 4_000_000;

/// Lines diffed by their longest common subsequence, after the common start
/// and end are set apart.
pub(crate) fn line_diff(a: &str, b: &str) -> Vec<DiffLine> {
    let a: Vec<&str> = a.lines().collect();
    let b: Vec<&str> = b.lines().collect();
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ma, mb) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut out: Vec<DiffLine> = a[..head]
        .iter()
        .map(|l| DiffLine::Same(l.to_string()))
        .collect();
    let (n, m) = (ma.len(), mb.len());
    if n.saturating_mul(m) > MAX_CELLS {
        out.extend(ma.iter().map(|l| DiffLine::Left(l.to_string())));
        out.extend(mb.iter().map(|l| DiffLine::Right(l.to_string())));
    } else {
        // lcs[i][j]: the common lines of ma[i..] and mb[j..].
        let w = m + 1;
        let mut lcs = vec![0u32; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * w + j] = if ma[i] == mb[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if ma[i] == mb[j] {
                out.push(DiffLine::Same(ma[i].to_string()));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
                out.push(DiffLine::Left(ma[i].to_string()));
                i += 1;
            } else {
                out.push(DiffLine::Right(mb[j].to_string()));
                j += 1;
            }
        }
        out.extend(ma[i..].iter().map(|l| DiffLine::Left(l.to_string())));
        out.extend(mb[j..].iter().map(|l| DiffLine::Right(l.to_string())));
    }
    out.extend(
        a[a.len() - tail..]
            .iter()
            .map(|l| DiffLine::Same(l.to_string())),
    );
    out
}

// -- the report -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportFormat {
    Html,
    Markdown,
}

/// One object that differs.
pub(crate) struct ReportItem {
    pub kind: String,
    pub key: String,
    pub status: Status,
    /// What differs inside a changed table, one line each.
    pub details: Vec<String>,
    /// Each side's text: a table's DDL, a code object's definition.
    pub left: Option<String>,
    pub right: Option<String>,
}

pub(crate) struct Report {
    pub left: SideOrigin,
    pub right: SideOrigin,
    pub left_scope: Option<Scope>,
    pub right_scope: Option<Scope>,
    pub options: CompareOptions,
    pub warnings: Vec<String>,
    pub items: Vec<ReportItem>,
    pub equal: usize,
    pub generated_at: String,
}

impl Report {
    fn count(&self, status: Status) -> usize {
        self.items.iter().filter(|i| i.status == status).count()
    }

    /// Added (only on the right), removed (only on the left), changed.
    fn sections(&self) -> [(Status, &'static str); 3] {
        [
            (Status::OnlyRight, "added"),
            (Status::OnlyLeft, "removed"),
            (Status::Changed, "changed"),
        ]
    }
}

/// A table's DDL as its driver writes it (create, indexes and foreign keys);
/// `None` when that driver isn't in this build or writes none.
fn table_text(driver: &str, t: &TableSchema) -> Option<String> {
    let d = dbine_drivers::find(driver)?;
    d.table_ddl(
        t,
        DdlParts {
            create: true,
            indexes: true,
            foreign_keys: true,
            ..Default::default()
        },
    )
    .ok()
    .filter(|s| !s.trim().is_empty())
}

/// One line per item of a changed table that differs.
fn table_details(d: &TableDiff, l: &Labels) -> Vec<String> {
    let side = |s: Status| match s {
        Status::OnlyLeft => Some(l.fill("onlyIn", &[("side", l.get("left").to_string())])),
        Status::OnlyRight => Some(l.fill("onlyIn", &[("side", l.get("right").to_string())])),
        _ => None,
    };
    let mut out = Vec::new();
    for (label, items) in [
        ("columns", &d.columns),
        ("indexes", &d.indexes),
        ("foreignKeys", &d.foreign_keys),
        ("checks", &d.checks),
    ] {
        for it in items
            .iter()
            .filter(|i: &&ItemDiff| i.status != Status::Equal)
        {
            let what = side(it.status).unwrap_or_else(|| it.fields.join(", "));
            out.push(format!("{} · {}: {what}", l.get(label), it.name));
        }
    }
    if d.primary_key != Status::Equal {
        out.push(match side(d.primary_key) {
            Some(s) => format!("{}: {s}", l.get("primaryKey")),
            None => l.get("primaryKey").to_string(),
        });
    }
    if !d.fields.is_empty() {
        out.push(format!("{}: {}", l.get("props"), d.fields.join(", ")));
    }
    out
}

/// The items of every table and code object that isn't Equal, in the
/// comparison's order.
pub(crate) fn build_report(
    left: &DbModel,
    right: &DbModel,
    left_origin: SideOrigin,
    right_origin: SideOrigin,
    options: CompareOptions,
    warnings: Vec<String>,
    labels: &Labels,
) -> Report {
    let r = compare(left, right, &options);
    let mut items = Vec::new();
    let mut equal = 0;
    for d in &r.tables {
        if d.status == Status::Equal {
            equal += 1;
            continue;
        }
        let lt = d.left.map(|i| &left.tables[i]);
        let rt = d.right.map(|i| &right.tables[i]);
        items.push(ReportItem {
            kind: lt.or(rt).map_or("table", |t| t.kind.as_str()).to_string(),
            key: d.key.clone(),
            status: d.status,
            details: if d.status == Status::Changed {
                table_details(d, labels)
            } else {
                Vec::new()
            },
            left: lt.and_then(|t| table_text(&left.driver, t)),
            right: rt.and_then(|t| table_text(&right.driver, t)),
        });
    }
    for o in &r.objects {
        if o.status == Status::Equal {
            equal += 1;
            continue;
        }
        items.push(ReportItem {
            kind: o.kind.clone(),
            key: o.key.clone(),
            status: o.status,
            details: Vec::new(),
            left: o.left.map(|i| left.objects[i].definition.clone()),
            right: o.right.map(|i| right.objects[i].definition.clone()),
        });
    }
    Report {
        left: left_origin,
        right: right_origin,
        left_scope: left.scope.clone(),
        right_scope: right.scope.clone(),
        options,
        warnings,
        items,
        equal,
        generated_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    }
}

fn kind_key(k: SideKind) -> &'static str {
    match k {
        SideKind::Live => "kind.live",
        SideKind::Snapshot => "kind.snapshot",
        SideKind::Folder => "kind.folder",
        SideKind::Git => "kind.git",
    }
}

/// Each side's facts, as `(label key, left, right)` rows (empty on both: left out).
fn side_rows(r: &Report, l: &Labels) -> Vec<(String, String, String)> {
    let row = |key: &str, f: &dyn Fn(&SideOrigin) -> String| {
        (l.get(key).to_string(), f(&r.left), f(&r.right))
    };
    let opt = |o: &Option<String>| o.clone().unwrap_or_default();
    [
        row("source", &|o| o.label.clone()),
        row("source", &|o| l.get(kind_key(o.kind)).to_string()),
        row(
            "driver",
            &|o| match o.engine_version.as_deref().filter(|v| !v.is_empty()) {
                Some(v) => format!("{} ({v})", o.driver),
                None => o.driver.clone(),
            },
        ),
        row("database", &|o| o.database.clone()),
        row("path", &|o| opt(&o.path)),
        row("commit", &|o| opt(&o.commit)),
        row("takenAt", &|o| opt(&o.taken_at)),
    ]
    .into_iter()
    .enumerate()
    // The kind's row has no title of its own.
    .map(|(i, (k, a, b))| {
        if i == 1 {
            (String::new(), a, b)
        } else {
            (k, a, b)
        }
    })
    .filter(|(_, a, b)| !a.is_empty() || !b.is_empty())
    .collect()
}

/// A side's scope as lines: "todo", or its schema, kind and object lists.
fn scope_lines(s: &Option<Scope>, l: &Labels) -> Vec<String> {
    let Some(s) = s.as_ref().filter(|s| !s.is_all()) else {
        return vec![l.get("scopeAll").to_string()];
    };
    let mut out = Vec::new();
    if let Pick::Only(v) = &s.schemas {
        out.push(format!("{}: {}", l.get("scopeSchemas"), v.join(", ")));
    }
    if let Pick::Only(v) = &s.kinds {
        out.push(format!("{}: {}", l.get("scopeKinds"), v.join(", ")));
    }
    if let Pick::Only(v) = &s.objects {
        let names: Vec<String> = v
            .iter()
            .map(|k| match k.schema.as_deref().filter(|s| !s.is_empty()) {
                Some(sc) => format!("{sc}.{} ({})", k.name, k.kind),
                None => format!("{} ({})", k.name, k.kind),
            })
            .collect();
        out.push(format!("{}: {}", l.get("scopeObjects"), names.join(", ")));
    }
    out
}

fn option_line(o: &CompareOptions, l: &Labels) -> String {
    let on: Vec<&str> = [
        (o.ignore_case, "ignoreCase"),
        (o.ignore_schema, "ignoreSchema"),
        (o.ignore_comments, "ignoreComments"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, k)| l.get(k))
    .collect();
    if on.is_empty() {
        l.get("none").to_string()
    } else {
        on.join(", ")
    }
}

/// An item's diff: its two texts line by line (one side only: all `-` or `+`).
fn item_diff(it: &ReportItem) -> Vec<DiffLine> {
    line_diff(
        it.left.as_deref().unwrap_or(""),
        it.right.as_deref().unwrap_or(""),
    )
}

// -- HTML -----------------------------------------------------------------------------

const STYLE: &str = "body{font:14px/1.45 -apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;margin:24px auto;max-width:1100px;padding:0 16px;color:#1f2328;background:#fff}\
h1{font-size:22px;margin:0 0 4px}h2{font-size:17px;margin:28px 0 8px;border-bottom:1px solid #d0d7de;padding-bottom:4px}\
.muted{color:#656d76}table{border-collapse:collapse;margin:6px 0}th,td{border:1px solid #d0d7de;padding:4px 10px;text-align:left;vertical-align:top}\
th{background:#f6f8fa}details{border:1px solid #d0d7de;border-radius:6px;margin:6px 0;padding:6px 10px}summary{cursor:pointer;font-weight:600}\
.kind{color:#656d76;font-weight:400;margin-right:6px}ul{margin:6px 0;padding-left:22px}\
pre{background:#f6f8fa;border-radius:6px;padding:8px;overflow:auto;font:12px/1.4 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;margin:8px 0 2px}\
pre span{display:block;white-space:pre}.del{background:#ffebe9;color:#82071e}.add{background:#dafbe1;color:#116329}\
@media (prefers-color-scheme:dark){body{background:#0d1117;color:#e6edf3}th{background:#161b22}th,td,details,h2{border-color:#30363d}pre{background:#161b22}\
.del{background:#3c1618;color:#ffa198}.add{background:#12261e;color:#7ee787}.muted,.kind{color:#8d96a0}}";

pub(crate) fn render_html(r: &Report, l: &Labels) -> String {
    let mut h = String::with_capacity(16 * 1024);
    let title = esc(l.get("title"));
    h.push_str(&format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<h1>{title}</h1>\n<p class=\"muted\">{}: {}</p>\n",
        esc(l.get("generated")),
        esc(&r.generated_at)
    ));
    // The sides.
    h.push_str(&format!(
        "<table>\n<tr><th></th><th>{}</th><th>{}</th></tr>\n",
        esc(l.get("left")),
        esc(l.get("right"))
    ));
    for (k, a, b) in side_rows(r, l) {
        h.push_str(&format!(
            "<tr><th>{}</th><td>{}</td><td>{}</td></tr>\n",
            esc(&k),
            esc(&a),
            esc(&b)
        ));
    }
    h.push_str("</table>\n");
    // What each side covers.
    h.push_str(&format!("<h2>{}</h2>\n<table>\n", esc(l.get("scope"))));
    for (side, scope) in [("left", &r.left_scope), ("right", &r.right_scope)] {
        let lines: Vec<String> = scope_lines(scope, l).iter().map(|x| esc(x)).collect();
        h.push_str(&format!(
            "<tr><th>{}</th><td>{}</td></tr>\n",
            esc(l.get(side)),
            lines.join("<br>")
        ));
    }
    h.push_str("</table>\n");
    h.push_str(&format!(
        "<p><b>{}:</b> {}</p>\n",
        esc(l.get("options")),
        esc(&option_line(&r.options, l))
    ));
    if !r.warnings.is_empty() {
        h.push_str(&format!("<h2>{}</h2>\n<ul>\n", esc(l.get("warnings"))));
        for w in &r.warnings {
            h.push_str(&format!("<li>{}</li>\n", esc(w)));
        }
        h.push_str("</ul>\n");
    }
    // The counts.
    h.push_str(&format!("<h2>{}</h2>\n<table>\n", esc(l.get("summary"))));
    for (status, key) in r.sections() {
        h.push_str(&format!(
            "<tr><th>{}</th><td>{}</td></tr>\n",
            esc(l.get(key)),
            r.count(status)
        ));
    }
    h.push_str(&format!(
        "<tr><th>{}</th><td>{}</td></tr>\n</table>\n",
        esc(l.get("equal")),
        r.equal
    ));
    if r.items.is_empty() {
        h.push_str(&format!("<p>{}</p>\n", esc(l.get("noDifferences"))));
    } else {
        h.push_str(&format!(
            "<p class=\"muted\">{}</p>\n",
            esc(&l.fill(
                "legend",
                &[
                    ("left", l.get("left").to_string()),
                    ("right", l.get("right").to_string())
                ]
            ))
        ));
    }
    for (status, key) in r.sections() {
        let items: Vec<&ReportItem> = r.items.iter().filter(|i| i.status == status).collect();
        if items.is_empty() {
            continue;
        }
        h.push_str(&format!("<h2>{} ({})</h2>\n", esc(l.get(key)), items.len()));
        for it in items {
            h.push_str(&format!(
                "<details>\n<summary><span class=\"kind\">{}</span>{}</summary>\n",
                esc(&it.kind),
                esc(&it.key)
            ));
            if !it.details.is_empty() {
                h.push_str("<ul>\n");
                for d in &it.details {
                    h.push_str(&format!("<li>{}</li>\n", esc(d)));
                }
                h.push_str("</ul>\n");
            }
            if it.left.is_none() && it.right.is_none() {
                h.push_str(&format!(
                    "<p class=\"muted\">{}</p>\n",
                    esc(l.get("noText"))
                ));
            } else {
                h.push_str("<pre>");
                for line in item_diff(it) {
                    let (class, mark, text) = match &line {
                        DiffLine::Same(t) => ("", "  ", t),
                        DiffLine::Left(t) => (" class=\"del\"", "- ", t),
                        DiffLine::Right(t) => (" class=\"add\"", "+ ", t),
                    };
                    h.push_str(&format!("<span{class}>{mark}{}</span>", esc(text)));
                }
                h.push_str("</pre>\n");
            }
            h.push_str("</details>\n");
        }
    }
    h.push_str("</body>\n</html>\n");
    h
}

// -- Markdown -------------------------------------------------------------------------

/// Text in a Markdown table cell or line: no markup of its own, no line
/// break, no cell end.
fn md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '`' => out.push_str("\\`"),
            '*' => out.push_str("\\*"),
            '_' => out.push_str("\\_"),
            '[' => out.push_str("\\["),
            ']' => out.push_str("\\]"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => {}
            '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// A code fence longer than any run of backticks in `text` (at least 3).
fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

pub(crate) fn render_markdown(r: &Report, l: &Labels) -> String {
    let mut m = String::with_capacity(16 * 1024);
    m.push_str(&format!(
        "# {}\n\n{}: {}\n\n",
        md(l.get("title")),
        md(l.get("generated")),
        md(&r.generated_at)
    ));
    m.push_str(&format!(
        "| | {} | {} |\n|---|---|---|\n",
        md(l.get("left")),
        md(l.get("right"))
    ));
    for (k, a, b) in side_rows(r, l) {
        m.push_str(&format!("| {} | {} | {} |\n", md(&k), md(&a), md(&b)));
    }
    m.push_str(&format!("\n## {}\n\n", md(l.get("scope"))));
    for (side, scope) in [("left", &r.left_scope), ("right", &r.right_scope)] {
        let lines: Vec<String> = scope_lines(scope, l).iter().map(|x| md(x)).collect();
        m.push_str(&format!(
            "- **{}:** {}\n",
            md(l.get(side)),
            lines.join("; ")
        ));
    }
    m.push_str(&format!(
        "\n**{}:** {}\n",
        md(l.get("options")),
        md(&option_line(&r.options, l))
    ));
    if !r.warnings.is_empty() {
        m.push_str(&format!("\n## {}\n\n", md(l.get("warnings"))));
        for w in &r.warnings {
            m.push_str(&format!("- {}\n", md(w)));
        }
    }
    m.push_str(&format!(
        "\n## {}\n\n| | |\n|---|---|\n",
        md(l.get("summary"))
    ));
    for (status, key) in r.sections() {
        m.push_str(&format!("| {} | {} |\n", md(l.get(key)), r.count(status)));
    }
    m.push_str(&format!("| {} | {} |\n", md(l.get("equal")), r.equal));
    if r.items.is_empty() {
        m.push_str(&format!("\n{}\n", md(l.get("noDifferences"))));
        return m;
    }
    m.push_str(&format!(
        "\n{}\n",
        md(&l.fill(
            "legend",
            &[
                ("left", l.get("left").to_string()),
                ("right", l.get("right").to_string())
            ]
        ))
    ));
    for (status, key) in r.sections() {
        let items: Vec<&ReportItem> = r.items.iter().filter(|i| i.status == status).collect();
        if items.is_empty() {
            continue;
        }
        m.push_str(&format!(
            "\n## {} ({})\n\n| | |\n|---|---|\n",
            md(l.get(key)),
            items.len()
        ));
        for it in &items {
            m.push_str(&format!("| {} | {} |\n", md(&it.kind), md(&it.key)));
        }
        for it in items {
            m.push_str(&format!("\n### {} {}\n\n", md(&it.kind), md(&it.key)));
            for d in &it.details {
                m.push_str(&format!("- {}\n", md(d)));
            }
            if !it.details.is_empty() {
                m.push('\n');
            }
            if it.left.is_none() && it.right.is_none() {
                m.push_str(&format!("{}\n", md(l.get("noText"))));
                continue;
            }
            let body: String = item_diff(it)
                .into_iter()
                .map(|line| match line {
                    DiffLine::Same(t) => format!("  {t}\n"),
                    DiffLine::Left(t) => format!("- {t}\n"),
                    DiffLine::Right(t) => format!("+ {t}\n"),
                })
                .collect();
            let fence = fence_for(&body);
            m.push_str(&format!("{fence}diff\n{body}{fence}\n"));
        }
    }
    m
}

// -- the command ----------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ReportArgs {
    pub path: String,
    pub format: ReportFormat,
    pub left: DbModel,
    pub right: DbModel,
    pub left_origin: SideOrigin,
    pub right_origin: SideOrigin,
    #[serde(default)]
    pub options: CompareOptions,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// The texts in the UI's language (`compare:report.*`, flattened).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct ReportWritten {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn schema_compare_report(args: ReportArgs) -> CommandResult<ReportWritten> {
    if args.path.trim().is_empty() {
        return Err(CommandError::BadRequest(
            "falta dónde guardar el reporte".into(),
        ));
    }
    tokio::task::spawn_blocking(move || {
        let labels = labels_of(&args.labels);
        let report = build_report(
            &args.left,
            &args.right,
            args.left_origin,
            args.right_origin,
            args.options,
            args.warnings,
            &labels,
        );
        let text = match args.format {
            ReportFormat::Html => render_html(&report, &labels),
            ReportFormat::Markdown => render_markdown(&report, &labels),
        };
        write_atomic(Path::new(&args.path), &text)?;
        Ok(ReportWritten {
            path: args.path,
            added: report.count(Status::OnlyRight),
            removed: report.count(Status::OnlyLeft),
            changed: report.count(Status::Changed),
        })
    })
    .await
    .map_err(|e| CommandError::Internal(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, KeyDef};
    use dbine_schema::compare::CodeObject;

    fn labels() -> Labels {
        labels_of(&BTreeMap::new())
    }

    fn table(name: &str, ty: &str) -> TableSchema {
        TableSchema {
            kind: "table".into(),
            schema: Some("public".into()),
            name: name.into(),
            columns: vec![
                ColumnDef {
                    name: "id".into(),
                    data_type: "integer".into(),
                    ..Default::default()
                },
                ColumnDef {
                    name: "qty".into(),
                    data_type: ty.into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            ..Default::default()
        }
    }

    fn view(name: &str, definition: &str) -> CodeObject {
        CodeObject {
            kind: "view".into(),
            schema: Some("public".into()),
            name: name.into(),
            definition: definition.into(),
        }
    }

    fn model(tables: Vec<TableSchema>, objects: Vec<CodeObject>) -> DbModel {
        DbModel {
            driver: "postgres".into(),
            tables,
            objects,
            scope: None,
        }
    }

    /// a (only left), c (int), the view "orders<x>" with markup in its code, d.
    fn left() -> DbModel {
        model(
            vec![table("a", "int"), table("c", "int"), table("d", "int")],
            vec![view(
                "orders<x>",
                "CREATE VIEW v AS SELECT '</pre><script>alert(1)</script>'",
            )],
        )
    }

    /// b (only right), c (bigint), d.
    fn right() -> DbModel {
        model(
            vec![table("b", "int"), table("c", "bigint"), table("d", "int")],
            vec![],
        )
    }

    fn origin(kind: SideKind, label: &str, commit: Option<&str>) -> SideOrigin {
        SideOrigin {
            kind,
            label: label.into(),
            driver: "postgres".into(),
            database: "ventas".into(),
            path: None,
            commit: commit.map(Into::into),
            taken_at: None,
            app_version: None,
            engine_version: None,
            managed: false,
        }
    }
    fn origin_live(label: &str) -> SideOrigin {
        origin(SideKind::Live, label, None)
    }
    fn origin_git(commit: &str) -> SideOrigin {
        origin(
            SideKind::Git,
            "proyecto@0123456:db/s.dbine-schema.json",
            Some(commit),
        )
    }

    #[test]
    fn line_diff_keeps_common_lines() {
        use DiffLine::*;
        assert_eq!(
            line_diff("a\nb\nc", "a\nB\nc"),
            [
                Same("a".into()),
                Left("b".into()),
                Right("B".into()),
                Same("c".into())
            ]
        );
        assert_eq!(line_diff("", "x"), [Right("x".into())]);
        assert_eq!(line_diff("x", ""), [Left("x".into())]);
        assert_eq!(
            line_diff("a\nb\nc\nd", "a\nc\nx\nd"),
            [
                Same("a".into()),
                Left("b".into()),
                Same("c".into()),
                Right("x".into()),
                Same("d".into())
            ]
        );
        assert!(line_diff("", "").is_empty());
    }

    #[test]
    fn line_diff_of_huge_texts_is_whole() {
        let a = (0..3000)
            .map(|i| format!("a{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let b = (0..3000)
            .map(|i| format!("b{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let d = line_diff(&a, &b);
        assert_eq!(d.len(), 6000);
        assert!(
            d[..3000].iter().all(|l| matches!(l, DiffLine::Left(_)))
                && d[3000..].iter().all(|l| matches!(l, DiffLine::Right(_)))
        );
    }

    #[test]
    fn html_report_is_self_contained_and_escaped() {
        let r = build_report(
            &left(),
            &right(),
            origin_live("<prod>"),
            origin_git("0123456789abcdef0123456789abcdef01234567"),
            CompareOptions::default(),
            vec!["public/table/a.sql: editado a mano, no se refleja en la comparación".into()],
            &labels(),
        );
        assert_eq!((r.items.len(), r.equal), (4, 1));
        let html = render_html(&r, &labels());
        for banned in [
            "<script", "<link", " src=", "@import", "url(", "http://", "https://", "<img",
            "<iframe",
        ] {
            assert!(!html.contains(banned), "{banned}");
        }
        assert!(
            html.contains("&lt;prod&gt;")
                && html.contains("orders&lt;x&gt;")
                && html.contains("&lt;/pre&gt;&lt;script&gt;")
        );
        assert!(
            html.contains("0123456789abcdef0123456789abcdef01234567"),
            "the full commit"
        );
        assert!(html.contains("editado a mano"));
        let at = |s: &str| html.find(s).unwrap();
        assert!(
            at("public.b") < at("public.a") && at("public.a") < at("public.c"),
            "added, removed, changed"
        );
        // The changed table says what differs, and its diff reads left → right.
        assert!(html.contains("Columnas · qty: type"), "{html}");
        assert!(html.contains("<span class=\"del\">- ") && html.contains("<span class=\"add\">+ "));
        // Labels from the UI are escaped too.
        let given = BTreeMap::from([("title".to_string(), "<b>x</b>".to_string())]);
        let html = render_html(&r, &labels_of(&given));
        assert!(html.contains("&lt;b&gt;x&lt;/b&gt;") && !html.contains("<b>x</b>"));
    }

    #[test]
    fn markdown_report_survives_backticks_and_pipes() {
        let mut l = left();
        l.objects[0].definition = "CREATE VIEW v AS\n-- ```sql\nSELECT 1".into();
        l.tables[0].name = "a|b".into();
        let md = render_markdown(
            &build_report(
                &l,
                &right(),
                origin_live("x"),
                origin_live("y"),
                CompareOptions::default(),
                vec![],
                &labels(),
            ),
            &labels(),
        );
        assert!(md.contains("````diff\n"), "{md}");
        assert!(md.contains("a\\|b"), "{md}");
        assert!(md.lines().any(|l| l.starts_with("- ")) && md.lines().any(|l| l.starts_with("+ ")));
        assert!(!md.contains("<x>"), "names can't add markup: {md}");
    }

    #[test]
    fn report_states_the_scope() {
        let mut l = left();
        l.scope = Some(Scope {
            schemas: Pick::All,
            kinds: Pick::Only(vec!["table".into()]),
            objects: Pick::All,
        });
        let r = build_report(
            &l,
            &right(),
            origin_live("x"),
            origin_live("y"),
            CompareOptions::default(),
            vec![],
            &labels(),
        );
        assert!(
            r.items.iter().all(|i| i.kind == "table"),
            "the view is outside the left side's scope"
        );
        let html = render_html(&r, &labels());
        let kinds = format!("{}: table", labels().get("scopeKinds"));
        assert!(
            html.contains(labels().get("scope")) && html.contains(&kinds),
            "the left side's scope, by kind"
        );
        assert!(
            html.contains(labels().get("scopeAll")),
            "the right side's: everything"
        );
    }

    #[test]
    fn report_counts_what_it_wrote() {
        let dir = std::env::temp_dir().join(format!("dbine-p07-report-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.md");
        let args = ReportArgs {
            path: path.to_string_lossy().into_owned(),
            format: ReportFormat::Markdown,
            left: left(),
            right: right(),
            left_origin: origin_live("x"),
            right_origin: origin_live("y"),
            options: CompareOptions::default(),
            warnings: vec![],
            labels: BTreeMap::new(),
        };
        let written = tauri::async_runtime::block_on(schema_compare_report(args)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((written.added, written.removed, written.changed), (1, 2, 1));
        assert!(text.starts_with("# Comparación de esquemas"));
    }
}
