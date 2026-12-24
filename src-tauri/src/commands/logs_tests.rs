use super::*;

/// A folder of its own under the system's temp dir, removed when dropped.
struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("dbine-logs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn line(i: usize, level: &str) -> String {
    format!(
        "2026-12-24T10:00:{:02}.{i:06}Z {level:>5} dbine_lib::sync: message number {i}\n",
        i % 60
    )
}

/// Every page read backwards from the tail until the start of the file.
fn all_pages(path: &Path, max: u64) -> Vec<LogPage> {
    let mut pages = vec![page_before(path, None, max).unwrap()];
    while pages.last().unwrap().start > 0 {
        let before = pages.last().unwrap().start;
        let p = page_before(path, Some(before), max).unwrap();
        assert!(p.start < before, "no progress at {before}");
        pages.push(p);
    }
    pages
}

#[test]
fn parses_level_timestamp_and_target() {
    let h =
        parse_header("2026-12-19T00:38:45.734433Z  WARN dbine_lib::sync: sync failed error=x: y")
            .unwrap();
    assert_eq!(h.ts, "2026-12-19T00:38:45.734433Z");
    assert_eq!(h.level, "warn");
    assert_eq!(h.target.as_deref(), Some("dbine_lib::sync"));
    assert_eq!(h.message, "sync failed error=x: y");

    for (lvl, want) in [
        ("ERROR", "error"),
        (" INFO", "info"),
        ("DEBUG", "debug"),
        ("TRACE", "trace"),
    ] {
        let h = parse_header(&format!("2026-12-19T00:38:45.7Z {lvl} t: m")).unwrap();
        assert_eq!(h.level, want);
    }

    // A target with no `::`: not taken for a span.
    let h = parse_header("2026-12-19T00:38:45.7Z ERROR ui: TypeError: x is undefined").unwrap();
    assert_eq!(h.target.as_deref(), Some("ui"));
    assert_eq!(h.message, "TypeError: x is undefined");

    // tracing's spans before the target.
    let h = parse_header(
        "2026-12-19T00:38:45.7Z  INFO endpoint{id=50a5}:relay-actor:active-relay{url=https://r.example./}:connected: iroh::magicsock: hello: there",
    )
    .unwrap();
    assert_eq!(h.target.as_deref(), Some("iroh::magicsock"));
    assert_eq!(h.message, "hello: there");

    // The panic hook's raw line.
    let h =
        parse_header("2026-09-28T18:21:24.690Z [PANIC] panicked at src-tauri/src/lib.rs:225:56:")
            .unwrap();
    assert_eq!(h.level, "error");
    assert_eq!(h.target.as_deref(), Some("panic"));
    assert_eq!(h.message, "panicked at src-tauri/src/lib.rs:225:56:");

    assert!(parse_header("there is no reactor running").is_none());
    assert!(parse_header("   at dbine::x (src/a.rs:1)").is_none());
    assert!(parse_header("2026-12-19 not a header").is_none());
}

#[test]
fn source_is_app_ui_or_the_driver_package() {
    let e = group(
        b"2026-12-19T00:00:00Z  INFO dbine_plugin: [dbine-driver-oracle] ORA warning\n\
          2026-12-19T00:00:01Z ERROR ui: boom\n\
          2026-12-19T00:00:02Z  INFO dbine_lib::link: ok",
        0,
    );
    let sources: Vec<_> = e.iter().map(|e| e.source.as_str()).collect();
    assert_eq!(sources, ["driver:dbine-driver-oracle", "ui", "app"]);
}

#[test]
fn lines_without_a_header_stay_with_the_entry_above() {
    let text = "2026-09-28T18:21:24.690Z [PANIC] panicked at src/lib.rs:1:1:\n\
                there is no reactor running\n\
                \x20  0: backtrace\r\n\
                2026-09-28T18:21:25.000Z  INFO dbine_lib: next\n";
    let e = group(text.trim_end().as_bytes(), 100);
    assert_eq!(e.len(), 2);
    assert_eq!(e[0].offset, 100);
    assert_eq!(e[0].level.as_deref(), Some("error"));
    assert_eq!(
        e[0].raw,
        "2026-09-28T18:21:24.690Z [PANIC] panicked at src/lib.rs:1:1:\nthere is no reactor running\n   0: backtrace"
    );
    assert_eq!(e[1].message, "next");
    assert_eq!(
        e[1].offset,
        100 + text.find("2026-09-28T18:21:25").unwrap() as u64
    );

    // At the top of a buffer: a headless entry (it continues one above).
    let e = group(
        b"   at frame 2\n   at frame 3\n2026-09-28T18:21:25Z  INFO t: m",
        0,
    );
    assert_eq!(e.len(), 2);
    assert_eq!(e[0].level, None);
    assert_eq!(e[0].raw, "   at frame 2\n   at frame 3");
}

#[test]
fn pages_backwards_cover_every_entry_once_across_chunk_boundaries() {
    let dir = Dir::new("pages");
    let mut text = String::new();
    for i in 0..400 {
        text.push_str(&line(i, if i % 7 == 0 { "ERROR" } else { "INFO" }));
        // Multi-line entries that straddle page boundaries.
        if i % 13 == 0 {
            text.push_str("stack line one\n    stack line two\n");
        }
    }
    let path = dir.write("app.log.2026-12-24", &text);
    // Several page sizes, so the boundaries fall on every kind of byte.
    for max in [97u64, 256, 1000, 4096, 1 << 20] {
        let pages = all_pages(&path, max);
        // Chronological again: the oldest page first.
        let entries: Vec<&LogEntry> = pages.iter().rev().flat_map(|p| p.entries.iter()).collect();
        let rebuilt: String = entries.iter().map(|e| format!("{}\n", e.raw)).collect();
        assert_eq!(rebuilt, text, "page size {max}");
        // A page holds a whole entry: none is cut in two.
        if max >= 256 {
            assert_eq!(entries.len(), 400, "page size {max}");
            assert!(entries.iter().all(|e| e.level.is_some()), "page size {max}");
        }
        // Each page ends where the next newer one starts.
        for w in pages.windows(2) {
            assert_eq!(w[1].end, w[0].start, "page size {max}");
        }
        assert_eq!(pages[0].end, text.len() as u64);
        for e in &entries {
            assert!(text[e.offset as usize..].starts_with(&e.raw));
        }
    }
}

#[test]
fn a_page_that_starts_exactly_on_a_line_keeps_that_line() {
    let dir = Dir::new("exact");
    let (a, b) = (line(1, " INFO"), line(2, " WARN"));
    assert_eq!(a.len(), b.len());
    let path = dir.write("app.log", &format!("{a}{b}"));
    let p = page_before(&path, None, b.len() as u64).unwrap();
    assert_eq!(p.start, a.len() as u64);
    assert_eq!(p.entries.len(), 1);
    assert_eq!(format!("{}\n", p.entries[0].raw), b);
    let older = page_before(&path, Some(p.start), b.len() as u64).unwrap();
    assert_eq!((older.start, older.entries.len()), (0, 1));
    assert_eq!(format!("{}\n", older.entries[0].raw), a);
}

#[test]
fn a_trace_longer_than_a_page_still_advances() {
    let dir = Dir::new("longtrace");
    let mut text = line(0, "ERROR");
    for i in 0..50 {
        text.push_str(&format!("   {i}: some::deep::frame at src/x.rs:{i}\n"));
    }
    text.push_str(&line(1, " INFO"));
    let path = dir.write("app.log", &text);
    let pages = all_pages(&path, 120);
    let entries: Vec<&LogEntry> = pages.iter().rev().flat_map(|p| p.entries.iter()).collect();
    let rebuilt: String = entries.iter().map(|e| format!("{}\n", e.raw)).collect();
    assert_eq!(rebuilt, text);
    // The headless pieces are the trace's: the UI joins them to the entry above.
    assert!(entries.iter().filter(|e| e.level.is_none()).count() > 1);
}

#[test]
fn the_tail_leaves_a_half_written_line_for_follow_mode() {
    let dir = Dir::new("tail");
    let done = format!("{}{}", line(0, " INFO"), line(1, " WARN"));
    let path = dir.write("app.log.x", &format!("{done}2026-12-24T10:00:02Z  INF"));
    let p = page_before(&path, None, 1 << 20).unwrap();
    assert_eq!(p.entries.len(), 2);
    assert_eq!(p.end, done.len() as u64);

    // Nothing complete yet after `end`.
    let f = page_after(&path, p.end, 1 << 20).unwrap();
    assert!(f.entries.is_empty());
    assert_eq!(f.end, p.end);

    // The line finished, a continuation and a new entry appended.
    let more = "O t: m\n  continued\n2026-12-24T10:00:03Z ERROR t: bad\n";
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(more.as_bytes())
        .unwrap();
    let f = page_after(&path, p.end, 1 << 20).unwrap();
    assert_eq!(f.entries.len(), 2);
    assert_eq!(
        f.entries[0].raw,
        "2026-12-24T10:00:02Z  INFO t: m\n  continued"
    );
    assert_eq!(f.entries[1].level.as_deref(), Some("error"));
    assert_eq!(f.end, std::fs::metadata(&path).unwrap().len());

    // Follow polls a little at a time.
    let f = page_after(&path, p.end, 40).unwrap();
    assert_eq!(f.entries.len(), 1);
    assert!(f.end <= p.end + 40);

    // A file shorter than the offset: read the tail again.
    let f = page_after(&path, 1 << 30, 1 << 20).unwrap();
    assert!(f.reset);
    let f = page_before(&path, Some(1 << 30), 1 << 20).unwrap();
    assert!(f.reset);
}

#[test]
fn only_plain_files_inside_the_folder_are_read() {
    let root = Dir::new("resolve");
    let logs = root.0.join("logs");
    std::fs::create_dir_all(logs.join("sub")).unwrap();
    std::fs::write(logs.join("app.log.2026-12-24"), "x\n").unwrap();
    std::fs::write(logs.join("sub/inner.log"), "x\n").unwrap();
    let outside = root.write("secret.txt", "not a log\n");

    assert!(resolve(&logs, "app.log.2026-12-24").is_ok());
    for bad in [
        "",
        ".",
        "..",
        "../secret.txt",
        "sub/inner.log",
        "sub",
        "missing.log",
        outside.to_str().unwrap(),
        "app.log.2026-12-24/../../secret.txt",
        "..\\secret.txt",
        "a\0b",
    ] {
        assert!(resolve(&logs, bad).is_err(), "accepted {bad:?}");
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, logs.join("link.log")).unwrap();
        std::os::unix::fs::symlink(
            logs.join("app.log.2026-12-24"),
            logs.join("inside-link.log"),
        )
        .unwrap();
        assert!(resolve(&logs, "link.log").is_err());
        assert!(resolve(&logs, "inside-link.log").is_err());
        // Nor are links listed.
        let names: Vec<String> = list(&logs).unwrap().into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["app.log.2026-12-24"]);
    }
}

#[test]
fn list_puts_the_file_written_last_first() {
    let dir = Dir::new("list");
    let old = dir.write("app.log.2026-12-22", "a\n");
    dir.write("app.log.2026-12-24", "bb\n");
    dir.write(".hidden", "c\n");
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(t)
        .unwrap();
    let files = list(&dir.0).unwrap();
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["app.log.2026-12-24", "app.log.2026-12-22"]);
    assert!(files[0].current && !files[1].current);
    assert_eq!(files[0].size, 3);
}

#[test]
fn export_all_zips_every_file_whole() {
    let dir = Dir::new("zip");
    let big: String = (0..5000).map(|i| line(i, " INFO")).collect();
    dir.write("app.log.2026-12-24", &big);
    dir.write("app.log", "2026-09-28T18:21:24.690Z [PANIC] x\n");
    let out = Dir::new("zip-out");
    let dest = out.0.join("logs.zip");
    zip_all(&dir.0, &dest).unwrap();
    let mut z = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
    assert_eq!(z.len(), 2);
    let mut s = String::new();
    z.by_name("app.log.2026-12-24")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, big);

    // Saved inside the folder: the zip isn't put in itself.
    let inside = dir.0.join("all.zip");
    zip_all(&dir.0, &inside).unwrap();
    let z = zip::ZipArchive::new(std::fs::File::open(&inside).unwrap()).unwrap();
    assert_eq!(z.len(), 2);
}
