# Schema conversion between engines

`crates/dbine-schema` converts tables from one engine to another: types,
default values, auto-increments, keys, foreign keys, indexes and names. It's
the basis of structure migration between engines. From the interface it's
used with **Migrate…** in a database's menu ([migration.md](migration.md)).

It takes the tables as the source driver reads them (`database_schema`) and
returns the same tables in the target engine's terms, plus a report of
everything that changed. The DDL is then written by the target driver
(`table_ddl`), so the crate doesn't duplicate any engine's syntax.

```rust
let conv = dbine_schema::convert(&tables, "postgres", "sqlserver", &Options::default())?;
// conv.tables:  Vec<TableSchema> in SQL Server types
// conv.columns: source column → target column and type (to copy data)
// conv.issues:  the report
```

## How it converts

1. `parse` splits each native type into its parts: name, arguments,
   `unsigned`, time zone, arrays and wrappers such as `Nullable(...)`.
2. The source dialect classifies it into a neutral logical type
   (`LogicalType`). The logical type keeps what matters so as not to lose
   data: integer size and sign, precision and scale, fractional seconds, time
   zone, whether the text is unicode, the values of an enum.
3. The target dialect writes that logical type with its own names. If the
   value doesn't fit, it uses a bigger type instead of truncating; if
   something is still lost, it says so.
4. Default values are translated: "now", "today's date", "new UUID",
   booleans, sequences. A `nextval(...)` or `IDENTITY` becomes
   auto-increment in the target.
5. Foreign keys, `ON DELETE`/`ON UPDATE` actions, indexes and filtered
   indexes are carried according to what the target accepts.
6. Names are adapted:
   - Oracle's `CLIENTES` becomes `clientes` in PostgreSQL, because there that
     is the unquoted form. A name with mixed upper and lower case is
     respected.
   - If a name exceeds the target's maximum length, it's shortened without
     repeating.
7. The target dialect adds what its engine demands. For example: `ENGINE` and
   `ORDER BY` in ClickHouse, partition key in Cassandra, time index in
   GreptimeDB, distribution in StarRocks.

Between engines of the same family (for example PostgreSQL → CockroachDB)
types, defaults and options are copied as they are; only capability
differences are applied.

## The report

Nothing is lost silently. Each change is recorded with its severity:

| Severity | What it means | Example |
|---|---|---|
| Info | Faithful change worth knowing | `serial` → `IDENTITY`; UUID as `char(36)` |
| Warning | Same values, different behavior | a GIN index ends up with the default type |
| Loss | Values may not fit or lose detail | `datetime2(7)` → `timestamp(6)`; the time zone in MySQL |
| Dropped | The target can't express it | foreign keys in ClickHouse; a filtered unique index |

## What it doesn't do (yet)

- **It doesn't copy data.** `conv.columns` says which source column goes to
  which target column, including those the target adds (time index,
  `ROW_ID`) and those it renames. It's what the data copy will use.
- **Views, procedures and triggers** aren't converted.
- **PostgreSQL enums created with `CREATE TYPE`** arrive as an unknown type
  and the target's DDL fails. They have to be converted by hand.
- **Foreign keys → relationships** in graph engines: they're dropped and
  reported.
- **`STRUCT`, `ROW`, `Tuple`** are converted to JSON, without a note.

## Engines

All DBine drivers have a dialect, except those in the "Not applicable"
table. The `tests/coverage.rs` test fails if a driver is added without a
dialect or a reason.

**Source only.** Conversion to these engines returns an error that explains
why:

| Engine | Reason |
|---|---|
| Apache Drill | Only `CREATE TABLE … AS SELECT`, with no column list. |
| Apache Calcite Avatica | It has no DDL of its own: it depends on the engine behind it. |
| InfluxDB 1, 2 and 3 | Measurements are created when data is written. |
| NetSuite | It's read-only. |
| Archivos CSV / Parquet / JSON | Each file is a read-only view. |

**Not applicable:**

| Engine | Reason |
|---|---|
| Redis, Valkey, Dragonfly | Key-value: there are no tables or columns. |
| etcd | Key tree without a schema. |
| Arrow Flight SQL | Generic protocol: the engine behind it isn't known. |

### Decisions by family

- **MySQL / MariaDB:**
  - `tinyint(1)` is taken as boolean, which is MySQL's convention.
  - `TIMESTAMP` normalizes to UTC and only covers 1970 to 2038, so a
    timestamp with time zone becomes `DATETIME`, with a warning.
  - If the row exceeds 65,535 bytes, the widest `VARCHAR`s become
    `mediumtext`.
- **SQL Server:**
  - `timestamp` is `rowversion`.
  - `tinyint` goes from 0 to 255.
  - A `(max)` column that is part of a key is shrunk, with a warning.
- **Oracle:**
  - `DATE` also stores the time.
  - `AL32UTF8` is assumed: text goes as `VARCHAR2(n CHAR)`.
  - `''` is `NULL`.
  - There is no `ON UPDATE`.
- **SQLite:** types are chosen by affinity. Only a single-column `INTEGER`
  primary key can be auto-increment.
- **ClickHouse:**
  - `ENGINE = MergeTree` and `ORDER BY` come from the primary key.
  - Dates go to `Date32` and `DateTime64`, because `DateTime` only covers
    1970 to 2106.
  - It has no foreign keys.
- **MongoDB:**
  - Each column ends up in a `$jsonSchema` validator, and `NOT NULL` becomes
    `required`.
  - The primary key becomes a unique index. Mongo keeps its own `_id`,
    because renaming the key would break composite keys and references.
- **Cassandra:**
  - The first column of the primary key is the partition key; the others are
    clustering.
  - It has no `NOT NULL` or defaults.
- **Elasticsearch:**
  - Short texts become `keyword` and long ones `text`.
  - Decimals of up to 18 digits become `scaled_float`.
- **Graphs:** each table is a label and each column a property. The key and
  unique indexes become `UNIQUE` constraints.
- **Qdrant:**
  - Each table is a collection and each row a point. A key of one integer
    or UUID column is the point id, renamed `id`; any other key stays in the
    payload, indexed, and the points get new UUIDs when copied.
  - The payload has no schema: a column's type is the payload index it would
    take (`keyword`, `integer`, `float`, `datetime`, `geo`…), and only
    indexed fields keep one. Indexes are of one field, never unique.
  - Vectors keep their size, and their index its HNSW parameters and
    distance; a multivector leaves Qdrant as JSON. A vector without an
    index gets `Euclid` (l2), which stores values as they arrive; with
    Cosine, Qdrant stores vectors normalized and the plan warns.
  - Fields without a payload index keep no type: back in SQL, their type
    comes from the values (a timestamp may come back as text).
  - Sparse vectors between pgvector or Oracle and Qdrant are rewritten, with
    indices from 0 in Qdrant. Qdrant keeps no dimension for them: a migration
    that creates the pgvector or Oracle column reads the vector from the
    source first and declares the dimension of its highest index. Details in
    [vectors.md](vectors.md#qdrant).
- **Chroma:**
  - Each table is a collection and each row a record. A key of one column
    is the record's id, renamed `id` and written as text (`1` becomes
    `"1"`); any other key stays in the metadata and each record gets a new
    UUID when copied, so copying again duplicates the records.
  - A text column named `document` or `uri` is the record's own field. Any
    other column is a metadata key, flat: text, integer, float, boolean or a
    list of one of them. A JSON object becomes its text, a list that comes
    as text stays text, dates and times go as text, and a NULL is a key left
    out of the record; the plan says each change.
  - One embedding per record: the dense vector with a vector index (else the
    first dense vector) is `embedding`. The others stay in the metadata as
    lists of numbers, with no index, and the plan warns. A table without a
    dense vector can't be loaded into Chroma: every record needs an
    embedding.
  - The vector index is HNSW with the space `cosine`, `l2` or `ip`; a SPANN
    index becomes HNSW with its space and the parameters both have. A
    vector without an index gets `l2`, which stores the values as they
    arrive. Chroma doesn't quantize from its API.
  - Chroma's own server has no sparse vectors: a sparse vector stays in the
    metadata as its text (pgvector's `{1:0.5}/30000`), with no index or
    similarity search, and the plan warns.
  - Chroma indexes every metadata key by itself, so the other indexes are
    left out, and it has no unique indexes. Details in
    [vectors.md](vectors.md#chroma).
- **Pinecone:**
  - Each table is an index and each row a record. A key of one column is the
    record's id, as text (`_id` in a document index); any other key, or none,
    stays in the metadata and each record gets a new UUID when copied.
  - The metadata has no schema: a column's type is the JSON type a sample
    shows (text, number, boolean or a list of texts). Indexes are of one
    field each, never unique.
  - A table with one dense vector and at most one sparse vector goes into a
    vector index; with two or more dense vectors, or two sparse, into a
    document index (API 2026-07), each vector a field with its own metric.
    Vectors keep float32, and a vector without an index gets `euclidean`.
  - Details in [vectors.md](vectors.md#pinecone).
- **LanceDB:**
  - A table's columns are Arrow types (`BIGINT`, `VARCHAR`, `DOUBLE`,
    `TIMESTAMP`, `DECIMAL(p,s)`, `T[]` for a list, `STRUCT(…)` for a record).
    Bits become one byte of 0 or 1 each.
  - Vectors are fixed-size lists: `FLOAT[n]`, `FLOAT16[n]`, `DOUBLE[n]` and
    `UTINYINT[n]`. HNSW becomes `IVF_HNSW_SQ` with `m` and `ef_construction`;
    IVFFlat becomes `IVF_FLAT` with `lists`. A byte vector uses `IVF_FLAT`
    with Hamming; a vector without an index gets `IVF_HNSW_SQ` with L2.
  - Scalar indexes are of one column and never unique; full-text indexes are
    kept, and so is the key, as LanceDB's unenforced primary key.
  - It has no defaults, auto-increment, foreign keys, checks or comments.
    Details in [vectors.md](vectors.md#lancedb).
- **Faiss:**
  - An index is a file: `id` (the Faiss id, an integer), one vector
    (`vector(n)`, float32, or `bit(n)` for a binary index) and the fields of
    its sidecar file (`bigint`, `double`, `text`, `boolean`, `json`).
  - The vector of the first vector index is the index's vector; other
    vectors stay as lists of numbers, said. A vector without a dimension, or
    a sparse one, stays a field.
  - HNSW keeps `m`, `ef_construction` and `ef_search`; IVFFlat becomes an
    IVF with its `lists`; `int8` and `pq` become SQ8 and PQ; another
    algorithm becomes HNSW, said. L2, inner product, L1 and Hamming are kept;
    cosine becomes the inner product, said. A vector without an index gets
    Flat with L2.
  - A single integer key is the Faiss id (renamed `id`, and kept in an
    IDMap2); any other key is a field, and Faiss numbers the vectors by
    position, said.
  - It has no other indexes, defaults, auto-increment, foreign keys, checks
    or comments. Details in [vectors.md](vectors.md#faiss).
- **Milvus:**
  - Each table is a collection and each row an entity, with one primary key,
    typed fields and at least one vector, each vector with its index. Names
    take letters, digits and `_`; any other character becomes `_`.
  - Types: integers keep their size (an unsigned one takes the next signed
    size), whole decimals of up to 18 digits are `Int64` and other numbers
    `Double`. Text is `VarChar`, which Milvus measures in bytes (up to 65,535):
    n characters take `VarChar(4n)`, so longer or unbounded text may not fit,
    said. Timestamps and dates become `Timestamptz` (a date is its midnight
    UTC, `2024-01-31T00:00:00Z`); times, intervals, UUIDs, binaries (as `0x…`
    hex), enums and sets are text. Geometry goes as WKT without the SRID:
    coordinates aren't transformed, so distances stay in the source's units,
    and the plan warns when the SRID isn't 4326.
  - The key: one integer or text column is the primary key (`Int64` or
    `VarChar`); an auto-increment key is `autoID`, and the collection takes
    given keys too: a copy turns on `allow_insert_auto_id` only while it
    writes and leaves the collection as it was. Any other key, or none, gives way
    to a new `Int64` key Milvus makes, named `id` (`pk` if taken); the old
    key's columns stay as indexed fields, and copying again duplicates the
    entities. Indexes are of one field, never unique.
  - Vectors keep their size and element where Milvus has it; a vector
    without an index gets AUTOINDEX with `l2` (`hamming` for bits, `ip` for
    sparse ones), because Milvus loads no collection with an unindexed vector.
    An HNSW index on bits stays HNSW. The indexes and metrics Milvus takes
    per vector type are in [vectors.md](vectors.md#milvus).
  - A migration doesn't index a JSON field from the source (Milvus asks for
    a path and a type the source doesn't say). In the designer, an index on
    a JSON field without `json_cast_type` gets `JSON` (every path), said.
  - Sparse vectors: positions count from 0, and Milvus takes no negative value
    and no position at or above 4294967295: such a vector is refused before
    it's sent, and the plan warns. PostgreSQL, Oracle and Qdrant understand
    Milvus's sparse format (`{"3": 0.5}`): a migration from Milvus into them
    works, and a pgvector `sparsevec` takes the column's dimensions. Details in
    [vectors.md](vectors.md#milvus).
- **Ahnlich:**
  - Each table is a store and each row an entry. The store's one vector is
    its key (the column named `key`, else the source's key when it is one
    vector, else the first vector with a vector index, else the first
    vector), renamed `key`; rows with the same vector become one entry. A
    table with no dense vector with a dimension can't be a store.
  - The value has no schema: everything else is text, binaries are `image`
    fields, and a second vector or a sparse one is a text field. The source's
    key, when it isn't the vector, stays as fields with a predicate index each.
  - An HNSW index keeps `m` and `ef_construction`; `kdtree` stays. The
    distances are `l2`, `cosine` and `ip`; an index without a distance gets
    `l2`, because Ahnlich has no distance per store.
  - A key vector that can be null gets a warning, and the copy stops at the
    first row without one. Details in
    [vectors.md](vectors.md#ahnlich-and-ahnlich-ai).
- **Ahnlich AI:**
  - A text column is the key (the one named `key`, else a single text primary
    key, else the first text column), or a binary column becomes an image
    key. The store's model is `all-minilm-l6-v2` for text and `resnet-50` for
    images, and it keeps the original input (`STOREORIGINAL`); both are
    options to change.
  - Vectors from other engines stay as text fields, and their vector indexes
    are left out: the proxy stores what its model makes of each key. The
    primary key, when it isn't the input, becomes plain fields with a
    predicate index each.
- **Weaviate:**
  - Each table is a collection and each row an object. The object id is `id`,
    a UUID: a key of one UUID column is the id (renamed `id`). Any other key
    stays a property, and the objects get new UUIDs when copied, so copying
    again duplicates them. `id` is a name Weaviate reserves: a column `id`
    that isn't the key becomes `source_id`. When rows are
    written, a whole number used as the id (another engine's integer key, a
    data compare's new row) is the UUID that holds it (`1` →
    `00000000-0000-0000-0000-000000000001`), so writing it again is the
    same object.
  - Properties are typed: whole numbers `int`, other numbers `number`,
    strings `text`, bytes `blob`, dates and timestamps `date` (a timestamp
    without a zone as UTC), points `geoCoordinates`, lists their elements'
    list. JSON has no free type there (an `object` declares its nested
    properties): it becomes `text` with its JSON, said, and so does other
    spatial data. A collection's name starts with a capital and a property's
    with a lower-case letter; the plan says when a name changes.
  - Vectors keep their size, as `float32` (a loss for `float64` and `int32`,
    said; bits become 0 and 1). Each is a named vector with its index: `hnsw`
    with `m` and `ef_construction`, `flat` or `dynamic`, the distances
    `cosine`, `l2`, `ip`, `l1` and `hamming`, and the quantizations `pq`,
    `bq`, `sq` and `rq`. A vector without an index gets `l2-squared`
    (Euclid), which ranks as the Euclidean distance and stores the values as
    they arrive. Sparse vectors aren't Weaviate's (its keyword search is BM25
    on text): they become text, said. A multivector leaves Weaviate as JSON.
  - A cross-reference leaving Weaviate for another engine is the column with
    its beacons (JSON), without a foreign key; a foreign key coming in stays
    the column with the key's value.
  - Indexes are a property's inverted indexes: filterable for any, range for
    a number or a date. Unique and partial ones are plain, one per property.
    Details in [vectors.md](vectors.md#weaviate).
- **HelixDB:**
  - Each table is a node label (HelixDB 2). Every node gets an `$id` from the
    server, so the source's key becomes properties, with a unique equality
    index when it is one property of a node (several properties get one
    equality index each). Names that start with `$` are reserved: the
    column is renamed, said.
  - Types: integers `integer` (an unsigned 8-byte integer past the signed
    range is reported), decimals and money `float` (exact up to 15 digits,
    said), dates `date_time` (midnight UTC), timestamps in milliseconds
    (micro and nanoseconds are lost), timestamps without a zone as UTC,
    bytes `bytes` (Cypher and SQL can't read them: only native queries),
    spatial and unknown types `string`, said.
  - Vectors are `float32`, a property indexed by (label, property). `float64`
    and `int32` lose precision and bits become 0 and 1, said. Sparse vectors
    aren't HelixDB's: the index is left out with the reason. The index is HNSW
    with `m` 16 and `ef_construction` 200, fixed: those parameters aren't
    used. Distances are cosine, Euclidean (`l2`) and Manhattan (`l1`): inner
    product becomes cosine (the same order for vectors of length 1), Hamming
    over bits becomes `l1`, and Jaccard and others are left out. An index
    covers one vector and one distance. A vector without an index gets a
    Euclidean one, said.
  - Other indexes: one per property (a multi-column index becomes one per
    column); unique only for one property of a node.
  - No other constraints or foreign keys come in. An edge label is made from
    the migration's edge tables (`$from`, `$to`).
  Details in [vectors.md](vectors.md#helixdb).
- **KDB+ (q):**
  - A keyed table's key is the primary key, both ways. A key that holds
    every column can't be one in q (a keyed table needs a value column): the
    table stays unkeyed, with a warning.
  - Text from other engines becomes `string`; a `symbol` reads as text of
    any length. Enums become `symbol` (q doesn't restrict the values), sets
    `symbol list`, arrays typed lists (`long list`), binaries `byte list`.
  - `month` reads as a date, `minute` and `second` as times, `timespan` as
    an interval, `datetime` as a millisecond timestamp. Decimals with
    decimals and money become `float`, with a loss.
  - Not carried over: attributes (`s#`, `u#`, `p#`, `g#`: neither read nor
    written), enumerations (a database's `sym` columns read as `symbol`),
    general lists (`list`, reported as an unknown type). Names q can't take
    are renamed as `.Q.id` does (`select` → `select1`, `order id` →
    `order_id`). There are no NOT NULL, defaults or indexes.

## What the converter checks

- **Limits:** each type is converted to one that admits all its values. For
  example, MySQL's `INT UNSIGNED` becomes PostgreSQL's `BIGINT`, because an
  `INTEGER` could overflow.
- **Each engine's own types:** JSON, enums and arrays are translated to the
  target's equivalent type, or a warning is given when it doesn't have one.
- **Functions in defaults:** `NOW()`, `GETDATE()` or `NEWID()` are translated
  to the target's equivalent function, or a warning is given when it doesn't
  have one.
- **Vectors:** a vector column keeps its dimension and element where the
  target has a vector type, and a vector index is mapped to the target's
  algorithm and distance, or left out with the reason. How each case goes is
  in [vectors.md](vectors.md#schema-conversion-between-engines).

## Tests

```sh
cargo test -p dbine-schema          # unit and end-to-end, no servers
```

Tests against real servers are marked `#[ignore]`. They read the same
`DBINE_TEST_<ENGINE>_URL` variables as the drivers' tests. How to run them is
in the header of each file: `live_core.rs`, `analytics.rs`, `enterprise.rs`,
`niche.rs`, `nosql.rs`, `odbc_engines.rs`, `kdb.rs`, `qdrant.rs`, `chroma.rs`,
`pinecone.rs`, `milvus.rs` and `weaviate.rs`.

Each live test does the same:

1. Creates in the source a table with all the representative types.
2. Reads it with the source driver and converts it.
3. Creates it in the target with the target driver's DDL and reads it back.
4. Inserts the same row of boundary values on both sides (maximums, decimals,
   dates with time zone, unicode) and compares it.

Where possible, it also does the round trip (A → B → A).
