//! The forwards' processes on record (forwards.rs), so a DBine that crashed
//! doesn't leave a local port open into the customer's network: each
//! forward writes one small file in `<app data>/forwards/` when it starts
//! (who owns it, its PID and process group, its start time, the exact
//! program and arguments) and removes it when its process ends. At the next
//! start of the app or the CLI, an entry whose owner is gone is a leftover:
//! its process group is stopped only if that PID is still the same process
//! (same start time and the same program and arguments, so a reused PID is
//! never touched), and the entry goes either way.
//!
//! One file per forward (`<owner pid>-<pid>.json`): the app and the CLI may
//! run at once, and neither rewrites the other's entries. An entry of a
//! DBine that still runs is left alone.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where the entries go (`<app data>/forwards`): set once at start.
pub fn set_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// A forward's process as it was started.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Entry {
    /// The DBine process that started it, and when that one started.
    pub owner_pid: u32,
    pub owner_started: String,
    pub pid: u32,
    /// Its process group (the PID: it leads its own); 0 on Windows.
    pub pgid: i64,
    /// When it started, in a form that a clock or time zone change doesn't
    /// alter: the boot and the ticks since it on Linux, `ps`'s `lstart` in
    /// UTC on macOS, the creation date in UTC on Windows.
    pub started: String,
    pub program: String,
    pub args: Vec<String>,
}

/// A running process, as the system says it now.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub started: String,
    /// The command line (Unix) or the image path (Windows).
    pub command: String,
    pub pgid: i64,
}

/// What the system says of `pid`, or None if there's no such process.
#[cfg(unix)]
pub fn proc_info(pid: u32) -> Option<Proc> {
    fn ps(pid: u32, field: &str) -> Option<String> {
        let program = ["/bin/ps", "/usr/bin/ps"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .unwrap_or("ps");
        let out = std::process::Command::new(program)
            .args(["-ww", "-o", &format!("{field}="), "-p", &pid.to_string()])
            // `lstart` in one format whatever the user's locale and time
            // zone (they may change while DBine runs).
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    let started = linux_started(pid)?;
    #[cfg(not(target_os = "linux"))]
    let started = ps(pid, "lstart")?;
    let pgid = ps(pid, "pgid")?.parse().ok()?;
    let command = ps(pid, "args").unwrap_or_default();
    Some(Proc {
        started,
        command,
        pgid,
    })
}

/// When `pid` started: the boot's id and the clock ticks since that boot.
/// Not `ps`'s `lstart`: it adds the boot's time of day, which moves when the
/// system's clock is adjusted, so one process may show two start times.
#[cfg(target_os = "linux")]
fn linux_started(pid: u32) -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let ticks = start_ticks(&String::from_utf8_lossy(&stat))?;
    Some(format!("{}:{ticks}", boot.trim()))
}

/// `starttime` (field 22) of a `/proc/<pid>/stat` line. The program's name
/// (field 2) may hold spaces and parentheses: count from its last `)`.
#[cfg(any(target_os = "linux", test))]
pub fn start_ticks(stat: &str) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(windows)]
pub fn proc_info(pid: u32) -> Option<Proc> {
    use std::os::windows::process::CommandExt;
    if pid == 0 {
        return None;
    }
    let script = format!(
        "$p = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}'; if ($p) {{ $p.CreationDate.ToUniversalTime().ToString('o'); $p.ExecutablePath }}"
    );
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let out =
        std::process::Command::new(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .output()
            .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let started = lines.next()?.to_string();
    let command = lines.next().unwrap_or("").to_string();
    Some(Proc {
        started,
        command,
        pgid: 0,
    })
}

/// This DBine process and when it started (the owner of what it records).
fn me() -> &'static (u32, String) {
    static ME: OnceLock<(u32, String)> = OnceLock::new();
    ME.get_or_init(|| {
        let pid = std::process::id();
        (pid, proc_info(pid).map(|p| p.started).unwrap_or_default())
    })
}

/// The command line runs `program` with exactly `args` at its end: the
/// program's path, or its name first (`aws`), or an interpreter running it
/// (`python3 /…/aws …`).
pub fn command_matches(command: &str, program: &str, args: &[String]) -> bool {
    let command = command.trim();
    let tail = args.join(" ");
    if tail.is_empty() || !command.ends_with(&tail) {
        return false;
    }
    let head = command[..command.len() - tail.len()].trim_end();
    let name = Path::new(program).file_name().and_then(|n| n.to_str());
    head.ends_with(program)
        || head
            .split_whitespace()
            .last()
            .and_then(|w| Path::new(w).file_name().and_then(|n| n.to_str()))
            .is_some_and(|w| Some(w) == name)
}

/// The process now is the one the entry recorded (Unix: start time,
/// process group, program and arguments).
pub fn same_unix(e: &Entry, now: &Proc) -> bool {
    !e.started.is_empty()
        && now.started == e.started
        && now.pgid == e.pgid
        && command_matches(&now.command, &e.program, &e.args)
}

/// The same on Windows: start time and image path.
pub fn same_windows(e: &Entry, now: &Proc) -> bool {
    !e.started.is_empty()
        && now.started == e.started
        && now.command.eq_ignore_ascii_case(&e.program)
}

fn same(e: &Entry, now: &Proc) -> bool {
    if cfg!(windows) {
        same_windows(e, now)
    } else {
        same_unix(e, now)
    }
}

/// Record a forward's process just started; the file to remove when it ends.
pub fn record(dir: &Path, pid: u32, program: &str, args: &[String]) -> Option<PathBuf> {
    let now = proc_info(pid)?;
    let (owner_pid, owner_started) = me().clone();
    let entry = Entry {
        owner_pid,
        owner_started,
        pid,
        pgid: now.pgid,
        started: now.started,
        program: program.to_string(),
        args: args.to_vec(),
    };
    std::fs::create_dir_all(dir).ok()?;
    let file = dir.join(format!("{owner_pid}-{pid}.json"));
    let tmp = dir.join(format!(".{owner_pid}-{pid}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(&entry).ok()?).ok()?;
    std::fs::rename(&tmp, &file).ok()?;
    Some(file)
}

/// Its process ended: the entry goes.
pub fn remove(file: &Path) {
    let _ = std::fs::remove_file(file);
}

/// The owner still runs (same PID and start time).
fn owner_alive(e: &Entry) -> bool {
    if (e.owner_pid, e.owner_started.as_str()) == (me().0, me().1.as_str()) {
        return true;
    }
    proc_info(e.owner_pid)
        .is_some_and(|p| !e.owner_started.is_empty() && p.started == e.owner_started)
}

/// Stop the leftovers in `dir` (see the module's comment). Returns the PIDs
/// it stopped.
pub fn sweep(dir: &Path) -> Vec<u32> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut stopped = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        let name = item.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".tmp") {
            remove(&path);
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        let Some(entry) = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Entry>(&b).ok())
        else {
            remove(&path);
            continue;
        };
        if owner_alive(&entry) {
            continue;
        }
        match proc_info(entry.pid) {
            Some(now) if same(&entry, &now) => {
                tracing::warn!(
                    pid = entry.pid,
                    program = %entry.program,
                    "stopping a port forward left by a DBine that ended"
                );
                stop_group(&entry);
                stopped.push(entry.pid);
            }
            Some(_) => tracing::info!(
                pid = entry.pid,
                "a leftover port forward's PID is another process now: left alone"
            ),
            None => {}
        }
        remove(&path);
    }
    stopped
}

/// Stop a leftover's process group: politely, then for good.
#[cfg(unix)]
fn stop_group(e: &Entry) {
    let Ok(pgid) = u32::try_from(e.pgid) else {
        return;
    };
    if pgid <= 1 {
        return;
    }
    super::signal_group(pgid, super::SIGTERM);
    let until = std::time::Instant::now() + Duration::from_millis(1500);
    while std::time::Instant::now() < until {
        match proc_info(e.pid) {
            Some(now) if same(e, &now) => std::thread::sleep(Duration::from_millis(50)),
            _ => return,
        }
    }
    super::signal_group(pgid, super::SIGKILL);
}

#[cfg(windows)]
fn stop_group(e: &Entry) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &e.pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .status();
}

/// At start (app or CLI): where the entries go, and the leftovers of a
/// DBine that ended without stopping its forwards. `background`: the sweep
/// doesn't hold the start up.
pub fn init(dir: PathBuf, background: bool) {
    set_dir(dir.clone());
    if background {
        std::thread::spawn(move || {
            sweep(&dir);
        });
    } else {
        sweep(&dir);
    }
}
