//! The app side: a driver host as a child process (or, through a [`Dialer`],
//! a host somewhere else: DBine Enterprise's gateway), and `RemoteDriver` /
//! `RemoteSession`, which implement the driver contract by forwarding each
//! call to it. The rest of the app can't tell them from a built-in driver.

use crate::proto::{
    read_frame, write_frame, Call, DriverMeta, FromHost, Hello, Ready, Reply, ToHost, WireError,
    BATCH_WINDOW, PROTOCOL,
};
use dbine_driver::serde_static::intern;
use dbine_driver::transfer::{
    self, BatchSinkRef, BatchSource, BucketSum, CloneScript, CopySpec, DeltaResult, DeltaSpec,
    LoadSpec, ReadSpec, RowBatch, TransferColumn,
};
use dbine_driver::{
    async_trait, Capabilities, ColumnFilter, ColumnInfo, ConnectionConfig, CreateTemplate,
    DbObject, DdlParts, DesignerSpec, Driver, DriverInfo, Error, KeyPage, KeyScan, KeySearch,
    MessageSinkRef, MonitorSnapshot, ObjectRef, ProfiledStatement, ProfilerOptions,
    ProfilerStarted, ProgressSinkRef, QueryOutcome, Result, RowChange, RowSinkRef, Session,
    SortKey, SyncScript, TableChange, TableSchema,
};
use std::collections::HashMap;
use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

enum Waiter {
    Async(tokio::sync::oneshot::Sender<Result<Reply>>),
    Blocking(std::sync::mpsc::Sender<Result<Reply>>),
}

impl Waiter {
    fn send(self, r: Result<Reply>) {
        match self {
            Waiter::Async(tx) => {
                let _ = tx.send(r);
            }
            Waiter::Blocking(tx) => {
                let _ = tx.send(r);
            }
        }
    }
}

/// Where a run's streamed rows go (the app's export / migration sink).
#[derive(Clone)]
struct SinkTarget {
    sink: RowSinkRef,
    /// Result sets before this run's first one.
    base: usize,
    error: Arc<Mutex<Option<String>>>,
}

/// Where a `live` run's messages and ended statements go.
#[derive(Clone, Default)]
struct Live {
    messages: Option<MessageSinkRef>,
    progress: Option<ProgressSinkRef>,
}

struct Pending {
    waiter: Waiter,
    sink: Option<SinkTarget>,
    live: Option<Live>,
    /// A transfer call's events, for the task that made the call.
    events: Option<tokio::sync::mpsc::UnboundedSender<Event>>,
}

/// What a transfer call receives while it runs.
enum Event {
    Begin(Vec<TransferColumn>),
    Batch(RowBatch),
    Ack,
    Committed(u64),
}

/// A running driver host.
pub struct Host {
    package: String,
    /// What the host said it is (`Ready.version`: its driver id).
    version: String,
    stdin: Mutex<Box<dyn std::io::Write + Send>>,
    pending: Mutex<HashMap<u64, Pending>>,
    next: AtomicU64,
    alive: AtomicBool,
    /// The host's process; None for a dialed host (its stream ends with it).
    child: Mutex<Option<Child>>,
    /// The thread that reads the host's frames, where its runs' row sinks
    /// run: a synchronous call made there would wait for a reply that only
    /// this thread can read.
    reader: std::sync::OnceLock<std::thread::ThreadId>,
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Ok(mut c) = self.child.lock() {
            if let Some(c) = c.as_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

/// Opens the frame stream to a host that runs somewhere else (DBine
/// Enterprise's gateway): what the host writes comes out of the reader, what
/// is written goes to it, in the same length-prefixed frames as a child's
/// stdin and stdout.
#[async_trait]
pub trait Dialer: Send + Sync {
    async fn dial(
        &self,
        package: &str,
    ) -> Result<(
        Box<dyn std::io::Write + Send>,
        Box<dyn std::io::Read + Send>,
    )>;
}

fn dead(package: &str) -> Error {
    Error::Connect(format!("el driver «{package}» se cerró inesperadamente (el detalle está en el log de DBine); volvé a conectar"))
}

/// How long a host may take to say it's ready.
const HANDSHAKE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a spawn waits for a busy executable (see [`spawn_when_free`]).
const BUSY_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// `cmd.spawn()`, tried again for a moment while the executable is busy
/// (ETXTBSY, on Linux). A file can't be executed while a process has it
/// open for writing, and a child that another thread of this process forks
/// inherits every descriptor open at that moment until it execs: a host
/// just written (the updater's download, a test's script) is busy for the
/// few milliseconds any other spawn takes. That's not a broken host.
fn spawn_when_free(cmd: &mut Command) -> std::io::Result<Child> {
    let until = std::time::Instant::now() + BUSY_FOR;
    let mut pause = std::time::Duration::from_millis(5);
    loop {
        match cmd.spawn() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() + pause < until =>
            {
                std::thread::sleep(pause);
                pause = (pause * 2).min(std::time::Duration::from_millis(200));
            }
            r => return r,
        }
    }
}

/// Why a host didn't start.
enum SpawnError {
    /// The host itself is broken (it exits or stays silent before greeting,
    /// speaks another protocol or says it's another version): another
    /// version of the driver may work. The reason, for the log and the
    /// settings page, and the error for the user.
    Bad(String, Error),
    /// It couldn't be started (permissions, the antivirus): another version
    /// would fare the same.
    Other(Error),
}

impl SpawnError {
    fn into_error(self) -> Error {
        match self {
            SpawnError::Bad(_, e) | SpawnError::Other(e) => e,
        }
    }
}

impl Host {
    /// Start `exe` (the host of `package`) and greet it. Blocking: call it
    /// off the async runtime.
    pub fn spawn(
        package: &str,
        exe: &std::path::Path,
        args: &[String],
        components_dir: Option<PathBuf>,
    ) -> Result<Arc<Host>> {
        Host::launch(package, exe, args, components_dir, None).map_err(SpawnError::into_error)
    }

    /// [`Host::spawn`], refusing a host that doesn't say it's `expect`.
    fn launch(
        package: &str,
        exe: &std::path::Path,
        args: &[String],
        components_dir: Option<PathBuf>,
        expect: Option<&str>,
    ) -> std::result::Result<Arc<Host>, SpawnError> {
        let mut cmd = Command::new(exe);
        cmd.args(args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console window per driver.
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = spawn_when_free(&mut cmd).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                SpawnError::Other(Error::Connect(format!(
                    "no se pudo iniciar el driver «{package}»: el sistema o el antivirus lo bloqueó ({e}). Permití {} y volvé a conectar.",
                    exe.display()
                )))
            } else {
                SpawnError::Bad(format!("no arrancó: {e}"), Error::Connect(format!("no se pudo iniciar el driver «{package}»: {e}")))
            }
        })?;
        let fail = |child: &mut Child, reason: String| {
            let _ = child.kill();
            let _ = child.wait();
            SpawnError::Bad(reason.clone(), Error::Connect(format!("el driver «{package}» no arrancó bien ({reason}); el detalle está en el log de DBine")))
        };
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(fail(&mut child, "sin entrada o salida".into()));
        };

        let log_pkg = package.to_string();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(std::result::Result::ok)
            {
                tracing::info!(target: "dbine_plugin", "[{log_pkg}] {line}");
            }
        });

        let mut writer = BufWriter::new(stdin);
        let hello = Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            components_dir: components_dir.map(|d| d.display().to_string()),
        };
        if write_frame(&mut writer, &hello).is_err() {
            return Err(fail(&mut child, "se cerró antes de estar listo".into()));
        }
        // The greeting on a thread of its own, so a host that never answers
        // doesn't hang the connection.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let ready: Option<Ready> = read_frame(&mut reader).ok().flatten();
            let _ = tx.send((reader, ready));
        });
        let (reader, ready) = match rx.recv_timeout(HANDSHAKE) {
            Ok((reader, Some(ready))) => (reader, ready),
            Ok((_, None)) => {
                let status = child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                return Err(fail(
                    &mut child,
                    format!("se cerró antes de estar listo{status}"),
                ));
            }
            Err(_) => {
                return Err(fail(
                    &mut child,
                    format!("no respondió en {} s", HANDSHAKE.as_secs()),
                ))
            }
        };
        if ready.protocol != PROTOCOL {
            let reason = format!(
                "habla el protocolo {} y esta versión de DBine el {PROTOCOL}",
                ready.protocol
            );
            let _ = child.kill();
            let _ = child.wait();
            return Err(SpawnError::Bad(
                reason,
                Error::Connect(format!(
                    "el driver «{package}» ({}) habla el protocolo {} y esta versión de DBine el {PROTOCOL}",
                    ready.version, ready.protocol
                )),
            ));
        }
        if let Some(expect) = expect.filter(|e| *e != ready.version) {
            return Err(fail(
                &mut child,
                format!(
                    "dice ser la versión {} y se esperaba la {expect}",
                    ready.version
                ),
            ));
        }
        tracing::info!(target: "dbine_plugin", "driver «{package}» {} listo", ready.version);
        Ok(Host::attach(
            package,
            &ready.version,
            writer,
            reader,
            Some(child),
        ))
    }

    /// Greets a dialed host over its stream. Blocking: call it off the async
    /// runtime.
    fn greet(
        package: &str,
        mut writer: Box<dyn std::io::Write + Send>,
        reader: Box<dyn std::io::Read + Send>,
    ) -> Result<Arc<Host>> {
        let hello = Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            components_dir: None,
        };
        write_frame(&mut writer, &hello)
            .map_err(|e| Error::Connect(format!("no se pudo abrir el driver «{package}»: {e}")))?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = reader;
            let ready: Option<Ready> = read_frame(&mut reader).ok().flatten();
            let _ = tx.send((reader, ready));
        });
        let (reader, ready) = match rx.recv_timeout(HANDSHAKE * 3) {
            Ok((reader, Some(ready))) => (reader, ready),
            Ok((_, None)) => {
                return Err(Error::Connect(format!(
                    "el driver «{package}» no está disponible del otro lado"
                )))
            }
            Err(_) => {
                return Err(Error::Connect(format!(
                    "el driver «{package}» no respondió en {} s",
                    (HANDSHAKE * 3).as_secs()
                )))
            }
        };
        if ready.protocol != PROTOCOL {
            return Err(Error::Connect(format!(
                "el driver «{package}» ({}) habla el protocolo {} y esta versión de DBine el {PROTOCOL}",
                ready.version, ready.protocol
            )));
        }
        tracing::info!(target: "dbine_plugin", "driver «{package}» {} listo (remoto)", ready.version);
        Ok(Host::attach(package, &ready.version, writer, reader, None))
    }

    /// A greeted host: `stdin` takes the calls, `reader` gives its frames.
    fn attach(
        package: &str,
        version: &str,
        stdin: impl std::io::Write + Send + 'static,
        mut reader: impl std::io::Read + Send + 'static,
        child: Option<Child>,
    ) -> Arc<Host> {
        let host = Arc::new(Host {
            package: package.to_string(),
            version: version.to_string(),
            stdin: Mutex::new(Box::new(stdin)),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            child: Mutex::new(child),
            reader: std::sync::OnceLock::new(),
        });
        let weak = Arc::downgrade(&host);
        let thread = std::thread::spawn(move || loop {
            let msg: Option<FromHost> = read_frame(&mut reader).ok().flatten();
            let Some(host) = weak.upgrade() else { return };
            match msg {
                Some(m) => host.dispatch(m),
                None => {
                    host.fail_all();
                    return;
                }
            }
        });
        // Set before any call can be made: nothing reaches the reader
        // thread until then.
        let _ = host.reader.set(thread.thread().id());
        host
    }

    /// What the host said it is: its driver id.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Whether the calling thread is the one reading this host's frames (a
    /// row sink of one of its runs): a call made from it would wait for a
    /// reply that this very thread should read.
    fn on_reader_thread(&self) -> bool {
        self.reader.get() == Some(&std::thread::current().id())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// The host's process id.
    pub fn pid(&self) -> u32 {
        self.child
            .lock()
            .ok()
            .and_then(|c| c.as_ref().map(|c| c.id()))
            .unwrap_or(0)
    }

    fn fail_all(&self) {
        self.alive.store(false, Ordering::Relaxed);
        let pending: Vec<Pending> = self
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, p)| p)
            .collect();
        for p in pending {
            p.waiter.send(Err(dead(&self.package)));
        }
    }

    fn dispatch(&self, msg: FromHost) {
        match msg {
            FromHost::Reply { id, result } => {
                if let Some(p) = self.pending.lock().unwrap().remove(&id) {
                    p.waiter.send(result.map_err(|w: WireError| Error::from(w)));
                }
            }
            FromHost::SinkBegin { id, index, columns } => self.sink_event(id, |t| {
                t.sink
                    .0
                    .lock()
                    .expect("sink")
                    .begin(t.base + index as usize, &columns)
            }),
            FromHost::SinkRow { id, index, row } => self.sink_event(id, |t| {
                t.sink
                    .0
                    .lock()
                    .expect("sink")
                    .row(t.base + index as usize, &row)
            }),
            FromHost::Progress(p) => dbine_driver::runtime::report_progress(&p),
            FromHost::Message { id, message } => {
                if let Some(s) = self.live(id).and_then(|l| l.messages) {
                    (s.0)(&message);
                }
            }
            FromHost::StatementEnded { id, end } => {
                if let Some(s) = self.live(id).and_then(|l| l.progress) {
                    (s.0)(&end);
                }
            }
            FromHost::BatchBegin { id, columns } => self.event(id, Event::Begin(columns)),
            FromHost::Batch { id, batch } => self.event(id, Event::Batch(batch)),
            FromHost::BatchAck { id } => self.event(id, Event::Ack),
            FromHost::Committed { id, rows } => self.event(id, Event::Committed(rows)),
        }
    }

    /// Never blocks: this runs on the host's reader thread.
    fn event(&self, id: u64, ev: Event) {
        if let Some(tx) = self
            .pending
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|p| p.events.clone())
        {
            let _ = tx.send(ev);
        }
    }

    /// Start a transfer call; its events go to `events`.
    fn start(
        &self,
        call: Call,
        events: tokio::sync::mpsc::UnboundedSender<Event>,
    ) -> Result<(u64, tokio::sync::oneshot::Receiver<Result<Reply>>)> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().unwrap().insert(
            id,
            Pending {
                waiter: Waiter::Async(tx),
                sink: None,
                live: None,
                events: Some(events),
            },
        );
        if let Err(e) = self.send(&ToHost::Call { id, call }) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        Ok((id, rx))
    }

    fn sink_event(&self, id: u64, f: impl FnOnce(&SinkTarget) -> std::io::Result<()>) {
        let target = self
            .pending
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|p| p.sink.clone());
        let Some(t) = target else { return };
        if t.error.lock().unwrap().is_some() {
            return;
        }
        if let Err(e) = f(&t) {
            *t.error.lock().unwrap() = Some(e.to_string());
            let _ = self.send(&ToHost::SinkFailed {
                id,
                error: e.to_string(),
            });
        }
    }

    fn send(&self, msg: &ToHost) -> Result<()> {
        if !self.is_alive() {
            return Err(dead(&self.package));
        }
        let mut w = self.stdin.lock().unwrap();
        write_frame(&mut *w, msg).map_err(|_| {
            self.alive.store(false, Ordering::Relaxed);
            dead(&self.package)
        })
    }

    fn live(&self, id: u64) -> Option<Live> {
        self.pending
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|p| p.live.clone())
    }

    fn register(&self, waiter: Waiter, sink: Option<SinkTarget>, live: Option<Live>) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().unwrap().insert(
            id,
            Pending {
                waiter,
                sink,
                live,
                events: None,
            },
        );
        id
    }

    async fn call_with(&self, call: Call, sink: Option<SinkTarget>) -> Result<Reply> {
        self.call_live(call, sink, None).await
    }

    async fn call_live(
        &self,
        call: Call,
        sink: Option<SinkTarget>,
        live: Option<Live>,
    ) -> Result<Reply> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = self.register(Waiter::Async(tx), sink, live);
        // Dropped before the reply (the app gave up on it): stop it there too.
        struct Guard<'a> {
            host: &'a Host,
            id: u64,
            done: bool,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                if !self.done && self.host.pending.lock().unwrap().remove(&self.id).is_some() {
                    let _ = self.host.send(&ToHost::Abort { id: self.id });
                }
            }
        }
        let mut guard = Guard {
            host: self,
            id,
            done: false,
        };
        if let Err(e) = self.send(&ToHost::Call { id, call }) {
            self.pending.lock().unwrap().remove(&id);
            guard.done = true;
            return Err(e);
        }
        let r = rx.await.unwrap_or_else(|_| Err(dead(&self.package)));
        guard.done = true;
        r
    }

    pub async fn call(&self, call: Call) -> Result<Reply> {
        self.call_with(call, None).await
    }

    /// For the contract's synchronous methods (`table_ddl`, `browse_query`…):
    /// waits on this thread, never on the async runtime.
    pub fn call_blocking(&self, call: Call) -> Result<Reply> {
        let (tx, rx) = std::sync::mpsc::channel();
        let id = self.register(Waiter::Blocking(tx), None, None);
        if let Err(e) = self.send(&ToHost::Call { id, call }) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        rx.recv().unwrap_or_else(|_| Err(dead(&self.package)))
    }
}

impl Host {
    /// Run a call that takes the app's batches (`BulkLoad`, `DeltaApply`):
    /// send them as the host takes them (at most `BATCH_WINDOW` ahead), pass
    /// its progress on, and return its reply.
    async fn with_batches(
        &self,
        call: Call,
        source: &mut dyn BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<Reply> {
        let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
        let (id, mut reply) = self.start(call, etx)?;
        let mut guard = AbortGuard {
            host: self,
            id,
            done: false,
        };
        let (mut credits, mut sent_all) = (BATCH_WINDOW, false);
        let r = loop {
            tokio::select! {
                biased;
                r = &mut reply => {
                    guard.done = true;
                    break r.unwrap_or_else(|_| Err(dead(&self.package)));
                }
                ev = erx.recv() => match ev {
                    Some(Event::Ack) => credits += 1,
                    Some(Event::Committed(n)) => progress(n),
                    Some(_) => {}
                    None => {
                        guard.done = true;
                        break (&mut reply).await.unwrap_or_else(|_| Err(dead(&self.package)));
                    }
                },
                b = source.next(), if !sent_all && credits > 0 => {
                    let last = b.is_none();
                    if let Err(e) = self.send(&ToHost::Batch { id, batch: b }) {
                        break Err(e);
                    }
                    if last {
                        sent_all = true;
                    } else {
                        credits -= 1;
                    }
                }
            }
        };
        while let Ok(ev) = erx.try_recv() {
            if let Event::Committed(n) = ev {
                progress(n);
            }
        }
        drop(guard);
        r
    }
}

/// Stops a transfer call on the host when its task gives up before the reply.
struct AbortGuard<'a> {
    host: &'a Host,
    id: u64,
    done: bool,
}

impl Drop for AbortGuard<'_> {
    fn drop(&mut self) {
        if !self.done && self.host.pending.lock().unwrap().remove(&self.id).is_some() {
            let _ = self.host.send(&ToHost::Abort { id: self.id });
        }
    }
}

fn count(r: Result<Reply>) -> Result<u64> {
    match r? {
        Reply::Count(n) => Ok(n),
        _ => Err(unexpected()),
    }
}

/// The host and id behind a session, for a native copy.
fn remote_of(s: &mut dyn Session) -> Result<(u64, Arc<Host>)> {
    let unsupported =
        || Error::Unsupported("la copia directa necesita dos sesiones del mismo driver".into());
    let r = s
        .as_any()
        .ok_or_else(unsupported)?
        .downcast_mut::<RemoteSession>()
        .ok_or_else(unsupported)?;
    Ok((r.id, r.host.clone()))
}

fn unexpected() -> Error {
    Error::State("respuesta inesperada del driver".into())
}

/// Which host a new connection should use.
#[derive(Debug, Clone)]
pub struct Target {
    pub exe: PathBuf,
    /// Its driver id: a running host of another id is left to its sessions
    /// and a new one starts. None: whatever runs will do.
    pub id: Option<String>,
    /// Refuse the host if it says it's another version than `id`.
    pub check_version: bool,
}

/// Where a [`Launcher`] gets its hosts from.
#[async_trait]
pub trait HostSource: Send + Sync {
    /// The host new connections should use (downloading it if needed).
    async fn resolve(&self) -> Result<Target>;
    /// The host of `id` is broken (`reason`): don't give it again.
    fn bad(&self, id: &str, reason: &str) {
        let _ = (id, reason);
    }
}

/// A fixed executable.
struct Fixed(PathBuf);

#[async_trait]
impl HostSource for Fixed {
    async fn resolve(&self) -> Result<Target> {
        Ok(Target {
            exe: self.0.clone(),
            id: None,
            check_version: false,
        })
    }
}

/// A driver crate's host, started on first use and again after it dies.
/// Each connection asks the source which host to use: when that changes
/// (a driver update), new connections get a new host and the sessions on
/// the old one keep it until they close.
pub struct Launcher {
    package: String,
    source: Arc<dyn HostSource>,
    args: Vec<String>,
    components_dir: Option<PathBuf>,
    /// Hosts reached over a stream instead of started here.
    dialer: Option<Arc<dyn Dialer>>,
    host: tokio::sync::Mutex<Option<Arc<Host>>>,
    current: Mutex<Option<Arc<Host>>>,
    /// A second host for the synchronous calls made on the first one's
    /// reader thread ([`Launcher::get_for_sync_call`]), started the first
    /// time one is, and when it was last handed out. It closes once idle
    /// for `side_idle` ms.
    side: Mutex<Option<(Arc<Host>, std::time::Instant)>>,
    side_idle: AtomicU64,
}

/// How long the second host ([`Launcher::get_for_sync_call`]) stays up
/// with no call.
const SIDE_IDLE: std::time::Duration = std::time::Duration::from_secs(60);

impl Launcher {
    pub fn new(
        package: &str,
        components_dir: Option<PathBuf>,
        source: Arc<dyn HostSource>,
    ) -> Arc<Self> {
        Launcher::with_args(package, source, Vec::new(), components_dir)
    }

    /// A fixed executable (tests, `DBINE_DRIVERS_DIR`).
    pub fn at(
        package: &str,
        exe: PathBuf,
        args: Vec<String>,
        components_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        Launcher::with_args(package, Arc::new(Fixed(exe)), args, components_dir)
    }

    pub fn with_args(
        package: &str,
        source: Arc<dyn HostSource>,
        args: Vec<String>,
        components_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Launcher {
            package: package.to_string(),
            source,
            args,
            components_dir,
            dialer: None,
            host: tokio::sync::Mutex::new(None),
            current: Mutex::new(None),
            side: Mutex::new(None),
            side_idle: AtomicU64::new(SIDE_IDLE.as_millis() as u64),
        })
    }

    /// Hosts of `package` reached through `dialer`, dialed again when the
    /// stream ends.
    pub fn dialed(package: &str, dialer: Arc<dyn Dialer>) -> Arc<Self> {
        Arc::new(Launcher {
            package: package.to_string(),
            source: Arc::new(Fixed(PathBuf::new())),
            args: Vec::new(),
            components_dir: None,
            dialer: Some(dialer),
            host: tokio::sync::Mutex::new(None),
            current: Mutex::new(None),
            side: Mutex::new(None),
            side_idle: AtomicU64::new(SIDE_IDLE.as_millis() as u64),
        })
    }

    async fn dial(&self, dialer: &Arc<dyn Dialer>) -> Result<Arc<Host>> {
        let mut slot = self.host.lock().await;
        if let Some(h) = slot.as_ref().filter(|h| h.is_alive()) {
            return Ok(h.clone());
        }
        let (w, r) = dialer.dial(&self.package).await?;
        let pkg = self.package.clone();
        let host = tokio::task::spawn_blocking(move || Host::greet(&pkg, w, r))
            .await
            .map_err(|e| Error::State(e.to_string()))??;
        *slot = Some(host.clone());
        *self.current.lock().unwrap() = Some(host.clone());
        Ok(host)
    }

    async fn start(&self, t: &Target) -> std::result::Result<Arc<Host>, SpawnError> {
        let (pkg, args, dir, exe) = (
            self.package.clone(),
            self.args.clone(),
            self.components_dir.clone(),
            t.exe.clone(),
        );
        let expect = t.id.clone().filter(|_| t.check_version);
        tokio::task::spawn_blocking(move || Host::launch(&pkg, &exe, &args, dir, expect.as_deref()))
            .await
            .map_err(|e| SpawnError::Other(Error::State(e.to_string())))?
    }

    pub async fn get(&self) -> Result<Arc<Host>> {
        if let Some(d) = &self.dialer {
            return self.dial(d).await;
        }
        let mut slot = self.host.lock().await;
        let target = self.source.resolve().await?;
        if let Some(h) = slot
            .as_ref()
            .filter(|h| h.is_alive() && target.id.as_deref().is_none_or(|id| h.version() == id))
        {
            return Ok(h.clone());
        }
        let host = match self.start(&target).await {
            Ok(h) => h,
            // A broken version: drop it and try once with what the source
            // gives instead (the previous one, or the app's own).
            Err(SpawnError::Bad(reason, err)) => {
                let Some(id) = target.id.as_deref() else {
                    return Err(err);
                };
                tracing::warn!(target: "dbine_plugin", "driver «{}» {id} descartado: {reason}", self.package);
                self.source.bad(id, &reason);
                let retry = self.source.resolve().await?;
                if retry.id == target.id {
                    return Err(err);
                }
                match self.start(&retry).await {
                    Ok(h) => h,
                    Err(SpawnError::Bad(reason, err)) => {
                        if let Some(id) = retry.id.as_deref() {
                            tracing::warn!(target: "dbine_plugin", "driver «{}» {id} descartado: {reason}", self.package);
                            self.source.bad(id, &reason);
                        }
                        return Err(err);
                    }
                    Err(SpawnError::Other(e)) => return Err(e),
                }
            }
            Err(SpawnError::Other(e)) => return Err(e),
        };
        *slot = Some(host.clone());
        *self.current.lock().unwrap() = Some(host.clone());
        Ok(host)
    }

    /// The driver id of the host new calls go to, if one is running.
    pub fn running_version(&self) -> Option<String> {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .filter(|h| h.is_alive())
            .map(|h| h.version.clone())
    }

    /// The running host's process id, if one is running.
    pub fn pid(&self) -> Option<u32> {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .filter(|h| h.is_alive())
            .map(|h| h.pid())
    }

    /// For synchronous callers: the running host, or start one on a thread
    /// of its own.
    pub fn get_blocking(self: &Arc<Self>) -> Result<Arc<Host>> {
        if let Some(h) = self
            .current
            .lock()
            .unwrap()
            .as_ref()
            .filter(|h| h.is_alive())
        {
            return Ok(h.clone());
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| Error::State(e.to_string()))?;
            rt.block_on(me.get())
        })
        .join()
        .map_err(|_| Error::State("no se pudo iniciar el driver".into()))?
    }

    /// The host for a synchronous call (`insert_script`, `table_ddl`…):
    /// the running one, unless the call is made on its reader thread. That
    /// is where a run's row sink runs, and a sink may call its driver (a
    /// database script with data writes each batch of rows as the driver's
    /// INSERTs, issue #240): the call's reply would come in on the very
    /// thread waiting for it, and both the run and the host would hang for
    /// good. Such calls go to a second host of the same driver instead, so
    /// the reader thread still holds the first one back (a slow sink slows
    /// the run down rather than piling up its rows).
    fn get_for_sync_call(self: &Arc<Self>) -> Result<Arc<Host>> {
        let host = self.get_blocking()?;
        if !host.on_reader_thread() {
            return Ok(host);
        }
        let mut side = self.side.lock().unwrap();
        if let Some((h, used)) = side
            .as_mut()
            .filter(|(h, _)| h.is_alive() && h.version() == host.version())
        {
            *used = std::time::Instant::now();
            return Ok(h.clone());
        }
        let me = self.clone();
        let started = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| Error::State(e.to_string()))?;
            rt.block_on(me.start_side())
        })
        .join()
        .map_err(|_| Error::State("no se pudo iniciar el driver".into()))??;
        *side = Some((started.clone(), std::time::Instant::now()));
        drop(side);
        // Closes it once idle; a call that has it keeps it until it ends.
        let me = Arc::downgrade(self);
        std::thread::spawn(move || loop {
            let idle = match me.upgrade() {
                Some(l) => std::time::Duration::from_millis(l.side_idle.load(Ordering::Relaxed)),
                None => return,
            };
            std::thread::sleep((idle / 4).clamp(
                std::time::Duration::from_millis(50),
                std::time::Duration::from_secs(15),
            ));
            let Some(l) = me.upgrade() else { return };
            let mut side = l.side.lock().unwrap();
            let done = match side.as_ref() {
                None => true,
                Some((h, used)) => {
                    !h.is_alive()
                        || (used.elapsed() >= idle && h.pending.lock().unwrap().is_empty())
                }
            };
            if done {
                *side = None;
                return;
            }
        });
        Ok(started)
    }

    /// The second host's process id, while it's up
    /// ([`Launcher::get_for_sync_call`]).
    pub fn side_pid(&self) -> Option<u32> {
        self.side
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(h, _)| h.is_alive())
            .map(|(h, _)| h.pid())
    }

    /// How long the second host stays up with no call (tests).
    #[doc(hidden)]
    pub fn set_side_idle(&self, idle: std::time::Duration) {
        self.side_idle
            .store(idle.as_millis() as u64, Ordering::Relaxed);
    }

    /// Start another host the way [`Launcher::get`] starts the first one.
    async fn start_side(&self) -> Result<Arc<Host>> {
        if let Some(d) = &self.dialer {
            let (w, r) = d.dial(&self.package).await?;
            let pkg = self.package.clone();
            return tokio::task::spawn_blocking(move || Host::greet(&pkg, w, r))
                .await
                .map_err(|e| Error::State(e.to_string()))?;
        }
        let target = self.source.resolve().await?;
        self.start(&target).await.map_err(SpawnError::into_error)
    }
}

/// A driver served by a host process.
pub struct RemoteDriver {
    meta: DriverMeta,
    query_help: &'static str,
    script_separator: &'static str,
    launcher: Arc<Launcher>,
    /// Another crate's host for connections whose option (the key) is
    /// "true" (`dbine_drivers::VARIANTS`: SQL Server's legacy TLS).
    variants: Vec<(&'static str, Arc<Launcher>)>,
}

impl RemoteDriver {
    pub fn new(meta: DriverMeta, launcher: Arc<Launcher>) -> Self {
        RemoteDriver {
            query_help: intern(&meta.query_help),
            script_separator: intern(&meta.script_separator),
            meta,
            launcher,
            variants: Vec::new(),
        }
    }

    /// Connections with `option` = "true" open on `launcher`'s host (which
    /// serves this driver's id); every other call stays on this one's.
    pub fn with_variant(mut self, option: &'static str, launcher: Arc<Launcher>) -> Self {
        self.variants.push((option, launcher));
        self
    }

    /// The host a connection opens on.
    fn launcher_for(&self, cfg: &ConnectionConfig) -> &Arc<Launcher> {
        self.variants
            .iter()
            .find(|(option, _)| cfg.option(option) == Some("true"))
            .map_or(&self.launcher, |(_, l)| l)
    }

    pub fn package(&self) -> &str {
        &self.meta.package
    }

    fn blocking(&self, call: Call) -> Result<Reply> {
        self.launcher.get_for_sync_call()?.call_blocking(call)
    }

    fn id(&self) -> String {
        self.meta.info.id.to_string()
    }
}

#[async_trait]
impl Driver for RemoteDriver {
    fn info(&self) -> &DriverInfo {
        &self.meta.info
    }
    fn query_help(&self) -> &'static str {
        self.query_help
    }
    fn supports_explain(&self) -> bool {
        self.meta.supports_explain
    }
    fn stops_at_cap(&self) -> bool {
        self.meta.stops_at_cap
    }
    fn supports_profiler(&self) -> bool {
        self.meta.supports_profiler
    }
    fn supports_index_usage(&self) -> bool {
        self.meta.supports_index_usage
    }
    fn supports_cell_value(&self) -> bool {
        self.meta.supports_cell_value
    }
    fn writes_binary_hex(&self) -> bool {
        self.meta.writes_binary_hex
    }
    fn cross_database(&self) -> bool {
        self.meta.cross_database
    }
    fn supports_index_toggle(&self) -> bool {
        self.meta.supports_index_toggle
    }
    fn supports_refresh_statistics(&self) -> bool {
        self.meta.supports_refresh_statistics
    }
    fn supports_settings_script(&self) -> bool {
        self.meta.supports_settings_script
    }
    fn supports_map_login(&self) -> bool {
        self.meta.supports_map_login
    }
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        self.meta.vector_search.clone()
    }
    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        match self.blocking(Call::VectorSearch {
            driver: self.id(),
            target: target.clone(),
            request: req.clone(),
        })? {
            Reply::VectorSearch(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn map_login_script(
        &self,
        login: &str,
        user: &str,
        default_schema: Option<&str>,
    ) -> Result<String> {
        let call = Call::MapLoginScript {
            driver: self.id(),
            login: login.into(),
            user: user.into(),
            default_schema: default_schema.map(str::to_string),
        };
        text(self.blocking(call)?)
    }
    fn key_search(&self) -> Option<KeySearch> {
        self.meta.key_search.clone()
    }
    fn capabilities(&self) -> Capabilities {
        self.meta.capabilities
    }
    fn designer(&self) -> Option<DesignerSpec> {
        self.meta.designer.clone()
    }
    fn create_templates(&self) -> Vec<CreateTemplate> {
        self.meta.create_templates.clone()
    }
    fn supports_schema_sync(&self) -> bool {
        self.meta.supports_schema_sync
    }
    fn supports_schema_sync_for(&self, kind: &str) -> bool {
        match &self.meta.schema_sync_kinds {
            Some(kinds) => kinds.iter().any(|k| k == kind),
            None => self.meta.supports_schema_sync,
        }
    }
    fn script_dialect(&self) -> dbine_driver::ScriptDialect {
        self.meta
            .script_dialect
            .unwrap_or_else(|| dbine_driver::ScriptDialect::for_hint(self.meta.info.dialect))
    }
    /// The host's list. A host published before it may still be in a
    /// runtime mode it can't report (PostgreSQL's
    /// `standard_conforming_strings`, MySQL's `sql_mode`): its dialect, then
    /// every reading of the engine-blind fallback, which holds every mode
    /// of every driver this build knows. A read-only check that reads with
    /// all of them refuses more, never less.
    fn script_dialects(&self) -> Vec<dbine_driver::ScriptDialect> {
        match &self.meta.script_dialects {
            Some(list) if !list.is_empty() => list.clone(),
            _ => std::iter::once(self.script_dialect())
                .chain(dbine_driver::read_only::fallback_readings().iter().copied())
                .collect(),
        }
    }
    fn script_mode(&self) -> dbine_driver::ScriptMode {
        self.meta.script_mode.unwrap_or_default()
    }
    /// The host's own cut (a driver may override `split_script`); a host
    /// that can't answer (published before the call, or failing) leaves it
    /// to the dialect, as before.
    fn split_script(&self, text: &str) -> Vec<dbine_driver::ScriptStatement> {
        match self.blocking(Call::SplitScript {
            driver: self.id(),
            text: text.to_string(),
        }) {
            Ok(Reply::Units(units)) => units,
            _ => dbine_driver::sql::split_script(text, &self.script_dialect()),
        }
    }
    /// The host's own literal (PostgreSQL's variants write theirs); a host
    /// published before the call, or one that can't answer, leaves the
    /// contract's default for the dialect, which is safe for every engine
    /// of it (it errs only where the language has no way to write the
    /// value).
    fn param_literal(&self, value: &dbine_driver::ParamValue) -> Result<String> {
        match self.blocking(Call::ParamLiteral {
            driver: self.id(),
            value: value.clone(),
        }) {
            Ok(Reply::Text(t)) => Ok(t),
            _ => {
                let i = &self.meta.info;
                dbine_driver::params::literal(i.language, i.dialect, i.id, value)
            }
        }
    }
    fn script_defaults(&self) -> dbine_driver::ScriptDefaults {
        self.meta
            .script_defaults
            .unwrap_or_else(|| dbine_driver::ScriptDefaults::for_language(self.meta.info.language))
    }
    fn supports_manual_transactions(&self) -> bool {
        self.meta.supports_manual_transactions
    }
    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        self.meta.security.clone()
    }
    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        text(self.blocking(Call::SecurityScript {
            driver: self.id(),
            action: action.clone(),
        })?)
    }
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        self.meta.backup.clone()
    }
    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        text(self.blocking(Call::BackupScript {
            driver: self.id(),
            action: action.clone(),
        })?)
    }
    fn schema_spec(&self) -> Option<dbine_driver::SchemaSpec> {
        self.meta.schema_spec.clone()
    }
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        self.meta.rename.clone()
    }
    fn create_database_fields(&self) -> Vec<dbine_driver::Field> {
        self.meta.create_database_fields.clone()
    }
    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        text(self.blocking(Call::CreateDatabaseScript {
            driver: self.id(),
            name: name.to_string(),
            options: options.clone(),
        })?)
    }
    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        text(self.blocking(Call::AlterDatabaseScript {
            driver: self.id(),
            database: database.to_string(),
            changes: changes.clone(),
        })?)
    }
    fn create_schema_script(
        &self,
        database: Option<&str>,
        name: &str,
        owner: Option<&str>,
    ) -> Result<String> {
        let database = database.map(str::to_string);
        text(self.blocking(Call::CreateSchemaScript {
            driver: self.id(),
            name: name.to_string(),
            owner: owner.map(str::to_string),
            database,
        })?)
    }
    fn schema_owner_script(
        &self,
        database: Option<&str>,
        name: &str,
        owner: &str,
    ) -> Result<Option<String>> {
        let call = Call::SchemaOwnerScript {
            driver: self.id(),
            database: database.map(str::to_string),
            name: name.to_string(),
            owner: owner.to_string(),
        };
        match self.blocking(call) {
            Ok(Reply::MaybeText(s)) => Ok(s),
            // A host built before the call: the owner goes in the create, as it did there.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    fn schema_grant_script(
        &self,
        database: Option<&str>,
        name: &str,
        privileges: &[String],
        to: &str,
        grantable: bool,
    ) -> Result<String> {
        let call = Call::SchemaGrantScript {
            driver: self.id(),
            database: database.map(str::to_string),
            name: name.to_string(),
            privileges: privileges.to_vec(),
            to: to.to_string(),
            grantable,
        };
        match self.blocking(call) {
            Ok(r) => text(r),
            // A host built before the call (or a driver without schema grants,
            // which answers the same through `SecurityScript`).
            Err(Error::Unsupported(_)) => {
                let object = ObjectRef {
                    kind: "schema".into(),
                    schema: None,
                    name: name.to_string(),
                };
                let action = dbine_driver::SecurityAction::Grant {
                    privileges: privileges.to_vec(),
                    object: Some(object),
                    to: to.to_string(),
                    grantable,
                };
                self.security_script(&action)
            }
            Err(e) => Err(e),
        }
    }
    fn drop_schema_script(
        &self,
        database: Option<&str>,
        name: &str,
        cascade: bool,
    ) -> Result<String> {
        let database = database.map(str::to_string);
        text(self.blocking(Call::DropSchemaScript {
            driver: self.id(),
            name: name.to_string(),
            cascade,
            database,
        })?)
    }
    fn script_separator(&self) -> &'static str {
        self.script_separator
    }
    fn sync_script(&self, changes: &[TableChange]) -> Result<SyncScript> {
        match self.blocking(Call::SyncScript {
            driver: self.id(),
            changes: changes.to_vec(),
        })? {
            Reply::Sync(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn index_toggle_script(
        &self,
        table: &ObjectRef,
        index: &dbine_driver::IndexUsage,
        enable: bool,
    ) -> Result<SyncScript> {
        match self.blocking(Call::IndexToggleScript {
            driver: self.id(),
            table: table.clone(),
            index: index.clone(),
            enable,
        })? {
            Reply::Sync(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<SyncScript> {
        match self.blocking(Call::RenameScript {
            driver: self.id(),
            request: req.clone(),
        })? {
            Reply::Sync(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<SyncScript> {
        let call = Call::RenameDatabaseScript {
            driver: self.id(),
            database: database.into(),
            new_name: new_name.into(),
            objects: objects.to_vec(),
        };
        match self.blocking(call)? {
            Reply::Sync(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn refresh_statistics_script(&self, objects: &[String]) -> Result<SyncScript> {
        match self.blocking(Call::RefreshStatisticsScript {
            driver: self.id(),
            objects: objects.to_vec(),
        })? {
            Reply::Sync(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn settings_script(&self, changes: &dbine_driver::SettingsChanges) -> Result<SyncScript> {
        match self.blocking(Call::SettingsScript {
            driver: self.id(),
            changes: changes.clone(),
        })? {
            Reply::Sync(s) => Ok(s),
            _ => Err(unexpected()),
        }
    }
    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        text(self.blocking(Call::TableDdl {
            driver: self.id(),
            table: table.clone(),
            parts,
        })?)
    }
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        text(self.blocking(Call::InsertScript {
            driver: self.id(),
            target: target.clone(),
            columns: columns.to_vec(),
            rows: rows.to_vec(),
            types: Vec::new(),
            binary: Vec::new(),
        })?)
    }
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        // An older host ignores `types` and writes the untyped script.
        text(self.blocking(Call::InsertScript {
            driver: self.id(),
            target: target.clone(),
            columns: columns.iter().map(|c| c.name.clone()).collect(),
            rows: rows.to_vec(),
            types: columns.to_vec(),
            binary: Vec::new(),
        })?)
    }
    fn insert_script_binary(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
        binary: &[Vec<String>],
    ) -> Result<String> {
        // An older host ignores `binary` and writes the typed script.
        text(self.blocking(Call::InsertScript {
            driver: self.id(),
            target: target.clone(),
            columns: columns.iter().map(|c| c.name.clone()).collect(),
            rows: rows.to_vec(),
            types: columns.to_vec(),
            binary: binary.to_vec(),
        })?)
    }
    fn filtered_browse(&self, browse: &str, filters: &[ColumnFilter]) -> Result<String> {
        text(self.blocking(Call::FilteredBrowse {
            driver: self.id(),
            browse: browse.to_string(),
            filters: filters.to_vec(),
        })?)
    }
    fn sorted_browse(&self, query: &str, sort: &[SortKey]) -> Result<String> {
        if sort.is_empty() {
            return Ok(query.to_string());
        }
        text(self.blocking(Call::SortedBrowse {
            driver: self.id(),
            query: query.to_string(),
            sort: sort.to_vec(),
        })?)
    }
    fn aggregate_query(&self, query: &str, spec: &dbine_driver::AggregateSpec) -> Result<String> {
        text(self.blocking(Call::AggregateQuery {
            driver: self.id(),
            query: query.to_string(),
            spec: spec.clone(),
        })?)
    }
    fn update_script(&self, target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
        self.update_script_typed(target, changes, &[])
    }
    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        text(self.blocking(Call::UpdateScript {
            driver: self.id(),
            target: target.clone(),
            changes: changes.to_vec(),
            types: types.to_vec(),
        })?)
    }
    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        self.delete_script_typed(target, keys, &[])
    }
    fn delete_script_typed(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        text(self.blocking(Call::DeleteScript {
            driver: self.id(),
            target: target.clone(),
            keys: keys.to_vec(),
            types: types.to_vec(),
        })?)
    }
    fn data_load_wrap(&self, table: &TableSchema) -> (String, String) {
        match self.blocking(Call::DataLoadWrap {
            driver: self.id(),
            table: table.clone(),
        }) {
            Ok(Reply::Pair(a, b)) => (a, b),
            Ok(_) => (String::new(), String::new()),
            Err(e) => {
                tracing::warn!("data_load_wrap de {}: {e}", self.id());
                (String::new(), String::new())
            }
        }
    }
    fn supports_bulk_load(&self) -> bool {
        self.meta.supports_bulk_load
    }
    /// Only within its host: `copy_native` checks that both sessions are there.
    fn supports_native_copy(&self, _target: &str) -> bool {
        self.meta.native_copy
    }
    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &CopySpec,
        progress: transfer::Progress<'_>,
    ) -> Result<u64> {
        let (from, host) = remote_of(source)?;
        let (to, other) = remote_of(target)?;
        if !Arc::ptr_eq(&host, &other) {
            return Err(Error::Unsupported(
                "la copia directa necesita que origen y destino usen el mismo driver".into(),
            ));
        }
        let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
        let (id, mut reply) = host.start(
            Call::CopyNative {
                driver: self.id(),
                from,
                to,
                spec: spec.clone(),
            },
            etx,
        )?;
        let mut guard = AbortGuard {
            host: &host,
            id,
            done: false,
        };
        let r = loop {
            tokio::select! {
                biased;
                r = &mut reply => break r.unwrap_or_else(|_| Err(dead(&host.package))),
                ev = erx.recv() => match ev {
                    Some(Event::Committed(n)) => progress(n),
                    Some(_) => {}
                    None => break (&mut reply).await.unwrap_or_else(|_| Err(dead(&host.package))),
                },
            }
        };
        guard.done = true;
        while let Ok(ev) = erx.try_recv() {
            if let Event::Committed(n) = ev {
                progress(n);
            }
        }
        count(r)
    }
    fn supports_clone(&self) -> bool {
        self.meta.supports_clone
    }
    async fn clone_script(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        tables: &[ObjectRef],
    ) -> Result<CloneScript> {
        let (from, host) = remote_of(source)?;
        let (to, other) = remote_of(target)?;
        if !Arc::ptr_eq(&host, &other) {
            return Err(Error::Unsupported(
                "clonar necesita que origen y destino usen el mismo driver".into(),
            ));
        }
        match host
            .call(Call::CloneScript {
                driver: self.id(),
                from,
                to,
                tables: tables.to_vec(),
            })
            .await?
        {
            Reply::Clone(c) => Ok(c),
            _ => Err(unexpected()),
        }
    }
    fn supports_delta(&self) -> bool {
        self.meta.supports_delta
    }
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        let mut m = self.meta.write_modes.clone();
        if self.meta.insert_new && !m.contains(&dbine_driver::WriteMode::InsertNew) {
            m.push(dbine_driver::WriteMode::InsertNew);
        }
        m
    }
    fn append_only(&self) -> dbine_driver::AppendOnly {
        self.meta.append_only
    }
    fn atomic_writes(&self) -> bool {
        // A host built before the field: what the app assumed then.
        self.meta.atomic_writes || self.meta.supports_manual_transactions
    }
    fn delta_filter(&self, spec: &DeltaSpec, buckets: &[i64]) -> Result<String> {
        text(self.blocking(Call::DeltaFilter {
            driver: self.id(),
            spec: spec.clone(),
            buckets: buckets.to_vec(),
        })?)
    }
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let host = self.launcher_for(cfg).get().await?;
        match host
            .call(Call::Connect {
                driver: self.id(),
                config: cfg.clone(),
                database: database.map(String::from),
            })
            .await?
        {
            Reply::Session {
                id,
                interruptible,
                tls_pin_seen,
            } => Ok(Box::new(RemoteSession {
                host,
                id,
                interruptible,
                tls_pin_seen,
            })),
            _ => Err(unexpected()),
        }
    }
}

fn text(r: Reply) -> Result<String> {
    match r {
        Reply::Text(s) => Ok(s),
        _ => Err(unexpected()),
    }
}

/// A fallback read's batches on their way from the host's reader thread to
/// the task that reads: never blocks.
struct Relay {
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
    /// The app's sink failed: refuse the rest.
    stop: Arc<Mutex<Option<String>>>,
}

impl Relay {
    fn push(&self, ev: Event) -> std::io::Result<()> {
        if let Some(e) = self.stop.lock().unwrap().clone() {
            return Err(std::io::Error::other(e));
        }
        self.tx
            .send(ev)
            .map_err(|_| std::io::Error::other("la lectura terminó"))
    }
}

impl transfer::BatchSink for Relay {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        self.push(Event::Begin(columns.to_vec()))
    }
    fn batch(&mut self, batch: RowBatch) -> std::io::Result<()> {
        self.push(Event::Batch(batch))
    }
}

/// A session living in a host.
pub struct RemoteSession {
    host: Arc<Host>,
    id: u64,
    interruptible: bool,
    tls_pin_seen: Option<String>,
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        let _ = self.host.send(&ToHost::Close { session: self.id });
    }
}

impl RemoteSession {
    /// A batch or its columns reaching the app's sink; each batch is
    /// acknowledged so the host sends the next.
    fn feed(
        &self,
        id: u64,
        ev: Event,
        sink: &BatchSinkRef,
        failed: &mut Option<String>,
        begun: &mut bool,
    ) {
        let r = match ev {
            Event::Begin(cols) => {
                *begun = true;
                if failed.is_some() {
                    return;
                }
                sink.lock()
                    .map_err(|_| std::io::Error::other("destino de lotes"))
                    .and_then(|mut s| s.begin(&cols))
            }
            Event::Batch(b) => {
                let r = if failed.is_some() {
                    Ok(())
                } else {
                    sink.lock()
                        .map_err(|_| std::io::Error::other("destino de lotes"))
                        .and_then(|mut s| s.batch(b))
                };
                let _ = self.host.send(&ToHost::BatchAck { id });
                r
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            if failed.is_none() {
                *failed = Some(e.to_string());
                let _ = self.host.send(&ToHost::SinkFailed {
                    id,
                    error: e.to_string(),
                });
            }
        }
    }

    /// A batched read through `execute`, for hosts published before
    /// `ReadBatches`. Its rows arrive on the host's reader thread, which
    /// must never wait on the app's sink: every reply of this host goes
    /// through it (the target's, when both ends of a copy use the same
    /// driver), and the sink may be waiting for that target. So the batches
    /// are queued there and handed to the sink here, by the task that asked
    /// for them. Those hosts have no window for a run's rows, so the queue
    /// is unbounded: a newer host doesn't take this path.
    async fn read_via_execute(&mut self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stop = Arc::new(Mutex::new(None));
        let relay: BatchSinkRef = Arc::new(Mutex::new(Relay {
            tx,
            stop: stop.clone(),
        }));
        let mut failed = None;
        let give = |ev: Event, failed: &mut Option<String>| {
            if failed.is_some() {
                return;
            }
            let r = sink
                .lock()
                .map_err(|_| std::io::Error::other("destino de lotes"))
                .and_then(|mut s| match ev {
                    Event::Begin(cols) => s.begin(&cols),
                    Event::Batch(b) => s.batch(b),
                    _ => Ok(()),
                });
            if let Err(e) = r {
                // The relay refuses the rest, so the host stops sending them.
                *stop.lock().unwrap() = Some(e.to_string());
                *failed = Some(e.to_string());
            }
        };
        let r = {
            let read = transfer::read_via_execute(&mut *self, spec, relay);
            tokio::pin!(read);
            let mut open = true;
            loop {
                tokio::select! {
                    biased;
                    ev = rx.recv(), if open => match ev {
                        Some(ev) => give(ev, &mut failed),
                        None => open = false,
                    },
                    r = &mut read => break r,
                }
            }
        };
        while let Ok(ev) = rx.try_recv() {
            give(ev, &mut failed);
        }
        match failed {
            Some(e) => Err(Error::Query(e)),
            None => r,
        }
    }

    async fn run(&self, call: Call, out: &mut QueryOutcome) -> Result<()> {
        let sink = out.sink.clone().map(|sink| SinkTarget {
            sink,
            base: out.sink_base + out.results.len(),
            error: Arc::new(Mutex::new(None)),
        });
        let error_slot = sink.as_ref().map(|s| s.error.clone());
        let live = (out.message_sink.is_some() || out.progress_sink.is_some()).then(|| Live {
            messages: out.message_sink.clone(),
            progress: out.progress_sink.clone(),
        });
        let reply = self.host.call_live(call, sink, live).await?;
        let Reply::Run(mut o, err) = reply else {
            return Err(unexpected());
        };
        out.elapsed_ms += o.elapsed_ms;
        if out.error.is_none() {
            out.error = o.error.take();
        }
        out.absorb(o);
        if out.sink_error.is_none() {
            out.sink_error = error_slot.and_then(|e| e.lock().unwrap().clone());
        }
        match err {
            Some(w) => Err(Error::from(w)),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl Session for RemoteSession {
    async fn server_version(&mut self) -> Result<String> {
        text(
            self.host
                .call(Call::ServerVersion { session: self.id })
                .await?,
        )
    }
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        match self
            .host
            .call(Call::ListDatabases { session: self.id })
            .await?
        {
            Reply::Texts(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        match self
            .host
            .call(Call::ListObjects { session: self.id })
            .await?
        {
            Reply::Objects(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        match self
            .host
            .call(Call::Columns {
                session: self.id,
                obj: obj.clone(),
            })
            .await?
        {
            Reply::Columns(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        match self
            .host
            .call(Call::Definition {
                session: self.id,
                obj: obj.clone(),
            })
            .await?
        {
            Reply::MaybeText(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        match self.host.call_blocking(Call::BrowseQuery {
            session: self.id,
            obj: obj.clone(),
            limit,
        }) {
            Ok(Reply::Text(s)) => s,
            Ok(_) => String::new(),
            Err(e) => {
                tracing::warn!("browse_query: {e}");
                String::new()
            }
        }
    }
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let call = Call::Execute {
            session: self.id,
            text: text.to_string(),
            max_rows: max_rows as u64,
            sink: out.sink.is_some(),
            continue_on_error: out.continue_on_error,
            live: out.message_sink.is_some() || out.progress_sink.is_some(),
            stop_at_cap: out.stop_at_cap && out.sink.is_none(),
        };
        self.run(call, out).await
    }
    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let call = Call::Explain {
            session: self.id,
            text: text.to_string(),
            analyze,
            max_rows: max_rows as u64,
            sink: out.sink.is_some(),
        };
        self.run(call, out).await
    }
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // A host published before the call answers `Unsupported` (see
        // `proto::unknown_call`): the app then asks the user to approve the read.
        let call = Call::RunReadOnly {
            session: self.id,
            statement: statement.to_string(),
            max_rows: max_rows as u64,
            sink: out.sink.is_some(),
        };
        self.run(call, out).await
    }
    async fn execute_bound(
        &mut self,
        statement: &dbine_driver::BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // A host published before the call answers `Unsupported`: the app
        // then runs the statement with the values as literals.
        let call = Call::ExecuteBound {
            session: self.id,
            statement: statement.clone(),
            max_rows: max_rows as u64,
            sink: out.sink.is_some(),
        };
        self.run(call, out).await
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin_seen.clone()
    }
    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        if !self.interruptible {
            return None;
        }
        let (host, session) = (self.host.clone(), self.id);
        Some(Arc::new(move || {
            let _ = host.send(&ToHost::Cancel { session });
        }))
    }
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        match self
            .host
            .call(Call::DatabaseSchema { session: self.id })
            .await?
        {
            Reply::Schema(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.host
            .call(Call::CreateDatabase {
                session: self.id,
                name: name.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        self.host
            .call(Call::DropDatabase {
                session: self.id,
                name: name.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        match self.host.call(Call::Monitor { session: self.id }).await? {
            Reply::Monitor(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        match self.host.call(Call::Blocking { session: self.id }).await? {
            Reply::Blocking(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        match self
            .host
            .call(Call::Principals { session: self.id })
            .await?
        {
            Reply::Principals(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        // A host built before the call answers `Unsupported` (its manifest
        // doesn't offer "Asignar login…" anyway).
        match self
            .host
            .call(Call::UnmappedLogins { session: self.id })
            .await?
        {
            Reply::Texts(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        match self
            .host
            .call(Call::Grants {
                session: self.id,
                principal: principal.to_string(),
            })
            .await?
        {
            Reply::Grants(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        // A host built before the call answers `Unsupported`: the tab then
        // offers the manifest's fixed list.
        match self
            .host
            .call(Call::Privileges { session: self.id })
            .await?
        {
            Reply::Privileges(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        match self
            .host
            .call(Call::Backups {
                session: self.id,
                database: database.map(str::to_string),
            })
            .await?
        {
            Reply::Backups(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn kill_session(&mut self, id: &str) -> Result<()> {
        self.host
            .call(Call::KillSession {
                session: self.id,
                id: id.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        match self.host.call(Call::Processes { session: self.id }).await? {
            Reply::Processes(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        match self.host.call(Call::Jobs { session: self.id }).await? {
            Reply::Jobs(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        match self
            .host
            .call(Call::JobDetail {
                session: self.id,
                id: id.to_string(),
            })
            .await?
        {
            Reply::JobDetail(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        match self
            .host
            .call(Call::JobRuns {
                session: self.id,
                id: id.to_string(),
                limit,
            })
            .await?
        {
            Reply::JobRuns(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn run_job(&mut self, id: &str) -> Result<()> {
        self.host
            .call(Call::RunJob {
                session: self.id,
                id: id.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn stop_job(&mut self, id: &str) -> Result<()> {
        self.host
            .call(Call::StopJob {
                session: self.id,
                id: id.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.host
            .call(Call::SetJobEnabled {
                session: self.id,
                id: id.to_string(),
                enabled,
            })
            .await
            .map(|_| ())
    }
    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        match self
            .host
            .call(Call::SchedulerInfo { session: self.id })
            .await?
        {
            Reply::SchedulerInfo(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        match self
            .host
            .call(Call::SchedulerItems {
                session: self.id,
                kind: kind.to_string(),
            })
            .await?
        {
            Reply::SchedulerList(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        match self
            .host
            .call(Call::SchedulerForm {
                session: self.id,
                kind: kind.to_string(),
                id: id.map(str::to_string),
            })
            .await?
        {
            Reply::ObjectForm(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        match self
            .host
            .call(Call::SchedulerScript {
                session: self.id,
                kind: kind.to_string(),
                id: id.map(str::to_string),
                values: values.clone(),
            })
            .await?
        {
            Reply::Text(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        match self
            .host
            .call(Call::SchedulerSave {
                session: self.id,
                kind: kind.to_string(),
                id: id.map(str::to_string),
                values: values.clone(),
            })
            .await?
        {
            Reply::MaybeText(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        match self
            .host
            .call(Call::SchedulerDeleteScript {
                session: self.id,
                kind: kind.to_string(),
                id: id.to_string(),
            })
            .await?
        {
            Reply::Text(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        self.host
            .call(Call::SchedulerDelete {
                session: self.id,
                kind: kind.to_string(),
                id: id.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn scheduler_action_form(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
    ) -> Result<dbine_driver::ObjectForm> {
        match self
            .host
            .call(Call::SchedulerActionForm {
                session: self.id,
                kind: kind.to_string(),
                id: id.to_string(),
                action: action.to_string(),
            })
            .await?
        {
            Reply::ObjectForm(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        match self
            .host
            .call(Call::SchedulerActionScript {
                session: self.id,
                kind: kind.to_string(),
                id: id.to_string(),
                action: action.to_string(),
                values: values.clone(),
            })
            .await?
        {
            Reply::Text(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &dbine_driver::FormValues,
    ) -> Result<()> {
        self.host
            .call(Call::SchedulerAction {
                session: self.id,
                kind: kind.to_string(),
                id: id.to_string(),
                action: action.to_string(),
                values: values.clone(),
            })
            .await
            .map(|_| ())
    }
    async fn run_job_from(&mut self, id: &str, step: &str) -> Result<()> {
        self.host
            .call(Call::RunJobFrom {
                session: self.id,
                id: id.to_string(),
                step: step.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        self.host
            .call(Call::ClearJobHistory {
                session: self.id,
                id: id.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        match self
            .host
            .call(Call::SchedulerLogs { session: self.id })
            .await?
        {
            Reply::SchedulerLogs(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        match self
            .host
            .call(Call::FunctionCatalog { session: self.id })
            .await?
        {
            Reply::Functions(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        match self
            .host
            .call(Call::RoutineParameters {
                session: self.id,
                routine: routine.clone(),
            })
            .await?
        {
            Reply::Routines(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<dbine_driver::LookupRow>> {
        match self
            .host
            .call(Call::LookupRows {
                session: self.id,
                table: table.clone(),
                key_columns: key_columns.to_vec(),
                label_column: label_column.map(str::to_string),
                search: search.to_string(),
                limit,
            })
            .await?
        {
            Reply::LookupRows(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }

    /// A host built before the call answers `Unsupported` (its manifest
    /// doesn't say `supports_cell_value`, so the app doesn't ask it).
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        match self
            .host
            .call(Call::CellValue {
                session: self.id,
                request: req.clone(),
            })
            .await?
        {
            Reply::CellValue(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn job_script(&mut self, id: &str) -> Result<String> {
        match self
            .host
            .call(Call::JobScript {
                session: self.id,
                id: id.to_string(),
            })
            .await?
        {
            Reply::Text(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        match self
            .host
            .call(Call::CreateDatabaseChoices { session: self.id })
            .await?
        {
            Reply::Choices(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn create_database_with(
        &mut self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.host
            .call(Call::CreateDatabaseWith {
                session: self.id,
                name: name.to_string(),
                options: options.clone(),
            })
            .await
            .map(|_| ())
    }
    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        match self
            .host
            .call(Call::DatabaseProperties {
                session: self.id,
                database: database.to_string(),
            })
            .await?
        {
            Reply::DatabaseProperties(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.host
            .call(Call::AlterDatabase {
                session: self.id,
                database: database.to_string(),
                changes: changes.clone(),
            })
            .await
            .map(|_| ())
    }
    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        self.host
            .call(Call::CancelQuery {
                session: self.id,
                id: id.to_string(),
            })
            .await
            .map(|_| ())
    }
    async fn own_process_id(&mut self) -> Result<Option<String>> {
        match self
            .host
            .call(Call::OwnProcessId { session: self.id })
            .await
        {
            Ok(Reply::OwnProcessId(v)) => Ok(v),
            // A host built before the call: no engine progress.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn statement_progress(
        &mut self,
        id: &str,
    ) -> Result<Option<dbine_driver::StatementProgress>> {
        match self
            .host
            .call(Call::StatementProgress {
                session: self.id,
                id: id.to_string(),
            })
            .await
        {
            Ok(Reply::StatementProgress(v)) => Ok(v),
            // A host built before the call: nothing reported.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    /// A host built before the call answers `Unsupported`: the driver's
    /// dialect (`None`), as before. Any other failure is passed on, and the
    /// read-only check refuses the text: a newer host may be splitting with
    /// a mode the driver's dialect doesn't know.
    async fn effective_script_dialect(&mut self) -> Result<Option<dbine_driver::ScriptDialect>> {
        match self
            .host
            .call(Call::EffectiveScriptDialect { session: self.id })
            .await
        {
            Ok(Reply::Dialect(d)) => Ok(d),
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    /// A host built before the call answers `Unsupported`, passed on: the
    /// app reads it as "not available".
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        match self
            .host
            .call(Call::CheckSyntax {
                session: self.id,
                sql: sql.to_string(),
            })
            .await
        {
            Ok(Reply::SyntaxIssues(v)) => Ok(v),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        match self
            .host
            .call(Call::ServerSettings {
                session: self.id,
                database: database.map(str::to_string),
            })
            .await
        {
            Ok(Reply::ServerSettings(v)) => Ok(v),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn statement_stats(&mut self, sql: &str) -> Result<Option<dbine_driver::StatementStats>> {
        match self
            .host
            .call(Call::StatementStats {
                session: self.id,
                sql: sql.to_string(),
            })
            .await
        {
            Ok(Reply::StatementStats(v)) => Ok(v),
            // A host built before the call: the engine has nothing on it.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        match self
            .host
            .call(Call::TopStatements {
                session: self.id,
                opts: opts.clone(),
            })
            .await?
        {
            Reply::TopStatements(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn statement_plan(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
    ) -> Result<dbine_driver::StatementPlan> {
        match self
            .host
            .call(Call::StatementPlan {
                session: self.id,
                which: which.clone(),
            })
            .await?
        {
            Reply::StatementPlan(v) => Ok(*v),
            _ => Err(unexpected()),
        }
    }
    async fn plan_force_script(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
        force: bool,
    ) -> Result<String> {
        match self
            .host
            .call(Call::PlanForceScript {
                session: self.id,
                which: which.clone(),
                force,
            })
            .await?
        {
            Reply::PlanForceScript(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn profiler_start(&mut self, opts: &ProfilerOptions) -> Result<ProfilerStarted> {
        match self
            .host
            .call(Call::ProfilerStart {
                session: self.id,
                opts: opts.clone(),
            })
            .await?
        {
            Reply::ProfilerStarted(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn profiler_poll(&mut self) -> Result<Vec<ProfiledStatement>> {
        match self
            .host
            .call(Call::ProfilerPoll { session: self.id })
            .await?
        {
            Reply::Profiled(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn profiler_stop(&mut self) -> Result<()> {
        self.host
            .call(Call::ProfilerStop { session: self.id })
            .await
            .map(|_| ())
    }
    async fn scan_keys(&mut self, scan: &KeyScan) -> Result<KeyPage> {
        match self
            .host
            .call(Call::ScanKeys {
                session: self.id,
                scan: scan.clone(),
            })
            .await?
        {
            Reply::Keys(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn read_batches(&mut self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
        let (id, mut reply) = self.host.start(
            Call::ReadBatches {
                session: self.id,
                spec: spec.clone(),
            },
            etx,
        )?;
        let mut guard = AbortGuard {
            host: &self.host,
            id,
            done: false,
        };
        let (mut failed, mut begun) = (None, false);
        let r = loop {
            tokio::select! {
                biased;
                ev = erx.recv() => match ev {
                    Some(ev) => self.feed(id, ev, &sink, &mut failed, &mut begun),
                    None => break (&mut reply).await.unwrap_or_else(|_| Err(dead(&self.host.package))),
                },
                r = &mut reply => break r.unwrap_or_else(|_| Err(dead(&self.host.package))),
            }
        };
        guard.done = true;
        while let Ok(ev) = erx.try_recv() {
            self.feed(id, ev, &sink, &mut failed, &mut begun);
        }
        drop(guard);
        match r {
            // A driver published before batched reads: read through `execute`.
            Err(Error::Unsupported(_)) if !begun && spec.filter.is_none() => {
                self.read_via_execute(spec, sink).await
            }
            r => {
                let n = count(r)?;
                match failed {
                    Some(e) => Err(Error::Query(e)),
                    None => Ok(n),
                }
            }
        }
    }
    /// Only for drivers whose manifest says `supports_bulk_load` (an older
    /// host wouldn't understand the batches).
    async fn bulk_load(
        &mut self,
        spec: &LoadSpec,
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<u64> {
        count(
            self.host
                .with_batches(
                    Call::BulkLoad {
                        session: self.id,
                        spec: spec.clone(),
                        columns: columns.to_vec(),
                    },
                    source,
                    progress,
                )
                .await,
        )
    }
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        match self
            .host
            .call(Call::KeyRange {
                session: self.id,
                table: table.clone(),
                column: column.to_string(),
            })
            .await?
        {
            Reply::KeyRange(r) => Ok(r),
            _ => Err(unexpected()),
        }
    }
    async fn delta_summary(&mut self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        match self
            .host
            .call(Call::DeltaSummary {
                session: self.id,
                spec: spec.clone(),
            })
            .await?
        {
            Reply::Buckets(v) => Ok(v),
            _ => Err(unexpected()),
        }
    }
    async fn delta_apply(
        &mut self,
        spec: &DeltaSpec,
        buckets: &[i64],
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<DeltaResult> {
        let call = Call::DeltaApply {
            session: self.id,
            spec: spec.clone(),
            buckets: buckets.to_vec(),
            columns: columns.to_vec(),
        };
        match self.host.with_batches(call, source, progress).await? {
            Reply::Delta(r) => Ok(r),
            _ => Err(unexpected()),
        }
    }
    /// Only for drivers whose manifest lists `write_modes` (an older host
    /// wouldn't understand the call).
    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        let call = Call::WriteRows {
            session: self.id,
            spec: spec.clone(),
            columns: columns.to_vec(),
        };
        match self.host.with_batches(call, source, progress).await? {
            Reply::Written(r) => Ok(r),
            _ => Err(unexpected()),
        }
    }
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        match self
            .host
            .call(Call::Permissions {
                session: self.id,
                database: database.map(str::to_string),
            })
            .await
        {
            Ok(Reply::Permissions(p)) => Ok(p),
            // A host built before the check: nothing known, everything stays on.
            Err(Error::Unsupported(_)) => Ok(dbine_driver::Permissions::default()),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn transaction_state(&mut self) -> Result<Option<dbine_driver::TxState>> {
        match self
            .host
            .call(Call::TransactionState { session: self.id })
            .await
        {
            Ok(Reply::TxState(t)) => Ok(t),
            // A host built before the call: not tracked.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        match self
            .host
            .call(Call::SetAutocommit {
                session: self.id,
                on,
            })
            .await
        {
            Ok(_) => Ok(()),
            // A host built before the call: its sessions only autocommit.
            Err(Error::Unsupported(_)) if on => Ok(()),
            Err(e) => Err(e),
        }
    }
    async fn commit(&mut self) -> Result<()> {
        self.host
            .call(Call::Commit { session: self.id })
            .await
            .map(|_| ())
    }
    async fn rollback(&mut self) -> Result<()> {
        self.host
            .call(Call::Rollback { session: self.id })
            .await
            .map(|_| ())
    }
    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        match self
            .host
            .call(Call::HealthChecks {
                session: self.id,
                database: database.to_string(),
            })
            .await
        {
            Ok(Reply::HealthChecks(v)) => Ok(v),
            // A host built before the call: no checks of its own.
            Err(Error::Unsupported(_)) => Ok(Vec::new()),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        match self
            .host
            .call(Call::RowEstimates { session: self.id })
            .await
        {
            Ok(Reply::RowEstimates(v)) => Ok(v),
            // A host built before the call: none known.
            Err(Error::Unsupported(_)) => Ok(Vec::new()),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        match self
            .host
            .call(Call::ObjectComments { session: self.id })
            .await
        {
            Ok(Reply::ObjectComments(v)) => Ok(v),
            Err(Error::Unsupported(_)) => Ok(Vec::new()),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn search_code(
        &mut self,
        query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        match self
            .host
            .call(Call::SearchCode {
                session: self.id,
                query: query.clone(),
            })
            .await
        {
            Ok(Reply::CodeSearch(r)) => Ok(r),
            // A host built before the call: the app scans the definitions.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        match self
            .host
            .call(Call::ScriptChanges {
                session: self.id,
                text: text.to_string(),
            })
            .await
        {
            Ok(Reply::Changes(c)) => Ok(c),
            // A host built before the call: the app's language default.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        match self
            .host
            .call(Call::SearchValues {
                session: self.id,
                search: search.clone(),
            })
            .await
        {
            Ok(Reply::ValueSearch(r)) => Ok(r),
            // A host built before the call: the app takes its generic path.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        match self
            .host
            .call(Call::IndexUsage {
                session: self.id,
                table: table.clone(),
            })
            .await
        {
            Ok(Reply::IndexUsage(r)) => Ok(r),
            // A host built before the call: not reported.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        match self
            .host
            .call(Call::Dependents {
                session: self.id,
                target: target.clone(),
                scan: scan.clone(),
            })
            .await
        {
            Ok(Reply::Dependents(r)) => Ok(r),
            // A host built before the call: the generic scan, through its other calls.
            Err(Error::Unsupported(_)) => {
                dbine_driver::dependencies::scan(self, target, scan).await
            }
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        match self
            .host
            .call(Call::References {
                session: self.id,
                target: target.clone(),
                scan: scan.clone(),
            })
            .await
        {
            Ok(Reply::References(r)) => Ok(r),
            // A host built before the call: the generic scan, through its other calls.
            Err(Error::Unsupported(_)) => {
                dbine_driver::dependencies::references_scan(self, target, scan).await
            }
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn job_dependents(
        &mut self,
        database: &str,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        match self
            .host
            .call(Call::JobDependents {
                session: self.id,
                database: database.to_string(),
                target: target.clone(),
                scan: scan.clone(),
            })
            .await
        {
            Ok(Reply::JobDependents(r)) => Ok(r),
            // A host built before the call: the generic job scan, through
            // its jobs calls (empty where it has none).
            Err(Error::Unsupported(_)) => {
                dbine_driver::dependencies::job_dependents_scan(self, database, target, scan).await
            }
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        match self
            .host
            .call(Call::LineageGraph {
                session: self.id,
                database: database.to_string(),
                scope: scope.clone(),
                scan: scan.clone(),
            })
            .await
        {
            Ok(Reply::LineageGraph(r)) => Ok(r),
            // A host built before the call: the generic scan, through its other calls.
            Err(Error::Unsupported(_)) => {
                dbine_driver::dependencies::graph_scan(self, database, scope, scan).await
            }
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn job_references(
        &mut self,
        database: &str,
        job_id: &str,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        match self
            .host
            .call(Call::JobReferences {
                session: self.id,
                database: database.to_string(),
                job_id: job_id.to_string(),
                scan: scan.clone(),
            })
            .await
        {
            Ok(Reply::JobReferences(r)) => Ok(r),
            Err(Error::Unsupported(_)) => {
                dbine_driver::dependencies::job_references_scan(self, database, job_id, scan).await
            }
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        match self.host.call(Call::ListSchemas { session: self.id }).await {
            Ok(Reply::Schemas(v)) => Ok(v),
            // A host built before the call: the explorer derives the schemas from the objects.
            Err(Error::Unsupported(_)) => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(unexpected()),
        }
    }
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        // A host built before the call answers `Unsupported`, as a driver
        // without it does: the app pages `list_objects` itself.
        match self
            .host
            .call(Call::ListObjectsPage {
                session: self.id,
                query: query.clone(),
            })
            .await?
        {
            Reply::ObjectPage(p) => Ok(p),
            _ => Err(unexpected()),
        }
    }
    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::proto::read_frame;
    use dbine_driver::transfer::BatchSink;
    use dbine_driver::ResultColumn;
    use std::os::unix::net::UnixStream;
    use std::sync::Condvar;
    use std::time::Duration;

    type Out = Arc<Mutex<UnixStream>>;

    fn reply(out: &Out, id: u64, result: std::result::Result<Reply, WireError>) {
        write_frame(&mut *out.lock().unwrap(), &FromHost::Reply { id, result }).unwrap();
    }

    /// A host published before `ReadBatches`: `cat` echoes the app's calls
    /// back to this thread, which answers them through `out`.
    fn old_host(rows: u64) -> Arc<Host> {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        let mut calls = BufReader::new(child.stdout.take().unwrap());
        let (theirs, ours) = UnixStream::pair().unwrap();
        let out: Out = Arc::new(Mutex::new(ours));
        std::thread::spawn(move || {
            while let Ok(Some(msg)) = read_frame::<ToHost>(&mut calls) {
                let ToHost::Call { id, call } = msg else {
                    continue;
                };
                match call {
                    Call::ReadBatches { .. } => reply(
                        &out,
                        id,
                        Err(WireError::from(&Error::Unsupported("versión vieja".into()))),
                    ),
                    Call::BrowseQuery { .. } => {
                        reply(&out, id, Ok(Reply::Text("SELECT * FROM t".into())))
                    }
                    Call::ServerVersion { .. } => reply(&out, id, Ok(Reply::Text("1".into()))),
                    Call::Execute { .. } => {
                        let out = out.clone();
                        std::thread::spawn(move || {
                            let columns = vec![ResultColumn {
                                name: "id".into(),
                                type_name: String::new(),
                                vector: None,
                            }];
                            let _ = write_frame(
                                &mut *out.lock().unwrap(),
                                &FromHost::SinkBegin {
                                    id,
                                    index: 0,
                                    columns,
                                },
                            );
                            for i in 0..rows {
                                let row = FromHost::SinkRow {
                                    id,
                                    index: 0,
                                    row: vec![serde_json::json!(i)],
                                };
                                if write_frame(&mut *out.lock().unwrap(), &row).is_err() {
                                    return;
                                }
                            }
                            reply(&out, id, Ok(Reply::Run(QueryOutcome::default(), None)));
                        });
                    }
                    _ => {}
                }
            }
        });
        Host::attach("viejo", "", stdin, BufReader::new(theirs), Some(child))
    }

    /// A host published before `RunReadOnly`: its `Call` doesn't have it, so
    /// (as `host::run` does) the frame doesn't decode and it answers
    /// `Unsupported` through `unknown_call`. The app must read that as
    /// "not enforced" (`Error::Unsupported`), never as another error.
    #[tokio::test]
    async fn an_old_host_answers_run_read_only_unsupported() {
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        enum OldCall {
            ServerVersion { session: u64 },
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        enum OldToHost {
            Call { id: u64, call: OldCall },
        }
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        let mut calls = BufReader::new(child.stdout.take().unwrap());
        let (theirs, ours) = UnixStream::pair().unwrap();
        let out: Out = Arc::new(Mutex::new(ours));
        std::thread::spawn(move || {
            while let Ok(Some(body)) = crate::proto::read_raw(&mut calls) {
                match rmp_serde::from_slice::<OldToHost>(&body) {
                    Ok(OldToHost::Call {
                        id,
                        call: OldCall::ServerVersion { .. },
                    }) => reply(&out, id, Ok(Reply::Text("1".into()))),
                    Err(_) => {
                        if let Some((id, name)) = crate::proto::unknown_call(&body) {
                            let e = Error::Unsupported(format!(
                                "esta versión del driver no tiene «{name}»"
                            ));
                            reply(&out, id, Err(WireError::from(&e)));
                        }
                    }
                }
            }
        });
        let host = Host::attach("viejo", "", stdin, BufReader::new(theirs), Some(child));
        let mut s = RemoteSession {
            host,
            id: 1,
            interruptible: false,
            tls_pin_seen: None,
        };
        let mut out = QueryOutcome::default();
        let r = tokio::time::timeout(
            Duration::from_secs(5),
            s.run_read_only("SELECT 1", 10, &mut out),
        )
        .await
        .unwrap();
        assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
        assert!(out.results.is_empty());
        // The channel is still up.
        assert_eq!(s.server_version().await.unwrap(), "1");
        // The estimate's calls read the older host's refusal as "nothing
        // reported", the contract's default.
        assert_eq!(s.own_process_id().await.unwrap(), None);
        assert_eq!(s.statement_progress("53").await.unwrap(), None);
        assert_eq!(s.statement_stats("SELECT 1").await.unwrap(), None);
        // "Consultas costosas" has no default to fall back on.
        assert!(matches!(
            s.top_statements(&Default::default()).await,
            Err(Error::Unsupported(_))
        ));
        // How the session reads a script: the driver's dialect, as before.
        assert_eq!(s.effective_script_dialect().await.unwrap(), None);
        // A routine's parameters: the call reaches the host, and its refusal
        // comes back as `Unsupported`, which the app reads as none.
        let routine = ObjectRef {
            kind: "procedure".into(),
            schema: Some("dbo".into()),
            name: "p".into(),
        };
        match s.routine_parameters(&routine).await {
            Err(Error::Unsupported(m)) => assert!(m.contains("RoutineParameters"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    /// A host that knows `EffectiveScriptDialect` but fails to answer it
    /// (anything but `Unsupported`): the session passes the error on, and a
    /// read-only check over it refuses the text instead of reading it with
    /// the driver's dialect, since the host may be splitting with a mode
    /// that dialect doesn't know. Nothing reaches `Execute`.
    #[tokio::test]
    async fn a_failed_dialect_answer_fails_the_read_only_check_closed() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        let mut calls = BufReader::new(child.stdout.take().unwrap());
        let (theirs, ours) = UnixStream::pair().unwrap();
        let out: Out = Arc::new(Mutex::new(ours));
        let executed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran = executed.clone();
        std::thread::spawn(move || {
            while let Ok(Some(msg)) = read_frame::<ToHost>(&mut calls) {
                let ToHost::Call { id, call } = msg else {
                    continue;
                };
                match call {
                    Call::EffectiveScriptDialect { .. } => reply(
                        &out,
                        id,
                        Err(WireError::from(&Error::Connect("host down".into()))),
                    ),
                    Call::Execute { .. } => {
                        ran.store(true, std::sync::atomic::Ordering::SeqCst);
                        reply(&out, id, Ok(Reply::Run(QueryOutcome::default(), None)));
                    }
                    _ => {}
                }
            }
        });
        let host = Host::attach("nuevo", "", stdin, BufReader::new(theirs), Some(child));
        let mut s = RemoteSession {
            host,
            id: 1,
            interruptible: false,
            tls_pin_seen: None,
        };
        assert!(matches!(
            s.effective_script_dialect().await,
            Err(Error::Connect(_))
        ));
        let mut ro = dbine_driver::read_only::ReadOnlySession::with_dialect(
            Box::new(s),
            dbine_driver::ScriptDialect::generic(),
        );
        let mut q = QueryOutcome::default();
        let r = tokio::time::timeout(Duration::from_secs(5), ro.execute("SELECT 1", 10, &mut q))
            .await
            .unwrap();
        assert!(r.is_err(), "{r:?}");
        assert!(!executed.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// A host published before `ScriptChanges` answers `Unsupported`: the
    /// session says nothing (`None`), so the app uses the language default,
    /// where every unit it can't tell is a read asks. Never "no changes".
    #[tokio::test]
    async fn an_old_host_leaves_script_changes_to_the_app() {
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        enum OldCall {
            ServerVersion { session: u64 },
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        enum OldToHost {
            Call { id: u64, call: OldCall },
        }
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        let mut calls = BufReader::new(child.stdout.take().unwrap());
        let (theirs, ours) = UnixStream::pair().unwrap();
        let out: Out = Arc::new(Mutex::new(ours));
        std::thread::spawn(move || {
            while let Ok(Some(body)) = crate::proto::read_raw(&mut calls) {
                match rmp_serde::from_slice::<OldToHost>(&body) {
                    Ok(OldToHost::Call { id, .. }) => reply(&out, id, Ok(Reply::Text("1".into()))),
                    Err(_) => {
                        if let Some((id, name)) = crate::proto::unknown_call(&body) {
                            let e = Error::Unsupported(format!(
                                "esta versión del driver no tiene «{name}»"
                            ));
                            reply(&out, id, Err(WireError::from(&e)));
                        }
                    }
                }
            }
        });
        let host = Host::attach("viejo", "", stdin, BufReader::new(theirs), Some(child));
        let mut s = RemoteSession {
            host,
            id: 1,
            interruptible: false,
            tls_pin_seen: None,
        };
        let r = tokio::time::timeout(Duration::from_secs(5), s.script_changes("SET k v"))
            .await
            .unwrap();
        assert_eq!(r.unwrap(), None);
        // The channel is still up.
        assert_eq!(s.server_version().await.unwrap(), "1");
    }

    /// A host published before `SearchValues` answers `Unsupported`: the
    /// app takes its generic path (`None`), and the channel stays up.
    #[tokio::test]
    async fn an_old_host_leaves_value_search_to_the_app() {
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        enum OldCall {
            ServerVersion { session: u64 },
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        enum OldToHost {
            Call { id: u64, call: OldCall },
        }
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        let mut calls = BufReader::new(child.stdout.take().unwrap());
        let (theirs, ours) = UnixStream::pair().unwrap();
        let out: Out = Arc::new(Mutex::new(ours));
        std::thread::spawn(move || {
            while let Ok(Some(body)) = crate::proto::read_raw(&mut calls) {
                match rmp_serde::from_slice::<OldToHost>(&body) {
                    Ok(OldToHost::Call {
                        id,
                        call: OldCall::ServerVersion { .. },
                    }) => reply(&out, id, Ok(Reply::Text("1".into()))),
                    Err(_) => {
                        if let Some((id, name)) = crate::proto::unknown_call(&body) {
                            let e = Error::Unsupported(format!(
                                "esta versión del driver no tiene «{name}»"
                            ));
                            reply(&out, id, Err(WireError::from(&e)));
                        }
                    }
                }
            }
        });
        let host = Host::attach("viejo", "", stdin, BufReader::new(theirs), Some(child));
        let mut s = RemoteSession {
            host,
            id: 1,
            interruptible: false,
            tls_pin_seen: None,
        };
        let search = dbine_driver::ValueSearch {
            value: "x".into(),
            ..Default::default()
        };
        let r = tokio::time::timeout(Duration::from_secs(5), s.search_values(&search))
            .await
            .unwrap();
        assert!(matches!(r, Ok(None)), "{r:?}");
        assert_eq!(s.server_version().await.unwrap(), "1");
    }

    /// A sink that holds its first batch until the test lets it go, the way
    /// a migration's window holds the reader while the target writes.
    #[derive(Default)]
    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    struct Held {
        gate: Arc<Gate>,
        rows: usize,
    }

    impl BatchSink for Held {
        fn begin(&mut self, _: &[TransferColumn]) -> std::io::Result<()> {
            Ok(())
        }
        fn batch(&mut self, b: RowBatch) -> std::io::Result<()> {
            let mut s = self.gate.state.lock().unwrap();
            s.0 = true;
            self.gate.cv.notify_all();
            while !s.1 {
                s = self.gate.cv.wait(s).unwrap();
            }
            self.rows += b.len();
            Ok(())
        }
    }

    /// The fallback read of an old host must not wait on the app's sink in
    /// the host's reader thread: another call on the same host (the
    /// target's insert, in a copy between two connections of one driver)
    /// still gets its reply while the sink is full.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_old_hosts_fallback_read_leaves_the_reader_free() {
        let rows = 5_000;
        let host = old_host(rows);
        let mut reader = RemoteSession {
            host: host.clone(),
            id: 1,
            interruptible: false,
            tls_pin_seen: None,
        };
        let mut other = RemoteSession {
            host: host.clone(),
            id: 2,
            interruptible: false,
            tls_pin_seen: None,
        };
        let gate = Arc::new(Gate::default());
        let held = Arc::new(Mutex::new(Held {
            gate: gate.clone(),
            rows: 0,
        }));
        let sink: BatchSinkRef = held.clone();
        let read = tokio::spawn(async move {
            let spec = ReadSpec {
                table: ObjectRef {
                    kind: "table".into(),
                    schema: None,
                    name: "t".into(),
                },
                columns: None,
                filter: None,
            };
            reader.read_batches(&spec, sink).await
        });
        {
            let g = gate.clone();
            tokio::task::spawn_blocking(move || {
                let mut s = g.state.lock().unwrap();
                while !s.0 {
                    s = g.cv.wait(s).unwrap();
                }
            })
            .await
            .unwrap();
        }

        let answered = tokio::time::timeout(Duration::from_secs(5), other.server_version()).await;
        // Let the sink go before asserting, so a failure doesn't hang the test.
        gate.state.lock().unwrap().1 = true;
        gate.cv.notify_all();
        assert!(
            matches!(answered, Ok(Ok(ref v)) if v == "1"),
            "the other call got no reply: {answered:?}"
        );
        assert_eq!(read.await.unwrap().unwrap(), rows);
        assert_eq!(held.lock().unwrap().rows as u64, rows);
    }

    /// A fake host: a script that greets as `version` and answers its k-th
    /// call with `replies[k-1]`. Python reads the frames (it doesn't need
    /// to understand them); the frames are made here.
    fn fake_host(dir: &std::path::Path, name: &str, version: &str, replies: &[Reply]) -> PathBuf {
        let data = dir.join(name);
        std::fs::create_dir_all(&data).unwrap();
        let frame = |m: &dyn Fn(&mut Vec<u8>)| {
            let mut v = Vec::new();
            m(&mut v);
            v
        };
        std::fs::write(
            data.join("ready.bin"),
            frame(&|v| {
                write_frame(
                    v,
                    &Ready {
                        protocol: PROTOCOL,
                        version: version.into(),
                        drivers: vec![],
                    },
                )
                .unwrap()
            }),
        )
        .unwrap();
        for (i, r) in replies.iter().enumerate() {
            let id = i as u64 + 1;
            let bytes = match r {
                Reply::Session {
                    id: s,
                    interruptible,
                    tls_pin_seen,
                } => frame(&|v| {
                    write_frame(
                        v,
                        &FromHost::Reply {
                            id,
                            result: Ok(Reply::Session {
                                id: *s,
                                interruptible: *interruptible,
                                tls_pin_seen: tls_pin_seen.clone(),
                            }),
                        },
                    )
                    .unwrap()
                }),
                Reply::Text(t) => frame(&|v| {
                    write_frame(
                        v,
                        &FromHost::Reply {
                            id,
                            result: Ok(Reply::Text(t.clone())),
                        },
                    )
                    .unwrap()
                }),
                _ => unreachable!(),
            };
            std::fs::write(data.join(format!("reply-{id}.bin")), bytes).unwrap();
        }
        let py = dir.join("fake_host.py");
        std::fs::write(
            &py,
            "import os, struct, sys\n\
             d = sys.argv[1]\n\
             i, o = sys.stdin.buffer, sys.stdout.buffer\n\
             def frame():\n    h = i.read(4)\n    if len(h) < 4: return None\n    return i.read(struct.unpack('<I', h)[0])\n\
             frame()\n\
             o.write(open(os.path.join(d, 'ready.bin'), 'rb').read()); o.flush()\n\
             k = 0\n\
             while frame() is not None:\n    k += 1\n    p = os.path.join(d, 'reply-%d.bin' % k)\n    if os.path.exists(p):\n        o.write(open(p, 'rb').read()); o.flush()\n",
        )
        .unwrap();
        script(
            dir,
            name,
            &format!("exec python3 {} {}", py.display(), data.display()),
        )
    }

    fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join(format!("{name}.sh"));
        std::fs::write(&exe, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    fn target(exe: &std::path::Path, id: &str) -> Target {
        Target {
            exe: exe.to_path_buf(),
            id: Some(id.into()),
            check_version: true,
        }
    }

    /// The test's source: gives `now`; a bad host switches it to `fallback`.
    struct Src {
        now: Mutex<Target>,
        fallback: Option<Target>,
        bad: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl HostSource for Src {
        async fn resolve(&self) -> Result<Target> {
            Ok(self.now.lock().unwrap().clone())
        }
        fn bad(&self, id: &str, reason: &str) {
            self.bad.lock().unwrap().push((id.into(), reason.into()));
            if let Some(f) = &self.fallback {
                *self.now.lock().unwrap() = f.clone();
            }
        }
    }

    fn src(now: Target, fallback: Option<Target>) -> Arc<Src> {
        Arc::new(Src {
            now: Mutex::new(now),
            fallback,
            bad: Mutex::new(Vec::new()),
        })
    }

    fn text(r: Result<Reply>) -> String {
        match r {
            Ok(Reply::Text(t)) => t,
            Ok(Reply::Session { id, .. }) => format!("session {id}"),
            other => format!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_new_version_serves_new_connections_and_the_old_one_keeps_its_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let replies = |t: &str| {
            [
                Reply::Session {
                    id: 1,
                    interruptible: false,
                    tls_pin_seen: None,
                },
                Reply::Text(t.into()),
            ]
        };
        let a = fake_host(dir.path(), "a", "1.0.0+p1.e3", &replies("A"));
        let b = fake_host(dir.path(), "b", "1.0.1+p1.e3", &replies("B"));
        let source = src(target(&a, "1.0.0+p1.e3"), None);
        let launcher = Launcher::new("fake", None, source.clone());

        let old = launcher.get().await.unwrap();
        assert_eq!(old.version(), "1.0.0+p1.e3");
        assert_eq!(text(old.call(Call::Manifest).await), "session 1");
        assert!(
            Arc::ptr_eq(&old, &launcher.get().await.unwrap()),
            "same version: same host"
        );

        // The update: the next connection gets B.
        *source.now.lock().unwrap() = target(&b, "1.0.1+p1.e3");
        let new = launcher.get().await.unwrap();
        assert_eq!(new.version(), "1.0.1+p1.e3");
        assert!(!Arc::ptr_eq(&old, &new));
        assert_eq!(launcher.running_version().as_deref(), Some("1.0.1+p1.e3"));
        assert!(Arc::ptr_eq(&new, &launcher.get().await.unwrap()));

        // The old session's host still answers.
        assert!(old.is_alive());
        assert_eq!(text(old.call(Call::Manifest).await), "A");
        assert_eq!(text(new.call(Call::Manifest).await), "session 1");
        assert_eq!(text(new.call(Call::Manifest).await), "B");
        assert!(source.bad.lock().unwrap().is_empty());
    }

    /// A dialer to the fake host: its stdin and stdout as the stream, as a
    /// gateway's WebSocket would carry them.
    struct ToFake(PathBuf, Mutex<u32>);

    #[async_trait]
    impl Dialer for ToFake {
        async fn dial(
            &self,
            _package: &str,
        ) -> Result<(
            Box<dyn std::io::Write + Send>,
            Box<dyn std::io::Read + Send>,
        )> {
            *self.1.lock().unwrap() += 1;
            // The fake host was just written: busy while a child another
            // test forked meanwhile still holds it open.
            let mut child = spawn_when_free(
                Command::new(&self.0)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
            )
            .unwrap();
            let w = child.stdin.take().unwrap();
            let r = child.stdout.take().unwrap();
            // The process lives as long as its stream.
            std::mem::forget(child);
            Ok((Box::new(BufWriter::new(w)), Box::new(BufReader::new(r))))
        }
    }

    #[tokio::test]
    async fn a_dialed_host_answers_and_is_dialed_again_when_its_stream_ends() {
        let dir = tempfile::tempdir().unwrap();
        let replies = [
            Reply::Session {
                id: 7,
                interruptible: false,
                tls_pin_seen: None,
            },
            Reply::Text("over the gateway".into()),
        ];
        let exe = fake_host(dir.path(), "gw", "1.4.2", &replies);
        let dialer = Arc::new(ToFake(exe, Mutex::new(0)));
        let launcher = Launcher::dialed("fake", dialer.clone());
        let h = launcher.get().await.unwrap();
        assert_eq!(h.version(), "1.4.2");
        assert_eq!(h.pid(), 0, "dialed: pid 0");
        assert_eq!(text(h.call(Call::Manifest).await), "session 7");
        assert_eq!(text(h.call(Call::Manifest).await), "over the gateway");
        assert!(Arc::ptr_eq(&h, &launcher.get().await.unwrap()));
        assert_eq!(*dialer.1.lock().unwrap(), 1);

        // The stream ends (the fake host has no more replies and the third
        // call goes unanswered; drop it as a closed socket would): a new
        // dial on the next get.
        h.fail_all();
        let again = launcher.get().await.unwrap();
        assert!(!Arc::ptr_eq(&h, &again));
        assert_eq!(*dialer.1.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn a_host_that_exits_before_greeting_is_bad_and_the_previous_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let broken = script(dir.path(), "broken", "exit 3");
        let prev = fake_host(dir.path(), "prev", "1.0.0+p1.e3", &[]);
        let source = src(
            target(&broken, "1.0.1+p1.e3"),
            Some(target(&prev, "1.0.0+p1.e3")),
        );
        let launcher = Launcher::new("fake", None, source.clone());
        let h = launcher.get().await.unwrap();
        assert_eq!(h.version(), "1.0.0+p1.e3");
        let bad = source.bad.lock().unwrap().clone();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, "1.0.1+p1.e3");
        assert!(
            bad[0].1.contains("se cerró antes de estar listo"),
            "{}",
            bad[0].1
        );
    }

    /// A host still open for writing (here by the test; in the app, by a
    /// child another thread forked while the file was being written, until
    /// that child execs) can't be executed for a moment, ETXTBSY on Linux:
    /// it starts once it's free and isn't taken for a broken host.
    #[tokio::test]
    async fn a_host_busy_for_a_moment_starts_and_is_not_bad() {
        let dir = tempfile::tempdir().unwrap();
        let busy = fake_host(dir.path(), "busy", "1.0.1+p1.e3", &[]);
        let prev = fake_host(dir.path(), "prev", "1.0.0+p1.e3", &[]);
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&busy)
            .unwrap();
        let free = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(writer);
        });
        let source = src(
            target(&busy, "1.0.1+p1.e3"),
            Some(target(&prev, "1.0.0+p1.e3")),
        );
        let launcher = Launcher::new("fake", None, source.clone());
        let h = launcher.get().await.unwrap();
        free.join().unwrap();
        let bad = source.bad.lock().unwrap().clone();
        assert_eq!(h.version(), "1.0.1+p1.e3", "{bad:?}");
        assert!(bad.is_empty(), "{bad:?}");
    }

    #[tokio::test]
    async fn a_host_that_says_another_version_is_bad() {
        let dir = tempfile::tempdir().unwrap();
        let liar = fake_host(dir.path(), "liar", "0.9.0+p1.e3", &[]);
        let prev = fake_host(dir.path(), "prev", "1.0.0+p1.e3", &[]);
        let source = src(
            target(&liar, "1.0.1+p1.e3"),
            Some(target(&prev, "1.0.0+p1.e3")),
        );
        let launcher = Launcher::new("fake", None, source.clone());
        assert_eq!(launcher.get().await.unwrap().version(), "1.0.0+p1.e3");
        let bad = source.bad.lock().unwrap().clone();
        assert_eq!(bad.len(), 1);
        assert!(
            bad[0].1.contains("dice ser la versión 0.9.0+p1.e3"),
            "{}",
            bad[0].1
        );

        // Without anything else to go to, the error reaches the connection.
        let source = src(target(&liar, "1.0.1+p1.e3"), None);
        let launcher = Launcher::new("fake", None, source.clone());
        assert!(matches!(launcher.get().await, Err(Error::Connect(_))));
        assert_eq!(source.bad.lock().unwrap().len(), 1);

        // Unchecked (the app's own version): taken as it is.
        let source = src(
            Target {
                check_version: false,
                ..target(&liar, "1.0.1+p1.e3")
            },
            None,
        );
        assert_eq!(
            Launcher::new("fake", None, source)
                .get()
                .await
                .unwrap()
                .version(),
            "0.9.0+p1.e3"
        );
    }
}
