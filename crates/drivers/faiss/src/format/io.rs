//! Faiss's I/O primitives (`faiss/impl/io_macros.h`): every value is
//! written as its little-endian bytes (`WRITE1`), and a vector as its
//! length (a 64-bit `size_t`) followed by its elements (`WRITEVECTOR`).
//! `WRITEXBVECTOR` stores a byte vector's length in groups of four bytes.

use dbine_driver::{Error, Result};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const TRUNCATED: &str =
    "El archivo termina antes de tiempo: no es un índice de Faiss completo.";

/// A field of the file holds a value Faiss never writes.
pub fn corrupt(field: &str, value: impl std::fmt::Display) -> Error {
    Error::Query(format!(
        "El archivo no es un índice de Faiss válido: el campo {field} tiene un valor imposible ({value})."
    ))
}

fn io_err(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        Error::Query(TRUNCATED.into())
    } else {
        Error::Query(format!("No se pudo leer el archivo del índice: {e}"))
    }
}

pub fn write_err(e: std::io::Error) -> Error {
    Error::Query(format!("No se pudo escribir el archivo del índice: {e}"))
}

/// Writes `path` whole: `write` fills a new file beside it, which is then
/// renamed over it, so a reader never sees half a file. The new file's
/// name is random and it's created only where nothing exists yet, so
/// nothing already in the folder (a link to another file) is written
/// through; the rename replaces a link at `path` itself, never what it
/// points to. It gets the permissions `File::create` gives a new file;
/// `write` may change them. On failure the new file is removed.
pub fn replace_file(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    let (dir, prefix) = beside(path);
    let mut new = tempfile::Builder::new();
    new.prefix(&prefix).suffix(".dbine.tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        new.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut tmp = new.tempfile_in(dir).map_err(write_err)?;
    write(tmp.as_file_mut())?;
    tmp.persist(path).map_err(|e| write_err(e.error))?;
    Ok(())
}

/// The folder of `path` and the start of a temporary name beside it.
fn beside(path: &Path) -> (&Path, String) {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let prefix = format!(
        ".{}.",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    );
    (dir, prefix)
}

/// `dst`, created as a clone of `src` (APFS): instant, and it shares the
/// blocks until either file changes. Like `std::fs::copy`, it keeps the
/// source's permissions. It's created only where nothing exists yet: a
/// link at `dst` is an `AlreadyExists` error, never followed. That takes
/// `CLONE_NOFOLLOW`: without it, a link to a file that doesn't exist is
/// followed and the clone is created where it points.
#[cfg(target_os = "macos")]
pub fn clone_new(src: &std::fs::File, dst: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    /// `<sys/clonefile.h>`; the libc crate doesn't define it.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let dst = std::ffi::CString::new(dst.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `src` is an open descriptor and `dst` a NUL-terminated path,
    // both alive for the call.
    match unsafe {
        libc::fclonefileat(
            src.as_raw_fd(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            CLONE_NOFOLLOW,
        )
    } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// `path` replaced with a clone of `src` (see [`clone_new`]), made under a
/// random name beside it and renamed over it, as [`replace_file`] does.
/// `false` where the folder can't hold a clone of it (not APFS, another
/// volume, not macOS): then nothing was written, and the bytes are copied.
pub fn clone_over(src: &std::fs::File, path: &Path) -> Result<bool> {
    #[cfg(target_os = "macos")]
    {
        let (dir, prefix) = beside(path);
        let made = tempfile::Builder::new()
            .prefix(&prefix)
            .suffix(".dbine.tmp")
            .make_in(dir, |p| clone_new(src, p));
        match made {
            Ok(tmp) => {
                tmp.persist(path).map_err(|e| write_err(e.error))?;
                Ok(true)
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EXDEV)) => Ok(false),
            Err(e) => Err(write_err(e)),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (src, path);
        Ok(false)
    }
}

/// Reads a Faiss file. With `peek`, the bulk vectors (codes, ids, graph
/// links) are skipped instead of read: what is left describes the index
/// without loading its data.
pub struct Reader<R> {
    r: R,
    pos: u64,
    len: u64,
    pub peek: bool,
}

macro_rules! prim {
    ($name:ident, $t:ty) => {
        pub fn $name(&mut self) -> Result<$t> {
            let mut b = [0u8; std::mem::size_of::<$t>()];
            self.fill(&mut b)?;
            Ok(<$t>::from_le_bytes(b))
        }
    };
}

macro_rules! vec_of {
    ($name:ident, $bulk:ident, $t:ty) => {
        pub fn $name(&mut self) -> Result<Vec<$t>> {
            let n = self.count(std::mem::size_of::<$t>() as u64)?;
            self.elems::<$t>(n)
        }

        /// The vector, or nothing in a peek (its bytes are skipped).
        pub fn $bulk(&mut self) -> Result<Vec<$t>> {
            let n = self.count(std::mem::size_of::<$t>() as u64)?;
            if self.peek {
                self.skip(n * std::mem::size_of::<$t>() as u64)?;
                return Ok(Vec::new());
            }
            self.elems::<$t>(n)
        }
    };
}

impl<R: Read + Seek> Reader<R> {
    pub fn new(r: R, len: u64, peek: bool) -> Self {
        Reader {
            r,
            pos: 0,
            len,
            peek,
        }
    }

    pub fn pos(&self) -> u64 {
        self.pos
    }

    pub fn remaining(&self) -> u64 {
        self.len.saturating_sub(self.pos)
    }

    fn fill(&mut self, b: &mut [u8]) -> Result<()> {
        if (b.len() as u64) > self.remaining() {
            return Err(Error::Query(TRUNCATED.into()));
        }
        self.r.read_exact(b).map_err(io_err)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    pub fn skip(&mut self, n: u64) -> Result<()> {
        if n > self.remaining() {
            return Err(Error::Query(TRUNCATED.into()));
        }
        self.r.seek(SeekFrom::Current(n as i64)).map_err(io_err)?;
        self.pos += n;
        Ok(())
    }

    prim!(i32, i32);
    prim!(u32, u32);
    prim!(i64, i64);
    prim!(u64, u64);
    prim!(f32, f32);
    prim!(f64, f64);

    pub fn u8(&mut self) -> Result<u8> {
        let mut b = [0u8; 1];
        self.fill(&mut b)?;
        Ok(b[0])
    }

    /// A C++ `bool`: one byte, 0 or 1.
    pub fn bool(&mut self, field: &str) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(corrupt(field, v)),
        }
    }

    pub fn fourcc(&mut self) -> Result<[u8; 4]> {
        let mut b = [0u8; 4];
        self.fill(&mut b)?;
        Ok(b)
    }

    /// The length of a vector of `size`-byte elements, checked against what
    /// is left of the file so a corrupt length never allocates.
    fn count(&mut self, size: u64) -> Result<u64> {
        let n = self.u64()?;
        match n.checked_mul(size) {
            Some(bytes) if bytes <= self.remaining() => Ok(n),
            _ => Err(Error::Query(TRUNCATED.into())),
        }
    }

    fn elems<T: Elem>(&mut self, n: u64) -> Result<Vec<T>> {
        let mut raw = vec![0u8; n as usize * T::SIZE];
        self.fill(&mut raw)?;
        Ok(raw.chunks_exact(T::SIZE).map(T::from_le).collect())
    }

    /// `n` elements without a length before them (inverted lists).
    pub fn known<T: Elem>(&mut self, n: u64) -> Result<Vec<T>> {
        match n.checked_mul(T::SIZE as u64) {
            Some(bytes) if bytes <= self.remaining() => {}
            _ => return Err(Error::Query(TRUNCATED.into())),
        }
        if self.peek {
            self.skip(n * T::SIZE as u64)?;
            return Ok(Vec::new());
        }
        self.elems(n)
    }

    vec_of!(vec_f32, bulk_f32, f32);
    vec_of!(vec_f64, bulk_f64, f64);
    vec_of!(vec_i32, bulk_i32, i32);
    vec_of!(vec_i64, bulk_i64, i64);
    vec_of!(vec_u64, bulk_u64, u64);
    vec_of!(vec_u8, bulk_u8, u8);

    /// `READXBVECTOR`: the length counts groups of 4 bytes.
    pub fn bulk_xb(&mut self) -> Result<Vec<u8>> {
        let n = self.count(4)?;
        if self.peek {
            self.skip(n * 4)?;
            return Ok(Vec::new());
        }
        self.elems::<u8>(n * 4)
    }

    /// Pairs of 64-bit integers (a direct map's hash table).
    pub fn vec_pairs(&mut self) -> Result<Vec<(i64, i64)>> {
        let n = self.count(16)?;
        let flat = self.elems::<i64>(n * 2)?;
        Ok(flat
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0], p[1]))
            .collect())
    }
}

pub trait Elem: Sized + Copy {
    const SIZE: usize;
    fn from_le(b: &[u8]) -> Self;
    fn put(self, out: &mut Vec<u8>);
}

macro_rules! elem {
    ($t:ty) => {
        impl Elem for $t {
            const SIZE: usize = std::mem::size_of::<$t>();
            fn from_le(b: &[u8]) -> Self {
                <$t>::from_le_bytes(b.try_into().expect("element size"))
            }
            fn put(self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
        }
    };
}

elem!(u8);
elem!(i32);
elem!(i64);
elem!(u64);
elem!(f32);
elem!(f64);

/// Writes a Faiss file through a buffer, flushed in pieces.
pub struct Writer<W: Write> {
    w: W,
    buf: Vec<u8>,
}

impl<W: Write> Writer<W> {
    pub fn new(w: W) -> Self {
        Writer {
            w,
            buf: Vec::with_capacity(1 << 16),
        }
    }

    fn spill(&mut self) -> Result<()> {
        if self.buf.len() >= 1 << 20 {
            self.w.write_all(&self.buf).map_err(write_err)?;
            self.buf.clear();
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        self.w.write_all(&self.buf).map_err(write_err)?;
        self.w.flush().map_err(write_err)?;
        Ok(self.w)
    }

    pub fn put<T: Elem>(&mut self, v: T) -> Result<()> {
        v.put(&mut self.buf);
        self.spill()
    }

    pub fn bool(&mut self, v: bool) -> Result<()> {
        self.put(v as u8)
    }

    pub fn fourcc(&mut self, f: &[u8; 4]) -> Result<()> {
        self.buf.extend_from_slice(f);
        self.spill()
    }

    /// Elements without their length.
    pub fn raw<T: Elem>(&mut self, v: &[T]) -> Result<()> {
        for chunk in v.chunks(1 << 16) {
            for &x in chunk {
                x.put(&mut self.buf);
            }
            self.spill()?;
        }
        Ok(())
    }

    /// `WRITEVECTOR`.
    pub fn vec<T: Elem>(&mut self, v: &[T]) -> Result<()> {
        self.put(v.len() as u64)?;
        self.raw(v)
    }

    /// `WRITEXBVECTOR`: the length in groups of 4 bytes.
    pub fn xb(&mut self, v: &[u8]) -> Result<()> {
        self.put((v.len() / 4) as u64)?;
        self.raw(v)
    }

    pub fn pairs(&mut self, v: &[(i64, i64)]) -> Result<()> {
        self.put(v.len() as u64)?;
        for &(a, b) in v {
            self.put(a)?;
            self.put(b)?;
        }
        Ok(())
    }
}

/// The four characters of a code, printable (`IxF2`), for messages.
pub fn fourcc_text(f: &[u8; 4]) -> String {
    f.iter()
        .map(|&c| if c.is_ascii_graphic() { c as char } else { '?' })
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
mod clone_tests {
    use super::*;

    /// The file system that holds `p` (`apfs`, `hfs`, `msdos`…).
    fn fs_type(p: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path and a zeroed struct statfs fills.
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::statfs(c.as_ptr(), &mut st) }, 0);
        // SAFETY: statfs ends the name with a NUL inside the array.
        unsafe { std::ffi::CStr::from_ptr(st.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// On APFS a copy is a clone, made beside the target and renamed over
    /// it: a link at the target is replaced, and a link where the clone
    /// would go is refused, never followed.
    #[test]
    fn copies_are_clones_that_never_follow_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let canary = outside.path().join("canary");
        std::fs::write(&canary, "canary").unwrap();
        let from = dir.path().join("a.faiss");
        let bytes: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&from, &bytes).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&from, std::fs::Permissions::from_mode(0o640)).unwrap();
        let src = std::fs::File::open(&from).unwrap();

        // Where the clone would go is taken by a link: refused.
        for target in [&canary, &outside.path().join("missing")] {
            let link = dir.path().join(".taken");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let err = clone_new(&src, &link).unwrap_err();
            if fs_type(dir.path()) == "apfs" {
                assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
            }
        }
        assert!(!outside.path().join("missing").exists());

        // The target itself is a link: it's replaced, not followed.
        let to = dir.path().join("b.faiss");
        std::os::unix::fs::symlink(&canary, &to).unwrap();
        let cloned = clone_over(&src, &to).unwrap();
        if fs_type(dir.path()) == "apfs" {
            assert!(cloned, "APFS clones");
            assert!(std::fs::symlink_metadata(&to)
                .unwrap()
                .file_type()
                .is_file());
            assert_eq!(std::fs::read(&to).unwrap(), bytes);
            let mode = std::fs::metadata(&to).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640, "the source's permissions");
        }
        assert_eq!(std::fs::read_to_string(&canary).unwrap(), "canary");
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".dbine.tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}
