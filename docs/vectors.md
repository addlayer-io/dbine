# Vectors (embeddings)

DBine reads, edits, indexes, compares, moves and searches vectors in every
engine that stores them: `vector(n)` in PostgreSQL with pgvector,
`VECTOR(n)` in MySQL, Oracle, SQL Server and Snowflake, `dense_vector` in
Elasticsearch, vector fields in Redis, MongoDB Atlas and many more. The same
screens work in all of them; each engine keeps its own types, index
algorithms and distances.

What each engine supports, and what is missing and why, is in
[`engine-support.md`](engine-support.md#vectors).

## What you see in the app

### Results and the grid

- A vector cell shows its first numbers, as many as fit the column
  (`[0.12, -0.03, 0.88, …]`), and a badge with its dimensions. The badge's
  tooltip gives the dimensions and the element type (`float32`, `float16`,
  `int8`, `bit`…). **Copy cell** copies the whole vector.
- Sparse vectors show the engine's own text (`{1:0.5,4:2}/5` in pgvector,
  `[5,[1,4],[0.5,2]]` in Oracle).
- Where the driver doesn't mark a result column, the app recognises the
  column's type name (`vector(3)`, `F32_BLOB(3)`, `knn_vector(3)`,
  `vector<float, 3>`…). Arrays of floats that an engine uses for embeddings
  (`FLOAT[n]`, `Array(Float32)`, `ARRAY<FLOAT64>`, `LIST<FLOAT>`) are shown as
  vectors too, but they are not edited as vectors unless the driver marks
  them.
- **Filters:** a vector column filters by NULL / NOT NULL or by an SQL
  condition from the filter menu (for example `embedding <-> '[…]' < 0.5`).
  Other text is refused with the reason, because no engine compares vectors as
  text.
- **Sort:** sorting by a vector column sorts the **loaded rows** number by
  number, and a note says so. It is never sent to the server and exports don't
  apply it.

### Cell viewer

Opening a vector cell shows its element type, its dimensions (and the
column's declared ones when they differ), its L2 norm, minimum and maximum,
and every number in rows of 8 with their positions. **Copy as JSON** copies
it. Sparse vectors show their text as it is.

### Editing

- An edited or new vector must be a JSON array of finite numbers, not empty,
  with the column's dimensions. `int8`, `uint8` and bit vectors must stay
  within their element's range; `float16`, `bfloat16` and `float32` vectors
  must not overflow it. The same check applies in the grid, in the JSON tree
  of document results and in Add document.
- DBine sends the driver an array of numbers and the driver writes its
  engine's literal: `'[1,2]'`, `STRING_TO_VECTOR(…)`, `VEC_FromText(…)`,
  `N'[…]'`, `vector32('[…]')`, `TO_REAL_VECTOR(…)`, an array literal, a packed
  blob… Where the column's type matters (the element, the form it is stored
  in), the script is written from the types of the result or the describe.
- Vector columns are never part of the `WHERE` of an `UPDATE` or `DELETE`.
  Without a primary key they are left out of the all-columns `WHERE`, with a
  note. A primary key that includes a vector column can't identify the row.
  The one exception is an engine that keys each row by its vector (Ahnlich,
  see [Ahnlich](#ahnlich-and-ahnlich-ai)): there the grid edits and deletes
  by the vector, matched on its exact `float32` numbers. A vector in a
  pgvector primary key is still refused.
- Sparse vectors are edited as the engine's text, unchecked.
- **Copy as SQL INSERTs / UPDATEs** uses the table's driver, so each vector is
  the engine's literal. JSON, JSON Lines, YAML and Mongo copies write arrays.

### Table designer

Where the engine has vector indexes, each index in the designer has a
**Vector** switch. The vector column comes first (any vector type, or an array
of floats such as `FLOAT[n]`, `Array(Float32)` or `ARRAY<FLOAT64>`, or
pgvector's `bit(n)`), then the algorithm, the distance, the build parameters
(empty means the engine's default) and the filter columns where the engine
takes them. The designer offers each engine's vector type (for example
`vector(1536)`). It refuses, with the reason, what the engine would refuse: a
distance the algorithm doesn't have for that type, a column without a
dimension where the engine needs one, a parameter out of the engine's range.

Editing a table loads its vector indexes. Changing an index's algorithm,
distance, parameters or column drops it and creates it again, with a note.
Engines whose designer has no vector indexes keep an existing one as it is,
read-only.

### Explorer and the Indexes tab

- Index nodes in the explorer carry a short tag, for example
  `HNSW · Cosine`, `IVFFLAT · L2` or `DISKANN · Cosine`. Hovering shows the
  whole line with the build parameters.
- The **Indexes** tab has a **Vector index** column with the algorithm,
  distance and settings, and **Drop index…** and **Disable index…** show them.
- On Redis, Valkey and Dragonfly the explorer has a **Search indexes** folder
  after the key search (see [Redis, Valkey and Dragonfly](#redis-valkey-and-dragonfly)).

### Schema compare and sync

Each side shows a vector index's algorithm, distance and parameters. A
difference in them alone is listed and highlighted, and the sync drops and
creates the index. Two indexes that differ only in their distance or settings
are told apart in every engine. See [`schema-compare.md`](schema-compare.md).

### Data compare

- Vector columns compare by value: `[1e-07, 2]` equals `[0.0000001,2.0]`. Two
  columns compare at the lower precision of their sides (float32 unless both
  sides keep 64-bit numbers), so a float64 vector equals the float32 one a
  sync writes from it. Against a text, JSON or schemaless field, both sides
  are compared by value. Sparse vectors compare as the engine's text.
- A vector column is never the default key, except in an engine that keys
  each row by its vector (Ahnlich): there `key` is the default and rows are
  matched on the exact `float32` numbers of the vector.
- Vector cells show their first numbers and dimensions. When two vectors
  differ, both sides start at the first number that differs (`from #10`), with
  enough digits to tell them apart. Double-click opens a cell whole.
- The sync script writes vectors as the target engine's literal, and as arrays
  into schemaless or JSON fields. Exported lists write JSON arrays.
- BigQuery `ARRAY<FLOAT64>`, Doris and StarRocks `ARRAY<FLOAT>`, Spanner
  `ARRAY<FLOAT32>` without `vector_length`, and Neo4j `LIST<FLOAT>` show as
  vectors in table and query compares. They still compare, export and sync
  as the arrays they are.

See [`data-compare.md`](data-compare.md).

### Transfers, migration and clone

Vectors travel between engines as a JSON array of numbers, whole; each target
encodes it for its column's type. Reads from engines that send binary
(MySQL, SQL Server, SAP HANA, libSQL, MongoDB BinData…) are decoded to that
array first. This holds for [bulk transfer](bulk-transfer.md),
[migration](migration.md), **Clone table**, copy a subset, test data and
imports. Moves between pgvector and MySQL 9, MariaDB, GreptimeDB, Manticore,
SQL Server, Oracle, Elasticsearch, OpenSearch, Open Distro, Solr, Redis,
Cassandra, ScyllaDB, libSQL and MongoDB were run live and kept the values
exact (see the table below for what was tested where).

- **Binary vectors.** pgvector reads `bit(n)` as its bit string (`1011…`).
  When the target column holds vectors (a migration's libSQL `F1BIT_BLOB`,
  MongoDB `vector(n, bit)` or Oracle `VECTOR(n, BINARY)`), the transfer hands
  the target its bits, one 0 or 1 per dimension, so they arrive as that
  engine's binary vectors and its vector index finds them. Into a column that
  isn't a vector, a bit string stays a bit string. The other way, libSQL's
  1-bit vectors and Oracle's `BINARY` ones load into `bit(n)`.
- **Sparse vectors.** Oracle's `SPARSE` vectors (`[n,[i…],[v…]]`, indices from
  0) load into pgvector's `sparsevec` as `{i+1:v}/n`, in transfers, clones and
  insert scripts.
- **Sparse vectors with Milvus.** Milvus's sparse vector is a dict of position
  to value (`{"3": 0.5}`), positions from 0, like Qdrant's. It takes no
  negative value and no position at or above 4294967295: such a vector is
  refused before it is sent, and the migration plan says so. Into pgvector
  it loads as `sparsevec`, with its column's dimensions (positions are
  renumbered from 1). Oracle's `SPARSE` vectors and Qdrant's `sparse_vector`
  read it as well (positions from 0 in all three).
- **Sparse vectors with Qdrant.** pgvector's `sparsevec` numbers positions
  from 1 and Qdrant from 0, so `{1:0.5,3:0.25}/10` becomes
  `{"indices":[0,2],"values":[0.5,0.25]}`. Oracle's sparse text
  (`[10,[0,2],[0.5,0.25]]`) numbers from 0, as Qdrant does, so its indices
  pass unchanged. Both drop the dimension, which Qdrant doesn't keep. Coming
  back from Qdrant, a vector takes the dimension its target column declares
  (`sparsevec(10)`, `SPARSE(10)`).
- **Sparse vectors with Pinecone.** Pinecone numbers positions from 0, like
  Qdrant and Oracle, so a pgvector `sparsevec` is shifted by one and an
  Oracle sparse vector passes unchanged. Pinecone keeps no dimension for them
  either.
- **The dimension of a sparse vector, from its data.** When a migration
  creates a pgvector `sparsevec` or an Oracle `VECTOR(…, SPARSE)` column from
  a sparse vector whose source declares no dimension (Qdrant and Milvus keep
  none), the
  column declares the dimension of the highest index in the source's data
  (indices from 0, so highest + 1: index 9 gives `sparsevec(10)`). Every row
  then has the same dimension, and pgvector's and Oracle's distances work
  between rows. Before creating the table, the run reads only that column
  from the source (on Qdrant, a scroll of just that vector, without the
  payload). The plan reads no data: it says the dimension will come from the
  data, and the run's report says which one it took. The column stays without
  a dimension, as the report says, when the source is empty, when the
  source's vectors carry dimensions of their own that differ, or when the
  dimension is more than the type takes (Oracle's 65,535); each row then gets
  the smallest dimension that holds it, and distances fail between rows of
  different dimensions. A table that was already there keeps the dimension it
  declares, and the source isn't read for it.

### Schema conversion between engines

[`schema-conversion.md`](schema-conversion.md) converts the type and the
vector index. The converter uses the **target driver's real abilities** (its
designer): a target whose designer has no vector indexes gets the table
without them, and the conversion report says why.

**Types**

- A vector keeps its dimension and element where the target has an exact type
  (`vector(n)`, `halfvec(n)`, `VECTOR(n, FLOAT32)`, `F32_BLOB(n)`,
  `FLOAT_VECTOR(n)`, `dense_vector(n)`, `VECTOR(FLOAT, n)`…). Where the target
  has a different precision, the report says the number was approximated (for
  example `VECTOR(INT, n)` into a float target).
- A vector into an engine of the same family that has **no** vector type
  (pgvector into Materialize, H2, Yellowbrick, Redshift, Denodo or Aurora
  DSQL; libSQL into SQLite; SQL Server 2025 into Fabric or Babelfish) becomes
  an array of numbers (or JSON or text where needed), reported as
  approximated.
- Into an engine with no vectors at all (see
  [the list](#engines-without-vectors)), a vector becomes a list of numbers or
  JSON text with a warning.
- A sparse vector becomes text in the source's notation where the target has
  no sparse type (`VARCHAR` in DuckDB, `String` in ClickHouse, text in
  libSQL, Cassandra and Neo4j, JSON in BigQuery).
- A double vector moved into DuckDB keeps `DOUBLE[n]`, so no precision is lost,
  and loses its index (DuckDB indexes only `FLOAT[n]`).
- A `bit(n)` column searched by a Hamming or Jaccard index moves to other
  engines as a binary vector with its index: MongoDB `vector(n, bit)` searched
  by Euclidean, Oracle `VECTOR(n, BINARY)` with the same distance, libSQL
  `F1BIT_BLOB(n)` searched by cosine (see the indexes below). Its rows arrive
  as those binary vectors (see [Transfers](#transfers-migration-and-clone)).
  A `bit(n)` column without such an index is a plain bit string and stays one.
- Half precision (pgvector `halfvec`, SQL Server `float16`) becomes SAP HANA's
  `HALF_VECTOR`, with a note that older HANA Cloud releases need
  `REAL_VECTOR`.
- Doris and StarRocks `ARRAY<FLOAT>` reaching other engines still converts as
  a float array: the type alone doesn't say it holds embeddings.
- The dimension a source index holds (Manticore's `knn_dims`, Doris and
  StarRocks' `dim`, ClickHouse's `vector_similarity` dimension) becomes the
  target column's where the target declares it in the column.
- Into Milvus a dense vector keeps its size and its element (`float32`,
  `float16`, `bfloat16`, `int8`, bits); other elements are `float32`, said.
  See [Milvus](#milvus).
- Into Qdrant a dense vector keeps its size, and `float16` and `uint8` keep
  their element. Any other element is stored as `float32`: a loss for
  float64 and int32, said; int8, bfloat16 and bits keep their values (bits
  as 0 and 1). A sparse vector becomes Qdrant's `sparse_vector`, without its
  dimension (Qdrant fixes none, said). A vector without a dimension becomes a
  list of numbers in the payload. A Qdrant multivector (several vectors per
  point) has no counterpart in other engines: it leaves Qdrant as JSON, a
  list of lists.
- Into LanceDB a dense vector keeps its size and its element where LanceDB
  has it (`FLOAT[n]`, `FLOAT16[n]`, `DOUBLE[n]`, `UTINYINT[n]`); bfloat16 and
  8- and 32-bit integers become `FLOAT[n]` or `DOUBLE[n]`, which hold their
  values exactly, and bits become bytes of 0 and 1. A vector without a
  dimension becomes a list and a sparse one its source's text, said.
- Into Faiss an index has one vector, the one of the source's first vector
  index; see [Faiss](#faiss).
- Into Ahnlich a store has one vector, its key, and other vectors become
  text fields; see [Ahnlich](#ahnlich-and-ahnlich-ai).
- Into Weaviate a dense vector keeps its size and is stored as `float32`,
  its only element: a loss for float64 and int32, said; int8, bfloat16 and
  bits keep their values (bits as 0 and 1). A vector without a size is
  still a vector: Weaviate's index takes the size of its first one. A sparse
  vector isn't Weaviate's: it becomes text, said. A Weaviate multivector
  (several vectors per object) leaves Weaviate as JSON, a list of lists.

**Indexes**

- A vector index goes only to a column that can take it. One whose column has
  no dimension (where the target needs one), is sparse, or is outside the
  target's limits is **left out**, and the report says why. The table is still
  created.
- The algorithm and the distance are mapped to the closest one the target has,
  and the report lists each change as an "index changed" note. For example:
  pgvector `hnsw` becomes `ybhnsw` on YugabyteDB, a C-SPANN `CREATE VECTOR
  INDEX` on CockroachDB, `HNSW_FLAT` on SingleStore, MHNSW on MariaDB; `ivfflat`
  becomes `ivf_flat` on OceanBase; a squared Euclidean distance becomes
  `euclidean` in MongoDB and Cosmos DB; Hamming over bit vectors becomes Euclidean in MongoDB, DocumentDB, FerretDB
  and Cosmos DB, and `L2_SQUARED` or `l2_norm` in Couchbase; an Oracle
  `BINARY` index without a distance is created with `HAMMING`. In libSQL,
  Hamming over 1-bit vectors becomes cosine: libSQL has no Hamming distance,
  and its cosine distance on 1-bit vectors counts the bits that differ, which
  is the Hamming distance (checked on `sqld` 0.24.33). A Jaccard index has no
  equal there and is left out. L2 or L1 over bits becomes Hamming in pgvector.
- Into Elasticsearch, OpenSearch, Open Distro and Solr a vector index is mapped
  by the vector field its column becomes there; see
  [their section](#elasticsearch-opensearch-open-distro-and-solr).
- Into Milvus an HNSW index keeps `m` and `ef_construction`, also on bit
  vectors; the metrics are
  `cosine`, `l2` and `ip` (`hamming` and `jaccard` for bits), and a vector
  without an index gets AUTOINDEX with `l2`, said, because Milvus loads no
  collection with an unindexed vector.
- Into Qdrant an HNSW index keeps `m` and `ef_construction`; another
  algorithm becomes HNSW without its parameters, said, and `flat` stays exact
  (no graph). Cosine, L2, inner product and L1 are Qdrant's `Cosine`,
  `Euclid`, `Dot` and `Manhattan`; Hamming over bits becomes `Manhattan`,
  which on 0 and 1 is the same distance; Jaccard has no equal and is left
  out. Quantization becomes Qdrant's `int8`, `binary` or `pq` (`int4` becomes
  `int8` and BBQ `binary`, said). Qdrant searches a sparse vector by inner
  product with an inverted index of its own, so a sparse vector's index isn't
  needed (one by another distance is said to search differently). Each vector
  has one distance: a second index on it is left out, and a vector without
  one gets `Euclid` (l2) with Qdrant's HNSW defaults, said: Qdrant needs a
  distance per vector, and Euclid stores the values as they arrive. With
  Cosine, Qdrant stores each vector normalized to length 1: the search results
  are the same, but the stored values change for vectors that weren't length
  1, and the migration plan warns about it. See
  [Qdrant](#qdrant) for the point id and the payload.
- Into Chroma an HNSW index keeps `m` (`max_neighbors`), `ef_construction` and
  `ef_search`; a Chroma Cloud collection's SPANN is made HNSW with its space
  (the script says which SPANN parameters don't apply), and a sparse vector
  is left out of the collection, said: only Chroma Cloud had them, and it is
  shutting down; another algorithm becomes HNSW without its parameters,
  said. Chroma's spaces are `cosine`, `l2` and `ip` (inner
  product); another distance leaves the index out. Hamming over bits becomes
  `l2`, which on 0 and 1 counts the bits that differ. A vector without an
  index gets `l2` (Chroma's default, which stores the values as they arrive),
  said. Chroma quantizes nothing from its API. Only one vector per record is
  an embedding (the first with a vector index, else the first dense vector);
  the others stay in the metadata as lists of numbers, with no index, said.
  See [Chroma](#chroma).
- Into Pinecone the index keeps its metric where Pinecone has it: cosine, L2
  and inner product are `cosine`, `euclidean` and `dotproduct`; Hamming over
  bits becomes `euclidean`, which on 0 and 1 gives the same order; L1 and
  Jaccard have no equal and are left out, said. Pinecone picks the algorithm,
  so HNSW parameters and quantization go away. A sparse vector, alone or
  next to a dense one, is searched by dot product, said. A dense vector without an index
  gets `euclidean`, which supposes nothing about the vectors' length. A
  document index takes a metric per vector field. See [Pinecone](#pinecone)
  for the id and the metadata.
- Into LanceDB an HNSW index becomes `IVF_HNSW_SQ` with `m` and
  `ef_construction`, and IVFFlat `IVF_FLAT` with its `lists` as partitions.
  Cosine, L2, inner product and Hamming are LanceDB's `cosine`, `l2`, `dot`
  and `hamming`; L1 and Jaccard have no equal and are left out. A byte or bit
  vector is indexed with `IVF_FLAT` and Hamming. A vector without an index
  gets `IVF_HNSW_SQ` with L2, said. See [LanceDB](#lancedb) for the other
  indexes.
- Into Ahnlich an HNSW index keeps `m` and `ef_construction` and the
  distances are `l2`, `cosine` and `ip`; any other distance leaves the index
  out. See [Ahnlich](#ahnlich-and-ahnlich-ai).
- Into Weaviate each vector is a named vector with its own index. `hnsw`
  keeps `m` and `ef_construction`, and `flat` and `dynamic` stay; another
  algorithm becomes HNSW, said. Cosine, L2, inner product, L1 and Hamming
  are Weaviate's `cosine`, `l2-squared`, `dot`, `manhattan` and `hamming`
  (`l2-squared` ranks as the Euclidean distance does). Quantization becomes
  `pq`, `bq`, `sq` or `rq` (`int8` is `sq`, binary `bq`). Each vector has one
  index: a vector without one gets `l2-squared` (Euclid), said, because the
  values aren't assumed normalized and Weaviate's own default would be
  cosine. See [Weaviate](#weaviate) for the object id and the properties.
- Limits of the target are applied: HNSW parameters outside Atlas's ranges
  (`maxEdges` 16–64, `numEdgeCandidates` 100–3200) go to the nearest allowed
  value; Cosmos DB's `flat` index over more than 505 dimensions becomes
  `quantizedFlat`; Neo4j takes dimensions 1–4096, M 1–512 and ef_construction
  1–3200 and cosine or Euclidean only; Memgraph's quantization becomes its
  number type (`int8`, `f16`, `bf16`, `f64`, `b1x8`) and any other quantization
  leaves the index out; MongoDB (Atlas 8192), DocumentDB and FerretDB (2000),
  Cosmos DB (4096) and Couchbase (4096) don't create an index past their
  maximum number of dimensions; Cassandra doesn't create a cosine index on a
  vector of one dimension; ScyllaDB's vectors have at most 16,000 dimensions;
  Elasticsearch takes 4,096, OpenSearch 16,000 and Open Distro 10,000.
- On PostgreSQL with pgvector (PostgreSQL, TimescaleDB, AlloyDB, Cloud SQL,
  Aurora, EDB, Fujitsu, openGauss and the Greenplum family) HNSW and IVFFlat
  index up to 2,000 dimensions of `vector`, 4,000 of `halfvec` and 64,000 of
  `bit`. Past that, the index is left out with the reason and the migration
  goes on. YugabyteDB (`ybhnsw`) and CockroachDB (C-SPANN) keep it. Checked
  live through the migration: a libSQL `F32_BLOB(3072)` with its vector index
  arrives in PostgreSQL without the index (the plan says why) and in
  CockroachDB with it. (The
  conversion into the family keeps an index whatever its dimension, because it
  doesn't know which engine of the family it writes for; the table DDL then
  refuses it on an engine with a limit.)
- Targets whose designer has no indexes (Snowflake, Redshift, Materialize,
  Fabric, Aurora DSQL) or no vector indexes (MySQL Community, SQLite,
  DynamoDB, Timeplus, H2, Yellowbrick, Babelfish) get the table without the
  vector index, and the report says why.

### Test data

**Generate test data** offers a **Vector (random numbers)** generator wherever
the table has a vector column, and **Automatic** picks it. A column whose type
fixes the dimensions (`vector(1536)`, `VECTOR(3, FLOAT32)`) gets vectors of
that length; otherwise the generator has a dimensions setting (empty: the
column's dimensions, or 8). The values are random unit vectors; `int8` and
`uint8` columns get whole numbers in range. This includes the vector fields
of Redis, Valkey and Dragonfly search indexes. See
[`test-data.md`](test-data.md).

Sparse columns get one to eight non-zero positions, in their engine's own
text:

| Engine | Text | Positions | Values |
|---|---|---|---|
| pgvector `sparsevec` | `{2:0.5,4:1}/10` | from 1, within the column's dimensions | -1 to 1 |
| Oracle `VECTOR(…, SPARSE)` | `[10,[1,3],[0.5,1]]` | from 0, within the column's dimensions | -1 to 1 (whole numbers for `INT8`) |
| Qdrant, Pinecone, Chroma Cloud `sparse_vector` | `{"indices":[1,3],"values":[0.5,1]}` | from 0, no dimension | above 0, up to 1 (whole numbers for a `uint8` Qdrant vector) |
| Milvus `SparseFloatVector` | `{"1":0.5,"3":1}` | from 0, no dimension | above 0, up to 1 |
| OpenSearch `sparse_vector` | `{"1":0.5,"3":1}` (token ids) | no dimension | above 0, up to 1 |
| Elasticsearch `sparse_vector` | `{"datos":0.5,"venta":1}` | words of a small vocabulary instead of positions | above 0, up to 1 |

Where the engine keeps no dimension, the positions come from the dimensions
setting, or from 1 to 998 when it is empty. Those engines' values are term
weights (BM25, SPLADE, ELSER), so they stay positive; Milvus, Elasticsearch
and OpenSearch take no negative one.

### Copy a subset

Vector cells go to the target as the engine's literal. Masking keeps a vector
a vector: a hash or made-up value is a random vector of the same dimension,
and noise moves each number. A subset that the driver had to cut short
(Valkey's 10,000-document KNN maximum, for example) says it is partial in the
plan and in the run report (checked live on an index of 10,050 documents with
no `NUMERIC` field). Copying a subset of a Redis, Valkey or Dragonfly search
index keeps its definition: its `PREFIX` and its vector index (a definition
with no prefix gets `PREFIX 1 <name>:` instead of covering every hash). See
[`data-subset.md`](data-subset.md).

A sparse vector stays in the target engine's text (see
[Test data](#test-data)): a hash or made-up value is a random sparse vector,
with the original's dimension, or, where the engine keeps none, with positions
up to the
original's highest or up to 998, whichever is more; noise keeps the positions
and moves each value, and term weights never turn negative. On Elasticsearch,
a hash or made-up value is a map of the vocabulary's words, because the
original's tokens are the document's own words; noise keeps the tokens and
moves their weights. A value that doesn't read as the target engine's sparse
text is masked to NULL, never kept.

### Notebooks (DataFrame SQL)

In DataFrame SQL a result's vector column is a DuckDB `FLOAT[n]` array
(`DOUBLE[n]` for 64-bit vectors), so `array_cosine_similarity` and its kin work
over it. Result cells use the grid. A write cell into a vector column doesn't
warn about text length, and its preview shows vector cells as their first
numbers and dimensions. A notebook file keeps only each column's name and
type, so after reopening it a result is recognised as a vector only if its
type name says so (`FLOAT[n]` does; a MySQL `VARBINARY` or a Redis hash field
shows as text). See [`notebooks.md`](notebooks.md).

### Export

JSON and JSON Lines write vector columns as arrays of numbers. CSV, XML and
SQL keep the whole text. Excel stops with a message when a vector doesn't fit
in a cell (32,767 characters) instead of cutting it. There is no Parquet
export.

### Database docs

The generated Markdown and HTML show a vector index's settings in a column of
the table's indexes, where the table has one. See
[`database-docs.md`](database-docs.md).

### Vector search

Per-engine search support: see [`engine-support.md`](engine-support.md#vector-search).

**Find similar.** Right-click any cell of a row that has a vector, in the
rows of a table, and choose "Find similar" ("Buscar similares"). DBine writes
the engine's own query for the nearest 10 rows to that row's vector and opens
it in a new query that runs at once, so what ran is always in view and can be
edited or copied. The row itself is usually the first result, at distance 0.
With several vector columns the menu offers each one. A row whose vector is
NULL can't search. Sparse vectors search only where the engine searches
sparse vectors. The metric is the one the column's vector index uses, when
the table has one. If the grid has column filters, they go with the search
where the engine narrows a search with filters; where it doesn't, DBine says
the search covers the whole table.

**The panel.** "Vector search…" ("Búsqueda vectorial…") is in the table's menu
in the explorer, where the engine has a vector search, and in the same cell
menu (filled with that cell's column and vector). It asks for:

- **Column:** a vector column of the table.
- **What to search with:**
  - *A vector:* a JSON array, checked against the column's dimensions. For a
    sparse column, the engine's sparse text, for example `{1:0.5,4:2}/5`.
  - *A text turned into a vector by an AI model* (below).
  - *A text the engine vectorizes*, only where the engine does it itself (a
    collection's vectorizer). The text goes in the query and the server makes
    the vector.
- **Top K** (the engine's own limit applies), the **metric** where the engine
  lets the query choose it (it starts at the column's index metric) and a
  **threshold** (a distance at most, or a score at least, as the engine
  measures) where the engine applies one.
- **Keywords**, where the engine mixes them with the vector (hybrid search):
  the fusion (reciprocal rank, or weighted with a 0 to 1 weight for the
  vector side, as far as the engine offers each) and, where the engine names
  it, the field the keywords search: the panel lists the table's text fields
  and sparse vectors, and leaving it empty uses the engine's own default.
- "View the query", "Open in a query" (without running it) and "Search".

- **The grid's filters.** When the panel is opened from a cell of a filtered
  grid, it lists those filters with a checkbox (on by default) where the
  engine applies filters together with the search. Where it doesn't, the panel
  says the search covers the whole table. The driver's `VectorSearchSpec`
  says which (see [Vector search (contract)](#vector-search-contract)).

**Text to vector with an AI model.** The panel uses the providers set up for
the [AI assistant](ai-assistant.md#providers); DBine has no service of its own
in between.

- The built-in models, which run in a second llama.cpp server, so a search
  doesn't unload the chat's model, and download the first time they are used
  (the panel offers the download): nomic-embed-text v1.5 (768 dimensions,
  274 MB) and bge-m3 (1,024 dimensions, multilingual, 635 MB). They are the
  weights Ollama serves under the same names, so vectors made in either are
  found in the other. bge-m3 is preselected.
- Ollama, LM Studio, OpenAI, Azure OpenAI (the deployment's name is the
  model), Google Gemini, xAI and OpenAI-compatible servers, with the
  connection or key already saved for the assistant.
- Not Anthropic (it has no embeddings API) and not the Claude Code and Codex
  CLIs, which only chat.
- The model list shows the provider's models whose name looks like an
  embedding model; any other can be typed. An optional prefix is added in
  front of the text (some models want `search_query: `).
- "Make vector" turns the text into the vector and shows it in the vector
  field, so it can be read and edited before searching.
- **The model has to be the one that made the column's vectors.** The answer's
  length is checked against the column's dimensions. If the model gives more,
  DBine asks once more for the column's length (the `dimensions` parameter);
  if the model can't give it, the mismatch is reported. A vector is never cut.
  The built-in models give only their own length.
- A text turned into a vector by an AI model isn't offered for a sparse column.

**What goes where.**

- A vector you paste or the one of a row goes only into the query, to the
  connection's server.
- The text of an AI-model search goes to the provider you choose, and only
  the text (with the model, the prefix and the column's dimensions). With a
  local provider (built-in, Ollama, LM Studio) nothing leaves the machine; with
  a remote one the panel says which provider gets the text. The resulting
  vector then goes to the server in the query.
- The text of a server-side search goes to the connection's server.
- The rows found never go to the provider.

**Read-only and approvals.** The search is an ordinary read: the driver only
writes the query and DBine runs it like any other, so the connection's
read-only mode and approvals apply unchanged.

**Statistics and comparison.** The result of a search DBine wrote shows a
strip above the grid:

- how many results came back out of the K asked, and how long the search took;
- the spread of the scores (minimum, maximum, average and median), called
  similarity or distance as the query reads, and the gap between the first
  two results, which says how clearly the first wins. For a hybrid search
  (keywords with the vector) the score is the fusion's, and the strip labels
  it so: it is neither a similarity nor a distance;
- the query vector's dimensions and norm, and whether it is normalized (cosine
  and inner product then rank alike).

When there is an earlier search over the same table and column, the strip
offers to compare the two: how many results both found, how each shared
result moved in rank, and the first results only one of them found. Results
are identified by the table's key. Searches are remembered for the session
only, by the query's text: a query edited afterwards is no longer that
search.

### Embeddings map

"Embeddings map…" ("Mapa de embeddings…") in the table's menu, where the engine
has a vector search, draws a table's vectors on a plane or in space, so
groups and outliers can be seen.

- **It is always the first N rows**, not the whole table or a random sample:
  500, 1,000, 2,000 or 5,000 (the most the map takes). The map says so, how
  many rows it read and how many it left out (NULL vectors and vectors of other
  dimensions). Every number on the map is about that sample.
- The rows are read on a read-only session of their own, that Cancel stops.
- The vector column is dense; sparse columns aren't offered.
- **Projection:** PCA, t-SNE or UMAP. UMAP is DBine's own implementation
  (`crates/dbine-vecmap/src/umap.rs`), built on the sample's exact
  neighbours; it keeps groups and their neighbours together best, and PCA is
  the fastest. Everything is seeded, so the same sample gives the same map.
- **View:** 2D, or 3D. The 3D view is drawn by DBine itself, with no WebGL
  and no 3D library: a perspective view of shaded balls (nearer ones are
  bigger and more opaque) inside a faint wireframe cube. Dragging turns it,
  the wheel zooms it, and it turns slowly by itself until you touch it (a
  button beside the map stops and restarts the turn).
- **Clusters:** none, k-means (k from 2 to 20) or DBSCAN (distance and minimum
  points). They are found on the original vectors, not on the projection.
- **Colour** by a column of the table or by cluster. Each point is named by
  a **label** column (the table's first key column, by default).
- Distances are cosine (vectors scaled to unit length), unless the column's
  vector index uses another metric.
- Click a point to see its 10 nearest neighbours within the sample.

### AI assistant and MCP

- `describe_object`, `index_usage` and the database-wide index overview give
  each vector index's algorithm, distance (or "engine default") and build
  parameters, for example
  `[vector index: algorithm hnsw, metric cosine, ef_construction=64, m=16]`,
  so the assistant can write the similarity query with the operator or function
  the index serves. They show it for engines whose driver reports vector
  settings with the index usage.
- **Similarity reads.** A similarity search runs without approval where the
  server enforces the read as read-only and every function the query calls is
  a side-effect-free built-in. The functions of each engine are listed per
  variant (pgvector's and the variants that ship it, CockroachDB, CrateDB,
  RisingWave, MySQL 9, MariaDB, TiDB, SingleStore, OceanBase, Doris / VeloDB,
  StarRocks, Databend, GreptimeDB, Manticore, Oracle 23ai, SQL Server
  2025 / Azure SQL, libSQL, ClickHouse / Timeplus, DuckDB, BigQuery, Spanner,
  Snowflake, Databricks, Couchbase, Cosmos DB, SAP HANA, LanceDB and Db2
  12.1.2+: `VECTOR_DISTANCE`, `VECTOR`, `VECTOR_DIMENSION_COUNT`,
  `VECTOR_NORM` and `VECTOR_SERIALIZE`). Faiss has no read path DBine can
  enforce, so each of its reads asks for approval.
- pgvector's operators (`<->`, `<#>`, `<=>`, `<+>`, `<~>`, `<%>`) aren't
  function calls, so they never need approval on their own. pgvector's
  functions belong to an extension, so before such a read skips the approval
  DBine asks the server whether every function of that name, in any schema,
  is pgvector's. If a user's function has the same name, the user approves the
  read.
- Functions that call a model or another service (`VECTOR_EMBEDDING`,
  `AI_GENERATE_EMBEDDINGS`, Databricks' `vector_search`) always ask.
- **Neo4j** reads run as one Cypher statement in the READ access mode the
  server enforces. A read that calls only Neo4j's own functions (Cypher 25's
  `vector()`, `vector_distance`, `vector_norm` and `vector_dimension_count`,
  and `vector.similarity.*`) or searches a vector or full-text index
  (`db.index.vector.queryNodes`…) runs without approval. APOC, GDS, any other
  procedure and `LOAD CSV` ask. A read-only Neo4j or Memgraph connection runs
  vector and full-text index searches too.
- **Weaviate** `SEARCH` requests (gRPC's `Search`, which has no way to
  write) and GraphQL queries (Weaviate's GraphQL has no mutations) can't
  write. A similarity search over a vector the request gives (`nearVector`)
  or an object's stored vector (`nearObject`), with filters, BM25, sorting
  and grouping (and GraphQL's `Aggregate`), runs without approval when the
  text is exactly one search or one query. Anything that makes Weaviate call
  a model module asks, because it bills the user's AI provider: `nearText`,
  `nearImage` and the other modules' `near…` searches, `hybrid` (its query is
  vectorized), `generative` and `rerank` (in GraphQL also `ask` and
  `_additional` fields such as `generate` or `summary`). So do `AGGREGATE`
  and REST requests. The full list is in [`mcp.md`](mcp.md#reads).
- HelixDB's native read batches run without approval, as above; its Cypher
  and SQL ask.
- The other engines whose reads aren't SQL (Cassandra, ScyllaDB, Memgraph,
  Redis, MongoDB, Qdrant, Chroma, Pinecone, Milvus, Ahnlich, Ahnlich AI) ask for
  every read. Qdrant, Chroma and Pinecone can't prove a request is a read: that
  depends on the connection's API key, which DBine can't check (see
  [Qdrant](#qdrant), [Chroma](#chroma) and [Pinecone](#pinecone)). Ahnlich has
  no read-only mode to ask the server for.

See [`mcp.md`](mcp.md) and [`ai-assistant.md`](ai-assistant.md).

### Editor completion

Each engine's vector functions are offered in the editor: pgvector's operators
and functions, `VECTOR_DISTANCE` and friends in SQL Server and Oracle,
`COSINE_SIMILARITY` and `L2DISTANCE` in SAP HANA, Db2's `VECTOR_*` functions,
Painless's `cosineSimilarity` and the k-NN functions in Elasticsearch and
OpenSearch, Couchbase's `APPROX_VECTOR_DISTANCE`, MongoDB's `$vectorSearch`
and (8.3+) `$similarityCosine`, `$similarityDotProduct` and
`$similarityEuclidean`, and so on.

## Engines

"Live" means it ran against a real server or emulator (`dbine-test-*`
containers, or a local server). "Unit" means unit tests only, with the
behaviour taken from the vendor's documentation.

### PostgreSQL family

| Engine | Vector types | Vector indexes | Tested |
|---|---|---|---|
| PostgreSQL with pgvector (also Supabase, Neon, RDS and Aurora, Azure, Cloud SQL, EDB, Fujitsu) | `vector(n)`, `halfvec(n)`, `sparsevec(n)`; `bit(n)` for binary quantization | `hnsw` (`m`, `ef_construction`): L2, inner product, cosine and L1 on `vector`, `halfvec`, `sparsevec`; Hamming and Jaccard on `bit`. `ivfflat` (`lists`): L2, inner product, cosine on `vector` and `halfvec`; Hamming on `bit`. `diskann` where pgvectorscale or Azure's `pg_diskann` is installed (`vector` columns only) | Live on PostgreSQL 17; the managed services unit |
| TimescaleDB | as pgvector | as pgvector, plus `diskann` (`num_neighbors`, `search_list_size`, `max_alpha`, `storage_layout`) | Unit |
| AlloyDB | as pgvector | as pgvector, plus `scann` (cosine, L2, dot product) and `ivf` (`lists`, `quantizer`); neither indexes `sparsevec` or `bit` | Unit |
| YugabyteDB | `vector(n)` | `ybhnsw` (L2, cosine, inner product); an `hnsw` from PostgreSQL becomes it. No IVFFlat | Live |
| openGauss 7.0 (DataVec, built in) | as pgvector | `hnsw`, `ivfflat`, `diskann` | Live |
| Greenplum 7, Apache Cloudberry, Greengage | as pgvector, where the server has the extension | as pgvector | Unit (no image with pgvector) |
| KingbaseES | as pgvector | as pgvector | Unit (follows the vendor's announcements) |
| CockroachDB 25.2+ | `VECTOR(n)` | `CREATE VECTOR INDEX` (C-SPANN) with prefix columns; L2, cosine, inner product | Live in an earlier round; re-run blocked by disk, unit for the latest changes |
| CrateDB 5.5+ | `FLOAT_VECTOR(n)` | none to create: a `FLOAT_VECTOR` column is indexed (HNSW) by being declared | Live |
| RisingWave 2.6+ | `vector(n)` | `HNSW` (`m`, `ef_construction`) and `FLAT`; L2, cosine, inner product, L1; only on append-only tables | Live |

Particularities:

- Results show the dimension (`vector(3)`) and the whole JSON array, in the
  grid and also in exports, the results store and compares.
- The designer refuses a distance the algorithm doesn't have for the column's
  type, a type it doesn't index, and a parameter that isn't a number. The
  operator class follows the column's type (`vector_cosine_ops`,
  `halfvec_l2_ops`…).
- CockroachDB's `pg_am` reports its vector indexes as `prefix`, so DBine reads
  them from their definition (`USING cspann`). A `vector` or `halfvec` type or
  an HNSW index from PostgreSQL is written as `VECTOR(n)` / `CREATE VECTOR
  INDEX`, also when a schema sync compares a PostgreSQL table with a
  CockroachDB one. `sparsevec` and the distances C-SPANN lacks (L1, Hamming,
  Jaccard) are refused with the reason. Bulk load goes through `INSERT`s.
- CrateDB values arrive as `real[]` and are shown as JSON arrays; they are
  written as array literals because CrateDB doesn't cast text to a vector.
  `sparsevec` and a vector without a dimension are refused.
- CockroachDB and RisingWave index only their `VECTOR` / `vector(n)` columns:
  an index on a bit string or a sparse vector is refused with the reason.
- RisingWave can't describe a result with a vector column, so DBine marks the
  vector columns of queries over tables (single table, joins, FROM lists,
  aliases) from the tables' types. A computed or renamed vector column, and
  results streamed to an export, are not marked.
- Index size limits are per engine (see Schema conversion above). The
  designer, the table DDL and the sync refuse an index past its engine's limit
  and give the reason; for `vector` the reason says that an index on the
  column cast to `halfvec` reaches 4,000. DiskANN, AlloyDB's ScaNN and IVF,
  and KingbaseES are left to their servers.
- Reading or copying a table from openGauss works: openGauss ends its binary
  `COPY` without the trailer, and DBine accepts that.

### MySQL family

| Engine | Vector type | Vector index | Tested |
|---|---|---|---|
| MySQL 9.0+ | `VECTOR(n)` (float32) | None in MySQL Community (HeatWave only): a script or conversion writes a `--` note and the table is still created | Live (9.7.4) |
| MariaDB 11.7+ | `VECTOR(n)` (float32) | `CREATE VECTOR INDEX … M=… DISTANCE=euclidean\|cosine` (MHNSW). Needs a NOT NULL column. A sync rebuilds the index when its distance or `M` changes | Live (11.8.9) |
| TiDB 8.4+ | `VECTOR(n)`, `VECTOR` | HNSW on cosine or L2 distance; it lives in TiFlash, so the table needs a TiFlash replica (the script says so; without one the server answers error 8200) | Live (8.5.3) for the type; the index unit |
| OceanBase 4.3.3+ | `VECTOR(n)` | `hnsw`, `hnsw_sq`, `hnsw_bq`, `ivf_flat`, `ivf_sq8`, `ivf_pq`; L2, inner product, cosine | Live (4.4.2) |
| SingleStore 8.5+ | `VECTOR(n[, F32\|F16\|I8…])` | AUTO, FLAT, HNSW_FLAT, HNSW_PQ, IVF_FLAT, IVF_PQ, IVF_PQFS; dot product and Euclidean (no cosine) | Unit |
| Apache Doris 4.0+ / VeloDB | `ARRAY<FLOAT> NOT NULL` | ANN index `hnsw` or `ivf`; `l2_distance`, `inner_product`; the dimension is required | Unit |
| StarRocks 3.4+ | `ARRAY<FLOAT> NOT NULL` | `hnsw` or `ivfpq`; `l2_distance`, `cosine_similarity`; needs `enable_experimental_vector` on the FE (the script says so) | Unit |
| GreptimeDB | `VECTOR(n)` | The column's `VECTOR INDEX` in `CREATE TABLE` (`l2sq`, `cosine`, `ip`); a sync change is a note, because `ALTER` can't add one | Live (1.2.1) |
| Manticore Search | `float_vector` | The column's KNN settings (`knn_type='hnsw'`, `hnsw_similarity='L2'\|'IP'\|'COSINE'`), shown as an index named after the column | Live (29.9.0), transfer included |
| Databend | `VECTOR(n)` | `CREATE VECTOR INDEX … m=… ef_construct=… distance='cosine,l2,l1'` | Unit |

Particularities:

- MySQL 9 results are decoded from `MYSQL_TYPE_VECTOR`'s float32 bytes.
  MariaDB sends a binary string, so its vector columns are looked up in the
  catalog on a separate connection (the user's `FOUND_ROWS()` and warnings stay
  theirs); aliased `VEC_FromText(…) AS x`, derived tables and CTEs are marked
  too, a `UNION`'s columns only when they are `VEC_FromText` aliases.
- Literals: `STRING_TO_VECTOR('[…]')` (MySQL 9), `VEC_FromText('[…]')`
  (MariaDB), `'[…]'` (TiDB, OceanBase, SingleStore), array literals (Doris,
  StarRocks), `(…)` (Manticore, which edits with a partial `REPLACE … WHERE
  id=…`). GreptimeDB has no `UPDATE`: a row is replaced by inserting it again.
- Doris and StarRocks describe an existing AGGREGATE KEY table as such and
  don't write a vector index on it (the engine builds them only on DUPLICATE
  KEY, or PRIMARY KEY too in StarRocks). A conversion into them changes the key
  model to DUPLICATE KEY only when the vector index is actually created. A
  nullable column gets a note instead of the index.
- A vector index whose column can't be a vector on the target is dropped and
  reported, never written on JSON or an array.
- Manticore as a source: `float_vector` columns move to other engines as
  vectors with the dimension of their KNN settings, and their HNSW index moves
  too.

### SQL Server, Oracle, SAP HANA and Db2

| Engine | Vector type | Vector indexes | Tested |
|---|---|---|---|
| SQL Server 2025, Azure SQL | `vector(n)` (float32) and `vector(n, float16)` (preview) | DiskANN with cosine, Euclidean or dot distance (`CREATE VECTOR INDEX … WITH (METRIC = '…', TYPE = 'DiskANN')`) | Live on SQL Server (2019 for the TDS handshake; the vector features on 2025); Azure SQL unit |
| Oracle 23ai / 26ai | `VECTOR(n\|*, FLOAT32\|FLOAT64\|INT8\|BINARY\|*, DENSE\|SPARSE)` | HNSW (in memory) and IVF; cosine, Euclidean, dot, Manhattan, Hamming, Jaccard | Live (23.26.3) |
| SAP HANA Cloud | `REAL_VECTOR(n)`, `HALF_VECTOR(n)` | HNSW; cosine or Euclidean; `M`, `efConstruction`, `efSearch` | Unit |
| IBM Db2 LUW 12.1.2+ | `VECTOR(n, FLOAT32\|INT8)` | none (Db2 12.1.2 has no vector indexes) | Live (12.1.5) |

- **SQL Server:** DBine asks for the server's vector TDS type, so float32
  vector columns are marked with their dimension in every result and each cell
  is the whole JSON array. Table browsing (filtered and sorted too) also marks
  `float16` columns; in an ad-hoc query a `float16` vector arrives as JSON text
  and isn't marked, because the TDS feature carries float32 only. A vector is
  written as `N'[1,2,3]'`. Vectors can't be compared with `=`, so they are
  never part of a row key; sync by rows hashes them as their JSON text. Loads
  send the vector's binary form through `INSERT BULK` and refuse one of the
  wrong size. `CREATE VECTOR INDEX` needs `ALTER DATABASE SCOPED CONFIGURATION
  SET PREVIEW_FEATURES = ON`, and while the index exists the table takes no
  `INSERT`, `UPDATE` or `DELETE`; the script says both. The designer offers
  vectors on every version, and a server before 2025 refuses them at `CREATE`
  with a message that says which release has them. SQL Server can't disable or
  rebuild a vector index (Msg 42250), and **Disable index…** says so. Vector
  indexes are refused on vectors SQL Server keeps as JSON text (sparse, no
  dimension, too many dimensions).
- **Oracle:** results mark dimensions, format and sparseness. A `BINARY`
  vector is one 0 or 1 per dimension (the first dimension is the high bit of
  the first byte), like other engines' bit vectors. A `SPARSE` vector keeps
  Oracle's text `[dims,[indices],[values]]`. Index settings come from Data
  Pump's view (readable by the owner and by `SELECT_CATALOG_ROLE`), else from
  `VECSYS.VECTOR$INDEX` or `V$VECTOR_INDEX`; when none can be read, the script
  says so instead of silently using `COSINE`. The tables Oracle makes for each
  index are not shown, compared, synced or cloned. HNSW needs the vector
  memory pool (`VECTOR_MEMORY_SIZE` above 0). `BINARY` vectors accept only
  `HAMMING` and `JACCARD`; an index without a distance is created with
  `HAMMING`. Vector indexes can be made invisible and visible again; an
  unusable one can't be rebuilt (ORA-51926). Dense values and pgvector's
  `{i:v}/n` go into `SPARSE` columns as Oracle's sparse text, and sparse values
  into dense columns are spread out, since Oracle converts neither. A `SPARSE`
  vector loads into pgvector's `sparsevec`, and pgvector's binary vectors into
  `BINARY` columns. Values past 4,000 bytes are written as a
  `TO_CLOB('…') || '…'` chain.
- **SAP HANA Cloud:** DBine's HANA client (a patched copy of `hdbconnect`,
  see `vendor/hdbconnect_impl/PATCHES.md`) asks for the data format that has
  `REAL_VECTOR`, so the server sends vectors as that type: every vector column
  of a result is marked and decoded, a computed one (`TO_REAL_VECTOR(…)`,
  `VECTOR_EMBEDDING(…)`) or a view's too, with the dimension from the catalog
  for a table's column. A server that answers in an older format sends them as
  binary; they're decoded and marked when the catalog says the column is a
  vector. A `HALF_VECTOR` column is marked as such from the catalog. A
  column type newer than the client fails with an explanation (read it with
  `TO_NVARCHAR(column)`), and a table's browse then reads its vectors as
  text. Edits write
  `TO_REAL_VECTOR('[…]')`, or `TO_HALF_VECTOR('[…]')` for a `HALF_VECTOR`
  column when the column types are known. Outside HANA Cloud the designer's
  error says vector indexes are HANA Cloud's.
- **Db2 LUW:** Db2's CLI describes a `VECTOR` column as text (`VARCHAR`, or
  `CLOB` past 32,672 characters), so on Db2 12.1.2 and later DBine looks the
  vector columns up in `SYSCAT.COLUMNS`: results of a table's columns, the
  table's description, the schema and transfers mark them with their dimension
  and coordinate type. A vector built in the query itself stays text. Edits
  write `VECTOR('[…]', n, FLOAT32|INT8)` with the column's coordinate type when
  it is known. An edit from a caller that doesn't know the types writes
  `FLOAT32`, which Db2 refuses for an `INT8` column. Db2 can't compare vectors
  (`SQL0401N`), so a row of a table without a primary key can't be found by its
  vector to edit it. Db2 for i and z/OS take vectors as a list of numbers with
  a warning.

### Elasticsearch, OpenSearch, Open Distro and Solr

| Engine | Vector types | Vector index | Tested |
|---|---|---|---|
| Elasticsearch 7.x, 8.x, 9.x | `dense_vector(n)`, `(n, byte)`, `(n, bit)`, `(n, bfloat16)`, `sparse_vector`, `rank_vectors(n)` (8.18+), `semantic_text` | The field's own ANN index (`index: true`): `similarity` cosine, `l2_norm`, `dot_product`, `max_inner_product`; `index_options` `hnsw` or `flat` with `int8`, `int4` or `bbq` quantization, `m`, `ef_construction`, `confidence_interval` | Live on 7.17.25, 8.15.3, 9.2.0 and 9.5.5 (with a trial license for `rank_vectors`) |
| OpenSearch 2.x, 3.x | `knn_vector(n)`, `(n, byte)`, `(n, binary)` | `method` `hnsw` with `space_type` l2, cosinesimil, innerproduct, l1, linf, hamming; `engine`, `m`, `ef_construction`; `mode`, `compression_level` or a trained `model_id` | Live on 2.17.1, 2.18.0, 2.19.0 and 3.10.0 |
| Open Distro 1.13 | `knn_vector(n)` (float only) | The index's k-NN settings (`index.knn`, space type l2, cosinesimil, l1, `m`, `ef_construction`), shared by all its vector fields | Live on 1.13.3 |
| Solr 9 | `knn_vector(n)`, `(n, BYTE)` (`DenseVectorField`) | The field type's HNSW graph: `similarityFunction` euclidean, cosine, dot_product, maximum_inner_product; `hnswMaxConnections`, `hnswBeamWidth` | Live on 9.10.1, standalone and SolrCloud |

- Vector columns are marked from the mapping in searches, `_mget` and
  `GET _doc` / `_source`; byte vectors given as hex decode to numbers; bit and
  binary vectors read one 0/1 per dimension.
- **Scripts that know the target's types.** Insert, edit and data-sync scripts
  built with the target's column types (from a result or the table's
  description) write each vector the way its field takes it, so the script
  also runs outside DBine (Kibana, curl): a bit vector (Elasticsearch
  `dense_vector(n, bit)`, OpenSearch `knn_vector(n, binary)`) given one 0/1 per
  dimension becomes its packed signed bytes (`n / 8` of them), and byte
  vectors are written as integers. A script built without the types writes
  bit vectors one 0/1 per dimension: DBine's console packs them by the
  target's mapping when it runs it, and anywhere else it needs the packed
  bytes.
- A vector index of an OpenSearch field that names no engine gets the one its
  vectors need: Lucene for bytes, Faiss with Hamming for binary, NMSLIB for L1
  and L∞.
- **Schema conversion** maps a vector index by the vector field its column
  becomes in the target. Bit vectors (Elasticsearch `bit`, OpenSearch
  `binary`) are searched only by Hamming: a source index by L2 becomes Hamming,
  which ranks bits the same, and one by cosine or inner product is left out.
  Hamming exists only for bit vectors, so on a float column (on Open Distro,
  or bits whose dimension isn't a multiple of 8) the index is left out.
  OpenSearch searches byte vectors with Lucene, which has no L1, so such an
  index is left out. Elasticsearch quantizes float vectors only, `int4` needs
  an even dimension and BBQ 64 dimensions or more; otherwise the quantization
  is left to the engine. A column that doesn't become a vector field (no
  dimension on OpenSearch, Open Distro or Solr, a sparse vector, more
  dimensions than the engine takes) gets no vector index, and the report says
  why. A float array that another engine searches with a vector index stating
  its dimension (ClickHouse, BigQuery, Doris…) arrives as a vector field with
  its index.
- **OpenSearch to Open Distro.** Both write `knn_vector`, but Open Distro
  takes less: byte and binary vectors become float vectors (a note says so)
  and a binary vector's Hamming index is left out; a vector of more than
  10,000 dimensions isn't a vector field there; an index keeps only HNSW with
  L2, cosine or L1 and `m` / `ef_construction` (OpenSearch's engine, `mode`
  and `compression_level` are dropped, and an index by inner product or L∞ is
  left out). Open Distro keeps the distance and HNSW parameters for the whole
  index, so when two vector fields are searched differently the second one's
  index is left out and the report names the first. OpenSearch's own index
  settings (`index.replication.type`, `index.remote_store.*`) are left out on
  Elasticsearch and Open Distro, which refuse them, and the report lists each
  one.
- **Sync:** a new field gets its vector index in the same update. Changing or
  dropping the vector index of an existing Elasticsearch or OpenSearch field
  needs a reindex, so sync only warns. Settings left empty in the designer are
  the engine's choice: sync takes what the server reads back as the same
  index. On Solr, dropping a field's vector index makes the field
  `indexed: false` (with a reindex warning) and leaves its field type, since
  other fields may share it; changing one replaces the field type or gives the
  field a new one.
- **Transfers** are JSON-array text; the load packs 0/1 bit vectors into
  bytes. Solr's load takes a number only if it is a float32 (a byte for
  `BYTE`) and the length is the dimension, else it stops: vectors kept as
  float64 text (an Elasticsearch `_source` with more digits, MongoDB, JSON
  files) stop the load at the first such value.
- **Elasticsearch 7.x** has `dense_vector` without an ANN index: a mapping that
  asks for one gets a warning naming its fields (7.17 takes it without
  effect, older 7.x refuse it). Similarity search there is `script_score`.
- **Elasticsearch 8.0–8.10** index vectors only when asked: DBine always writes
  the distance with `index: true`. HNSW parameters given without a
  quantization are written `int8_hnsw`; on 8.0–8.11 choose quantization
  `none`. `bbq_*`, `bbq_disk`, `rescore_vector` and `bfloat16` (9.x) are
  written as given, without a check of the server's version. On 9.x, BBQ HNSW
  indexes with `rescore_vector`, int8 `flat` indexes and `bfloat16` vectors
  (9.3+) are created from the designer and read back as written, and a schema
  sync against the designer's model finds nothing to do (checked live on
  9.5.5).
- **Elasticsearch 9.2+** leaves vectors out of `_source`. DBine's browse and
  transfers ask for them, and get them rebuilt from the index. A search,
  `GET _doc` or `_mget` typed in the console that doesn't ask, and doesn't
  filter `_source` itself, gets a message saying how
  (`"_source": {"exclude_vectors": false}` or
  `?_source_exclude_vectors=false`). A `bfloat16` vector under a cosine index
  is stored normalized with its length, so it comes back with bfloat16's
  error (`[1, 1, 0.5, -2]` reads `[1.0009766, 1.0009766, 0.5004883,
  -2.0019531]`); under an L2 index it comes back as written when its numbers
  fit bfloat16. Float vectors under cosine come back exact.
- `rank_vectors` (several vectors per document) has no ANN index and isn't a
  vector column: its cells are the JSON array of arrays. It is an Enterprise
  feature. `semantic_text` is text whose embeddings Elasticsearch computes with
  an inference endpoint; it isn't a vector column and has no vector index of
  DBine's.
- **OpenSearch** builds an ANN index for every `knn_vector` of a k-NN index,
  so the description lists one for a field the designer left without. A float
  vector index that names no engine gets the server's default engine: NMSLIB
  up to 2.17, Faiss from 2.18. L2 works on every version. Cosine too: on 2.18
  Faiss has no `cosinesimil` (it has it from 2.19), so DBine creates a float
  or byte cosine index that names no engine with Lucene there, and says so
  (also for a mapping typed in the console, the designer's default and
  conversions such as pgvector's `vector_cosine_ops`). L1 and L∞ get NMSLIB,
  the only engine with them; OpenSearch 3.0 and later don't create new NMSLIB
  indexes, so on 3.x DBine refuses such an index before sending it and says to
  choose Faiss or Lucene with L2, cosine or inner product. Checked live on
  2.17.1, 2.18.0, 2.19.0 and 3.10.0. IVF needs a trained model and isn't
  offered by the designer; a `model_id` index is read and written as it is.
- **Open Distro** has float vectors only and fixes the distance and HNSW
  parameters in the index's settings at creation.
- **Solr:** more than 1024 dimensions are taken from Solr 9.5; 9.4 needs
  `SchemaCodecFactory` in the collection's `solrconfig.xml`, and 9.0–9.3 can't.
  The designer suggests 1024 and the DDL notes it above that. On a standalone
  server cores share their configset's managed schema, so a vector field type
  added for one core is seen by the others on that configset. Scripts that
  know the types write `BYTE` vectors as integers and refuse a value Solr would
  change without a word: it truncates `1.5` to `1` and wraps `200` to `-56`.

### Redis, Valkey and Dragonfly

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Redis 8 and Redis Stack | Hash fields as packed blobs (`FLOAT32`, `FLOAT64`, `FLOAT16`, `BFLOAT16`, `INT8`, `UINT8`), arrays in JSON documents, Redis 8 vector sets (`vectorset`) | `FT.CREATE … VECTOR HNSW\|FLAT\|SVS-VAMANA`; `COSINE`, `L2`, `IP` | Live on Redis 8.10.3 |
| Valkey (valkey-search) | Hash fields (`FLOAT32`, and `FLOAT16`/`BFLOAT16` from valkey-search 1.3) and JSON arrays | `HNSW`, `FLAT`; `FLOAT32`, `FLOAT16`, `BFLOAT16` | Live on 9.1.3 and 9.2.0 (valkey-search 1.3) |
| Dragonfly | Hash fields (all six types) and JSON arrays | `HNSW`, `FLAT`; database 0 only | Live on 2.0.0 |

- **Search indexes are objects.** They are listed in the **Search indexes**
  folder of the explorer (read without walking the keys; the folder shows
  before the first index exists, and its menu offers vector index templates),
  described (the document key `id` and each field, a vector field as
  `VECTOR(3, FLOAT32)`), scripted as their `FT.CREATE` and dropped with
  `FT.DROPINDEX` (the documents stay). The definition keeps the index-wide
  options (`LANGUAGE`, `SCORE`, `STOPWORDS`, valkey-search's `PUNCTUATION`…),
  so compare and sync make it again the same.
- **Schema compare and sync** on key databases work on search indexes
  (`FT.DROPINDEX` + `FT.CREATE`), not on keys. Each server reports some
  settings at their defaults (Redis 8 adds `M`, `EF_CONSTRUCTION`,
  `EF_RUNTIME`…), and DBine reads an index without those, so a Redis 8, a
  Valkey and a Dragonfly index with the same definition compare equal, also
  after a sync from one to another.
- **Results** show vectors as text (`[0.1,0.2,0.3]`), decoded by the type of
  the index that covers the key, and the column says it holds vectors: in
  `FT.SEARCH` (also under `RETURN … AS`), `FT.AGGREGATE … LOAD`, `HGET`,
  `HGETALL`, `HMGET`, `HSCAN`, and in `FT.HYBRID` (Redis 8.4+), which shows as
  a table of key, score and the `LOAD` fields. Vector sets show each element
  with its vector and attributes.
- **Designer:** vector types and, on an index row, algorithm, distance and
  parameters. `FLOAT16` and `BFLOAT16` need Redis Stack 7.4 or Redis 8, `INT8`
  and `UINT8` Redis 8.0, and `SVS-VAMANA` Redis 8.2 (`FLOAT32` or `FLOAT16`
  only); a refusal says which feature needs a newer server. An uncompressed
  `SVS-VAMANA` index is scripted without a `COMPRESSION` setting, since Redis
  refuses `COMPRESSION NO_COMPRESSION`. There are
  templates for a vector index over hashes, over JSON documents, and a vector
  set.
- **Editing:** a vector typed as `[0.1, 0.2, 0.3]` is written as its index's
  blob (the script says the type and values in a comment) or as a JSON array.
  One of another dimension than the index's is refused, because the server
  would keep it without indexing it. When the column types are known, the blob
  is the column's own type. New rows go where the grid is: a new document of a
  search index (under its prefix), a new element of a vector set (`VADD`), a
  new field of a hash.
- **Transfers:** a search index is read and loaded as its documents (the
  index's `FILTER` isn't applied when reading). A vector set can be a target:
  the element is its `element` column (or the first), the vector its `vector`
  column, and the other columns become its attributes; a new set is made
  without quantization, so the values copy whole. Copies to and from pgvector
  were run live with Redis 8.
- **Limits:** if two open connections have search indexes with the same name
  and vector types but a different key prefix or other fields, a script that
  only knows column types can't tell them apart and is refused: open the index
  again on the connection you are writing to. RediSearch before 2.8 doesn't
  report a vector field's settings: the field stays as `VECTOR` and its
  `FT.CREATE` needs them typed in. A vector set keeps its vectors normalized
  (`VEMB` gives them back within float rounding) and keeps the quantization
  DBine read from it: Redis refuses a mismatch with an error. Valkey and
  Dragonfly have no vector sets. Redis 8 and Dragonfly create search indexes
  only in database 0. Browsing a Valkey search index with no `NUMERIC` field
  asks for the nearest vectors, capped at 10,000 (valkey-search's maximum).
  Redis is not offered by the app's migration, which needs a schema-conversion
  dialect.

### Cassandra family

| Engine | Vector type | Vector index | Tested |
|---|---|---|---|
| Apache Cassandra 5 | `vector<float, n>` (other element types for storage) | SAI: cosine, Euclidean, dot product | Live on 5.0.9 |
| ScyllaDB 2025.4+ | `vector<float, n>` | `vector_index`: cosine, Euclidean, dot product; `m`, `ef_construction`, `search_beam_width`, `quantization` (f32, f16, bf16, i8, b1), `oversampling`, `rescoring`; filter columns and local indexes | Live on 2026.3.1 (index creation and options; ANN queries not run) |
| DataStax Astra DB | as Cassandra | as Cassandra; `source_model` is kept | Unit |
| Amazon Keyspaces | none | none | not applicable |

- Results and table data mark vector columns with their dimension and show
  vectors as text; describe, compare, sync and the DDL keep
  `vector<float, n>`. The designer offers `vector<float, 3>` and, on an index
  row, the distance (and on ScyllaDB the graph settings, quantization and
  filter columns). There are templates for a vector index on both.
- Similarity search is `ORDER BY v ANN OF […] LIMIT k` (Cassandra) and the
  `similarity_*` functions. ScyllaDB's ANN needs its separate Vector Store
  service.
- **ScyllaDB creates vector indexes only in keyspaces that use tablets**, and a
  keyspace can't switch to tablets after it is created. The conversion says so
  for each vector index, and a refused index explains it: create the table in a
  new keyspace with tablets (`NetworkTopologyStrategy`).
- Cassandra's SAI graph settings (`maximum_node_connections`,
  `construction_beam_width`) need the server option
  `cassandra.sai.vector.allow_custom_parameters`: DBine keeps them for an index
  read from such a server, doesn't offer them, and leaves them out (saying so)
  when converting from another engine.
- Conversion checks the column a vector index searches: a vector without a
  dimension becomes a list, a sparse one becomes text, and neither keeps its
  index; an indexed `vector<double, n>` becomes `vector<float, n>` (CQL indexes
  only float vectors). Keyspaces has no vectors: a vector becomes `list<…>`
  and its index is left out.
- A `text` column keeps text that looks like JSON as text, and receives
  another engine's JSON value as its JSON text.

### Qdrant

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Qdrant | A point's vectors in a collection: dense (`float32`, `float16`, `uint8`), sparse and multivectors, unnamed or named | HNSW (or none, "flat") per dense vector: `Cosine`, `Euclid`, `Dot`, `Manhattan`; scalar (`int8`), binary or product quantization | Live on 1.20.2 |

- **A collection is the table and a point is a row.** The columns are `id`,
  the payload's keys (nested values as JSON text; a key named like `id`,
  `score` or a vector shows as `payload.<key>`), `score` when the request
  ranks, and one column per vector. The collection's unnamed vector is the
  column `vector`. Qdrant has no databases: DBine shows one, `default`.
- **Results.** A dense vector is marked with its dimensions and element type
  (`float32`, `float16`, `uint8`), so the grid shows the badge and the cell
  viewer the whole vector. A sparse vector is marked as sparse, with no
  dimensions, and is written `{"indices": […], "values": […]}`. A multivector
  (several vectors per point) shows as JSON text, a list of lists, not as one
  vector.
- **Designer.** Column types are `vector(768)`, `vector(768, float16)`,
  `vector(768, uint8)`, `multivector(128)` and `sparse_vector`. Each dense
  vector can have a vector index row with the algorithm (`hnsw`, or `flat`,
  which is `m` = 0: no graph), the distance (`cosine`, `l2`, `ip`, `l1`, which
  are Qdrant's `Cosine`, `Euclid`, `Dot` and `Manhattan`), the HNSW
  parameters `m` (default 16) and `ef_construction` (Qdrant's `ef_construct`,
  default 100) and the quantization (`int8`, `binary` or `pq`; empty takes
  the collection's). A column also has **On disk**, and a sparse vector its
  **Modifier** (`IDF`). The collection's own HNSW, quantization, optimizers,
  WAL and strict mode are JSON options of the table, and the payload's indexes
  (`keyword`, `integer`, `float`, `bool`, `geo`, `datetime`, `text`, `uuid`)
  are the other indexes. A dense vector with no index row gets `Cosine` and
  Qdrant's HNSW defaults, because Qdrant needs a distance; the script says so.
  A vector of another engine with `float64`, `int8` or bit elements is
  stored as `float32` (the values don't change), and the script says so.
  Qdrant doesn't mix the unnamed vector with named ones: name all of them.
- **Explorer and Indexes tab.** Each dense vector shows its HNSW index with
  the metric, `m`, `ef_construct`, `full_scan_threshold`, `on_disk` and the
  quantization; a sparse vector shows its inverted index. Qdrant counts no
  use per index, so there are no counters; the tab says how many points have
  each indexed field and how many vectors are in an HNSW index.
- **Editing.** A dense vector is typed `[0.1, 0.2]`, a sparse one
  `{"indices": […], "values": […]}` and a multivector as a list of lists. The
  grid writes upserts, `set_payload` and `update_vectors`; a vector set to
  null is deleted from the point (`points/vectors/delete`). A point's id
  can't change: insert it with the new id and delete the old one.
- **Schema compare and sync.** A vector's `on_disk`, HNSW and quantization,
  and a sparse vector's modifier and index, are changed in place (one
  `PATCH`). Adding or removing a vector, and changing a vector's size,
  distance, datatype or multivector setting, aren't possible in a collection
  that exists: the sync leaves a warning and touches nothing, because the
  collection has to be created again and its points loaded again.
- **Transfers.** A collection is read with typed scrolls and written with
  upserts by `id`. A vector reaches it as a JSON array (sparse and
  multivectors as their JSON).
- **Schema conversion** (migrations to and from other engines; vectors and
  their indexes as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  Into Qdrant, the source's key is the point id when it is one integer or
  UUID column (renamed `id`). Any other key, or none, stays in the payload,
  with a payload index per field, and each point gets a new UUID when copied,
  so copying again duplicates the points; a column `id` that isn't the key
  becomes the payload field `id` (column `payload.id`). A payload field has
  no type unless it's indexed: each column's type is the payload index it
  would take (text `keyword`, whole decimals `integer`, other numbers
  `float`, dates and timestamps `datetime`, points `geo`, a list its
  elements' type, JSON `object`), an index of several columns becomes one per
  field, a unique one plain, and an index on JSON (or anything else without
  a payload index type) is left out. The report lists the fields without an
  index: when the collection is read back, their type comes from the values.
  A date or timestamp goes as its text, which the `datetime` index takes as
  it comes (date only, RFC 3339 or space-separated, with or without a zone:
  checked on 1.20.2). Out of Qdrant, a field takes its index's type or the
  JSON type its sample shows, so a field without an index may change type
  (a timestamp can come back as text); `id` becomes a 64-bit integer or a UUID, and a
  multivector JSON, its index left out.
- **AI assistant and MCP.** Its reads ask for approval, like the other
  engines whose reads aren't SQL. Qdrant can't prove a request only reads: it
  depends on the connection's API key, which DBine can't check.
- **Test data and masking.** A sparse vector gets Qdrant's own text, its
  positions from the dimensions setting (empty: 1 to 998) and its values
  positive (see [Test data](#test-data)); checked live on 1.20.2.
- **Limits.** Sorting by a vector column covers the loaded rows.

### Chroma

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Chroma | A record's one embedding in a collection (`float32`); an existing Chroma Cloud collection's sparse vectors are read as metadata keys | HNSW with the space `cosine`, `l2` or `ip` (an existing Chroma Cloud collection's SPANN is read) | Live on Chroma's own server 1.4.4; reading Chroma Cloud's SPANN and sparse vectors only follows its documentation |

- **A collection is the table and a record is a row.** The columns are `id`,
  `distance` when a query ranks (`score` for Chroma Cloud's `search`),
  `document`, `uri` when any record has one, the metadata keys in
  alphabetical order (Chroma keeps no order for them), the `embedding`
  marked as a vector (the grid shows the badge and the cell viewer the whole
  vector) and, on an existing Chroma Cloud collection, each sparse vector,
  marked sparse. A
  collection has one embedding per record and fixes its size with the first
  one written. The database level is the tenant's Chroma databases, which
  DBine can create and drop.
- **Designer.** The embedding is `vector(768)`; `id` and `document` are
  never created, and metadata keys are only told about in a comment, because
  Chroma declares none. The vector index row sets the algorithm (`hnsw`),
  the space (`cosine`, `l2`, `ip`) and the parameters by Chroma's names
  (`m` is `max_neighbors`, `ef_construction`, `ef_search`…). A key's
  **inverted index** can be turned off (its column option
  `inverted_index`). A collection's own metadata (a JSON object) and its
  `embedding_function` are table options. Without an index row the
  collection gets `l2` and the script says so. What only Chroma Cloud had
  (shutting down) is neither offered nor written: SPANN and sparse vector
  (BM25) columns. An existing Chroma Cloud collection still shows its SPANN
  index and sparse vectors; a script made from one (a clone, a migration)
  makes the SPANN index HNSW with its space and leaves the sparse vectors
  out, and says so.
- **Explorer and Indexes tab.** The tab lists the definitions: the record id,
  the document's full-text index, each metadata key's inverted index by value
  type (from the schema, where Chroma records every key written; one turned
  off shows as disabled), an existing Chroma Cloud collection's sparse
  vector index and the embedding's vector index with its space and
  parameters. Chroma counts no use per index, so
  there are no counters, and the tab says so.
- **Editing.** An insert needs an embedding. The grid writes `add`,
  `update` and `delete` by record id. Changing the id, emptying the
  document, the uri or the embedding (Chroma can't remove those), and
  writing `distance` are refused; a metadata key set to null is removed.
- **Filters and sort.** The grid's filters run on the server as the `get`'s
  `ids`, `where` and `where_document`. Chroma has no test for a missing key,
  so "is null" and "contains" on a metadata value are refused, and so are
  filters on the uri or the embeddings. Chroma's `get` has no order, so every
  sort is refused with its reason and the grid sorts the rows it loaded.
- **Schema compare and sync.** What Chroma changes in place is changed with
  `PUT`: the collection's metadata, its embedding function and the index
  parameters it allows (HNSW's `ef_search`, `max_neighbors`, `num_threads`,
  `resize_factor`, `sync_threshold`, `batch_size`; on an existing Chroma
  Cloud collection, SPANN's `ef_search` and `search_nprobe`). The space, the algorithm, `ef_construction`, the
  embedding's size and a key's index need the collection made again, and
  the sync warns and touches nothing.
- **Transfers.** A collection is read page by page with `get` (`limit` and
  `offset`: Chroma has no cursor) and written with upserts by record id,
  never over the server's largest batch. A row without an id gets a new
  UUID, and every row needs its embedding. **Clone table** works.
- **Schema conversion** (migrations to and from other engines; vectors and
  their indexes as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  Into Chroma, a key of one column is the id (renamed `id`, written as
  text); any other key stays in the metadata and each record gets a new UUID
  when copied, so copying again duplicates the records. Text columns named
  `document` and `uri` are the record's own. The metadata is flat: a JSON
  object becomes its text, a list given as text stays text, a list of one
  type stays a list, and a NULL is a key left out of the record. Dates and
  times go as text, so Chroma's `$gt` and `$lt` (numbers only) don't compare
  them. One embedding per record: a second vector becomes a list of numbers
  in the metadata, with a warning, and a table without a dense vector can't
  be loaded. A column named like one of the record's own fields (`id`,
  `document`, `uri`, `embedding`, `distance`, `score`) that isn't it is the
  metadata key `metadata.<name>`.
- **Data compare and sync by rows.** Chroma can't sum or filter by id on the
  server, so DBine pages both collections and hashes the records in buckets
  of a hash of the id. A cosine collection keeps its embeddings normalized
  and returns them with float32 rounding, so a copy never matches its
  source to the last digit.
- **Notebooks.** The Python export uses `requests` with the `chromadb`
  API's paths and reads only (`get`, `query`, `search`).
- **AI assistant and MCP.** Its reads ask for approval, like the other
  engines whose reads aren't SQL: Chroma's own server checks no key, and on
  Chroma Cloud what a key may do depends on the key, which DBine can't check.
- **Limits.** Sorting by a vector column covers the loaded rows.
  Chroma Cloud is shutting down, and what only it had isn't offered: forks
  (no native backups), SPANN and sparse vector (BM25) columns in the
  designer and the scripts, and the hybrid search with keywords (its
  `search`; the vector search uses `query`). What it reports is still
  shown, untested there: `indexing_status` in the Monitor, the health
  checks and the Indexes tab, and the collections attached functions
  write, in the dependencies. A Chroma server
  bug (seen on 1.4.4): deleting a whole collection or database leaves its
  list-valued metadata orphaned on its own server, and records of other
  collections made later inherit it. On a local server, DBine's own drops
  (the tree, the designer, schema sync, clone's replace, dropping a
  database, the health fix for empty collections) first read the
  collection's metadata and delete the records that hold a list, then the
  collection; if that fails, nothing is dropped. A hand-written console
  `DELETE` is sent as written.

### Pinecone

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Pinecone | A record's vectors in an index: one dense (`values`) and at most one sparse (`sparse_values`); in a document index (API 2026-07), each vector is a field of its own | One per index, chosen when the index is created: `cosine`, `euclidean` or `dotproduct`. Pinecone picks the algorithm. A document index has a metric per vector field | Live on Pinecone Local (end of life); the rest against Pinecone's OpenAPI specs, never against the real service |

- **An index is the table and a record is a row.** Namespaces are the
  databases (`__default__` first) and the indexes are the same in every
  namespace. The columns of a vector index are `id`, `score` when the
  request ranks, the metadata's keys (a key named like `id`, `score`,
  `values` or `sparse_values` shows as `metadata.<key>`), `values` and
  `sparse_values`. A document index has `_id`, `_score` when the request
  ranks, and then its fields.
- **Results.** The dense vector is marked with its dimensions (`float32`), so
  the grid shows the badge and the cell viewer the whole vector. A sparse
  vector is marked as sparse and written `{"indices": […], "values": […]}`;
  its positions start at 0.
- **Metadata** has no schema: a key's type is what a sample shows (text,
  number, boolean, or a list of texts, the only list Pinecone keeps). With no
  metadata field declared for filtering, Pinecone indexes every field; with
  some declared, only those can be filtered.
- **Designer.** The index type is **vectors** (one dense plus one sparse) or
  **documents** (API 2026-07, with declared fields). Column types are
  `vector(1536)` and `sparse_vector`. The vector index row has the metric
  (`cosine`, `l2`, `ip`, which are Pinecone's `cosine`, `euclidean` and
  `dotproduct`); a sparse vector, alone or next to the dense one, is
  searched only by dot product. A vector with no vector index row gets
  `cosine` in the designer, and the script says so. For where the index runs:
  serverless, pod or BYOC, with cloud, region, environment, pods, replicas,
  shards, deletion protection, tags, read capacity and an embedding model,
  as the deployment needs. A document index adds, per text field, full-text
  search, store text and the dense and sparse embedding models. The designer
  in edit mode reads an index back to the same request.
- **Editing.** Insert is an upsert, and a row without an id gets a UUID.
  Update goes by id, and a key set to null rewrites the record without it.
  Delete goes by id. Changing the id, or leaving a dense index without a
  vector, is refused with the reason.
- **Filters and sort.** The metadata filter in the grid runs through
  `fetch_by_metadata`; where the server has no such call (Pinecone Local), a
  query with a fixed vector does it, and a note says so. "Contains", `>` on
  text, filters on vectors and an id combined with metadata are refused.
  Sort is by id only.
- **Schema compare and sync.** Deletion protection, tags, replicas, the pod
  type, read capacity and the embedding model are changed in place. Anything
  else, such as the dimension, the metric, the vector type, where the index
  runs, pods and shards, or the declared fields of a document index, needs the
  index created again: the sync warns and touches nothing.
- **Transfers, clone and compare.** A transfer lists the ids and fetches the
  records, and writes upserts of 1,000 records or 1.8 MB (96 records when
  the index embeds text), in the four write modes, by id. A pod index can't list
  ids: it is read by query, up to 10,000 records. Clone works on vector and
  document indexes. Data compare uses hash buckets of the id.
- **Document indexes** are browsed, queried in the console, edited in the
  grid, transferred, cloned, synced by rows and by schema, and made in the
  designer. A vector index becomes a document index with
  `POST /indexes/<index>/convert`: DBine offers it as the fix of a health
  check and as a template, and runs it as a job that can be cancelled and
  shows in the processes. A pod index can't be converted.
- **Schema conversion** (migrations to and from other engines; vectors and
  their indexes as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  A table with one dense vector and at most one sparse vector goes into a
  vector index. A table with two or more dense vectors, or two sparse, goes
  into a document index, each vector its own field with its own metric. The
  key becomes the id (`_id` in a document index); a key of several columns, or
  none, gets a new UUID per record when copied, so copying again duplicates
  the records. The rest of the columns become metadata. A dense vector
  with no index gets `euclidean` in a migration (the designer's own default
  is `cosine`), and a vector without a dimension, or past Pinecone's 20,000,
  stays in the metadata as its JSON text, searched by nothing. A column named
  like one of the record's own keys goes to the metadata as
  `metadata.<name>`. Element types other than `float32` are stored as
  `float32`, said.
- **AI assistant and MCP.** Its reads ask for approval: Pinecone can't prove a
  request only reads, because that depends on the permissions of the
  connection's API key, which DBine can't check.
- **Notebooks.** A cell exports to Python as reads only, including a document
  index's browse. See [`notebooks.md`](notebooks.md).
- **Limits.** Serverless indexes are eventually consistent: a read right
  after a write may not see it. Sorting by a vector column covers the loaded
  rows.

### LanceDB

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| LanceDB | A fixed-size list column of a Lance table: `FLOAT[n]` (float32), `FLOAT16[n]`, `DOUBLE[n]` and `UTINYINT[n]` (bytes, searched by Hamming distance). A table can have several | IVF indexes: `IVF_HNSW_SQ`, `IVF_HNSW_PQ`, `IVF_HNSW_FLAT`, `IVF_PQ`, `IVF_FLAT`, `IVF_SQ`, `IVF_RQ`, with `l2`, `cosine`, `dot` or `hamming` | A local folder, against the real LanceDB library (no server). LanceDB Cloud, Enterprise and object storage (`s3://`, `gs://`, `az://`) not tested |

- **Connection.** Three forms: a local folder, picked with a folder dialog
  (LanceDB is embedded: DBine runs it in the app, using the crate `lancedb`
  0.41 and Lance 14); an object storage URI (`s3://`, `gs://`, `az://`) with
  the storage options as a JSON object; or LanceDB Cloud and Enterprise
  (`db://`), with the API key, the region, the server URL and, in Enterprise,
  the Flight SQL endpoint. The connection can be read-only. Its driver is
  large, about 58 MB compressed, and downloads only the first time someone
  connects to LanceDB (see [`on-demand-drivers.md`](on-demand-drivers.md)).
  DBine Enterprise doesn't offer LanceDB for a folder (it is a local-file
  engine), nor for `db://` or `s3://` URIs.
- **A table is a table and a record is a row.** The explorer's databases
  are LanceDB's namespaces. The columns are the table's own Arrow columns: a vector column is
  marked with its dimensions and element type, so the grid shows the badge and
  the cell viewer the whole vector.
- **Console: LanceDB SQL** (DataFusion's dialect, run in DBine over the Lance
  tables). The vector search is the form LanceDB documents:
  `SELECT id, _distance FROM docs ORDER BY distance(vector, [0.1, 0.2, 0.3], 'metric=cosine,nprobes=20') LIMIT 5`.
  The options are `metric` (`l2`, `cosine`, `dot`, `hamming`), `nprobes`,
  `refine_factor`, `ef` and `use_index=false` (a full scan). The `WHERE`
  filters before the search, and the rows carry LanceDB's `_distance`. A
  query of one table written this way uses LanceDB's vector index when there
  is one. Per row, `distance()`, `exact_distance()`, `cosine_distance()` and
  `inner_product()` compute a distance without an index, and `fts('docs',
  '{"match": {"column": "text", "terms": "cat"}}')` is the full-text search.
- **Designer.** Column types are `FLOAT[768]`, `FLOAT16[768]`, `DOUBLE[768]`
  and `UTINYINT[768]`. A vector index row takes the algorithm (any of the
  seven above), the distance and its parameters: `lists` (LanceDB's
  `num_partitions`), `m` and `ef_construction` for the HNSW ones, and
  `num_sub_vectors` and `num_bits` for the PQ and RQ ones. The other indexes
  are scalar (`BTREE`, `BITMAP`, `LABEL_LIST`) and full-text (`FTS`), each of
  one column. The same index is made with
  `CREATE INDEX vidx ON docs (vector) USING IVF_HNSW_SQ WITH (metric = 'cosine', m = 16, ef_construction = 150)`.
- **Explorer and Indexes tab.** Each index shows its columns, its size on
  disk, the pieces (segments) it is in and, for a vector index, its
  algorithm, distance and parameters. LanceDB counts no use per index, so
  there are no counters; the tab says how many rows each index covers and how
  many it doesn't yet (rows added after it was built, which a search reads
  apart until `OPTIMIZE docs INDEX`).
- **Editing.** A vector is typed as a JSON array (`[0.1, 0.2]`); the grid
  writes an array literal, which LanceDB casts to the column's fixed-size
  list. The grid's filters and sort use the standard `WHERE` and `ORDER BY`
  that the console runs.
- **Schema compare and sync.** LanceDB changes a table in place: it adds a
  column, drops one, changes a column's type (casting the values), lets a
  column take nulls, and drops and makes indexes again. A new column can't be
  NOT NULL (the rows already there have no value), an existing column can't
  become NOT NULL, and the primary key, a single column and unenforced, can't
  be changed or removed once set: the sync leaves a warning and touches
  nothing for those.
- **Transfers.** A table is read with LanceDB's own scan, the read's filter
  being a SQL filter, and written as Arrow batches of the table's own types.
  A vector reaches it as a JSON array.
- **Schema conversion** (migrations to and from other engines; vectors and
  their indexes as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  Into LanceDB, a dense vector keeps its size: float32, `float16`, float64
  and unsigned bytes keep their element; bfloat16 and 8- and 32-bit integers
  become `FLOAT[n]` or `DOUBLE[n]`, which hold their values exactly; a bit
  vector becomes a `UTINYINT[n]` of 0 and 1, whose Hamming distance is the
  bits' own. A vector without a dimension becomes a list, and a sparse one
  its source's text, said. HNSW becomes `IVF_HNSW_SQ` and keeps `m` and
  `ef_construction`; IVFFlat becomes `IVF_FLAT` with its `lists` as
  partitions. A byte or bit vector is indexed with `IVF_FLAT` and Hamming, the
  only index LanceDB builds on bytes. The distances are L2, cosine, dot (the
  inner product) and Hamming; L1 has no equal in LanceDB. A vector without an
  index gets `IVF_HNSW_SQ` with L2, as in Qdrant, so the values are never
  normalized; a migration builds the index after the rows, and a search that
  wants another distance says so (`distance(…, 'metric=cosine')`). Scalar
  indexes are of one column and none is unique: an index of several columns
  becomes one per column, and a unique one a plain one. Full-text indexes
  are kept, and so is the primary key as LanceDB's unenforced key. LanceDB
  has no defaults, auto-increment, foreign keys, checks or comments.
- **Notebooks.** The exported Python uses `lancedb` and DuckDB over the
  Lance datasets (with external access off). A vector search of the form
  `ORDER BY distance(…) LIMIT k` becomes `table.search(…)`; writes stay
  commented, with the reason. See [`notebooks.md`](notebooks.md).
- **AI assistant and MCP.** Reads go through DataFusion's planner with DDL,
  DML and statements disallowed, which is the server-enforced read path, so
  a read runs without approval when it calls only DataFusion's built-ins and
  LanceDB's own functions (`distance`, `exact_distance`, `cosine_distance`,
  `inner_product` and `fts`): none has a side effect and the context has no
  function of the user's.
- **Limits.** Sorting by a vector column covers the loaded rows.

### Faiss

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Faiss | The index file itself: `vector(n)` (float32) or `bit(n)` for a binary index. One vector per record | The index class is the index: Flat, HNSW, IVF, PQ and SQ, each with the distances Faiss gives it (`l2`, `ip`, `l1`, `linf`, `lp`, `canberra`, `braycurtis`, `jensenshannon`, `jaccard`, `naneuclidean`; `hamming` for binary) | Against faiss-cpu 1.16.0, both ways: the same search results, and identical files when DBine writes what Faiss writes. Live migrations with pgvector, both ways |

- **What it is.** Faiss is Meta's vector index library, not a server. DBine
  reads and writes the index files itself, in Rust, following Faiss's file
  format: there is no native library and nothing to download.
- **Connection.** A folder of `.faiss` or `.index` files, picked with the
  folder dialog, or a single file. Each file is an index (a collection in the
  tree), named after its file. The connection can be read-only. There is no
  TLS (they are local files), and DBine Enterprise doesn't offer Faiss (it is
  a local-file engine).
- **Index classes DBine reads and writes.**
  - Flat (every metric), IDMap and IDMap2.
  - HNSW over Flat, SQ and PQ.
  - IVF over Flat, SQ and PQ, with a Flat or an HNSW quantizer, and every
    direct map.
  - PQ and SQ (8, 4, 6, fp16, bf16, uniform and direct).
  - Binary Flat, IDMap, HNSW and IVF.
- **Index classes it refuses**, naming the class: PreTransform, OPQ and PCA,
  LSH, Refine, NSG, FastScan, RaBitQ, Panorama and IVF with on-disk lists.
  The index shows in the tree, and the health check lists it.
- **Rows.** `id`, then `distance` or `score` when the read is a search, then
  `vector`, then the fields of the sidecar. A binary vector is `bit(n)`, with
  the bits most significant first like `np.packbits`.
- **Sidecar (the fields).** Faiss stores vectors and ids only, so the fields
  live in an optional file beside the index: `<name>.jsonl`, or
  `<name>.json` (an object keyed by id, or an array). DBine creates it as
  JSONL when a write needs it. Parquet isn't read (the DuckDB driver can read
  it). LangChain's `.pkl` is never opened, because unpickling runs code; the
  health check reports it.
- **Ids follow Faiss's rules.** Without an IDMap or an IVF, an id is the
  vector's position, so removing a vector renumbers the ones after it, and the
  sidecar follows. Ids of your own need an IDMap, IDMap2 or an IVF.
- **Console: one Faiss method per command.** Each command is the method, the
  index name and a JSON body; blocks are separated by a blank line.
  `search docs {"vector": [0.1, 0.2, 0.3], "k": 5}`.
  - Reads: `search` (`"vector"`, `"vectors"`, or `"id"` to search as a stored
    vector; `"nprobe"`, `"efSearch"`; `"exact": true` scans every vector),
    `range_search` (`"radius"`: what is within it, a smaller distance or,
    with `ip` and `jaccard`, a larger score; with `"k"`, only the k closest
    of those), `reconstruct`, `reconstruct_n`, `info` and `list`.
  - Writes: `add` (alias `add_with_ids`), `update`, `remove_ids`,
    `drop_field`, `train`, `create {"factory", "d", "metric"}`, `set {nprobe,
    efSearch}`, `rename`, `drop`, `backup`, `restore` and `delete_backup`.
  - A read-only connection allows only the reads. Searches run as Faiss's
    do, with `efSearch` and `nprobe`.
- **Vector search** ("Find similar" and the search panel, see
  [Vector search](#vector-search)). It writes the console's `search`, or
  `range_search` with `"radius"` and `"k"` when there is a threshold, and
  takes the `nprobe` and `efSearch` set on the index. The metric is the
  index's; the result's column is `score` (higher is closer) for `ip` and
  `jaccard` on float vectors, and `distance` for the rest (L2 is squared, as
  Faiss gives it). On a binary index a Hamming threshold t keeps the
  distances up to t. No filters, sparse, text or hybrid search: Faiss has
  none.
- **Refused by Faiss's own rules.** Removing from an HNSW, from an IVF with
  an Array direct map, or from an IDMap over an IVF (Faiss corrupts its ids
  there); changing a vector in an HNSW; and giving ids to an index without an
  IDMap.
- **Training.** An IVF, a PQ or an SQ8 must be trained before it takes
  vectors (`train`). A load into an untrained index trains it first on the
  incoming rows, and writes the file once, atomically.
- **Designer and DDL.** `create` takes a factory string (`IDMap2,HNSW32,Flat`),
  the dimension and the metric. Clone uses each index's own factory string.
- **Editing.** A vector is typed as a JSON array. Each write replaces the
  index file whole, atomically; Faiss has no transactions, so the way back is
  the index's backup.
- **Transfers.** The four modes work. A native copy from Faiss to Faiss copies
  the file and its sidecar byte for byte. Data compare works, and sync by rows
  too.
- **Schema conversion** (see
  [Schema conversion between engines](#schema-conversion-between-engines)).
  Into Faiss, the vector of the source's first vector index is the index's
  vector, and any other stays a field as a list of numbers, said. pgvector
  becomes `IDMap2,HNSW24,Flat` with the inner product. Cosine becomes the
  inner product, which ranks the same on normalized vectors (DBine doesn't
  normalize them), said. A vector without an index becomes Flat with L2. A
  vector without a dimension, or a sparse one, stays a field. float64 and
  int32 lose precision, said. A row without a vector stops the copy. Coming
  back to pgvector, the result is an HNSW index with `vector_ip_ops`.
- **Operations.** Properties (`nprobe` and `efSearch` can be edited), a health
  check of 12 points, backups as file copies in `.faiss-backups` with restore
  and delete, index usage (which Faiss doesn't count: the tab describes the
  index and its lists or graph), row estimates, rename and a catalog of
  functions.
- **Notebooks.** The exported Python uses `faiss-cpu` (`faiss.read_index`) and
  reads only.
  See [`notebooks.md`](notebooks.md).
- **AI assistant and MCP.** Every read needs the user's approval, like a
  write.
- **Limits.**
  - PQ and SQ store a code, not the vector: what is read back is an
    approximation, and so is an export.
  - The whole file is read into memory, as `faiss.read_index` does; a session
    keeps at most four indexes read.
  - DBine's HNSW recall on inner-product data measured 0.89, against
    0.93 to 0.98 in Faiss: the graph build differs slightly.
  - Faiss has no grid filters, sort or aggregation: the grid works on the rows
    it loaded.

### Milvus

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Milvus (standalone, cluster and Zilliz Cloud) | A collection's vector fields: `FloatVector`, `Float16Vector`, `BFloat16Vector`, `Int8Vector`, `BinaryVector` and `SparseFloatVector` | One index per vector, by vector type (see the matrix below): FLAT, IVF_*, HNSW and its quantized variants, DiskANN, ScaNN and AUTOINDEX for dense vectors; HNSW, BIN_FLAT, BIN_IVF_FLAT and MINHASH_LSH for bits; SPARSE_INVERTED_INDEX and SPARSE_WAND for sparse vectors; `cosine`, `l2`, `ip`, `hamming`, `jaccard`, `mhjaccard`, `substructure`, `superstructure`, `bm25` | Live on 2.6.27 (the stable 2.6); checked on 3.0.6 |

- **A collection is the table and an entity is a row.** The columns are the
  primary key, `distance` when the request ranks (a search), the fields in the
  collection's order, the keys of the dynamic field (one named like a field or
  `distance` shows as `$meta.<key>`) and one column per vector, last. A
  search with several query vectors gives one result per vector. Milvus has
  databases: the tree is databases, then each one's collections, aliases and
  the partitions a user made.
- **Results.** Every vector type is decoded and marked as a vector, so the
  grid shows the badge and the cell viewer the whole vector: `float32`,
  `float16`, `bfloat16` and `int8` as numbers, a binary vector as one 0 or 1
  per dimension, and a sparse vector as Milvus's own text (`{"3": 0.5}`,
  positions from 0).
- **Loaded collections only.** Milvus queries and searches a collection only
  while it is loaded in memory. DBine never loads one silently: on a
  collection that isn't loaded the error says so and gives the load request
  (`POST /v2/vectordb/collections/load`), which you run yourself. A
  read-only connection refuses load and release too, because they change what
  the server holds in memory.
- **Designer.** Column types are Milvus's: `FloatVector(768)`,
  `Float16Vector(768)`, `BFloat16Vector(768)`, `Int8Vector(768)`,
  `BinaryVector(256)` (bits, a multiple of 8) and `SparseFloatVector`. The
  designer also has the primary key (`Int64` or `VarChar`, with `autoID`), the
  partition key and the clustering key (one of each), analyzers and BM25
  functions, the dynamic field, the TTL, `mmap` and the functions. A vector
  index row takes the algorithm, the metric, `m` and `ef_construction` (HNSW's
  `M` and `efConstruction`), `lists` (`nlist`) and any other parameter by
  Milvus's name. Milvus loads no collection with an unindexed vector, so a
  vector with no index row gets AUTOINDEX with `l2` (`hamming` for a binary
  vector, `ip` for a sparse one), and the script says so. Scalar indexes keep
  their Milvus type (`INVERTED`, `BITMAP`, `STL_SORT`, `TRIE`, `NGRAM`…);
  unique and partial indexes don't exist, so they are made plain and the
  script says so.
- **Indexes and metrics per vector type.** The designer, the DDL and
  migrations accept exactly the combinations below, which were each tried
  against Milvus 2.6.27 (built, loaded and searched). Any other is refused
  with the reason: the types the algorithm indexes, or the metrics the type
  is compared with.

  | Vector type | Indexes | Metrics |
  |---|---|---|
  | `FloatVector`, `Float16Vector`, `BFloat16Vector` | FLAT, IVF_FLAT, IVF_SQ8, IVF_PQ, IVF_RABITQ, HNSW, HNSW_SQ, HNSW_PQ, HNSW_PRQ, DISKANN, SCANN, AUTOINDEX | L2, IP, COSINE |
  | `Int8Vector` | The HNSW family and AUTOINDEX (no FLAT, no IVF) | L2, IP, COSINE |
  | `BinaryVector` | HNSW, BIN_FLAT and MINHASH_LSH | HAMMING, JACCARD, MHJACCARD, SUBSTRUCTURE, SUPERSTRUCTURE |
  | `BinaryVector` | AUTOINDEX | HAMMING, JACCARD, MHJACCARD |
  | `BinaryVector` | BIN_IVF_FLAT | HAMMING, JACCARD |
  | `SparseFloatVector` | AUTOINDEX, SPARSE_INVERTED_INDEX, SPARSE_WAND | IP, or BM25 when the vector is the output of a BM25 function |

  The `GPU_*` indexes (`GPU_IVF_FLAT`, `GPU_CAGRA`…) are passed as written,
  and the script notes that Milvus builds them only on a server with a GPU.
  They are untested: the test server has none.
- **An index on a JSON field.** Milvus asks for the type the values are cast
  to (`json_cast_type`). An index without one gets `JSON`, which indexes
  every path of the field, and the script says so. To index one path, set
  `json_path` and `json_cast_type` (`varchar`, `double`, `bool`,
  `array_varchar`…) in the index's options; then it goes as written, without
  a note.
- **Explorer and Indexes tab.** Each vector's index shows its type, metric and
  parameters, and how far its build went (indexed, total and pending rows, the
  state and why it failed). Milvus counts no use per index, so there are no
  counters.
- **Editing.** A dense vector is typed `[0.1, 0.2]`, a binary one as 0 and 1
  per dimension and a sparse one as `{"3": 0.5}`. The grid inserts, updates
  and deletes: an update is an upsert by primary key that changes only the
  fields given (`partialUpdate`, Milvus 2.6 and later); a delete is by key.
  The primary key can't change: insert the entity with the new key and
  delete the old one. `distance` is never written.
- **Filters and sort.** The grid's filters are one Milvus expression (`==`,
  `like` with `%`, `is null`, `in [...]`; a dynamic key is `$meta["key"]`),
  and a vector column isn't filtered by it. The sort runs on the server only
  on Milvus 3.0 (`orderByFields`); on 2.x, and for a vector or JSON field,
  the grid sorts the rows it loaded.
- **Schema compare and sync.** In place where Milvus allows it: adding a field
  (it takes nulls or has a default, so the entities there get it empty),
  dropping a field (Milvus 3.0), widening a `VarChar` or an `Array`, changing
  indexes (a vector index only changes with the collection released, so the
  script releases it first and loads it again at the end), properties
  (`mmap` also with a release and reload) and turning the dynamic field on.
  A field's type, dimension or element, the primary key and `autoID`, the
  partition and clustering keys, nullability, defaults and analyzers, the
  shards, partitions and consistency, and turning the dynamic field off can't
  change: the sync leaves a warning and touches nothing, because the
  collection has to be created again and its entities loaded again.
- **Transfers.** A collection is read by pages of primary key (as Milvus's
  query iterator does) and written with inserts. A vector reaches it as a
  JSON array (a binary one with a 0 or 1 per dimension), a sparse one as
  Milvus's dict. A function's output, such as BM25's sparse vector, can't be
  read and is left out. The collection has to be loaded. The grid's edits and
  the transfers write values this way:
  - **Dates.** Milvus has no date without a time: a date (`2024-01-31`) goes
    into a `Timestamptz` as its midnight UTC (`2024-01-31T00:00:00Z`). A
    value that already has a time goes as it came.
  - **Geometry.** A `Geometry` field takes WKT without the SRID: an EWKT's
    `SRID=<n>;` prefix is left out, and Milvus refuses EWKT and hex WKB.
    Coordinates are not transformed, so distances stay in the source
    system's units; the migration plan warns when the source's SRID isn't
    4326.
  - **`VarChar` is measured in bytes.** The grid and the transfers refuse a
    value too long in bytes (an accented letter or an `ñ` takes 2) before
    sending the batch, naming the column, the value's bytes and the limit.
  - **Collections with `autoID`.** Milvus refuses given keys there. When a
    load or a clone keeps the source's keys, DBine turns on
    `allow_insert_auto_id` only while it writes and leaves the collection as
    it was (unless it already had it); the write says so in a note.
- **Schema conversion** (migrations to and from other engines; vectors and
  their indexes as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  - Types: integers keep their size (an unsigned one takes the next signed
    size), whole decimals up to 18 digits are `Int64` and other numbers
    `Double`. Text is `VarChar`, whose limit Milvus counts in **bytes**: n
    characters take `VarChar(4n)`, up to 65,535, and longer or unbounded text
    may not fit (said). Timestamps and dates are `Timestamptz` (a date is its
    midnight UTC); times, intervals, UUIDs, binaries (as `0x…` hex), enums
    and sets are text. Geometry is WKT without the SRID, and the plan warns
    when the SRID isn't 4326 (coordinates aren't transformed). JSON and maps
    are `JSON`.
  - The primary key: one integer column is an `Int64` key and one text column
    a `VarChar` key, with their names. An auto-increment key is `autoID`, and
    the collection takes given keys too (`allow_insert_auto_id`), so a copy
    keeps the source's and new entities get one from Milvus. Any other key
    (of several columns or of another type), or none, gives way to a new
    `Int64` key Milvus makes (`autoID`), named `id` (`pk` when `id` is
    taken); the old key's columns stay as fields, indexed one by one, and
    copying again duplicates the entities.
  - Vectors keep their size and element where Milvus has it (`float32`,
    `float16`, `bfloat16`, `int8`, bits); the rest are `float32`, a loss for
    `float64` and `int32` (said). Bits whose count isn't a multiple of 8 are
    a `FloatVector` of 0 and 1. A vector without a dimension is JSON. A
    collection left without a vector gets one, `vector`, a
    `FloatVector(768)` that accepts nulls and stays empty.
  - Indexes: an HNSW index keeps `m` and `ef_construction`; IVF_FLAT keeps
    `lists`; 8-bit quantization is HNSW_SQ or IVF_SQ8. Cosine, L2 and inner
    product are `cosine`, `l2` and `ip`; bits take `hamming` or `jaccard`,
    and an HNSW index on bits stays HNSW (with `m` and `ef_construction`),
    while any other graph index on bits becomes AUTOINDEX, said; int8 vectors
    only the HNSW family; sparse vectors `ip` with SPARSE_INVERTED_INDEX.
    Milvus keeps the vectors as they come with every distance (a cosine index
    doesn't normalize them: checked on 2.6 and 3.0). A scalar index is of one
    field and never unique: one of several columns becomes one per field, and
    a JSON field isn't indexed whole.
  - Sparse vectors: positions count from 0 (pgvector's, from 1, are
    renumbered), Milvus takes no negative value and no position at or above
    4294967295. DBine refuses such a vector before sending it, and the
    migration plan warns that Milvus takes neither. Milvus keeps no dimension
    for them: a migration that creates a pgvector `sparsevec` or an Oracle
    sparse column reads the vector from the source first and declares the
    dimension of its highest position plus one. PostgreSQL loads Milvus's
    sparse format (`{"3": 0.5}`) into `sparsevec`, with the column's
    dimensions; Oracle and Qdrant understand it too, so a migration from
    Milvus into any of the three works.
  - Names: letters, digits and `_`, not starting with a digit, up to 255
    bytes; any other character becomes `_`.
- **AI assistant and MCP.** Its reads ask for approval, like the other
  engines whose reads aren't SQL. Milvus can't prove a request only reads: it
  depends on the user's privileges or the API key, which DBine can't check.
- **Limits.** Sorting by a vector column covers the loaded rows. Milvus has no
  explain: it shows no plan for a search.

### Ahnlich and Ahnlich AI

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Ahnlich (`ahnlich-db`, port 1369) | The key of every entry in a store: one dense `float32` vector, with the store's dimension | `kdtree` (Euclidean) and `hnsw` (Euclidean, cosine or dot product) on the keys; no distance is stored: each search names its own | Live (`ghcr.io/deven96/ahnlich-db:latest`, without authentication and with a user and key over TLS) |
| Ahnlich AI (`ahnlich-ai`, port 1370) | None of its own: each key is a text or an image that the store's model turns into a vector | The same `kdtree` and `hnsw`, as the store's algorithm indexes | Live (the proxy loading `all-minilm-l6-v2` only) |

Both are in-memory stores. Ahnlich is the vector database; Ahnlich AI is a
proxy in front of it that embeds what it receives, so a search is made with a
text or an image, not with numbers.

**Ahnlich**

- **A store is the table and an entry is a row.** The columns are `key` (the
  vector, marked with its dimensions and `float32`), `similarity` when the
  command ranks (`GETSIMN`), and one column per field of the entries'
  values. Values are text (an image or an audio clip is binary); a field named
  `key` or `similarity` shows as `metadata.<key>`. Stores live in schemas:
  `public`, plus the ones named in the connection's **Schemas** option
  (advanced), because Ahnlich can't list its schemas. DBine shows one
  database, `default`.
- **Connection.** The user and the API key (`--auth-config` of the server)
  travel as `Bearer user:apikey`, and only over TLS: a server started with
  `--enable-auth` needs TLS. TLS is on by default and verified (with an
  optional CA file in PEM, `caCert`); a server without authentication speaks
  plain, and the **TLS** switch goes off for it.
- **Console.** The language of `ahnlich-cli`: `LISTSTORES`, `GETSTORE`,
  `CREATESTORE`, `SET`, `GETSIMN`, `GETKEY`, `GETPRED`, `LISTSTOREENTRIES`,
  `DELKEY`, `DELPRED`, `DROPSTORE`, `INFOSERVER` and the rest, with vectors
  as `[0.1, 0.2]`, values as `{k: v}`, predicates (`WHERE (author = ana)`) and
  the HNSW settings. See [the editor](query-editor.md#statements-on-other-engines).
- **The key is the vector.** An entry's identity is its exact `float32`
  numbers: two entries never share a vector, and `GETKEY` and `DELKEY` find
  an entry by them. Because of that, **the grid edits and deletes rows by the
  `key` column**, matched on the exact numbers, and data compare takes `key`
  as its default key. This applies only to an engine that keys rows by their
  vector; a vector in a pgvector primary key is still refused. A changed
  vector is a new key: the grid sets the new entry and deletes the old one.
  Ahnlich replaces an entry's value whole, so an edit writes the whole row
  with the change (a field set to NULL is removed).
- **Filters and sort.** The grid's column filters become the command's
  `WHERE`: `=`, `!=`, `IN` and `NOT IN` on a field (values are text, so a
  number is compared as its text). Any other operator is refused with the
  reason, and the grid filters the rows it loaded. The vector itself is
  found by `GETKEY` or by similarity, never by a condition. There is no sort
  on the server: the grid sorts the rows it loaded.
- **Designer.** A store has a dimension (the type `vector(768)` of the key),
  fields typed `string`, `image` or `audio` (Ahnlich keeps no schema for
  them: they are mentioned in a comment), **predicate indexes** (one field
  each, plain: no unique or partial ones) and up to two algorithm indexes on
  the key: `kdtree` and `hnsw` with `m` (default 16) and `ef_construction`
  (default 100), and the distance (`l2`, `cosine`, `ip`).
- **Explorer and Indexes tab.** The key as the primary key, each predicate
  index and the algorithm indexes with their settings. Ahnlich counts no use
  per index: there are no counters, and the tab says it, with the store's
  entries and size.
- **Schema compare and sync.** Predicate and algorithm indexes change in
  place (created, dropped, and an HNSW whose settings change dropped and made
  again). The dimension is fixed when the store is made: a change leaves a
  warning and touches nothing, because it needs a new store and its entries
  copied.
- **Transfers.** A store is read in pages with its cursor and loaded with
  batched `SET`s; the four write modes work, by the vector (Insert checks no
  key of the batch exists, because `SET` would replace it). There are no
  transactions: what was loaded before a failure stays. Clone table goes
  through the generic path (the store's schema, then the read and the load).
  The migration's Sync mode compares entries by a hash of the vector's
  `float32` bits: Ahnlich can't hash on the server, so DBine pages each store
  and hashes as it goes. Range buckets aren't offered (a vector has no
  smaller or larger).
- **Schema conversion** (as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  Into Ahnlich a store has one vector, its key: the column named `key`, else
  the source's key when it is a single vector, else the first vector with a
  vector index, else the first vector; it is renamed `key`. Rows with the
  same vector become one entry (the last one copied), and the plan says so.
  The source's key, when it isn't that vector, stays as fields with a
  predicate index each. A second vector, a sparse one or one without a
  dimension becomes a text field with its numbers. A table with no dense
  vector with a dimension can't be a store, and the plan says so. A key
  vector that can be null gets a warning, and the copy stops at the first
  row without one. Everything else is text, as Ahnlich keeps it (numbers,
  dates, booleans and JSON as their text; predicates compare them as text,
  with no ranges); binaries are `image` fields. Another element type is
  stored as `float32` (a loss for `float64`, and for `int32` past 2^24).
  An HNSW index keeps `m` and `ef_construction`; another algorithm becomes
  HNSW, said, `kdtree` stays and `flat` needs no index. The distances are
  `l2`, `cosine` and `ip`; any other (L1, Hamming, Jaccard) has no equal and
  the index is left out. An index that doesn't name its distance gets `l2`,
  which is also Ahnlich's default. A vector without an index gets none,
  because Ahnlich has no distance per store: each search names its
  algorithm over the values as they were stored, never normalized.
  Quantization isn't kept: the index stays unquantized, said. Coming back,
  a store is one table with `key` as `vector(n)`.
- **Operations.** Monitor, Health check, Index usage, Properties, Processes
  and the command catalog are in the per-feature pages; none of them has CPU
  or request counters, because Ahnlich reports none.
- **Notebooks.** The Python export runs the reads with `ahnlich-client-py`
  and refuses the writes; each answer is a DataFrame. Snippets are Ahnlich's
  own commands.
- **AI assistant and MCP.** Reads ask for approval, as in the other engines
  whose reads aren't SQL: Ahnlich has no read-only mode and no per-user
  permissions to ask the server.
- **Limits.** Sorting by the vector covers the loaded rows. Vectors are
  `float32` only, one per entry, with no sparse form.

**Ahnlich AI**

- **Same tree and grid**, with the key as a text, an image or an audio clip
  (as `0x…` hex) instead of a vector. It shows no vectors and writes none:
  the proxy stores what its model makes of each key.
- **A store has models.** Its **query model** embeds what `GETSIMN` is asked
  with, its **index model** embeds each entry's key (they must give vectors
  of the same size), **Store the original** (`STOREORIGINAL`, on by default)
  keeps the text or image, and **Algorithm indexes** (`kdtree`,
  `hnsw {distance: cosine}`) is a field of the designer. The models are
  `all-minilm-l6-v2`, `all-minilm-l12-v2`, `bge-base-en-v1.5`,
  `bge-large-en-v1.5`, `clip-vit-b32-text`, `jina-embeddings-v2-base-code`
  and `clap-text` for text; `resnet-50`, `clip-vit-b32-image`, `buffalo-l` and
  `sface-yunet` for images; `clap-audio` for audio.
- **Search by meaning.** `GETSIMN 5 WITH [a small animal] USING cosinesimilarity IN notes`
  embeds the text with the query model and ranks the entries; `similarity`
  is a column of the result.
- **Without `STOREORIGINAL` the key can't be read back**: the proxy keeps only
  the vector. Then `GETKEY` and `DELKEY` don't work, and DBine refuses
  Insert, Update, Upsert and the sync by rows, with the reason. Replace and
  plain loads work, and the fields still read.
- **Editing by key.** An update deletes the entry (`DELKEY` by its original
  input) and then sets it whole again. The delete goes first because the
  model gives slightly different numbers for the same text depending on the
  batch it was embedded in, so a repeated `SET` could create a second entry.
  The proxy's own `UPSERT` matches by a condition, not by key, so DBine
  doesn't use it.
- **Transfers.** The four write modes, sync by rows and Clone table work
  through the original input (so they need `STOREORIGINAL`, except Replace
  and plain loads). Schema compare and sync change predicate and algorithm
  indexes in place; a store's models and `STOREORIGINAL` are fixed when it's
  made, so the sync warns and leaves them.
- **Schema conversion.** A text column becomes the key (the one named `key`,
  else a single text primary key, else the first text column), or, with no
  text, a binary column becomes an image with `resnet-50`. The model is
  `all-minilm-l6-v2` for text and the store keeps the original; both are
  options to change in the designer. A vector from another engine can't be
  loaded as one (the proxy stores what its model makes of each key), so it
  stays as a text field with its numbers and its vector index is left out.
  The primary key, when it isn't the input, becomes plain fields with a
  predicate index each.
- **Operations, Python export and MCP** as in Ahnlich, with the proxy's own
  `INFOSERVER`; it has no cluster info. The Python export uses the AI service
  of `ahnlich-client-py`, with text and image inputs, and refuses writes.

### Weaviate

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| Weaviate | An object's vectors in a collection: dense `float32`, or several per object (multivectors), as the collection's default vector or as named vectors | `hnsw`, `flat` or `dynamic` per vector: `cosine`, `dot`, `l2-squared`, `manhattan`, `hamming`; product (`pq`), binary (`bq`), scalar (`sq`) or rotational (`rq`) quantization | Live on 1.41, with GraphQL and with GraphQL off |

- **gRPC, not GraphQL.** Weaviate deprecated its GraphQL API on October 26,
  2026: new Weaviate Cloud clusters are created without it, clusters that
  haven't used it in 30 days lose it on December 1, 2026 and every Cloud
  cluster on May 1, 2027; self-hosted Weaviate keeps it until at least
  May 1, 2027. A server without it answers HTTP 422 "graphql api is
  disabled". DBine reads through Weaviate's gRPC API, the search API its
  own clients use: the browse, the filters and sort, transfers, clone and
  sync, the vectors' sizes and the row estimates. REST stays for the schema,
  objects, batch writes, backups, RBAC and nodes. The connection's
  **Puerto gRPC** is 50051 by default (443 on Weaviate Cloud, whose gRPC
  name is `grpc-<host>`), and an advanced **Servidor gRPC** names another
  host; TLS, the CA file and the API key are REST's. When the gRPC port
  doesn't answer (not published, a firewall) or the connection goes through
  an SSH tunnel (which carries the REST port only), DBine uses gRPC-Web on
  the REST port (`/v1/grpc-web/`, Weaviate 1.38.3 or later). The server's
  **Propiedades** say which one it uses.

- **A collection is the table and an object is a row.** The columns are `id`
  (the object's UUID), then `distance`, `certainty` and `score` when the
  search ranks, the properties (nested values as JSON text; a property named
  like `id` or a vector shows as `properties.<name>`), the other metadata the
  query asked for as `_additional.<key>`, and one column per vector. The
  collection's default vector is the column `vector`; a named vector, its
  name. A cross-reference shows as its beacons
  (`[{"beacon": "weaviate://localhost/<Collection>/<id>"}]`). Weaviate has no
  databases: DBine shows one, `default`. A collection with multi-tenancy has
  a **Tenants** folder, with each tenant as `Collection/tenant`, and its
  objects read and write per tenant; aliases are a folder of their own.
- **Results.** A dense vector is marked with its dimensions and `float32`, so
  the grid shows the badge and the cell viewer the whole vector. Weaviate's
  schema holds no size: the dimensions are read from the collection's first
  objects, so a collection without objects has none (`vector`). A multivector
  shows as JSON text, a list of lists, not as one vector.
- **Console.** A script mixes gRPC searches (`SEARCH` and `AGGREGATE`,
  Weaviate's `SearchRequest` and `AggregateRequest` as JSON), GraphQL queries
  (`{ Get { … } }`, `Aggregate`, `Explore`, where the server has GraphQL) and
  REST requests (`METHOD /v1/…` and a JSON body), separated by a blank line.
  A search by vector is `nearVector`:
  `SEARCH {"collection": "Article", "limit": 5, "nearVector": {"vector": [0.1, 0.2]}, "metadata": {"distance": true}}`
  (in GraphQL, `{ Get { Article(nearVector: {vector: [0.1, 0.2]}, limit: 5) { title _additional { id distance } } } }`).
  See [Statements on other engines](query-editor.md#statements-on-other-engines).
- **Designer.** Column types are `vector(768)` (or `vector`) and
  `multivector(128)`, besides the properties' own types (`text`, `int`,
  `number`, `boolean`, `date`, `uuid`, `blob`, `geoCoordinates`,
  `phoneNumber`, `object`, their `[]` lists, or the collections a
  cross-reference points at). Each vector can have a vector index row with
  the algorithm (`hnsw`, `flat` or `dynamic`), the distance (`cosine`, `ip`,
  `l2`, `hamming` and `l1` are Weaviate's `cosine`, `dot`, `l2-squared`,
  `hamming` and `manhattan`), the HNSW parameters `m` (`maxConnections`) and
  `ef_construction` (`efConstruction`) and the quantization (`pq`, `bq`, `sq`
  or `rq`). The rest of the vector index's configuration travels as JSON in
  the index option `config`, and a vector's **Vectorizer** is the module that
  computes it (JSON, as `vectorConfig` takes it; empty: none, the vectors are
  written with the objects). A lone vector column named `vector` is the
  collection's default vector; any other is a named vector. Properties have
  their tokenization, inverted indexes (filterable, searchable, range) and
  nested properties. The collection's table options are multi-tenancy
  (which can't be changed afterwards), automatic creation and activation of
  tenants, and the inverted index, replication, sharding and module
  configurations as JSON. A vector with no index row gets Weaviate's
  defaults (HNSW and cosine); the script says so. Unique and partial indexes
  are made plain, and the script says so.
- **Explorer and Indexes tab.** The tab lists the object id, each property's
  inverted indexes (filterable, searchable with its tokenization, range), the
  collection-wide ones (timestamps, null state, property length) and each
  vector's index with its distance, build settings and compression, or none.
  The state is each shard's: its objects, its vector index status (`READY`,
  `INDEXING`, `READONLY`), the vectors waiting for the index and whether it
  is compressed. Weaviate counts no use per index, so there are no counters;
  the tab says so.
- **Editing.** A dense vector is typed `[0.1, 0.2]` and a multivector as a
  list of lists. The grid inserts with batch upserts, updates with `PATCH`
  (only the given properties and vectors change; a property set to null is
  removed) and deletes by id. A vector can't be removed from an object:
  Weaviate keeps it, and the grid refuses with the reason. An object's id
  can't change: insert the object with the new id and delete the original. An id given as a whole number is turned into the UUID that
  holds it (`1` is `00000000-0000-0000-0000-000000000001`), so the same
  number always means the same object.
- **Filters and sort.** The browse is a `SEARCH` of every property (each
  one's type in a comment line above it). A column filter becomes a typed
  condition of its `filters` (`valueText`, `valueInt`, `valueNumber`,
  `valueBoolean`, a date as RFC 3339 text; in a GraphQL `Get`, its `where`).
  "Is empty" is
  refused (Weaviate doesn't index empty texts), and so are SQL conditions and
  the properties it can't filter (geo coordinates, phone numbers, blobs,
  objects, references, vectors): the grid filters the rows it loaded. Null
  filters work only where the collection indexes the null state
  (`indexNullState`). Sort is the search's `sortBy` (GraphQL's `sort`), by
  properties of text, number, date, boolean or UUID type and by `id`; it
  isn't applied to a similarity search or a cursor read, and the loaded rows
  are sorted then.
- **Schema compare and sync.** What Weaviate changes in place goes in place:
  a new property, a property's inverted index turned off, and, in one `PUT`
  of the collection, descriptions, a new named vector, the vector index's
  mutable settings (`ef`, `flatSearchCutoff`, quantization…), the inverted
  index, replication and the tenants' automatic creation and activation. A
  property's type, tokenization or nested properties, an index turned on, a
  removed property or vector, a vector's index type, distance,
  `maxConnections`, `efConstruction` or vectorizer, multi-tenancy and the
  shards can't change in a collection that exists: the script drops the
  collection and creates it again, with a warning that **its objects are
  lost** (a migration copies them).
- **Transfers.** A collection (or a tenant) is read with Weaviate's cursor
  over gRPC (`after`, every property by name, the vectors as bytes), and
  written with REST batches by `id` (an object that exists is replaced). A
  vector reaches the other side as a JSON array and several vectors per
  object as JSON; every value reads as REST gives it (checked against REST
  for every data type). A filtered read (a transfer's filter, a subset)
  pages the ids with the cursor and then asks for the objects among them
  that pass the filter: Weaviate's cursor takes no filter, and with a filter
  and a sort it sorts only the first `limit` results (checked on 1.41). The
  filter is a `where` as GraphQL or REST writes it, or gRPC's `Filters` as
  JSON. A reference to several collections is asked once per collection
  (Weaviate 1.41 answers every ask in one search with the first one's
  objects) and merged by object. The write modes (Insert, Update, Upsert,
  Replace) go by `id`; Update leaves a null vector as it is, said.
- **Schema conversion** (migrations to and from other engines; vectors and
  their indexes as in
  [Schema conversion between engines](#schema-conversion-between-engines)).
  Into Weaviate, the source's key is the object's id when it is one UUID
  column (renamed `id`). Any other key, or none, stays a property, and each
  object gets a new UUID when copied, so copying again duplicates the
  objects; a column `id` that isn't the key becomes `source_id`. Properties
  keep their types (`int`, `number`, `text`, `blob`, `date`, `geoCoordinates`,
  lists), and JSON becomes `text` with its JSON, said. Out of Weaviate, a
  cross-reference is the column with its beacons (JSON), a multivector JSON,
  and vectors keep `float32`.
- **Notebooks.** The Python export runs `SEARCH` and `AGGREGATE` cells with
  Weaviate's official client (`weaviate-client` v4, over gRPC) and GraphQL
  and REST cells with `requests`, the key from the environment: see
  [notebooks.md](notebooks.md).
- **Limits.** Sorting by a vector column covers the loaded rows. Weaviate has
  no sparse vectors (its keyword search is BM25 on text): a conversion turns
  them into text.

### HelixDB

| Engine | Where vectors live | Vector index | Tested |
|---|---|---|---|
| HelixDB 2 | A property of a node or edge, `float32` | HNSW on (label, property), fixed `m` 16 and `ef_construction` 200; cosine, Euclidean (`l2`) and Manhattan (`l1`); a tenant property | Live on server image v0.0.19; Helix Cloud untested (no account) |

- **There are no vector types.** A vector is a property, and its vector index
  is on (label, property). HelixDB 1's HelixQL, with its vector types, is
  archived and isn't supported.
- **Search and index management exist only in native queries.** Cypher and SQL
  have no syntax for them. Write the native query as a JSON object in the
  console ([query-editor.md](query-editor.md)); a search hit carries
  `$distance` (lower is closer) or `$score` (text search).
- **Rows.** `$id`, then `$from` and `$to` on edges, `$distance` or `$score` on
  hits, the properties, and the vectors last, marked as `float32` with their
  dimension. A `float32` value is shown as the shortest text that reads back
  the same (`0.1`, not `0.10000000149`).
- **Vector search** ("Find similar" and the search panel, see
  [Vector search](#vector-search)). It writes a native read:
  `vector_search_nodes` (or `_edges`) over the label's index, or
  `vector_search_nodes_within` when the grid has filters, which pick the
  candidates before the search (HelixDB's pre-filtered search, not a filter
  after it). The metric is the index's. The result's column is `$distance`,
  lower is closer with every metric: cosine gives `(1 - cos) / 2`, `l2` the
  squared distance and `l1` the sum of differences, and a threshold is in that
  same scale. Up to 800 results; a pre-filtered search refuses a filter that
  leaves more than 1,000,000 candidates, and a tenant-partitioned index is
  refused by the server (the search can't name the tenant). No sparse, text or
  hybrid search: HelixDB has none.
- **Indexes are found by probing** each property, because the API lists none:
  a vector search error gives the dimension, the tenant property and the
  distance; a text search answers or says the index doesn't exist; a Cypher
  plan names equality and range indexes. **Edge equality and range indexes
  can't be found**: no plan shows them.
- **Designer and DDL.** A vector index by cosine, `l2` or `l1`; equality
  (including unique); range with a direction; text; tenant. A vector without
  an index is stored as a list and can't be searched, so a migration gives it a
  Euclidean index.
- **Schema conversion.** Sparse vectors aren't HelixDB's. Inner product becomes
  cosine, Hamming over bits becomes `l1`, and Jaccard is left out. See
  [schema-conversion.md](schema-conversion.md#engines).
- **Migration.** A label with its vector property and HNSW index migrates to
  and from other engines; see
  [migration.md](migration.md#graph-labels-as-sources). pgvector to HelixDB
  and back is tested live.
- **AI assistant and MCP.** A native read batch runs without approval: the
  server refuses any mutation in a batch marked as a read. Cypher and SQL ask
  ([mcp.md](mcp.md#reads)).

### MongoDB and document engines

| Engine | Vector support | Tested |
|---|---|---|
| MongoDB (Atlas Vector Search; Community and Enterprise 8.2+ with mongot) | Arrays of numbers and BinData subtype 9 vectors (float32, int8, packed bits). Types `vector(N)`, `vector(N, float32)`, `vector(N, int8)`, `vector(N, bit)`. `vectorSearch` indexes: `hnsw`; cosine, Euclidean, dot product; `quantization` (`scalar`, `binary`), `hnswOptions` (`maxEdges`, `numEdgeCandidates`), filter fields. Also Cosmos DB for MongoDB vCore's `cosmosSearch` (`vector-hnsw`, `vector-ivf`, `vector-diskann`) | Live on Atlas Local; vCore unit |
| Amazon DocumentDB | `vector` indexes: HNSW (`m`, `efConstruction`), IVFFlat (`lists`); Euclidean, cosine, dot product; one field, no filter fields | Unit |
| FerretDB 2 | `cosmosSearch` indexes: `vector-hnsw` (`m`, `efConstruction`, `compression: half`), `vector-ivf` (`numLists`); COS, L2, IP; filter fields. `vector-diskann` isn't available on 2.7 | Live |
| Azure Cosmos DB for NoSQL | Fields of the container's vector embedding policy: `vector(N)`, `vector(N, int8)`, `vector(N, uint8)`. `vectorIndexes` of type `diskANN`, `quantizedFlat`, `flat`; cosine, Euclidean, dot product | Emulator for `diskANN`; the rest unit |
| Couchbase 8.0 | GSI vector indexes (hyperscale `CREATE VECTOR INDEX`, composite `CREATE INDEX … (cat, emb VECTOR)`) with `COSINE`, `L2`, `L2_SQUARED`, `DOT`; Search vector indexes (7.6+) through the Search service's REST API. Types `vector(N)` and `vector(N, base64)` | Live on 8.0 |

- **MongoDB:** a field is a vector when it holds BinData vectors or a vector
  index declares it (DBine looks up the collection's indexes, cached for 30 s).
  A field whose vectors are all BinData of one element is typed with it
  (`vector(N, int8)`); `vector(N)` is an array, or a field holding both forms.
  Atlas Vector Search indexes are listed from `$listSearchIndexes` with their
  status (READY, BUILDING, PENDING, FAILED), created with
  `createSearchIndex`, changed in place with `updateSearchIndex`, dropped with
  `dropSearchIndex`, and renaming a field updates them. A definition DBine
  can't say whole is kept, and changes from the designer or a compare are
  written over it. Atlas Search indexes with `knnVector` fields are listed,
  compared and copied too. A vector index on a `vector(N, bit)` field uses the
  Euclidean distance, the only one Atlas searches bit vectors by. The shell
  has `createSearchIndex`, `getSearchIndexes`, `updateSearchIndex`,
  `dropSearchIndex`; the editor completes `$vectorSearch` and, from 8.3, the
  `$similarity*` operators.
- **Editing in MongoDB:** an edit keeps the stored form. When the column's
  type is known, each vector is written as BinData of that element for
  `vector(N, float32|int8|bit)` and as an array for `vector(N)`. Without types
  it follows what recent results of the collection showed (30 minutes, per
  collection name, process-wide); values are never changed, but two
  connections with the same collection name and different forms could swap the
  form. DocumentDB always gets arrays. Copies keep each document's form.
- **Search indexes build asynchronously** in mongot, which pauses builds when
  its disk is over 85% full. MongoDB 7 and other servers without mongot have
  none, and creating one fails with the server's message. When the search
  indexes can't be read for another reason (permission, mongot starting), the
  schema says so. Vector search indexes can't be hidden.
- **Cosmos DB for NoSQL:** the policy is written when the container is
  created (it can't change later, and sync says so). Vector paths stay out of
  the range index. A `flat` index over more than 505 dimensions is created as
  `quantizedFlat`. When the server doesn't return the embedding policy (the
  emulator), DBine takes the distance as cosine, the element as float32 and
  the dimension from the items it reads, and the schema says so; a field
  without items has no dimension and must get one before the container can be
  copied.
- **Couchbase:** hyperscale indexes are read with their dimension, similarity
  and description (`IVF<lists>,<quantization>`), scripted, compared and
  rebuilt; the designer makes them (hyperscale by default, composite by kind)
  with filter fields. On a collection without documents a vector index can't
  train: DBine creates it deferred and says to run `BUILD INDEX` once the
  documents are in. Search vector indexes are made through the Search
  service's REST API (`CREATE SEARCH INDEX … WITH {definition}`); the designer
  doesn't create them. Fields that keep vectors as base64 text of
  little-endian float32 (`vector_base64`, or a GSI index with
  `DECODE_VECTOR(field, false)`) are typed `vector(N, base64)`: results and
  copies show numbers, edits that know the types write base64, and into other
  engines it moves as float32. Big-endian base64 is shown as the index's
  expression, not as a vector field. Queries with `APPROX_VECTOR_DISTANCE`,
  `VECTOR_DISTANCE`, `SEARCH()` and the other vector functions run from DBine.
- **Transfers** read vectors as JSON arrays; loads from other engines write
  arrays of numbers (into DocumentDB and FerretDB, `int8` and bit vectors
  become arrays of numbers, and FerretDB leaves BinData vectors out of its
  searches). pgvector's binary vectors arrive in a `vector(n, bit)` field as
  arrays of 0 and 1, which its Euclidean `vectorSearch` index finds, not as
  packed BinData. A migration into a new collection knows its vector fields
  from the converted structure, since MongoDB describes an empty collection by
  no field. MongoDB to MongoDB keeps each value's form; the direct copy keeps
  the raw BSON.
- CouchDB (Mango and Nouveau are full-text), DynamoDB (vector search goes
  through OpenSearch zero-ETL or S3 Vectors, separate services) and etcd have
  no vectors.

### Embedded and analytical engines

| Engine | Vector types | Vector index | Tested |
|---|---|---|---|
| libSQL / Turso | `F32_BLOB(n)` (`FLOAT32(n)`), `F64_BLOB`, `F16_BLOB`, `FB16_BLOB`, `F8_BLOB`, `F1BIT_BLOB` | `libsql_vector_idx` (DiskANN): cosine (on `F1BIT_BLOB`, the Hamming distance), L2; `max_neighbors`, `compress_neighbors`, `insert_l`, `search_l`, `alpha`; a partial index keeps its `WHERE` | Live on a local `sqld` 0.24.33; Turso cloud not tested |
| SQLite | A file libSQL wrote: its vector columns are decoded, edited and moved like libSQL's | SQLite can't create or use libSQL's index. A libSQL file's index is listed (as DiskANN) and compared; DDL, sync, clone and rename leave it out and say why | Live |
| DuckDB | `FLOAT[n]`, `DOUBLE[n]` | `vss` `HNSW` (`l2sq`, `cosine`, `ip`; `M`, `M0`, `ef_construction`, `ef_search`) on `FLOAT[n]` columns only | Live |
| ClickHouse | `Array(Float32)`, `Array(BFloat16)` | `vector_similarity('hnsw', 'cosineDistance'\|'L2Distance'\|'dotProduct', dimension[, quantization, m, ef_construction])` | Live on 25.3 LTS and 26.9; older and other versions unit |
| Timeplus Proton | `array(float32)` | none: Proton has no vector index | Unit; live edits and transfers not run |

- **libSQL:** DBine decodes the blobs itself, so results and transfers show
  whole vectors. 8-bit values come out as libSQL scales them, and 1-bit values
  as 0 and 1. Each vector is written in its column's format (`vector32('[…]')`,
  `vector64('[…]')`…). An index needs a vector column with a dimension; the
  designer refuses, with the reason, an index on a column without one, L2 on
  1-bit vectors (libSQL accepts it but ranks wrong) and 1-bit compression with
  L2. An L2 index on 1-bit vectors already on the server is scripted as it is
  by clone, script export, same-engine migration and compare, with a warning.
  On 1-bit vectors libSQL's cosine distance (`vector_distance_cos`, and the
  index's ranking) counts the bits that differ: it is the Hamming distance, so
  pgvector's binary vectors migrate into `F1BIT_BLOB(n)` with their Hamming
  index as a cosine one (checked live on `sqld` 0.24.33).
  The indexes' shadow tables (`<index>_shadow`, `libsql_vector_meta_shadow`)
  belong to libSQL and are hidden. The **Indexes** tab shows the shadow tables'
  size.
- **SQLite:** sqlite-vec (`vec0` tables, `vec_*` functions) needs a loadable
  extension, and DBine never loads SQLite extensions: `vec0` tables show as
  virtual tables that can't be read. Their shadow tables are hidden from the
  explorer, schema, compare, clone and migrations.
- **DuckDB:** the vss index DDL runs `INSTALL vss; LOAD vss;` and turns on
  `hnsw_enable_experimental_persistence` first. Opening a file with HNSW
  indexes never downloads anything: a writable connection loads vss if it is
  installed on the computer, a read-only one loads nothing (reads work without
  it), and without vss a write to such a table fails with an error that says
  how to install it. An HNSW index's distance and settings are read from its
  statement. DuckDB 1.5 lists the statement without its `WITH (…)` clause, so
  on a 1.5 file the distance comes from vss's index report
  (`pragma_hnsw_index_info()`, when vss is loaded), and `M` and
  `ef_construction`, which that report doesn't have, are lost: the index is
  read without them, so a script or a clone creates it with vss's defaults.
  In the CSV / Parquet / JSON
  folder connection, vector
  columns are marked in results only: those connections have no tables of
  their own, and Parquet has no fixed-size arrays. An index on a `DOUBLE[n]`,
  sparse or dimensionless vector is left out in a conversion, with the reason.
- **ClickHouse:** a ClickHouse array has no fixed length, so the dimension
  belongs to the index. DBine writes the form of ClickHouse 25.8 and later;
  24.8–25.7 indexes (experimental, no dimension) are read and written back in
  their own form after `SET allow_experimental_vector_similarity_index = 1`.
  `dotProduct` needs 26.4 and `BFloat16` 25.1; an older server's error says
  which version is needed. On 26.4 to 26.9 a `dotProduct` index search ranks
  wrong unless rescoring is on (a ClickHouse bug, fixed in 26.10).
  `Array(Float64)` isn't marked as a vector in arbitrary results, because a
  result has no index context; browsing its table shows it as a vector when a
  vector index searches it, and its index still moves.

### Cloud warehouses and graph engines

| Engine | Vector type | Vector index | Tested |
|---|---|---|---|
| BigQuery | `ARRAY<FLOAT64>` | `CREATE VECTOR INDEX` `IVF` or `TREE_AH`; cosine, Euclidean, dot product; filter columns as `STORING` | Emulator for types; indexes unit (the emulator has none) |
| Cloud Spanner | `ARRAY<FLOAT32\|FLOAT64>(vector_length=>n)` | `CREATE VECTOR INDEX` with `distance_type`, `tree_depth`, `num_leaves`, `num_branches`, `leaf_scatter_factor`; filter columns as `STORING` | Emulator |
| Snowflake | `VECTOR(FLOAT\|INT, n)`, up to 4096 dimensions | none: the similarity functions scan the table | Unit (no account) |
| Neo4j | Float-list properties; Neo4j 2025.10+ native `VECTOR<FLOAT32>(n)` (Bolt 6.0) | `vector.dimensions`, `vector.similarity_function` (cosine, Euclidean), `vector.hnsw.m`, `vector.hnsw.ef_construction`, `vector.quantization.enabled` | Live on 5.26 and 2025.10.1 Enterprise (reads; write tests blocked by disk in round 1) |
| Memgraph | Float lists | `CREATE VECTOR INDEX … WITH CONFIG {dimension, metric, capacity, scalar_kind, resize_coefficient}` | Live |
| Arrow Flight SQL | Fixed-size float lists, named `FLOAT[n]` / `DOUBLE[n]` | Those of the engine behind it (over DuckDB with `vss`, HNSW is shown) | Live |

- **BigQuery:** arrays can't hold or be NULL; an empty float array, how
  BigQuery stores a NULL array, reads as NULL. An array holding NaN or ±∞
  keeps its plain form. BigQuery has no other secondary indexes: a plain index
  row is commented out in the DDL and reported as a warning. Another engine's
  vector becomes `ARRAY<FLOAT64>` (no dimension is enforced), and its index
  becomes IVF (`TREE_AH` from ScaNN); an index on a sparse vector is left out.
  As a source, `ARRAY<FLOAT64>` stays a list of floats.
- **Spanner:** results carry no `vector_length`, so result columns are vectors
  of unknown dimension. Scripts write `ARRAY<FLOAT32>[…]`, or
  `ARRAY<FLOAT64>[…]` when the script knows the column's type, because Spanner
  doesn't coerce between the two. The `IS NOT NULL` filter Spanner requires on
  nullable columns is added, and settings Spanner refuses (`tree_depth` other
  than 2 or 3, sizes of 0, `leaf_scatter_factor` above 32) are reported before
  anything runs. A vector index needs a column with `vector_length`; with no
  known dimension, or on a sparse vector, it is left out and reported.
- **Snowflake:** scripts cast `[…]::VECTOR(FLOAT, n)` (and
  `VECTOR(INT, n)` when the type is known). An `INT` vector, or one whose
  element type is unknown, becomes `VECTOR(FLOAT, n)` with a warning. A vector
  index from another engine is left out with the reason; a graph engine's index
  still gives its float list the type `VECTOR(FLOAT, n)`.
- **Neo4j:** results mark a column as a vector when all of its lists have the
  same length; table browsing shows whole nodes, so a vector inside a node isn't
  marked in the grid's column. With Neo4j 2025.10+, DBine negotiates Bolt 6.0
  and reads the native `VECTOR` type; edits and copies write `vector(…)`
  (those statements run in Cypher 25). Older protocol versions return a
  placeholder instead of the vector. Vectors from other engines load as
  `LIST<FLOAT>`, which vector indexes take. DBine checks the server's limits
  before running (dimensions 1–4096, M 1–512, ef_construction 1–3200). The
  `vector.similarity.*`, `db.index.vector.queryNodes` and 2025.10
  (`vector()`, `vector_distance`, `vector_norm`, `vector_dimension_count`)
  functions are offered. A conversion into Neo4j leaves out an index on a
  sparse vector or with a similarity other than cosine or Euclidean. Reads
  from MCP clients and the assistant run in the READ access mode the server
  enforces (see [AI assistant and MCP](#ai-assistant-and-mcp)).
- **Memgraph:** the vector index needs a dimension, from the index or from the
  column (pgvector `vector(3)`, Spanner `vector_length`, Neo4j
  `VECTOR<FLOAT32>(3)`); when nothing states it, the index is left out with the
  reason. Memgraph doesn't list `capacity` or `resize_coefficient` back, so
  sync doesn't count them as changes.

### Engines without vectors

These have no vector column type, or no vector type or index that DBine
drives. A vector converted into them becomes a list of numbers or JSON text
with a warning, and a vector index is left out with the reason. The designer
offers no vector type or index.

- **PostgreSQL family:** Amazon Redshift, Materialize, H2, Denodo, Yellowbrick,
  Amazon Aurora DSQL (which loads no extensions). Babelfish's TDS endpoint
  belongs to the SQL Server family; its PostgreSQL endpoint is Aurora
  PostgreSQL, where pgvector works.
- **MySQL family:** Amazon Aurora MySQL (no vector type in its MySQL 8). Cloud
  SQL for MySQL and MySQL HeatWave's vector store are not covered.
- **SQL Server and ODBC:** SQL Server 2022 and earlier (and
  `sqlserver_legacy`), Fabric Warehouse, Babelfish, Firebird, Db2 for i and
  z/OS, Informix, Teradata, Vertica, Netezza, Exasol, SAP ASE, SQL Anywhere,
  Spark and Hive over ODBC, Access, Altibase, CUBRID and generic ODBC.
- **Cloud and analytics:**
  - **Databricks and Azure Databricks:** vector search indexes are a separate
    service (Mosaic AI Vector Search), not SQL DDL. `vector_search()` runs as
    an ordinary query, always after approval from the assistant, and arrays
    show as arrays.
  - **Trino, Starburst and Athena:** no vector type or index; array similarity
    functions run as ordinary queries.
  - **Presto:** no vector type or index is documented. Its function list has
    `create_vector_index`, which DBine doesn't drive.
  - **Spark, Hive, Cloudera, Impala and Kyuubi:** no native vector column
    type.
  - **Dremio:** no vector type, index or similarity functions.
  - **Drill:** no vector type; its `cosine_distance` is a string-similarity
    function.
  - **InfluxDB 1 and 2, TDengine, ksqlDB and Phoenix / Avatica:** no vector
    type. InfluxDB 3 has no vector type either, but its `array_distance`
    works on lists as an ordinary query.
  - **IoTDB / TimechoDB:** its `VECTOR` is an aligned time series, not
    embeddings.
  - **kdb+:** q vectors are lists, not embeddings; KDB.AI is a separate
    product.
  - **OrientDB:** OrientDB 3.2 has no vector index.
  - **Power BI:** DAX models, no vectors.
  - **Amazon Neptune:** no user-defined indexes, so a vector converted into it
    loses its dimension and arrives as a float list.
  Snowflake, BigQuery, Timeplus and Spanner have vector columns but a
  different story for indexes: see their rows above.
- **Others:** Amazon Keyspaces, CouchDB, DynamoDB, etcd, and Valkey and
  Dragonfly's vector sets.

## Limits

- **Display:** the grid shows the first numbers of a vector; the cell viewer
  and **Copy cell** have the whole vector. Sorting by a vector column covers
  the loaded rows only.
- **`bit(n)` in PostgreSQL** reads and writes as PostgreSQL's bit string
  (`1011`), not as a vector, even when a `bit_hamming_ops` or `bit_jaccard_ops`
  index covers it: plain bit strings exist without pgvector, so DBine can't
  tell a binary vector from one. Only the index is a vector index. A transfer
  into another engine's vector column still gets its bits as a binary vector.
- **Edit and data-sync scripts in pgvector** write a dense vector as `'[…]'`,
  whatever the target column's type, unless the script knows the target's
  types. A transfer into a `sparsevec` column writes the `{i:v}/n` notation,
  and into a `bit(n)` column a 0/1 vector's bit string.
- **Connections set to the simple query protocol only** (PostgreSQL family)
  don't mark vector columns, because that protocol carries no column types.
  The cells are still whole JSON arrays.
- **Scripts that don't know the column types** write the engine's default
  vector form: `TO_REAL_VECTOR` for a SAP HANA `HALF_VECTOR`, `FLOAT32` for a
  Db2 `INT8` column, `ARRAY<FLOAT32>` for a Spanner `FLOAT64` vector, arrays
  for Couchbase base64 fields, a `VECTOR(INT, n)` cast for a Snowflake `INT`
  column (all fixed when the app passes the types of the result or the
  describe). In Elasticsearch and OpenSearch such a script writes bit vectors
  one 0/1 per dimension, and in Solr byte vectors as given: DBine's console
  packs bit vectors by the target's mapping when it runs the script, and run
  anywhere else it needs the packed bytes. Scripts DBine builds from a result
  or a table carry the types.
- **OpenSearch versions:** the designer and conversions still offer and keep
  L1 and L∞ for OpenSearch 3.x, because neither knows the server's version;
  the session refuses them on 3.x with what to choose instead.
- **Elasticsearch 9.2+** gives a `bfloat16` vector under a cosine index back
  normalized, with bfloat16's error.
- **DuckDB 1.5 files** lose an HNSW index's `M` and `ef_construction` (see
  [DuckDB](#embedded-and-analytical-engines)).
- **MongoDB** gets other engines' binary vectors as arrays of 0 and 1, not
  packed BinData.
- **Vector index changes that can't be applied in place:** Elasticsearch and
  OpenSearch need a reindex (sync only warns), GreptimeDB can't add one with
  `ALTER`, SQL Server can't disable or rebuild one, and Cosmos DB for NoSQL
  fixes the vector policy when the container is created.
- **Dimensions and distances are the engine's:** an index past the engine's
  dimension limit, with a distance the algorithm lacks, or on a type it doesn't
  index is refused with the reason, or left out of a conversion and reported.
- **Float arrays that are not vectors:** `Array(Float64)` in ClickHouse
  (outside browsing), BigQuery `ARRAY<FLOAT64>`, Doris and StarRocks
  `ARRAY<FLOAT>`, Spanner without `vector_length` and Neo4j lists are arrays,
  not typed vectors: they are shown as vectors where the engine says they hold
  embeddings, but the engine doesn't enforce a dimension, and converting from
  them keeps a float list.
- **Excel export** stops with a message for a vector longer than a cell
  (32,767 characters). There is no Parquet export.
- **Notebooks** keep only a column's name and type in the file.
- **sqlite-vec** is not read: DBine never loads SQLite extensions.
- **Moving vectors between engines** needs each side's driver to know the
  vector type. SQL Server's vector TDS feature carries float32 only.
- **A vector set** (Redis 8) keeps normalized vectors.
- **Pinecone** was never run against the real service. Its live tests use
  Pinecone Local, which reached end of life on 2026-10-07, speaks API 2025-01
  and accepts any key; the rest was checked against Pinecone's OpenAPI specs.
  See [`engine-support.md`](engine-support.md#pinecone).
- **LanceDB** has no L1 distance and no index over sparse vectors, a new
  column can't be NOT NULL, and its primary key can't change once set (see
  [LanceDB](#lancedb)). Its Cloud, Enterprise and object storage connections
  are not tested.
- **Not tested against a server:** see the "Tested" column above and
  [`engine-support.md`](engine-support.md#vectors). SAP HANA Cloud,
  Snowflake, SingleStore, Databend, Doris, StarRocks, AlloyDB,
  DocumentDB, Astra DB, Keyspaces, Azure SQL and Cosmos DB for MongoDB vCore
  are covered by unit tests only. So are Elasticsearch 8.0 to 8.11, OpenSearch
  1.x and 2.0 to 2.16, OpenSearch IVF, Faiss PQ, `mode` and
  `compression_level`, Solr 9.4 above 1024 dimensions, and Oracle HNSW over
  binary vectors (the test instance has no vector memory pool, so its IVF index
  was searched instead).

## Contract

- `Capabilities::vectors`: the engine stores vectors and the driver handles
  them. The UI shows vector features only where it is set.
- `ResultColumn::vector` (`VectorMeta`: `dims`, `element`, `sparse`) marks a
  result or describe column. Elements: `f32`, `f64`, `f16`, `bf16`, `i8`,
  `u8`, `i32`, `bit`.
- A vector cell is text with a JSON array of numbers, whole. Sparse vectors
  keep the engine's text. In a transfer it is `Cell::Text` or `Json`. In an
  edit or insert script it is a JSON array (`vector::rows_for_scripts`) and the
  driver writes its engine's literal.
- `Driver::insert_script_typed`, `update_script_typed` and
  `delete_script_typed` take the target's columns with their types, for
  drivers whose literal depends on the column's element or stored form. The
  defaults ignore the types.
- `IndexDef::vector` and `IndexUsage::vector` carry a `VectorIndex`
  (`algorithm`, `metric`, `params`), with the standard names of
  `vector::metric` (`cosine`, `l2`, `ip`, `l1`, `hamming`, `jaccard`) where
  one fits. `DesignerSpec::vector_indexes` (`VectorIndexSpec`) says what the
  designer offers.
- `Driver::supports_schema_sync_for(kind)` (and the plugin manifest's
  `schema_sync_kinds`) says which object kinds schema sync can apply; Redis,
  Valkey and Dragonfly answer for their search indexes.
- The shared helpers (`crates/dbine-driver/src/vector.rs`) parse and write
  vectors and decode the binary forms (float32, float64, float16, bfloat16,
  int8, uint8, bits).
- Schema conversion reads each driver's designer to know what the target can
  create (`crates/dbine-schema`).

### Vector search (contract)

- `Driver::vector_search_spec() -> Option<VectorSearchSpec>`: what the
  engine's search can do. `None` (the default): no search, and the UI doesn't
  offer it. The spec has `sparse` (sparse query vectors), `server_text` (the
  engine vectorizes a text), `fusions` (`rrf`, `weighted`; empty: no hybrid
  search), `metrics` (empty: the column's index or definition fixes it),
  `threshold`, `filters` (column filters narrow the search on the server),
  `max_k` (0: no limit of its own) and `keyword_field` (the hybrid search
  names what the keywords search, so the panel offers the field).
- `Driver::vector_search(target, &VectorSearch) -> VectorSearchScript`: the
  native query, in the driver's language. The driver only writes it; the app
  runs it as any read. The result is the `text`, the `score_column` and
  `higher_is_closer` (a similarity, or a distance where lower is closer).
  The default answers `Unsupported`.
- `VectorSearch`: `column`, `query` (`Dense`, `Sparse` with its dimensions, or
  `Text` for a server-side vectorizer; a text the app vectorizes arrives as
  `Dense`), `k`, `metric`, `threshold`, `filters`, `keywords`, `fusion`,
  `alpha`, and what the app already knows, so a driver can write the form its
  engine needs:
  - `column_type` (`VectorMeta`: element, dimensions, sparse): engines that
    want the query vector in the column's own element (float16, int8, binary…)
    write it so; `None` keeps the driver's default (float32).
  - `index` (`SearchIndex`: `name`, `metric`, `algorithm`): the column's
    vector index as the describe read it, for engines that name the index in
    the query or whose score's direction depends on it. It is informative: the
    metric asked for is `metric`.
  - `columns` and `column_types`: the table's columns and their declared
    types, in order (empty: unknown), for engines that can't select every
    column next to the score or whose filters are typed by the field.
  - `keywords_column`: what the keywords search, for engines whose hybrid
    search names it (`keyword_field`); `None`: the engine's default.
  - `server_version`: the version the session reported, so a driver writes
    the form its version takes or refuses with the version needed.
- `VectorSearch::effective_metric()` is the metric the search measures with:
  the one asked for, else the column's index's. `similarity_metric(name)` says
  whether an engine that reports a metric's own value as the score scores
  closer results higher (cosine and inner product: yes; L2, L1, Hamming,
  Jaccard: no) and gives `None` for any other name.
- `VectorSearch::check(&spec)` is what every driver runs first: a column, a
  `k` of at least 1 and within `max_k`, a vector with finite numbers, and only
  what the spec offers (sparse, text, metric, threshold, filters, fusion,
  `alpha` between 0 and 1). What the spec lacks is refused as `Unsupported`.
- Plugins: `Call::VectorSearch { driver, target, request }`, and the
  manifest's `vector_search` (the spec; left out when absent, so the manifest
  of a driver without it is unchanged). A host published before it answers
  `Unsupported` and its manifest doesn't offer it.
- App commands: `vector_search_query` (the driver's script),
  `vector_map` (the first rows on a read-only session `vmap:<id>`,
  projected and clustered by the `dbine-vecmap` crate; `cancel_query` with that
  key stops it), `ai_embed` and `ai_embed_models` (text to vector with a
  provider: `crates/dbine-ai/src/embed.rs`).
