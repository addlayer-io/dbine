use super::*;
use crate::mcp::{activity, McpRuntime};
use crate::state::AppState;
use dbine_core::StateStore;

const URL: &str = "http://127.0.0.1:27517/mcp";

/// A home of its own, removed at the end.
struct Home {
    dir: PathBuf,
    places: Places,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn home(tag: &str) -> Home {
    let dir = std::env::temp_dir().join(format!(
        "dbine-test-mcp-install-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let places = Places {
        home: dir.join("home"),
        app_data: dir.join("appdata"),
        codex: dir.join("home").join(".codex"),
    };
    std::fs::create_dir_all(&places.home).unwrap();
    Home { dir, places }
}

fn runtime() -> McpRuntime {
    McpRuntime::with_log(
        AppState::new(StateStore::open_in_memory().unwrap()),
        activity::ActivityLog::in_memory(),
    )
}

fn p(name: &str) -> PathBuf {
    PathBuf::from(name)
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// Whether this build's serde_json keeps keys in document order (the
/// app's does; a build without the drivers' features may not).
fn keeps_order() -> bool {
    let m: serde_json::Map<String, Value> = serde_json::from_str(r#"{"b":1,"a":2}"#).unwrap();
    m.keys().next().map(String::as_str) == Some("b")
}

#[test]
fn json_merge_into_a_missing_or_empty_file() {
    for t in [Target::Claude, Target::ClaudeDesktop, Target::Cursor] {
        for text in [None, Some(""), Some("  \n")] {
            let out = merged(t, &p("c.json"), text, URL, "dbine_abc").unwrap();
            let v = json_of(&out);
            assert_eq!(
                v["mcpServers"]["dbine"],
                json_entry(t, URL, "dbine_abc"),
                "{t:?}"
            );
            assert_eq!(v.as_object().unwrap().len(), 1);
            assert!(out.ends_with('\n'));
            let found = entry_in(t, &p("c.json"), &out).unwrap().unwrap();
            assert_eq!(
                found,
                Found {
                    url: URL.into(),
                    token: "dbine_abc".into(),
                    exact: true
                }
            );
        }
    }
    // The shapes the copy-and-paste snippets give.
    let v = json_of(&merged(Target::Cursor, &p("c.json"), None, URL, "t").unwrap());
    assert_eq!(
        v["mcpServers"]["dbine"],
        json!({ "url": URL, "headers": { "Authorization": "Bearer t" } })
    );
    let v = json_of(&merged(Target::ClaudeDesktop, &p("c.json"), None, URL, "t").unwrap());
    assert_eq!(
        v["mcpServers"]["dbine"],
        json!({
            "command": "npx",
            "args": ["-y", "mcp-remote", URL, "--header", "Authorization:${DBINE_AUTH}"],
            "env": { "DBINE_AUTH": "Bearer t" }
        })
    );
}

#[test]
fn json_merge_keeps_other_servers_and_keys() {
    let original = "{\n    \"theme\": \"dark\",\n    \"mcpServers\": {\n        \"zeta\": { \"command\": \"z\", \"args\": [\"1\"] },\n        \"alpha\": { \"url\": \"https://a\" }\n    },\n    \"numStartups\": 12\n}";
    let out = merged(Target::Cursor, &p("mcp.json"), Some(original), URL, "tok").unwrap();
    let v = json_of(&out);
    assert_eq!(v["theme"], "dark");
    assert_eq!(v["numStartups"], 12);
    assert_eq!(
        v["mcpServers"]["zeta"],
        json!({ "command": "z", "args": ["1"] })
    );
    assert_eq!(v["mcpServers"]["alpha"], json!({ "url": "https://a" }));
    assert_eq!(v["mcpServers"]["dbine"]["url"], URL);
    // Its indentation, and no newline at the end as before.
    assert!(out.contains("\n    \"theme\""), "{out}");
    assert!(!out.ends_with('\n'));
    if keeps_order() {
        let keys: Vec<&String> = v["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["zeta", "alpha", "dbine"]);
        assert!(out.find("theme").unwrap() < out.find("numStartups").unwrap());
    }
}

#[test]
fn json_merge_updates_dbines_entry_only() {
    let original = r#"{"mcpServers":{"dbine":{"url":"http://127.0.0.1:1111/mcp","headers":{"Authorization":"Bearer old"}},"other":{"url":"https://o"}}}"#;
    let found = entry_in(Target::Cursor, &p("m.json"), original)
        .unwrap()
        .unwrap();
    assert_eq!(found.url, "http://127.0.0.1:1111/mcp");
    assert_eq!(found.token, "old");
    let out = merged(Target::Cursor, &p("m.json"), Some(original), URL, "new").unwrap();
    let v = json_of(&out);
    assert_eq!(v["mcpServers"].as_object().unwrap().len(), 2);
    assert_eq!(v["mcpServers"]["other"], json!({ "url": "https://o" }));
    assert_eq!(
        v["mcpServers"]["dbine"],
        json_entry(Target::Cursor, URL, "new")
    );
    // An entry of another shape is found, and isn't exact.
    let odd = r#"{"mcpServers":{"dbine":{"url":"http://127.0.0.1:27517/mcp","headers":{"Authorization":"Bearer t"},"disabled":true}}}"#;
    assert!(
        !entry_in(Target::Cursor, &p("m.json"), odd)
            .unwrap()
            .unwrap()
            .exact
    );
}

#[test]
fn json_malformed_files_are_refused() {
    for bad in [
        "{ \"mcpServers\": ",
        "[1, 2]",
        "// comment\n{}",
        r#"{"mcpServers": []}"#,
    ] {
        assert!(
            merged(Target::Cursor, &p("m.json"), Some(bad), URL, "t").is_err(),
            "{bad}"
        );
        assert!(
            entry_in(Target::Cursor, &p("m.json"), bad).is_err(),
            "{bad}"
        );
        assert!(removed(Target::Cursor, &p("m.json"), bad).is_err(), "{bad}");
    }
    let e = merged(Target::Cursor, &p("/x/m.json"), Some("{"), URL, "t").unwrap_err();
    assert!(
        e.contains("/x/m.json") && e.contains("no lo modifica"),
        "{e}"
    );
}

#[test]
fn json_remove_takes_out_dbine_only() {
    let original = r#"{"a":1,"mcpServers":{"dbine":{"url":"u"},"other":{"url":"o"}}}"#;
    let out = removed(Target::Claude, &p("c.json"), original)
        .unwrap()
        .unwrap();
    let v = json_of(&out);
    assert_eq!(
        v,
        json!({ "a": 1, "mcpServers": { "other": { "url": "o" } } })
    );
    assert_eq!(removed(Target::Claude, &p("c.json"), &out).unwrap(), None);
    assert_eq!(
        removed(Target::Claude, &p("c.json"), r#"{"a":1}"#).unwrap(),
        None
    );
}

#[test]
fn toml_merge_into_a_missing_file() {
    let out = merged(Target::Codex, &p("config.toml"), None, URL, "dbine_abc").unwrap();
    assert_eq!(
        out,
        "[mcp_servers.dbine]\nurl = \"http://127.0.0.1:27517/mcp\"\nhttp_headers = { Authorization = \"Bearer dbine_abc\" }\n"
    );
    let found = entry_in(Target::Codex, &p("config.toml"), &out)
        .unwrap()
        .unwrap();
    assert!(found.exact);
    assert_eq!(
        (found.url.as_str(), found.token.as_str()),
        (URL, "dbine_abc")
    );
}

#[test]
fn toml_merge_keeps_comments_and_other_servers() {
    let original = "# my settings\nmodel = \"o3\"  # the default\n\n[mcp_servers.docs]\ncommand = \"npx\"\nargs = [\"-y\", \"docs-mcp\"]\n\n[profiles.fast]\nmodel = \"mini\"\n";
    let out = merged(Target::Codex, &p("config.toml"), Some(original), URL, "t1").unwrap();
    // Everything that was there is there, byte for byte; the entry joins
    // the other servers.
    for part in [
        "# my settings\nmodel = \"o3\"  # the default\n\n[mcp_servers.docs]\ncommand = \"npx\"\nargs = [\"-y\", \"docs-mcp\"]\n",
        "\n[profiles.fast]\nmodel = \"mini\"\n",
    ] {
        assert!(out.contains(part), "{out}");
    }
    assert!(
        out.find("[mcp_servers.dbine]").unwrap() < out.find("[profiles.fast]").unwrap(),
        "{out}"
    );
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(doc["mcp_servers"]["docs"]["command"].as_str(), Some("npx"));
    assert_eq!(doc["mcp_servers"]["dbine"]["url"].as_str(), Some(URL));
    assert_eq!(doc["profiles"]["fast"]["model"].as_str(), Some("mini"));
    assert!(
        entry_in(Target::Codex, &p("config.toml"), &out)
            .unwrap()
            .unwrap()
            .exact
    );
}

#[test]
fn toml_merge_updates_dbines_entry_in_its_place() {
    let original = "[mcp_servers.dbine]\nurl = \"http://127.0.0.1:1/mcp\"\nhttp_headers = { \"Authorization\" = \"Bearer old\" }\n\n[mcp_servers.other]\nurl = \"https://o\"\n";
    let found = entry_in(Target::Codex, &p("c.toml"), original)
        .unwrap()
        .unwrap();
    assert_eq!(
        (found.url.as_str(), found.token.as_str()),
        ("http://127.0.0.1:1/mcp", "old")
    );
    let out = merged(Target::Codex, &p("c.toml"), Some(original), URL, "new").unwrap();
    assert!(
        out.find("[mcp_servers.dbine]").unwrap() < out.find("[mcp_servers.other]").unwrap(),
        "{out}"
    );
    assert_eq!(out.matches("[mcp_servers.dbine]").count(), 1);
    assert!(out.contains("url = \"https://o\""));
    let found = entry_in(Target::Codex, &p("c.toml"), &out)
        .unwrap()
        .unwrap();
    assert_eq!(
        (found.url.as_str(), found.token.as_str(), found.exact),
        (URL, "new", true)
    );
    // An inline table of servers takes it inline.
    let inline = "mcp_servers = { other = { url = \"https://o\" } }\n";
    let out = merged(Target::Codex, &p("c.toml"), Some(inline), URL, "t").unwrap();
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(
        doc["mcp_servers"]["other"]["url"].as_str(),
        Some("https://o")
    );
    assert_eq!(doc["mcp_servers"]["dbine"]["url"].as_str(), Some(URL));
    // Extra keys make it not exact.
    let extra = "[mcp_servers.dbine]\nurl = \"http://127.0.0.1:27517/mcp\"\nhttp_headers = { Authorization = \"Bearer t\" }\nenabled = false\n";
    assert!(
        !entry_in(Target::Codex, &p("c.toml"), extra)
            .unwrap()
            .unwrap()
            .exact
    );
}

#[test]
fn toml_malformed_files_are_refused() {
    for bad in ["[mcp_servers\nurl = 1", "a = ", "mcp_servers = 3\n"] {
        assert!(
            merged(Target::Codex, &p("c.toml"), Some(bad), URL, "t").is_err(),
            "{bad}"
        );
        assert!(entry_in(Target::Codex, &p("c.toml"), bad).is_err(), "{bad}");
        assert!(removed(Target::Codex, &p("c.toml"), bad).is_err(), "{bad}");
    }
}

#[test]
fn toml_remove_takes_out_dbine_only() {
    let original = "# keep\nmodel = \"x\"\n\n# DBine's\n[mcp_servers.dbine]\nurl = \"u\"\n\n[mcp_servers.other]\nurl = \"o\" # mine\n";
    let out = removed(Target::Codex, &p("c.toml"), original)
        .unwrap()
        .unwrap();
    // The comment right above its header goes with the entry.
    assert_eq!(
        out,
        "# keep\nmodel = \"x\"\n\n[mcp_servers.other]\nurl = \"o\" # mine\n"
    );
    assert_eq!(removed(Target::Codex, &p("c.toml"), &out).unwrap(), None);
    assert_eq!(
        removed(Target::Codex, &p("c.toml"), "model = \"x\"\n").unwrap(),
        None
    );
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn write_backs_up_and_keeps_the_token_private() {
    let h = home("write");
    let file = h.places.home.join(".cursor").join("mcp.json");
    // A new file (and its folder), owner only.
    write(&file, "{}\n").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}\n");
    assert!(!file.with_file_name("mcp.json.bak").exists());
    #[cfg(unix)]
    assert_eq!(mode(&file), 0o600);
    // An existing one: the old text in .bak, the new one readable by its owner only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    write(&file, "{\"a\":1}\n").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"a\":1}\n");
    let bak = file.with_file_name("mcp.json.bak");
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), "{}\n");
    #[cfg(unix)]
    {
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&bak), 0o600);
    }
    // No temporary file is left.
    let left: Vec<_> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
}

#[cfg(unix)]
#[test]
fn write_follows_a_link() {
    let h = home("link");
    let real = h.dir.join("dotfiles").join("mcp.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "{}").unwrap();
    let link = h.places.home.join("mcp.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    write(&link, "{\"x\":1}").unwrap();
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "{\"x\":1}");
}

#[test]
fn setup_states() {
    let h = home("states");
    let rt = runtime();
    let inner = &rt.inner;
    let state = |t| setup_of(inner, &h.places, t, URL).state;
    // Nothing on this computer.
    for t in TARGETS {
        assert_eq!(state(t), SetupState::NotDetected, "{t:?}");
    }
    // Its folder: installed, without DBine.
    std::fs::create_dir_all(h.places.home.join(".cursor")).unwrap();
    std::fs::create_dir_all(&h.places.codex).unwrap();
    std::fs::create_dir_all(h.places.app_data.join("Claude")).unwrap();
    std::fs::write(h.places.file(Target::Claude), "{\"numStartups\": 3}").unwrap();
    for t in TARGETS {
        assert_eq!(state(t), SetupState::NotInstalled, "{t:?}");
    }
    // Installed with a token of a DBine client: up to date, and whose it is.
    let (_, token) = inner.create_client("mine").unwrap();
    for t in TARGETS {
        let path = h.places.file(t);
        let text = read(&path).unwrap();
        write(
            &path,
            &merged(t, &path, text.as_deref(), URL, &token).unwrap(),
        )
        .unwrap();
        let s = setup_of(inner, &h.places, t, URL);
        assert_eq!(
            (s.state, s.client.as_deref()),
            (SetupState::Installed, Some("mine")),
            "{t:?}"
        );
        // Another port: outdated.
        assert_eq!(
            setup_of(inner, &h.places, t, "http://127.0.0.1:9999/mcp").state,
            SetupState::Outdated
        );
    }
    // A token no client has (revoked): outdated.
    let path = h.places.file(Target::Cursor);
    write(
        &path,
        &merged(Target::Cursor, &path, None, URL, "dbine_gone").unwrap(),
    )
    .unwrap();
    let s = setup_of(inner, &h.places, Target::Cursor, URL);
    assert_eq!((s.state, s.client), (SetupState::Outdated, None));
    // A file that can't be read: malformed, with why.
    std::fs::write(h.places.file(Target::Codex), "[broken").unwrap();
    let s = setup_of(inner, &h.places, Target::Codex, URL);
    assert_eq!(s.state, SetupState::Malformed);
    assert!(s.error.unwrap().contains("config.toml"));
}

#[test]
fn install_creates_a_client_once_and_refuses_bad_files() {
    let h = home("install");
    let rt = runtime();
    let inner = &rt.inner;
    std::fs::create_dir_all(h.places.home.join(".cursor")).unwrap();
    // No token: a new client named after the app.
    let pv = preview(inner, &h.places, Target::Cursor, URL, None, false).unwrap();
    assert_eq!(pv.action, "create");
    assert_eq!(pv.new_client.as_deref(), Some("Cursor"));
    assert!(pv.content.contains("dbine_…") && pv.content.contains(URL));
    assert_eq!(
        load_clients(&inner.state).len(),
        0,
        "a preview creates nothing"
    );
    let created = install_file(inner, &h.places, Target::Cursor, URL, None).unwrap();
    assert_eq!(created.as_deref(), Some("Cursor"));
    assert_eq!(
        setup_of(inner, &h.places, Target::Cursor, URL).state,
        SetupState::Installed
    );
    // Again (the port changed): the file's token is kept, no new client.
    let other = "http://127.0.0.1:30000/mcp";
    let pv = preview(inner, &h.places, Target::Cursor, other, None, false).unwrap();
    assert_eq!(
        (pv.action, pv.new_client.as_deref(), pv.client.as_deref()),
        ("update", None, Some("Cursor"))
    );
    assert!(
        !pv.content.contains(&{
            let text = std::fs::read_to_string(h.places.file(Target::Cursor)).unwrap();
            entry_in(Target::Cursor, &p("x"), &text)
                .unwrap()
                .unwrap()
                .token
        }),
        "the preview never shows the whole token"
    );
    assert_eq!(
        install_file(inner, &h.places, Target::Cursor, other, None).unwrap(),
        None
    );
    assert_eq!(load_clients(&inner.state).len(), 1);
    assert_eq!(
        setup_of(inner, &h.places, Target::Cursor, other).state,
        SetupState::Installed
    );
    // Codex next: "Codex", and a second new client for Claude Code named apart.
    inner.create_client("Claude Code").unwrap();
    assert_eq!(
        install_file(inner, &h.places, Target::Claude, URL, None)
            .unwrap()
            .as_deref(),
        Some("Claude Code (2)")
    );
    // A token given must be a DBine client's.
    assert!(install_file(inner, &h.places, Target::Codex, URL, Some("dbine_nobody")).is_err());
    let (_, given) = inner.create_client("given").unwrap();
    assert_eq!(
        install_file(inner, &h.places, Target::Codex, URL, Some(&given)).unwrap(),
        None
    );
    assert_eq!(
        setup_of(inner, &h.places, Target::Codex, URL)
            .client
            .as_deref(),
        Some("given")
    );
    // A malformed file: not written, no client created.
    let desktop = h.places.file(Target::ClaudeDesktop);
    std::fs::create_dir_all(desktop.parent().unwrap()).unwrap();
    std::fs::write(&desktop, "{ nope").unwrap();
    let before = load_clients(&inner.state).len();
    assert!(install_file(inner, &h.places, Target::ClaudeDesktop, URL, None).is_err());
    assert!(preview(inner, &h.places, Target::ClaudeDesktop, URL, None, false).is_err());
    assert_eq!(std::fs::read_to_string(&desktop).unwrap(), "{ nope");
    assert!(!desktop
        .with_file_name("claude_desktop_config.json.bak")
        .exists());
    assert_eq!(load_clients(&inner.state).len(), before);
    // Remove: only the entry.
    assert!(remove_file(&h.places, Target::Cursor).unwrap());
    let v = json_of(&std::fs::read_to_string(h.places.file(Target::Cursor)).unwrap());
    assert_eq!(v, json!({ "mcpServers": {} }));
    assert!(!remove_file(&h.places, Target::Cursor).unwrap());
    assert_eq!(
        setup_of(inner, &h.places, Target::Cursor, URL).state,
        SetupState::NotInstalled
    );
}

/// Claude Code through its CLI: a stand-in `claude` that records its
/// arguments.
#[cfg(unix)]
#[tokio::test]
async fn install_with_claude_codes_cli() {
    use std::os::unix::fs::PermissionsExt;
    let h = home("cli");
    let rt = runtime();
    let log = h.dir.join("calls.txt");
    let bin = h.dir.join("claude");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\necho -- >> '{}'\n[ \"$2\" = remove ] && exit 1\nexit 0\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cli = Cli { bin, path: None };
    let created = install_cli(&rt.inner, &h.places, &cli, URL, None)
        .await
        .unwrap();
    assert_eq!(created.as_deref(), Some("Claude Code"));
    let calls = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<Vec<&str>> = calls
        .split("--\n")
        .filter(|c| !c.is_empty())
        .map(|c| c.lines().collect())
        .collect();
    assert_eq!(calls[0], ["mcp", "remove", "--scope", "user", "dbine"]);
    assert_eq!(
        &calls[1][..8],
        [
            "mcp",
            "add",
            "--scope",
            "user",
            "--transport",
            "http",
            "dbine",
            URL
        ]
    );
    assert_eq!(calls[1][8], "--header");
    let token = calls[1][9].strip_prefix("Authorization: Bearer ").unwrap();
    assert_eq!(owner(&rt.inner, token).as_deref(), Some("Claude Code"));
    // A failing remove is an error to the caller (who checks the file).
    assert!(remove_cli(&cli).await.is_err());
}
