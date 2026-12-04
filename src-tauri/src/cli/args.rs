//! The command line's words: `dbine <command> [--flag value | --flag=value]…`,
//! parsed by hand (no crate). Every error is a `BadRequest` in Spanish that
//! names the flag; a password is never taken and never repeated.

use crate::dbdocs::DocFormat;
use crate::error::{CommandError, CommandResult};
use dbine_core::export::Format;
use dbine_schema::compare::CompareOptions;

/// The subcommands, the deferred ones included.
const COMMANDS: [&str; 7] = [
    "compare", "snapshot", "export", "docs", "run", "format", "datagen",
];

/// Whether `first` (argv[1]) asks for the command line rather than the app.
pub(crate) fn is_cli(first: &str) -> bool {
    COMMANDS.contains(&first) || matches!(first, "help" | "--help" | "-h" | "--version" | "-V")
}

/// A word that reads as a command (`comapre`, `snap-shot`): letters and
/// dashes, starting with a letter. A file DBine opens has a dot or a slash.
pub(crate) fn looks_like_command(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphabetic() || c == '-')
}

/// A lone flag meant for the command line, without a command: `--json`, or
/// a mistyped `--help` / `--version` (`--hlep`). The app's own flags
/// (`--new-window`) aren't.
pub(crate) fn lone_cli_flag(arg: &str) -> bool {
    let Some(body) = arg.strip_prefix("--") else {
        return false;
    };
    body == "json"
        || (looks_like_command(body) && ["help", "version"].iter().any(|w| distance(body, w) <= 2))
}

/// Edit distance (Levenshtein), for the closest command name.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The command closest to a mistyped one, when it's close enough.
fn closest(word: &str) -> Option<&'static str> {
    let w = word.to_ascii_lowercase();
    COMMANDS[..5]
        .iter()
        .chain(&["help"])
        .map(|c| (distance(&w, c), *c))
        .filter(|(d, c)| *d <= 3.min(c.len() / 2 + 1))
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

#[derive(Debug)]
pub(crate) struct Parsed {
    pub command: Command,
    pub json: bool,
}

#[derive(Debug)]
pub(crate) enum Command {
    Help {
        topic: Option<String>,
    },
    Version,
    /// `format`, `datagen`: listed, not available yet.
    Later {
        name: &'static str,
    },
    Compare(CompareCmd),
    Snapshot(SnapshotCmd),
    Export(ExportCmd),
    Docs(DocsCmd),
    Run(RunCmd),
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Help { .. } => "help",
            Command::Version => "version",
            Command::Later { name } => name,
            Command::Compare(_) => "compare",
            Command::Snapshot(_) => "snapshot",
            Command::Export(_) => "export",
            Command::Docs(_) => "docs",
            Command::Run(_) => "run",
        }
    }
}

/// One side of a comparison, in point 7's forms.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SideArg {
    Conn {
        connection: String,
        database: String,
    },
    Snapshot {
        path: String,
    },
    Folder {
        path: String,
    },
    Git {
        project: String,
        rev: String,
        path: String,
    },
}

#[derive(Debug)]
pub(crate) struct CompareCmd {
    pub source: SideArg,
    pub target: SideArg,
    pub report: Option<String>,
    pub script: Option<String>,
    pub include_drops: bool,
    pub apply: bool,
    pub atomic: bool,
    pub yes_production: bool,
    pub fail_on_diff: bool,
    pub options: CompareOptions,
}

#[derive(Debug, PartialEq)]
pub(crate) struct SnapshotCmd {
    pub connection: String,
    pub database: String,
    pub schemas: Vec<String>,
    pub out: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum QueryText {
    Inline(String),
    /// `@file`: the query is that file's text.
    File(String),
}

#[derive(Debug, PartialEq)]
pub(crate) struct ExportCmd {
    pub connection: String,
    pub database: String,
    pub query: QueryText,
    pub out: String,
    pub format: Option<Format>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct DocsCmd {
    pub connection: String,
    pub database: String,
    pub schemas: Vec<String>,
    pub out: String,
    pub format: Option<DocFormat>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct RunCmd {
    pub connection: String,
    pub database: String,
    pub file: String,
    pub atomic: bool,
    pub yes_production: bool,
}

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::BadRequest(msg.into())
}

const NO_PASSWORDS: &str =
    "DBine no recibe contraseñas en la línea de comandos: usa las que la conexión tiene guardadas";

/// A password flag in any of its spellings, alone or with `=value`.
fn is_password_flag(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(n, _)| n);
    name == "-p" || name.starts_with("--pass") || name == "--pwd"
}

/// A flag of a command: its name (without `--`), whether it takes a value,
/// and whether it may repeat.
struct Flag {
    name: &'static str,
    value: bool,
    repeat: bool,
}

const fn value(name: &'static str) -> Flag {
    Flag {
        name,
        value: true,
        repeat: false,
    }
}

const fn switch(name: &'static str) -> Flag {
    Flag {
        name,
        value: false,
        repeat: false,
    }
}

const fn many(name: &'static str) -> Flag {
    Flag {
        name,
        value: true,
        repeat: true,
    }
}

const COMPARE_FLAGS: &[Flag] = &[
    value("source"),
    value("target"),
    value("report"),
    value("script"),
    switch("include-drops"),
    switch("apply"),
    switch("atomic"),
    switch("yes-production"),
    switch("fail-on-diff"),
    switch("ignore-case"),
    switch("ignore-schema"),
    switch("ignore-comments"),
];
const SNAPSHOT_FLAGS: &[Flag] = &[
    value("connection"),
    value("database"),
    many("schema"),
    value("out"),
];
const EXPORT_FLAGS: &[Flag] = &[
    value("connection"),
    value("database"),
    value("query"),
    value("out"),
    value("format"),
];
const DOCS_FLAGS: &[Flag] = &[
    value("connection"),
    value("database"),
    many("schema"),
    value("out"),
    value("format"),
];
const RUN_FLAGS: &[Flag] = &[
    value("connection"),
    value("database"),
    value("file"),
    switch("atomic"),
    switch("yes-production"),
];

/// The flags given to one command, by name.
#[derive(Default)]
struct Given {
    values: Vec<(&'static str, String)>,
    switches: Vec<&'static str>,
}

impl Given {
    fn one(&self, name: &str) -> Option<String> {
        self.values
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.clone())
    }
    fn all(&self, name: &str) -> Vec<String> {
        self.values
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| v.clone())
            .collect()
    }
    fn on(&self, name: &str) -> bool {
        self.switches.contains(&name)
    }
    fn need(&self, cmd: &str, name: &str) -> CommandResult<String> {
        self.one(name)
            .ok_or_else(|| bad(format!("falta --{name}: mirá «dbine {cmd} --help»")))
    }
}

/// The flags after the command word. `--json` is taken out by the caller.
fn flags(cmd: &str, args: &[String], known: &[Flag]) -> CommandResult<Given> {
    let mut given = Given::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        let Some(body) = arg.strip_prefix("--") else {
            // Never repeated: a stray word may be a connection string.
            return Err(bad(format!(
                "argumento inesperado: las opciones van como --nombre valor (mirá «dbine {cmd} --help»)"
            )));
        };
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (body, None),
        };
        let Some(flag) = known.iter().find(|f| f.name == name) else {
            return Err(bad(format!(
                "opción desconocida «--{name}»: mirá «dbine {cmd} --help»"
            )));
        };
        let seen = given.values.iter().any(|(n, _)| *n == flag.name)
            || given.switches.contains(&flag.name);
        if seen && !flag.repeat {
            return Err(bad(format!("--{name} aparece más de una vez")));
        }
        if !flag.value {
            if inline.is_some() {
                return Err(bad(format!("--{name} no lleva valor")));
            }
            given.switches.push(flag.name);
            continue;
        }
        let v = match inline {
            Some(v) => v,
            None => {
                let Some(v) = args.get(i) else {
                    return Err(bad(format!("falta el valor de --{name}")));
                };
                i += 1;
                v.clone()
            }
        };
        if v.is_empty() && flag.name != "database" {
            return Err(bad(format!("falta el valor de --{name}")));
        }
        given.values.push((flag.name, v));
    }
    Ok(given)
}

/// Parse argv[1..].
pub(crate) fn parse(args: &[String]) -> CommandResult<Parsed> {
    // Before anything else, wherever it is: a password is never taken.
    if args.iter().any(|a| is_password_flag(a)) {
        return Err(bad(NO_PASSWORDS));
    }
    let Some(word) = args.first() else {
        return Ok(Parsed {
            command: Command::Help { topic: None },
            json: false,
        });
    };
    let rest: Vec<String> = args[1..]
        .iter()
        .filter(|a| a.as_str() != "--json")
        .cloned()
        .collect();
    let json = args[1..].iter().any(|a| a == "--json");
    let parsed = |command| Ok(Parsed { command, json });
    match word.as_str() {
        "--version" | "-V" => return parsed(Command::Version),
        "help" | "--help" | "-h" => {
            return parsed(Command::Help {
                topic: rest.first().filter(|t| !t.starts_with('-')).cloned(),
            })
        }
        "format" => return parsed(Command::Later { name: "format" }),
        "datagen" => return parsed(Command::Later { name: "datagen" }),
        _ => {}
    }
    if !COMMANDS.contains(&word.as_str()) {
        // Only a word that reads as one is repeated (never a path or a string).
        if let Some(flag) = word.strip_prefix("--").filter(|_| lone_cli_flag(word)) {
            return Err(bad(match flag {
                "json" => "falta el comando: mirá «dbine --help»".to_string(),
                _ => format!("opción desconocida «--{flag}»: mirá «dbine --help»"),
            }));
        }
        return Err(bad(match closest(word).filter(|_| looks_like_command(word)) {
            Some(c) => format!("comando desconocido «{word}»: ¿quisiste decir «dbine {c}»? Mirá «dbine --help»"),
            None => "comando desconocido: mirá «dbine --help»".to_string(),
        }));
    }
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        return parsed(Command::Help {
            topic: Some(word.clone()),
        });
    }
    let cmd = word.as_str();
    let command = match cmd {
        "compare" => {
            let g = flags(cmd, &rest, COMPARE_FLAGS)?;
            let source = parse_side_flag("source", &g.need(cmd, "source")?)?;
            let target = parse_side_flag("target", &g.need(cmd, "target")?)?;
            let apply = g.on("apply");
            for f in ["atomic", "yes-production"] {
                if g.on(f) && !apply {
                    return Err(bad(format!("--{f} solo se usa con --apply")));
                }
            }
            Command::Compare(CompareCmd {
                source,
                target,
                report: g.one("report"),
                script: g.one("script"),
                include_drops: g.on("include-drops"),
                apply,
                atomic: g.on("atomic"),
                yes_production: g.on("yes-production"),
                fail_on_diff: g.on("fail-on-diff"),
                options: CompareOptions {
                    ignore_case: g.on("ignore-case"),
                    ignore_schema: g.on("ignore-schema"),
                    ignore_comments: g.on("ignore-comments"),
                },
            })
        }
        "snapshot" => {
            let g = flags(cmd, &rest, SNAPSHOT_FLAGS)?;
            Command::Snapshot(SnapshotCmd {
                connection: g.need(cmd, "connection")?,
                database: g.one("database").unwrap_or_default(),
                schemas: g.all("schema"),
                out: g.need(cmd, "out")?,
            })
        }
        "export" => {
            let g = flags(cmd, &rest, EXPORT_FLAGS)?;
            let query = g.need(cmd, "query")?;
            let query = match query.strip_prefix('@') {
                Some(file) if !file.is_empty() => QueryText::File(file.to_string()),
                _ => QueryText::Inline(query),
            };
            let format = match g.one("format") {
                Some(f) => Some(export_format(&f).ok_or_else(|| {
                    bad(format!(
                        "formato desconocido en --format: usá {}",
                        EXPORT_FORMATS.map(|(n, _)| n).join(", ")
                    ))
                })?),
                None => None,
            };
            Command::Export(ExportCmd {
                connection: g.need(cmd, "connection")?,
                database: g.one("database").unwrap_or_default(),
                query,
                out: g.need(cmd, "out")?,
                format,
            })
        }
        "docs" => {
            let g = flags(cmd, &rest, DOCS_FLAGS)?;
            let format = match g.one("format").map(|f| f.to_ascii_lowercase()) {
                None => None,
                Some(f) if f == "html" || f == "htm" => Some(DocFormat::Html),
                Some(f) if f == "markdown" || f == "md" => Some(DocFormat::Markdown),
                Some(_) => return Err(bad("formato desconocido en --format: usá html o markdown")),
            };
            Command::Docs(DocsCmd {
                connection: g.need(cmd, "connection")?,
                database: g.one("database").unwrap_or_default(),
                schemas: g.all("schema"),
                out: g.need(cmd, "out")?,
                format,
            })
        }
        _ => {
            let g = flags(cmd, &rest, RUN_FLAGS)?;
            Command::Run(RunCmd {
                connection: g.need(cmd, "connection")?,
                database: g.one("database").unwrap_or_default(),
                file: g.need(cmd, "file")?,
                atomic: g.on("atomic"),
                yes_production: g.on("yes-production"),
            })
        }
    };
    parsed(command)
}

/// [`parse_side`], its error naming the flag.
fn parse_side_flag(flag: &str, text: &str) -> CommandResult<SideArg> {
    parse_side(text).map_err(|e| bad(format!("--{flag}: {e}")))
}

const SIDE_FORMS: &str = "usá conn:<conexión>[/<base>], snapshot:<archivo>, folder:<carpeta> o git:<proyecto>[@<revisión>]:<ruta>";

/// A comparison side: `conn:<name|id>[/<db>]`, `snapshot:<file>`,
/// `folder:<dir>`, `git:<project>[@<rev>]:<path>`. The text is never
/// repeated in an error (it may be a connection string).
pub(crate) fn parse_side(text: &str) -> CommandResult<SideArg> {
    let Some((prefix, rest)) = text.split_once(':') else {
        return Err(bad(format!("lado no válido: {SIDE_FORMS}")));
    };
    if rest.is_empty() {
        return Err(bad(format!(
            "al lado {} le falta el resto: {SIDE_FORMS}",
            shown_prefix(prefix)
        )));
    }
    match prefix {
        "conn" => {
            // A saved name may hold an `@` (`ana@prod`); a URL or a
            // `key=value;…` string never is one.
            if super::connections::looks_like_connection_string(rest) {
                return Err(bad(
                    "un lado conn: es el nombre o el id de una conexión guardada, no una cadena de conexión",
                ));
            }
            let (connection, database) = match rest.rsplit_once('/') {
                Some((c, d)) => (c, d),
                None => (rest, ""),
            };
            if connection.is_empty() {
                return Err(bad(format!(
                    "al lado conn: le falta la conexión: {SIDE_FORMS}"
                )));
            }
            Ok(SideArg::Conn {
                connection: connection.to_string(),
                database: database.to_string(),
            })
        }
        "snapshot" => Ok(SideArg::Snapshot {
            path: rest.to_string(),
        }),
        "folder" => Ok(SideArg::Folder {
            path: rest.to_string(),
        }),
        "git" => {
            let colon = rest.find(':');
            let (project, rev, path) = match rest.find('@') {
                Some(at) if colon.is_none_or(|c| at < c) => {
                    let after = &rest[at + 1..];
                    let Some((rev, path)) = after.split_once(':') else {
                        return Err(bad(format!(
                            "al lado git: le falta la ruta del archivo: {SIDE_FORMS}"
                        )));
                    };
                    if rev.is_empty() {
                        return Err(bad(format!(
                            "al lado git: le falta la revisión después de «@»: {SIDE_FORMS}"
                        )));
                    }
                    (&rest[..at], rev, path)
                }
                _ => match colon {
                    Some(c) => (&rest[..c], "", &rest[c + 1..]),
                    None => {
                        return Err(bad(format!(
                            "al lado git: le falta la ruta del archivo: {SIDE_FORMS}"
                        )))
                    }
                },
            };
            if project.is_empty() {
                return Err(bad(format!(
                    "al lado git: le falta el proyecto: {SIDE_FORMS}"
                )));
            }
            if path.is_empty() {
                return Err(bad(format!(
                    "al lado git: le falta la ruta del archivo: {SIDE_FORMS}"
                )));
            }
            Ok(SideArg::Git {
                project: project.to_string(),
                rev: rev.to_string(),
                path: path.to_string(),
            })
        }
        _ => Err(bad(format!("lado no válido: {SIDE_FORMS}"))),
    }
}

/// A known prefix as written, for a message; anything else is not repeated.
fn shown_prefix(prefix: &str) -> String {
    if matches!(prefix, "conn" | "snapshot" | "folder" | "git") {
        format!("{prefix}:")
    } else {
        "dado".to_string()
    }
}

/// The shared exporter's formats, by the name the command line takes.
const EXPORT_FORMATS: [(&str, Format); 9] = [
    ("csv", Format::Csv),
    ("csv-semicolon", Format::CsvSemicolon),
    ("csv-excel", Format::CsvExcel),
    ("tsv", Format::Tsv),
    ("json", Format::Json),
    ("jsonl", Format::JsonLines),
    ("sql", Format::Sql),
    ("xlsx", Format::Xlsx),
    ("xml", Format::Xml),
];

/// An export format by its name (`--format`), any case.
pub(crate) fn export_format(name: &str) -> Option<Format> {
    EXPORT_FORMATS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, f)| *f)
}

/// An export format by the file's extension, any case.
pub(crate) fn format_of_path(path: &str) -> Option<Format> {
    let ext = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    Some(match ext.as_str() {
        "csv" => Format::Csv,
        "tsv" => Format::Tsv,
        "json" => Format::Json,
        "jsonl" | "ndjson" => Format::JsonLines,
        "sql" => Format::Sql,
        "xlsx" => Format::Xlsx,
        "xml" => Format::Xml,
        _ => return None,
    })
}

const HELP_ROOT: &str = "dbine: la línea de comandos de DBine
Uso: dbine <comando> [opciones]

Comandos:
  compare    compara dos esquemas (base, snapshot, carpeta o git): reporte, script de sincronización o aplicarlo
  snapshot   guarda el esquema de una base en un archivo .dbine-schema.json
  export     exporta el resultado de una consulta a un archivo o a la salida estándar
  docs       documenta una base en HTML o Markdown
  run        ejecuta un script en una conexión guardada

Próximamente:
  format     formatear archivos SQL
  datagen    generar datos de prueba

En todos los comandos:
  --json          la salida en JSON, para scripts y CI
  --help, -h      la ayuda del comando
  --version, -V   la versión de DBine

Las conexiones son las guardadas en DBine, por nombre o id. Las contraseñas salen del llavero del sistema: nunca de la línea de comandos.
Códigos de salida: 0 bien; 1 hay diferencias (compare con --fail-on-diff); 2 error.
Para la ayuda de un comando: dbine <comando> --help";

const HELP_COMPARE: &str = "Uso: dbine compare --source <lado> --target <lado> [opciones]
Compara dos esquemas: qué cambiar en el destino (--target) para que quede como el origen (--source).

Lados:
  conn:<conexión>[/<base>]                 una conexión guardada, por nombre o id
  snapshot:<archivo>                       un snapshot .dbine-schema.json
  folder:<carpeta>                         una carpeta de scripts del generador
  git:<proyecto>[@<revisión>]:<ruta>       un snapshot en el repositorio git de un proyecto, en una revisión (hash, rama, etiqueta o HEAD)

Opciones:
  --report <archivo.html|archivo.md>   escribe el reporte de diferencias
  --script <archivo.sql>               escribe el script que deja el destino como el origen
  --include-drops                      el script también borra lo que solo está en el destino
  --apply                              ejecuta el script en el destino (solo conn:)
  --atomic                             con --apply: todo o nada, donde el motor lo permite
  --yes-production                     con --apply: confirma un destino de producción
  --fail-on-diff                       sale con 1 si hay diferencias
  --ignore-case                        los nombres se comparan sin distinguir mayúsculas
  --ignore-schema                      empareja por nombre, sin el esquema
  --ignore-comments                    los comentarios no cuentan como diferencias
  --json                               la salida en JSON";

const HELP_SNAPSHOT: &str = "Uso: dbine snapshot --connection <conexión> --out <archivo> [opciones]
Guarda el esquema de una base (sin datos) en un archivo .dbine-schema.json.

Opciones:
  --connection <conexión>   la conexión guardada, por nombre o id
  --database <base>         la base; si no, la de la conexión
  --schema <esquema>        solo ese esquema (se puede repetir)
  --out <archivo>           el archivo del snapshot
  --json                    la salida en JSON";

const HELP_EXPORT: &str = "Uso: dbine export --connection <conexión> --query <sql|@archivo> --out <archivo|-> [opciones]
Exporta las filas de una consulta (solo lectura) a un archivo, o a la salida estándar con --out -.

Opciones:
  --connection <conexión>   la conexión guardada, por nombre o id
  --database <base>         la base; si no, la de la conexión
  --query <sql|@archivo>    la consulta, o @archivo para leerla de un archivo
  --out <archivo|->         el archivo, o - para la salida estándar
  --format <formato>        csv, csv-semicolon, csv-excel, tsv, json, jsonl, sql, xlsx o xml; si no, la extensión de --out (csv con -)
  --json                    el resumen en JSON (con --out -, en la salida de errores)";

const HELP_DOCS: &str = "Uso: dbine docs --connection <conexión> --out <archivo|carpeta> [opciones]
Documenta una base: tablas, columnas, objetos y comentarios, en el idioma de DBine.

Opciones:
  --connection <conexión>   la conexión guardada, por nombre o id
  --database <base>         la base; si no, la de la conexión
  --schema <esquema>        solo ese esquema (se puede repetir)
  --out <archivo|carpeta>   el archivo, o una carpeta donde crearlo
  --format <formato>        html o markdown; si no, la extensión de --out (html si no hay)
  --json                    la salida en JSON";

const HELP_RUN: &str = "Uso: dbine run --connection <conexión> --file <script|-> [opciones]
Ejecuta un script en una conexión guardada (con - lo lee de la entrada estándar). No muestra filas: muestra cuántas sentencias corrieron, las filas afectadas, los mensajes del servidor y las sentencias destructivas.

Opciones:
  --connection <conexión>   la conexión guardada, por nombre o id
  --database <base>         la base; si no, la de la conexión
  --file <script|->         el script
  --atomic                  todo o nada: en una transacción, donde el motor lo permite
  --yes-production          confirma un script que cambia algo en una conexión de producción
  --json                    la salida en JSON";

/// The help text of a command, or the root's.
pub(crate) fn help(topic: Option<&str>) -> &'static str {
    match topic {
        Some("compare") => HELP_COMPARE,
        Some("snapshot") => HELP_SNAPSHOT,
        Some("export") => HELP_EXPORT,
        Some("docs") => HELP_DOCS,
        Some("run") => HELP_RUN,
        _ => HELP_ROOT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn ok(a: &[&str]) -> Parsed {
        parse(&args(a)).unwrap_or_else(|e| panic!("{a:?}: {e}"))
    }

    fn err(a: &[&str]) -> String {
        match parse(&args(a)) {
            Ok(p) => panic!("{a:?} parsed: {p:?}"),
            Err(e) => {
                assert!(matches!(e, CommandError::BadRequest(_)), "{e:?}");
                e.to_string()
            }
        }
    }

    #[test]
    fn every_command_parses_with_its_flags() {
        let p = ok(&[
            "compare",
            "--source",
            "snapshot:a.dbine-schema.json",
            "--target=conn:Ventas/main",
            "--report",
            "r.md",
            "--script",
            "s.sql",
            "--include-drops",
            "--fail-on-diff",
            "--ignore-schema",
            "--json",
        ]);
        assert!(p.json);
        let Command::Compare(c) = p.command else {
            panic!("compare")
        };
        assert_eq!(
            c.source,
            SideArg::Snapshot {
                path: "a.dbine-schema.json".into()
            }
        );
        assert_eq!(
            c.target,
            SideArg::Conn {
                connection: "Ventas".into(),
                database: "main".into()
            }
        );
        assert_eq!(c.report.as_deref(), Some("r.md"));
        assert_eq!(c.script.as_deref(), Some("s.sql"));
        assert!(c.include_drops && c.fail_on_diff && !c.apply && !c.atomic && !c.yes_production);
        assert!(c.options.ignore_schema && !c.options.ignore_case && !c.options.ignore_comments);

        let p = ok(&[
            "compare",
            "--source=conn:a",
            "--target",
            "conn:b",
            "--apply",
            "--atomic",
            "--yes-production",
            "--ignore-case",
            "--ignore-comments",
        ]);
        assert!(!p.json);
        let Command::Compare(c) = p.command else {
            panic!("compare")
        };
        assert!(c.apply && c.atomic && c.yes_production);
        assert!(c.options.ignore_case && c.options.ignore_comments);

        for form in [
            args(&[
                "snapshot",
                "--connection",
                "v",
                "--database",
                "main",
                "--schema",
                "a",
                "--out",
                "x",
            ]),
            args(&[
                "snapshot",
                "--connection=v",
                "--database=main",
                "--schema=a",
                "--out=x",
            ]),
        ] {
            let Command::Snapshot(s) = parse(&form).unwrap().command else {
                panic!("snapshot")
            };
            assert_eq!(
                s,
                SnapshotCmd {
                    connection: "v".into(),
                    database: "main".into(),
                    schemas: vec!["a".into()],
                    out: "x".into()
                }
            );
        }

        for (form, query) in [
            (
                args(&[
                    "export",
                    "--connection",
                    "v",
                    "--query",
                    "SELECT 1",
                    "--out",
                    "-",
                    "--format",
                    "jsonl",
                ]),
                QueryText::Inline("SELECT 1".into()),
            ),
            (
                args(&[
                    "export",
                    "--connection=v",
                    "--query=@q.sql",
                    "--out=-",
                    "--format=jsonl",
                ]),
                QueryText::File("q.sql".into()),
            ),
        ] {
            let Command::Export(e) = parse(&form).unwrap().command else {
                panic!("export")
            };
            assert_eq!(
                e,
                ExportCmd {
                    connection: "v".into(),
                    database: String::new(),
                    query,
                    out: "-".into(),
                    format: Some(Format::JsonLines)
                }
            );
        }

        let Command::Docs(d) = ok(&[
            "docs",
            "--connection",
            "v",
            "--schema",
            "a",
            "--schema=b",
            "--out",
            "d",
            "--format",
            "markdown",
        ])
        .command
        else {
            panic!("docs")
        };
        assert_eq!(d.schemas, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(d.format, Some(DocFormat::Markdown));

        for form in [
            args(&[
                "run",
                "--connection",
                "v",
                "--file",
                "-",
                "--atomic",
                "--yes-production",
            ]),
            args(&[
                "run",
                "--connection=v",
                "--file=-",
                "--atomic",
                "--yes-production",
            ]),
        ] {
            let Command::Run(r) = parse(&form).unwrap().command else {
                panic!("run")
            };
            assert_eq!(
                r,
                RunCmd {
                    connection: "v".into(),
                    database: String::new(),
                    file: "-".into(),
                    atomic: true,
                    yes_production: true
                }
            );
        }

        // --json and --help anywhere after the command.
        assert!(ok(&["run", "--json", "--connection", "v", "--file", "x"]).json);
        assert!(matches!(
            ok(&["export", "--connection", "v", "--help"]).command,
            Command::Help { topic: Some(t) } if t == "export"
        ));
        assert!(matches!(ok(&["--version"]).command, Command::Version));
        assert!(matches!(ok(&["-V"]).command, Command::Version));
        assert!(matches!(
            ok(&["help", "run"]).command,
            Command::Help { topic: Some(t) } if t == "run"
        ));
        assert!(matches!(ok(&["-h"]).command, Command::Help { topic: None }));
    }

    #[test]
    fn sides_follow_the_point_7_forms() {
        let conn = |c: &str, d: &str| SideArg::Conn {
            connection: c.into(),
            database: d.into(),
        };
        assert_eq!(
            parse_side("conn:Prod / EU/sales").unwrap(),
            conn("Prod / EU", "sales")
        );
        assert_eq!(parse_side("conn:Ventas").unwrap(), conn("Ventas", ""));
        // A saved name may hold an `@`; a URL may not.
        assert_eq!(parse_side("conn:ana@prod").unwrap(), conn("ana@prod", ""));
        assert_eq!(
            parse_side("conn:ana@prod/main").unwrap(),
            conn("ana@prod", "main")
        );
        assert_eq!(parse_side("conn:a/b/").unwrap(), conn("a/b", ""));
        assert_eq!(
            parse_side(r"snapshot:C:\x\y.dbine-schema.json").unwrap(),
            SideArg::Snapshot {
                path: r"C:\x\y.dbine-schema.json".into()
            }
        );
        assert_eq!(
            parse_side("folder:./out").unwrap(),
            SideArg::Folder {
                path: "./out".into()
            }
        );
        let git = |p: &str, r: &str, f: &str| SideArg::Git {
            project: p.into(),
            rev: r.into(),
            path: f.into(),
        };
        assert_eq!(
            parse_side("git:repo@v1.2:db/model.dbine-schema.json").unwrap(),
            git("repo", "v1.2", "db/model.dbine-schema.json")
        );
        assert_eq!(
            parse_side("git:repo:db/x.dbine-schema.json").unwrap(),
            git("repo", "", "db/x.dbine-schema.json")
        );
        assert_eq!(
            parse_side("git:repo@main:db/a:b.dbine-schema.json").unwrap(),
            git("repo", "main", "db/a:b.dbine-schema.json")
        );
        // A rev that looks like an option is parsed as text (point 7 checks it).
        assert_eq!(
            parse_side("git:esquemas@--output=x:b.dbine-schema.json").unwrap(),
            git("esquemas", "--output=x", "b.dbine-schema.json")
        );
        for bad in [
            "mysql:x",
            "conn:",
            "git:repo@main",
            "git:repo",
            "git:@main:x",
            "git:repo@:x",
            "nothing",
            "conn:/db",
        ] {
            assert!(parse_side(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credentials_are_never_taken_or_echoed() {
        for a in [
            &[
                "run",
                "--connection",
                "c",
                "--file",
                "x.sql",
                "--password=hunter2",
            ][..],
            &[
                "run",
                "--pwd",
                "hunter2",
                "--connection",
                "c",
                "--file",
                "x.sql",
            ],
            &[
                "run",
                "--connection",
                "c",
                "--file",
                "x.sql",
                "-p",
                "hunter2",
            ],
            &["export", "--pass=hunter2", "--connection", "c"],
            &["--version", "--password", "hunter2"],
            &[
                "compare",
                "--source",
                "conn:postgres://ana:hunter2@db/x",
                "--target",
                "conn:b",
            ],
            &[
                "compare",
                "--source",
                "postgres://ana:hunter2@db/x",
                "--target",
                "conn:b",
            ],
            &[
                "compare",
                "--source",
                "conn:Server=db;User Id=sa;Password=hunter2",
                "--target",
                "conn:b",
            ],
            &[
                "compare",
                "--source",
                "conn:host=db password=hunter2",
                "--target",
                "conn:b",
            ],
        ] {
            let e = err(a);
            assert!(
                e.contains("contraseña")
                    || e.contains("cadena de conexión")
                    || e.contains("lado no válido"),
                "{a:?}: {e}"
            );
            assert!(!e.contains("hunter2"), "{a:?} echoed: {e}");
        }
        // A stray word is never repeated either.
        let e = err(&[
            "run",
            "--connection",
            "c",
            "--file",
            "x",
            "postgres://u:hunter2@h",
        ]);
        assert!(!e.contains("hunter2"), "{e}");
        // Nor the value of an unknown flag.
        let e = err(&[
            "run",
            "--secret=hunter2",
            "--connection",
            "c",
            "--file",
            "x",
        ]);
        assert!(e.contains("--secret") && !e.contains("hunter2"), "{e}");
    }

    #[test]
    fn usage_errors_name_the_problem() {
        assert!(err(&["compare", "--sorce", "conn:a", "--target", "conn:b"]).contains("«--sorce»"));
        assert!(err(&["export", "--connection", "c", "--query", "q", "--out"]).contains("--out"));
        assert!(err(&[
            "export",
            "--connection",
            "c",
            "--query",
            "q",
            "--out",
            "a",
            "--out",
            "b"
        ])
        .contains("--out"));
        assert!(err(&["compare", "--source", "conn:a"]).contains("--target"));
        assert!(
            err(&["compare", "--source", "conn:a", "--target", "conn:b", "--atomic"])
                .contains("--apply")
        );
        assert!(err(&[
            "compare",
            "--source",
            "conn:a",
            "--target",
            "conn:b",
            "--yes-production"
        ])
        .contains("--apply"));
        assert!(err(&[
            "export",
            "--connection",
            "c",
            "--query",
            "q",
            "--out",
            "-",
            "--yes-production"
        ])
        .contains("--yes-production"));
        for cmd in ["docs", "snapshot"] {
            assert!(
                err(&[cmd, "--connection", "c", "--out", "x", "--yes-production"])
                    .contains("--yes-production")
            );
        }
        assert!(
            err(&["run", "--connection", "c", "--file", "x", "--atomic=1"]).contains("--atomic")
        );
        assert!(err(&[
            "export",
            "--connection",
            "c",
            "--query",
            "q",
            "--out",
            "x",
            "--format",
            "parquet"
        ])
        .contains("--format"));
        assert!(
            err(&["compare", "--source", "mysql:x", "--target", "conn:b"]).contains("--source")
        );
        assert!(err(&["run", "--connection", "c"]).contains("--file"));
    }

    #[test]
    fn later_commands_are_listed() {
        assert!(matches!(
            ok(&["format", "--file", "x.sql"]).command,
            Command::Later { name: "format" }
        ));
        assert!(matches!(
            ok(&["datagen", "whatever", "--json"]),
            Parsed {
                command: Command::Later { name: "datagen" },
                json: true
            }
        ));
        let root = help(None);
        for word in [
            "format",
            "datagen",
            "Próximamente",
            "compare",
            "snapshot",
            "export",
            "docs",
            "run",
        ] {
            assert!(root.contains(word), "{word}");
        }
    }

    #[test]
    fn every_flag_is_in_its_help() {
        for (cmd, known) in [
            ("compare", COMPARE_FLAGS),
            ("snapshot", SNAPSHOT_FLAGS),
            ("export", EXPORT_FLAGS),
            ("docs", DOCS_FLAGS),
            ("run", RUN_FLAGS),
        ] {
            let text = help(Some(cmd));
            for f in known {
                assert!(
                    text.contains(&format!("--{} ", f.name)),
                    "{cmd} --{}",
                    f.name
                );
            }
            assert!(text.contains("--json"), "{cmd} --json");
        }
    }

    #[test]
    fn export_formats_are_the_exporters() {
        for (name, f) in [
            ("csv", Format::Csv),
            ("csv-semicolon", Format::CsvSemicolon),
            ("csv-excel", Format::CsvExcel),
            ("tsv", Format::Tsv),
            ("json", Format::Json),
            ("jsonl", Format::JsonLines),
            ("sql", Format::Sql),
            ("xlsx", Format::Xlsx),
            ("xml", Format::Xml),
        ] {
            assert_eq!(export_format(name), Some(f), "{name}");
        }
        assert_eq!(export_format("parquet"), None);
        assert_eq!(format_of_path("a.ndjson"), Some(Format::JsonLines));
        assert_eq!(format_of_path("A.XLSX"), Some(Format::Xlsx));
        assert_eq!(format_of_path("a.txt"), None);
        assert_eq!(format_of_path("-"), None);
    }

    #[test]
    fn mistyped_commands_say_the_closest() {
        let e = err(&["comapre", "--source", "conn:a"]);
        assert!(e.contains("«dbine compare»"), "{e}");
        assert!(err(&["exprot"]).contains("«dbine export»"));
        assert!(err(&["--json"]).contains("falta el comando"));
        assert!(err(&["--hlep"]).contains("«--hlep»"));
        assert!(!err(&["zzzzzzzz"]).contains("quisiste"));
        for w in ["comapre", "snap-shot", "Export"] {
            assert!(looks_like_command(w), "{w}");
        }
        for w in ["a.sqlite", "/tmp/x", "-x", "", "1abc", r"C:\x"] {
            assert!(!looks_like_command(w), "{w}");
        }
        assert!(lone_cli_flag("--json") && lone_cli_flag("--hlep") && lone_cli_flag("--verison"));
        assert!(!lone_cli_flag("--new-window") && !lone_cli_flag("--run-task"));
    }

    #[test]
    fn is_cli_words() {
        for w in [
            "compare",
            "snapshot",
            "export",
            "docs",
            "run",
            "format",
            "datagen",
            "help",
            "--help",
            "-h",
            "--version",
            "-V",
        ] {
            assert!(is_cli(w), "{w}");
        }
        for w in ["/tmp/x.sqlite", "--run-task", "", "Compare", "--json"] {
            assert!(!is_cli(w), "{w}");
        }
    }
}
