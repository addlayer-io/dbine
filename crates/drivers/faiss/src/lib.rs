//! Faiss, Meta's vector similarity library: not a server, but index files
//! that `faiss.write_index` writes (`.faiss`, `.index`). A connection is
//! one index file or a folder of them; each index is a table of the tree.
//!
//! DBine reads and writes Faiss's file format itself (`format`) and runs
//! Faiss's own algorithms on it (`algo`, `engine`): no native library.

pub mod algo;
pub mod engine;
pub mod factory;
pub mod format;
