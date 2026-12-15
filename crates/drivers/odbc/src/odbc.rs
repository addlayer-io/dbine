//! Thin safe layer over the raw function table: handles that free
//! themselves, diagnostics, and reading cells as JSON.

use crate::ffi::*;
use dbine_driver::{json_bytes, json_f64, json_i64, json_u64, Error, Result};
use serde_json::Value;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// A raw handle that can cross threads. ODBC 3 handles are thread-safe at
/// the driver-manager level; we still serialize all use of a connection
/// behind a mutex, except `SQLCancel`, which ODBC allows from another thread.
#[derive(Clone, Copy)]
pub struct H(pub Handle);
// SAFETY: see above.
unsafe impl Send for H {}
unsafe impl Sync for H {}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from_wide(buf: &[u16]) -> String {
    String::from_utf16_lossy(buf)
}

fn ok(rc: SqlReturn) -> bool {
    rc == SQL_SUCCESS || rc == SQL_SUCCESS_WITH_INFO
}

/// A length or indicator the driver wrote into an `SQLLEN`. A driver built
/// with a 32-bit `SQLLEN` under a 64-bit driver manager (IBM's macOS
/// clidriver, `libdb2.dylib`, under unixODBC) writes only the low half:
/// it's sign-extended from there, so NULL (-1) and SQL_NO_TOTAL (-4) read
/// as such ([`Conn::len32`]).
pub fn sql_len(raw: SqlLen, len32: bool) -> SqlLen {
    if len32 {
        raw as i32 as SqlLen
    } else {
        raw
    }
}

/// [`sql_len`] for an `SQLULEN` (a column size, the rows fetched).
pub fn sql_ulen(raw: SqlULen, len32: bool) -> SqlULen {
    if len32 {
        raw as u32 as SqlULen
    } else {
        raw
    }
}

/// What [`Conn::probe_len32`] puts in the indicator: a driver that writes
/// 64 bits overwrites the high half, one that writes 32 leaves it.
const LEN_SENTINEL: SqlLen = 0x1111_1111_1111_1111;

/// Whether an indicator that held [`LEN_SENTINEL`] and got a NULL's -1
/// was written as 32 bits.
fn wrote_32_bits(ind: SqlLen) -> bool {
    (ind as u64) >> 32 == (LEN_SENTINEL as u64) >> 32 && ind as i32 == SQL_NULL_DATA as i32
}

#[derive(Debug, Clone)]
pub struct Diag {
    pub state: String,
    /// The engine's own code (SQLCODE, error number); 0 when it gives none.
    pub native: i32,
    pub message: String,
}

impl Diag {
    /// A server message (not an error) as the script log shows it:
    /// SQLSTATE class 01 is a warning, except `01000` ("general warning"),
    /// which is how PRINT-like output arrives.
    pub fn to_message(&self) -> dbine_driver::Message {
        let level = if self.state.starts_with("01") && self.state != "01000" {
            dbine_driver::MessageLevel::Warning
        } else {
            dbine_driver::MessageLevel::Info
        };
        let code = if self.native != 0 {
            self.native.to_string()
        } else {
            self.state.clone()
        };
        dbine_driver::Message {
            level,
            text: self.message.clone(),
            code: Some(code).filter(|c| !c.is_empty()),
            ..Default::default()
        }
    }
}

/// Every diagnostic record on a handle.
pub fn diags(api: &Api, htype: i16, h: Handle) -> Vec<Diag> {
    let mut out = Vec::new();
    for rec in 1..=32i16 {
        let mut state = [0u16; 6];
        let mut native = 0i32;
        let mut msg = vec![0u16; 2048];
        let mut len = 0i16;
        // SAFETY: buffers sized as declared.
        let rc = unsafe {
            (api.SQLGetDiagRecW)(
                htype,
                h,
                rec,
                state.as_mut_ptr(),
                &mut native,
                msg.as_mut_ptr(),
                msg.len() as i16,
                &mut len,
            )
        };
        if !ok(rc) {
            break;
        }
        let len = (len.max(0) as usize).min(msg.len() - 1);
        out.push(Diag {
            state: from_wide(&state[..5]),
            native,
            message: clean_message(&from_wide(&msg[..len])),
        });
    }
    out
}

/// Drops the `[vendor][driver][server]` prefixes ODBC stacks on messages.
pub fn clean_message(m: &str) -> String {
    let mut s = m.trim();
    while s.starts_with('[') {
        match s.find(']') {
            Some(i) => s = s[i + 1..].trim_start(),
            None => break,
        }
    }
    if s.is_empty() {
        m.trim().to_string()
    } else {
        s.to_string()
    }
}

fn join(d: &[Diag]) -> String {
    let msgs: Vec<&str> = d
        .iter()
        .map(|d| d.message.as_str())
        .filter(|m| !m.is_empty())
        .collect();
    if msgs.is_empty() {
        "error ODBC sin diagnóstico".into()
    } else {
        msgs.join("\n")
    }
}

/// Error while connecting.
pub fn connect_error(d: &[Diag]) -> Error {
    let msg = join(d);
    if d.iter().any(|d| d.state == "28000") {
        Error::AuthFailed(msg)
    } else if d.iter().any(|d| {
        matches!(d.state.as_str(), "IM002" | "IM003") || d.message.contains("Can't open lib")
    }) {
        Error::Connect(format!(
            "{msg}\nEl driver ODBC indicado no está instalado o no está registrado en odbcinst.ini. Drivers instalados: {}.",
            installed_drivers_text()
        ))
    } else {
        Error::Connect(msg)
    }
}

fn installed_drivers_text() -> String {
    match crate::installed_odbc_drivers() {
        Ok(v) if !v.is_empty() => v.join(", "),
        Ok(_) => "ninguno".into(),
        Err(_) => "no se pudieron listar".into(),
    }
}

/// Error from a statement: the first record's SQLSTATE and native code
/// (SQLCODE, error number). A connection failure (class 08) ends the script.
pub fn query_error(d: &[Diag]) -> Error {
    if d.iter().any(|d| d.state == "HY008") {
        return Error::Cancelled;
    }
    let Some(first) = d.iter().find(|d| !d.state.starts_with("01")).or(d.first()) else {
        return Error::Query(join(d));
    };
    let mut e = dbine_driver::ScriptError::new(join(d));
    if !first.state.is_empty() && first.state != "00000" {
        e = e.with_sqlstate(first.state.clone());
    }
    if first.native != 0 {
        e = e.with_code(first.native.to_string());
    }
    if first.state.starts_with("08") {
        e = e.fatal();
    }
    e.into()
}

pub struct Env {
    pub api: &'static Api,
    pub h: H,
}

impl Env {
    pub fn new(api: &'static Api) -> Result<Env> {
        let mut h: Handle = ptr::null_mut();
        // SAFETY: plain ODBC calls with valid out-pointers.
        unsafe {
            if !ok((api.SQLAllocHandle)(
                SQL_HANDLE_ENV,
                ptr::null_mut(),
                &mut h,
            )) {
                return Err(Error::Connect("no se pudo crear el entorno ODBC".into()));
            }
            let env = Env { api, h: H(h) };
            if !ok((api.SQLSetEnvAttr)(
                h,
                SQL_ATTR_ODBC_VERSION,
                SQL_OV_ODBC3 as *mut c_void,
                0,
            )) {
                return Err(connect_error(&diags(api, SQL_HANDLE_ENV, h)));
            }
            Ok(env)
        }
    }

    /// Installed drivers (odbcinst.ini / the Windows registry).
    pub fn drivers(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut dir = SQL_FETCH_FIRST;
        loop {
            let mut desc = vec![0u16; 512];
            let mut dlen = 0i16;
            let mut attrs = vec![0u16; 4096];
            let mut alen = 0i16;
            // SAFETY: buffers sized as declared.
            let rc = unsafe {
                (self.api.SQLDriversW)(
                    self.h.0,
                    dir,
                    desc.as_mut_ptr(),
                    desc.len() as i16,
                    &mut dlen,
                    attrs.as_mut_ptr(),
                    attrs.len() as i16,
                    &mut alen,
                )
            };
            if !ok(rc) {
                break;
            }
            let n = (dlen.max(0) as usize).min(desc.len() - 1);
            out.push(from_wide(&desc[..n]));
            dir = SQL_FETCH_NEXT;
        }
        out
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and freed once.
        unsafe { (self.api.SQLFreeHandle)(SQL_HANDLE_ENV, self.h.0) };
    }
}

pub struct Conn {
    pub api: &'static Api,
    pub dbc: H,
    /// Db2 LUW 12.1.2 or later: its CLI describes a VECTOR column as text,
    /// so the vector columns are looked up in the catalog
    /// ([`crate::vector::result_types`]).
    pub vector_catalog: bool,
    /// The driver writes 32-bit lengths into `SQLLEN`s ([`sql_len`],
    /// [`Self::probe_len32`]): lengths are read from their low half, and
    /// row and parameter arrays have one row (their stride would be wrong).
    pub len32: bool,
    connected: bool,
    // Dropped after the connection handle (see Drop).
    _env: Env,
}

pub struct ConnectOptions<'a> {
    pub conn_str: &'a str,
    pub login_timeout_secs: usize,
    pub read_only: bool,
    /// Switch to this catalog after connecting (SQL_ATTR_CURRENT_CATALOG).
    pub catalog: Option<&'a str>,
}

impl Conn {
    pub fn open(api: &'static Api, o: &ConnectOptions) -> Result<Conn> {
        let env = Env::new(api)?;
        let mut h: Handle = ptr::null_mut();
        // SAFETY: plain ODBC calls; string buffers outlive the calls.
        unsafe {
            if !ok((api.SQLAllocHandle)(SQL_HANDLE_DBC, env.h.0, &mut h)) {
                return Err(connect_error(&diags(api, SQL_HANDLE_ENV, env.h.0)));
            }
            let mut conn = Conn {
                api,
                dbc: H(h),
                vector_catalog: false,
                len32: false,
                connected: false,
                _env: env,
            };
            (api.SQLSetConnectAttrW)(
                h,
                SQL_ATTR_LOGIN_TIMEOUT,
                o.login_timeout_secs as *mut c_void,
                0,
            );
            let cs = wide(o.conn_str);
            let rc = (api.SQLDriverConnectW)(
                h,
                ptr::null_mut(),
                cs.as_ptr(),
                cs.len() as i16,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                SQL_DRIVER_NOPROMPT,
            );
            if !ok(rc) {
                return Err(connect_error(&diags(api, SQL_HANDLE_DBC, h)));
            }
            conn.connected = true;
            if o.read_only {
                // A hint for many drivers, enforced by some (DB2, Informix…);
                // the app's keyword guard covers the rest.
                let rc = (api.SQLSetConnectAttrW)(
                    h,
                    SQL_ATTR_ACCESS_MODE,
                    SQL_MODE_READ_ONLY as *mut c_void,
                    0,
                );
                if !ok(rc) {
                    tracing::debug!("odbc: the driver ignored SQL_ATTR_ACCESS_MODE read-only");
                }
            }
            if let Some(cat) = o.catalog.filter(|c| !c.is_empty()) {
                let w = wide(cat);
                let rc = (api.SQLSetConnectAttrW)(
                    h,
                    SQL_ATTR_CURRENT_CATALOG,
                    w.as_ptr() as *mut c_void,
                    (w.len() * 2) as i32,
                );
                if !ok(rc) {
                    return Err(connect_error(&diags(api, SQL_HANDLE_DBC, h)));
                }
            }
            Ok(conn)
        }
    }

    /// Autocommit on or off (`SQL_ATTR_AUTOCOMMIT`). Off: the driver opens
    /// a transaction with the next statement, ended by [`Self::end_tran`].
    pub fn set_autocommit(&self, on: bool) -> Result<()> {
        const SQL_ATTR_AUTOCOMMIT: i32 = 102;
        const SQL_IS_UINTEGER: i32 = -1;
        // SAFETY: an integer attribute passed as the pointer value.
        let rc = unsafe {
            (self.api.SQLSetConnectAttrW)(
                self.dbc.0,
                SQL_ATTR_AUTOCOMMIT,
                ptr::without_provenance_mut(usize::from(on)),
                SQL_IS_UINTEGER,
            )
        };
        if ok(rc) {
            Ok(())
        } else {
            Err(query_error(&diags(self.api, SQL_HANDLE_DBC, self.dbc.0)))
        }
    }

    /// `SQLEndTran`: commit (`true`) or roll back the connection's transaction.
    pub fn end_tran(&self, commit: bool) -> Result<()> {
        // SAFETY: valid connection handle.
        let rc = unsafe {
            (self.api.SQLEndTran)(SQL_HANDLE_DBC, self.dbc.0, if commit { 0 } else { 1 })
        };
        if ok(rc) {
            Ok(())
        } else {
            Err(query_error(&diags(self.api, SQL_HANDLE_DBC, self.dbc.0)))
        }
    }

    /// A string from SQLGetInfo, empty when the driver doesn't say.
    pub fn info_string(&self, what: u16) -> String {
        let mut buf = vec![0u16; 512];
        let mut len = 0i16;
        // SAFETY: buffer sized as declared (length in bytes).
        let rc = unsafe {
            (self.api.SQLGetInfoW)(
                self.dbc.0,
                what,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * 2) as i16,
                &mut len,
            )
        };
        if !ok(rc) {
            return String::new();
        }
        let n = ((len.max(0) as usize) / 2).min(buf.len() - 1);
        from_wide(&buf[..n])
    }

    /// A 32-bit mask from SQLGetInfo (SQL_STRING_FUNCTIONS…), `None` when
    /// the driver doesn't say.
    pub fn info_u32(&self, what: u16) -> Option<u32> {
        let mut v = 0u32;
        let mut len = 0i16;
        // SAFETY: a 4-byte out buffer, declared as such.
        let rc = unsafe {
            (self.api.SQLGetInfoW)(
                self.dbc.0,
                what,
                &mut v as *mut u32 as *mut c_void,
                4,
                &mut len,
            )
        };
        ok(rc).then_some(v)
    }

    pub fn stmt<'a>(&'a self, shared: &'a StmtSlot) -> Result<Stmt<'a>> {
        let mut h: Handle = ptr::null_mut();
        // SAFETY: valid connection handle and out-pointer.
        let rc = unsafe { (self.api.SQLAllocHandle)(SQL_HANDLE_STMT, self.dbc.0, &mut h) };
        if !ok(rc) {
            return Err(query_error(&diags(self.api, SQL_HANDLE_DBC, self.dbc.0)));
        }
        *shared.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(H(h));
        Ok(Stmt {
            api: self.api,
            h: H(h),
            slot: shared,
            len32: self.len32,
        })
    }

    /// Whether the driver writes 32-bit lengths into `SQLLEN`s: `sql`, a
    /// one-row query whose first column is NULL, is read with SQLGetData
    /// into an indicator whose high half is set ([`LEN_SENTINEL`]); a
    /// driver that leaves that half writes 32 bits. `false` (64 bits) when
    /// the probe fails.
    pub fn probe_len32(&self, sql: &str) -> bool {
        let slot = StmtSlot::default();
        let Ok(st) = self.stmt(&slot) else {
            return false;
        };
        if st.exec(sql).is_err() || !matches!(st.fetch(), Ok(true)) {
            return false;
        }
        let mut buf = [0u16; 32];
        let mut ind = LEN_SENTINEL;
        // SAFETY: buffer length in bytes.
        let rc = unsafe {
            (self.api.SQLGetData)(
                st.h.0,
                1,
                SQL_C_WCHAR,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * 2) as SqlLen,
                &mut ind,
            )
        };
        let len32 = ok(rc) && wrote_32_bits(ind);
        if len32 {
            tracing::debug!("odbc: the driver writes 32-bit lengths: no row or parameter arrays");
        }
        len32
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // SAFETY: handles are ours and freed once, the env after the dbc.
        unsafe {
            if self.connected {
                (self.api.SQLDisconnect)(self.dbc.0);
            }
            (self.api.SQLFreeHandle)(SQL_HANDLE_DBC, self.dbc.0);
        }
    }
}

/// The statement in flight, reachable from the interrupter, and whether a
/// cancel was asked for.
#[derive(Default)]
pub struct StmtSlot {
    current: Mutex<Option<H>>,
    pub cancelled: AtomicBool,
}

impl StmtSlot {
    /// `SQLCancel` on the running statement, from any thread. The slot's
    /// lock keeps the statement from being freed meanwhile.
    pub fn cancel(&self, api: &Api) {
        self.cancelled.store(true, Ordering::SeqCst);
        let cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = *cur {
            // SAFETY: the handle is alive while we hold the lock.
            unsafe { (api.SQLCancel)(h.0) };
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// An optional wide-string argument of a catalog function.
struct WArg(Option<Vec<u16>>);

impl WArg {
    fn new(s: Option<&str>) -> Self {
        WArg(s.map(wide))
    }
    fn ptr(&self) -> *const u16 {
        static EMPTY: [u16; 1] = [0];
        self.0.as_ref().map_or(ptr::null(), |v| {
            if v.is_empty() {
                EMPTY.as_ptr()
            } else {
                v.as_ptr()
            }
        })
    }
    fn len(&self) -> i16 {
        self.0.as_ref().map_or(0, |v| v.len() as i16)
    }
}

pub struct ColDesc {
    pub name: String,
    pub sql_type: i16,
    /// The column size SQLDescribeCol reports (characters for text).
    pub size: u64,
    pub type_name: String,
}

/// How a column is read and turned into JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int,
    Float,
    Bit,
    Decimal,
    Date,
    Timestamp,
    Binary,
    Text,
}

pub fn kind_of(sql_type: i16) -> Kind {
    match sql_type {
        SQL_INTEGER | SQL_SMALLINT | SQL_TINYINT | SQL_BIGINT => Kind::Int,
        SQL_FLOAT | SQL_REAL | SQL_DOUBLE => Kind::Float,
        SQL_BIT => Kind::Bit,
        SQL_NUMERIC | SQL_DECIMAL => Kind::Decimal,
        SQL_TYPE_DATE | SQL_DATETIME => Kind::Date,
        SQL_TYPE_TIMESTAMP | SQL_TIMESTAMP_V2 => Kind::Timestamp,
        SQL_BINARY | SQL_VARBINARY | SQL_LONGVARBINARY => Kind::Binary,
        // Chars, times, intervals, GUIDs, XML and vendor types: as text.
        _ => Kind::Text,
    }
}

/// Integers are read as text: covers unsigned 64-bit values too.
pub fn int_value(s: &str) -> Value {
    let t = s.trim();
    if let Ok(i) = t.parse::<i64>() {
        json_i64(i)
    } else if let Ok(u) = t.parse::<u64>() {
        json_u64(u)
    } else {
        Value::String(t.to_string())
    }
}

/// Some drivers print decimals without the leading zero (`.50`).
pub fn decimal_value(s: &str) -> Value {
    let t = s.trim();
    let fixed = if let Some(r) = t.strip_prefix("-.") {
        format!("-0.{r}")
    } else if let Some(r) = t.strip_prefix('.') {
        format!("0.{r}")
    } else {
        t.to_string()
    };
    Value::String(fixed)
}

pub fn fmt_date(d: &SqlDate) -> String {
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

pub fn fmt_timestamp(t: &SqlTimestamp) -> String {
    let mut s = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    );
    if t.fraction > 0 {
        let f = format!("{:09}", t.fraction);
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
    s
}

/// Longest text cell kept (in UTF-16 units); the rest isn't read.
const MAX_TEXT: usize = 8 * 1024 * 1024;

pub struct Stmt<'a> {
    api: &'static Api,
    h: H,
    slot: &'a StmtSlot,
    /// [`Conn::len32`].
    len32: bool,
}

/// The first result set of a procedure ([`Stmt::exec_call_set`]): its
/// column names and every row as text.
#[derive(Debug, Default)]
pub struct CallSet {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

/// A parameter marker of [`Stmt::exec_call`], as text.
#[derive(Clone, Copy)]
pub enum CallParam<'a> {
    /// Sent (`None`: NULL).
    In(Option<&'a str>),
    /// Sent, and read back after the call.
    InOut(Option<&'a str>),
    /// Read back after the call.
    Out,
}

impl Drop for Stmt<'_> {
    fn drop(&mut self) {
        let mut cur = self.slot.current.lock().unwrap_or_else(|e| e.into_inner());
        *cur = None;
        // SAFETY: freed once, with the slot cleared under its lock so a
        // concurrent SQLCancel can't see a dangling handle.
        unsafe { (self.api.SQLFreeHandle)(SQL_HANDLE_STMT, self.h.0) };
    }
}

impl Stmt<'_> {
    /// The raw statement handle (for transfer.rs's bound buffers).
    pub fn raw(&self) -> Handle {
        self.h.0
    }

    /// A cancel was asked for on this statement's session.
    pub fn slot_cancelled(&self) -> bool {
        self.slot.is_cancelled()
    }

    /// [`Conn::len32`].
    pub fn len32(&self) -> bool {
        self.len32
    }

    pub fn err(&self) -> Error {
        if self.slot.is_cancelled() {
            return Error::Cancelled;
        }
        query_error(&diags(self.api, SQL_HANDLE_STMT, self.h.0))
    }

    /// Informational messages (PRINT, warnings) left on the statement.
    pub fn messages(&self) -> Vec<String> {
        self.diag_messages()
            .into_iter()
            .map(|d| d.message)
            .collect()
    }

    /// [`Self::messages`] with their SQLSTATE and native code.
    pub fn diag_messages(&self) -> Vec<Diag> {
        diags(self.api, SQL_HANDLE_STMT, self.h.0)
            .into_iter()
            .filter(|d| d.state != "01004" && !d.message.is_empty())
            .collect()
    }

    /// `SQLExecDirect`. Returns false when the statement affected no rows
    /// (SQL_NO_DATA) and whether the driver left messages.
    pub fn exec(&self, sql: &str) -> Result<SqlReturn> {
        let w = wide(sql);
        // SAFETY: the text outlives the call.
        let rc = unsafe { (self.api.SQLExecDirectW)(self.h.0, w.as_ptr(), w.len() as i32) };
        if rc == SQL_ERROR || rc == SQL_INVALID_HANDLE {
            return Err(self.err());
        }
        Ok(rc)
    }

    /// Execute with text parameters bound in order.
    pub fn exec_params(&self, sql: &str, params: &[&str]) -> Result<SqlReturn> {
        let bufs: Vec<Vec<u16>> = params.iter().map(|p| wide(p)).collect();
        let mut lens: Vec<SqlLen> = bufs.iter().map(|b| (b.len() * 2) as SqlLen).collect();
        for (i, b) in bufs.iter().enumerate() {
            // SAFETY: `bufs` and `lens` outlive the execution below.
            let rc = unsafe {
                (self.api.SQLBindParameter)(
                    self.h.0,
                    (i + 1) as u16,
                    SQL_PARAM_INPUT,
                    SQL_C_WCHAR,
                    SQL_WVARCHAR,
                    b.len().max(1),
                    0,
                    b.as_ptr() as *mut c_void,
                    (b.len() * 2) as SqlLen,
                    &mut lens[i],
                )
            };
            if !ok(rc) {
                return Err(self.err());
            }
        }
        let rc = self.exec(sql);
        drop(bufs);
        rc
    }

    /// Execute a CALL whose parameter markers are `params`, in order, as
    /// text: the values of the input-output and output ones, in order (up
    /// to 4 KiB each, `None` for NULL), read once every result set the
    /// procedure left is passed.
    pub fn exec_call(&self, sql: &str, params: &[CallParam]) -> Result<Vec<Option<String>>> {
        self.call_inner(sql, params, false).map(|(_, outs)| outs)
    }

    /// [`Self::exec_call`], keeping the first result set the procedure
    /// returns (its column names and every row as text) before the output
    /// parameters are read.
    pub fn exec_call_set(
        &self,
        sql: &str,
        params: &[CallParam],
    ) -> Result<(CallSet, Vec<Option<String>>)> {
        self.call_inner(sql, params, true)
            .map(|(set, outs)| (set.unwrap_or_default(), outs))
    }

    fn call_inner(
        &self,
        sql: &str,
        params: &[CallParam],
        keep_first: bool,
    ) -> Result<(Option<CallSet>, Vec<Option<String>>)> {
        /// Room for a value read back, in UTF-16 units with the terminator.
        const CAP: usize = 4096;
        // Every buffer and length is in place before the first bind: none
        // of them moves or is resized until the values are read below.
        let mut bufs: Vec<Vec<u16>> = Vec::with_capacity(params.len());
        let mut lens: Vec<SqlLen> = Vec::with_capacity(params.len());
        for p in params {
            let (mut b, len) = match p {
                CallParam::In(Some(v)) | CallParam::InOut(Some(v)) => {
                    let w = wide(v);
                    let n = (w.len() * 2) as SqlLen;
                    (w, n)
                }
                CallParam::In(None) | CallParam::InOut(None) => (Vec::new(), SQL_NULL_DATA),
                CallParam::Out => (Vec::new(), 0),
            };
            if !matches!(p, CallParam::In(_)) {
                if b.len() >= CAP {
                    return Err(Error::Query(
                        "Un valor de entrada y salida es demasiado largo.".into(),
                    ));
                }
                b.resize(CAP, 0);
            } else if b.is_empty() {
                b.push(0);
            }
            bufs.push(b);
            lens.push(len);
        }
        for (i, (b, len)) in bufs.iter_mut().zip(lens.iter_mut()).enumerate() {
            let (io, size, room) = match params[i] {
                CallParam::In(_) => (SQL_PARAM_INPUT, (*len / 2).max(1) as SqlULen, *len),
                CallParam::InOut(_) => (SQL_PARAM_INPUT_OUTPUT, CAP - 1, (CAP * 2) as SqlLen),
                CallParam::Out => (SQL_PARAM_OUTPUT, CAP - 1, (CAP * 2) as SqlLen),
            };
            // SAFETY: `bufs` and `lens` are neither moved nor resized until
            // the values are read below.
            let rc = unsafe {
                (self.api.SQLBindParameter)(
                    self.h.0,
                    (i + 1) as u16,
                    io,
                    SQL_C_WCHAR,
                    SQL_WVARCHAR,
                    size,
                    0,
                    b.as_mut_ptr() as *mut c_void,
                    room.max(0),
                    len,
                )
            };
            if !ok(rc) {
                return Err(self.err());
            }
        }
        let rc = self.exec(sql)?;
        let mut first = None;
        // Output parameters are set once the result sets are done.
        if rc != SQL_NO_DATA {
            if keep_first {
                loop {
                    let n = self.num_cols()?;
                    if n > 0 {
                        let cols = self.describe(n)?.into_iter().map(|c| c.name).collect();
                        first = Some(CallSet {
                            cols,
                            rows: self.text_rows()?,
                        });
                        break;
                    }
                    if !self.more_results()? {
                        break;
                    }
                }
            }
            while self.more_results()? {}
        }
        let outs = params
            .iter()
            .zip(bufs.iter().zip(&lens))
            .filter(|(p, _)| !matches!(p, CallParam::In(_)))
            .map(|(_, (b, len))| {
                let len = sql_len(*len, self.len32);
                if len == SQL_NULL_DATA {
                    return None;
                }
                let n = if len >= 0 {
                    (len as usize / 2).min(CAP - 1)
                } else {
                    b.iter().position(|c| *c == 0).unwrap_or(CAP - 1)
                };
                Some(from_wide(&b[..n]))
            })
            .collect();
        Ok((first, outs))
    }

    pub fn num_cols(&self) -> Result<u16> {
        let mut n = 0i16;
        // SAFETY: valid out-pointer.
        let rc = unsafe { (self.api.SQLNumResultCols)(self.h.0, &mut n) };
        if !ok(rc) {
            return Err(self.err());
        }
        Ok(n.max(0) as u16)
    }

    pub fn describe(&self, ncols: u16) -> Result<Vec<ColDesc>> {
        let mut out = Vec::with_capacity(ncols as usize);
        for col in 1..=ncols {
            let mut name = vec![0u16; 512];
            let mut name_len = 0i16;
            let mut data_type = 0i16;
            let mut size: SqlULen = 0;
            let mut digits = 0i16;
            let mut nullable = 0i16;
            // SAFETY: buffers sized as declared.
            let rc = unsafe {
                (self.api.SQLDescribeColW)(
                    self.h.0,
                    col,
                    name.as_mut_ptr(),
                    name.len() as i16,
                    &mut name_len,
                    &mut data_type,
                    &mut size,
                    &mut digits,
                    &mut nullable,
                )
            };
            if !ok(rc) {
                return Err(self.err());
            }
            let n = (name_len.max(0) as usize).min(name.len() - 1);
            out.push(ColDesc {
                name: from_wide(&name[..n]),
                sql_type: data_type,
                size: sql_ulen(size, self.len32) as u64,
                type_name: self.col_text(col, SQL_DESC_TYPE_NAME).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// A text attribute of a result column (SQLColAttribute): its type
    /// name, base table, base column… `None` when the driver fails it.
    pub fn col_text(&self, col: u16, field: u16) -> Option<String> {
        let mut buf = vec![0u16; 256];
        let mut len = 0i16;
        let mut num: SqlLen = 0;
        // SAFETY: buffer length in bytes.
        let rc = unsafe {
            (self.api.SQLColAttributeW)(
                self.h.0,
                col,
                field,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * 2) as i16,
                &mut len,
                &mut num,
            )
        };
        ok(rc).then(|| from_wide(&buf[..((len.max(0) as usize) / 2).min(buf.len() - 1)]))
    }

    /// Next row; false at the end.
    pub fn fetch(&self) -> Result<bool> {
        if self.slot.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // SAFETY: valid statement handle.
        let rc = unsafe { (self.api.SQLFetch)(self.h.0) };
        match rc {
            SQL_NO_DATA => Ok(false),
            rc if ok(rc) => Ok(true),
            _ => Err(self.err()),
        }
    }

    /// Close the cursor, discarding the rows not fetched and any result
    /// after them (`SQLFreeStmt(SQL_CLOSE)`, the ODBC way to end a read
    /// early): the connection and its transaction stay as they were.
    pub fn close_cursor(&self) -> Result<()> {
        const SQL_CLOSE: u16 = 0;
        // SAFETY: valid statement handle.
        let rc = unsafe { (self.api.SQLFreeStmt)(self.h.0, SQL_CLOSE) };
        if ok(rc) {
            Ok(())
        } else {
            Err(self.err())
        }
    }

    /// Next result set; false when there are no more.
    pub fn more_results(&self) -> Result<bool> {
        // SAFETY: valid statement handle.
        let rc = unsafe { (self.api.SQLMoreResults)(self.h.0) };
        match rc {
            SQL_NO_DATA => Ok(false),
            rc if ok(rc) => Ok(true),
            _ => Err(self.err()),
        }
    }

    pub fn row_count(&self) -> Option<u64> {
        let mut n: SqlLen = -1;
        // SAFETY: valid out-pointer.
        let rc = unsafe { (self.api.SQLRowCount)(self.h.0, &mut n) };
        let n = sql_len(n, self.len32);
        (ok(rc) && n >= 0).then_some(n as u64)
    }

    /// A fixed-size value; None when NULL.
    fn get_fixed<T: Default>(&self, col: u16, c_type: i16) -> Result<Option<T>> {
        let mut v = T::default();
        let mut ind: SqlLen = 0;
        // SAFETY: `v` is a plain C struct/number of the declared size.
        let rc = unsafe {
            (self.api.SQLGetData)(
                self.h.0,
                col,
                c_type,
                &mut v as *mut T as *mut c_void,
                std::mem::size_of::<T>() as SqlLen,
                &mut ind,
            )
        };
        if !ok(rc) {
            return Err(self.err());
        }
        Ok((sql_len(ind, self.len32) != SQL_NULL_DATA).then_some(v))
    }

    /// A cell as text, read in chunks; None when NULL.
    pub fn get_text(&self, col: u16) -> Result<Option<String>> {
        let mut buf = vec![0u16; 4096];
        let mut out: Vec<u16> = Vec::new();
        loop {
            let mut ind: SqlLen = 0;
            let cap = buf.len() * 2;
            // SAFETY: buffer length in bytes.
            let rc = unsafe {
                (self.api.SQLGetData)(
                    self.h.0,
                    col,
                    SQL_C_WCHAR,
                    buf.as_mut_ptr() as *mut c_void,
                    cap as SqlLen,
                    &mut ind,
                )
            };
            if rc == SQL_NO_DATA {
                break;
            }
            if !ok(rc) {
                return Err(self.err());
            }
            let ind = sql_len(ind, self.len32);
            if ind == SQL_NULL_DATA {
                return Ok(None);
            }
            let whole = ind != SQL_NO_TOTAL && (ind as usize) < cap;
            let bytes = if whole { ind as usize } else { cap - 2 };
            out.extend_from_slice(&buf[..bytes / 2]);
            // A sink's run takes the text whole, the grid up to MAX_TEXT,
            // the value viewer one unit past its limit (each unit is at
            // least a byte of UTF-8: enough to know the text goes on).
            if rc == SQL_SUCCESS
                || whole
                || (out.len() >= MAX_TEXT && !dbine_driver::values_whole())
                || dbine_driver::binary_cap().is_some_and(|c| out.len() > c)
            {
                break;
            }
        }
        Ok(Some(from_wide(&out)))
    }

    /// Up to a bit more than `json_bytes` shows, so it can mark the cut;
    /// whole, in chunks, for a sink's run ([`dbine_driver::values_whole`]),
    /// and past the value viewer's limit ([`dbine_driver::binary_cap`])
    /// only by the chunk that crossed it.
    fn get_binary(&self, col: u16) -> Result<Option<Vec<u8>>> {
        let whole = dbine_driver::values_whole();
        let mut buf = vec![0u8; if whole { 256 * 1024 } else { 2048 }];
        let mut out = Vec::new();
        loop {
            let mut ind: SqlLen = 0;
            // SAFETY: buffer length in bytes.
            let rc = unsafe {
                (self.api.SQLGetData)(
                    self.h.0,
                    col,
                    SQL_C_BINARY,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as SqlLen,
                    &mut ind,
                )
            };
            if rc == SQL_NO_DATA {
                break;
            }
            if !ok(rc) {
                return Err(self.err());
            }
            let ind = sql_len(ind, self.len32);
            if ind == SQL_NULL_DATA {
                return Ok(None);
            }
            let n = if ind == SQL_NO_TOTAL || ind as usize > buf.len() {
                buf.len()
            } else {
                ind as usize
            };
            out.extend_from_slice(&buf[..n]);
            // SQL_SUCCESS: that was the rest of it.
            if !whole
                || rc == SQL_SUCCESS
                || dbine_driver::binary_cap().is_some_and(|c| out.len() > c)
            {
                break;
            }
        }
        Ok(Some(out))
    }

    pub fn cell(&self, col: u16, kind: Kind) -> Result<Value> {
        Ok(match kind {
            Kind::Int => self.get_text(col)?.map_or(Value::Null, |s| int_value(&s)),
            Kind::Decimal => self
                .get_text(col)?
                .map_or(Value::Null, |s| decimal_value(&s)),
            Kind::Float => self
                .get_fixed::<f64>(col, SQL_C_DOUBLE)?
                .map_or(Value::Null, json_f64),
            Kind::Bit => self
                .get_fixed::<u8>(col, SQL_C_BIT)?
                .map_or(Value::Null, |b| Value::Bool(b != 0)),
            Kind::Date => self
                .get_fixed::<SqlDate>(col, SQL_C_TYPE_DATE)?
                .map_or(Value::Null, |d| fmt_date(&d).into()),
            Kind::Timestamp => self
                .get_fixed::<SqlTimestamp>(col, SQL_C_TYPE_TIMESTAMP)?
                .map_or(Value::Null, |t| fmt_timestamp(&t).into()),
            Kind::Binary => self
                .get_binary(col)?
                .map_or(Value::Null, |b| json_bytes(&b)),
            Kind::Text => self.get_text(col)?.map_or(Value::Null, Value::String),
        })
    }

    /// Every row of the current result set, each column as text.
    pub fn text_rows(&self) -> Result<Vec<Vec<Option<String>>>> {
        let n = self.num_cols()?;
        let mut rows = Vec::new();
        while self.fetch()? {
            let mut r = Vec::with_capacity(n as usize);
            for c in 1..=n {
                r.push(self.get_text(c)?);
            }
            rows.push(r);
        }
        Ok(rows)
    }

    fn check(&self, rc: SqlReturn) -> Result<()> {
        if ok(rc) {
            Ok(())
        } else {
            Err(self.err())
        }
    }

    pub fn tables(
        &self,
        cat: Option<&str>,
        schema: Option<&str>,
        table: Option<&str>,
        ty: Option<&str>,
    ) -> Result<()> {
        let (a, b, c, d) = (
            WArg::new(cat),
            WArg::new(schema),
            WArg::new(table),
            WArg::new(ty),
        );
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLTablesW)(
                self.h.0,
                a.ptr(),
                a.len(),
                b.ptr(),
                b.len(),
                c.ptr(),
                c.len(),
                d.ptr(),
                d.len(),
            )
        };
        self.check(rc)
    }

    pub fn columns(&self, schema: Option<&str>, table: &str) -> Result<()> {
        let (a, b, c, d) = (
            WArg::new(None),
            WArg::new(schema),
            WArg::new(Some(table)),
            WArg::new(None),
        );
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLColumnsW)(
                self.h.0,
                a.ptr(),
                a.len(),
                b.ptr(),
                b.len(),
                c.ptr(),
                c.len(),
                d.ptr(),
                d.len(),
            )
        };
        self.check(rc)
    }

    pub fn primary_keys(&self, schema: Option<&str>, table: &str) -> Result<()> {
        let (a, b, c) = (WArg::new(None), WArg::new(schema), WArg::new(Some(table)));
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLPrimaryKeysW)(
                self.h.0,
                a.ptr(),
                a.len(),
                b.ptr(),
                b.len(),
                c.ptr(),
                c.len(),
            )
        };
        self.check(rc)
    }

    /// SQLForeignKeys for the foreign keys of `table` (the referencing side).
    pub fn foreign_keys(&self, schema: Option<&str>, table: &str) -> Result<()> {
        let (pc, ps, pt) = (WArg::new(None), WArg::new(None), WArg::new(None));
        let (fc, fs, ft) = (WArg::new(None), WArg::new(schema), WArg::new(Some(table)));
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLForeignKeysW)(
                self.h.0,
                pc.ptr(),
                pc.len(),
                ps.ptr(),
                ps.len(),
                pt.ptr(),
                pt.len(),
                fc.ptr(),
                fc.len(),
                fs.ptr(),
                fs.len(),
                ft.ptr(),
                ft.len(),
            )
        };
        self.check(rc)
    }

    /// SQLStatistics: every index of `table`.
    pub fn statistics(&self, schema: Option<&str>, table: &str) -> Result<()> {
        let (a, b, c) = (WArg::new(None), WArg::new(schema), WArg::new(Some(table)));
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLStatisticsW)(
                self.h.0,
                a.ptr(),
                a.len(),
                b.ptr(),
                b.len(),
                c.ptr(),
                c.len(),
                SQL_INDEX_ALL,
                SQL_QUICK,
            )
        };
        self.check(rc)
    }

    pub fn procedures(&self) -> Result<()> {
        let (a, b, c) = (WArg::new(None), WArg::new(Some("%")), WArg::new(Some("%")));
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLProceduresW)(
                self.h.0,
                a.ptr(),
                a.len(),
                b.ptr(),
                b.len(),
                c.ptr(),
                c.len(),
            )
        };
        self.check(rc)
    }

    /// SQLProcedureColumns: the parameters, result value and result columns
    /// of every routine in the schemas `schema` matches (a search pattern).
    pub fn procedure_columns(&self, schema: &str) -> Result<()> {
        self.procedure_columns_of(schema, "%")
    }

    /// SQLProcedureColumns for the routines `routine` matches in the
    /// schemas `schema` matches (both search patterns: `_` matches any
    /// character, so the caller keeps only the name it asked for).
    pub fn procedure_columns_of(&self, schema: &str, routine: &str) -> Result<()> {
        let (a, b) = (WArg::new(None), WArg::new(Some(schema)));
        let (c, d) = (WArg::new(Some(routine)), WArg::new(Some("%")));
        // SAFETY: arguments outlive the call.
        let rc = unsafe {
            (self.api.SQLProcedureColumnsW)(
                self.h.0,
                a.ptr(),
                a.len(),
                b.ptr(),
                b.len(),
                c.ptr(),
                c.len(),
                d.ptr(),
                d.len(),
            )
        };
        self.check(rc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_types_map_to_kinds() {
        assert_eq!(kind_of(SQL_INTEGER), Kind::Int);
        assert_eq!(kind_of(SQL_BIGINT), Kind::Int);
        assert_eq!(kind_of(SQL_DOUBLE), Kind::Float);
        assert_eq!(kind_of(SQL_DECIMAL), Kind::Decimal);
        assert_eq!(kind_of(SQL_TYPE_TIMESTAMP), Kind::Timestamp);
        assert_eq!(kind_of(SQL_TYPE_DATE), Kind::Date);
        assert_eq!(kind_of(SQL_VARBINARY), Kind::Binary);
        assert_eq!(kind_of(SQL_WVARCHAR), Kind::Text);
        assert_eq!(kind_of(-154), Kind::Text); // SQL Server time(n)
        assert_eq!(kind_of(-11), Kind::Text); // GUID
    }

    #[test]
    fn integers_keep_precision() {
        assert_eq!(int_value(" 42 "), serde_json::json!(42));
        assert_eq!(
            int_value("9223372036854775807"),
            serde_json::json!("9223372036854775807")
        );
        assert_eq!(
            int_value("18446744073709551615"),
            serde_json::json!("18446744073709551615")
        );
    }

    #[test]
    fn decimals_get_their_leading_zero() {
        assert_eq!(decimal_value(".50"), serde_json::json!("0.50"));
        assert_eq!(decimal_value("-.5"), serde_json::json!("-0.5"));
        assert_eq!(decimal_value("12.30"), serde_json::json!("12.30"));
    }

    #[test]
    fn dates_are_iso() {
        let t = SqlTimestamp {
            year: 2024,
            month: 1,
            day: 31,
            hour: 13,
            minute: 45,
            second: 0,
            fraction: 0,
        };
        assert_eq!(fmt_timestamp(&t), "2024-01-31 13:45:00");
        let t = SqlTimestamp {
            fraction: 120_000_000,
            ..t
        };
        assert_eq!(fmt_timestamp(&t), "2024-01-31 13:45:00.12");
        assert_eq!(
            fmt_date(&SqlDate {
                year: 7,
                month: 3,
                day: 9
            }),
            "0007-03-09"
        );
    }

    #[test]
    fn vendor_prefixes_are_dropped() {
        assert_eq!(
            clean_message(
                "[Microsoft][ODBC Driver 18 for SQL Server][SQL Server]Invalid object name 'x'."
            ),
            "Invalid object name 'x'."
        );
        assert_eq!(clean_message("plain"), "plain");
    }

    /// What IBM's macOS clidriver left in 64-bit `SQLLEN`s (zero-filled,
    /// or holding a -1 or the probe's sentinel before), and a 64-bit
    /// driver's.
    #[test]
    fn lengths_written_as_32_bits_are_sign_extended() {
        assert_eq!(sql_len(0x0000_0000_FFFF_FFFF, true), SQL_NULL_DATA);
        assert_eq!(sql_len(0x0000_0000_FFFF_FFFC, true), SQL_NO_TOTAL);
        assert_eq!(sql_len(0x0000_0000_0000_0010, true), 16);
        assert_eq!(sql_len(0xFFFF_FFFF_0000_0001_u64 as SqlLen, true), 1);
        assert_eq!(sql_len(0x1111_1111_FFFF_FFFF, true), SQL_NULL_DATA);
        // 64-bit drivers' values stay as they are.
        assert_eq!(sql_len(-1, false), -1);
        assert_eq!(sql_len(0x1_0000_0000, false), 0x1_0000_0000);
        assert_eq!(sql_ulen(0xFFFF_FFFF_0000_0031, true), 49);
        assert_eq!(
            sql_ulen(0xFFFF_FFFF_0000_0031, false),
            0xFFFF_FFFF_0000_0031
        );
    }

    #[test]
    fn the_probe_tells_a_32_bit_write_from_a_64_bit_one() {
        // libdb2.dylib: only the low half got the -1.
        assert!(wrote_32_bits(0x1111_1111_FFFF_FFFF));
        // A 64-bit driver: all of it.
        assert!(!wrote_32_bits(SQL_NULL_DATA));
        // Not a NULL, or not written at all: not taken as 32 bits.
        assert!(!wrote_32_bits(0x1111_1111_0000_0004));
        assert!(!wrote_32_bits(LEN_SENTINEL));
    }
}
