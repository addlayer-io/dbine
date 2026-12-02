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
