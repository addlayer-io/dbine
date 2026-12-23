# Databases in local containers

DBine finds the databases running in containers on your machine (Docker
Desktop, Colima, OrbStack, Rancher Desktop, Podman…) and offers to import
them as connections.

## When it looks

- **At startup.** A few seconds after the window opens, DBine checks in the
  background. If it finds databases that aren't saved yet, a dialog lists
  them: "These local databases were detected… Do you want to import them into
  DBine?".
  - It never delays the start. If Docker isn't installed or isn't running,
    nothing shows.
  - On the first launch it waits for the other first-run offers (importing
    other tools' connections, the usage-data notice). It never opens over
    another dialog: it waits until that one closes.
  - It runs in the main window only.
  - **Settings › General › Detect databases in Docker at startup** turns it
    off.
- **When you ask.** The **Docker** source of **Import connections** (the
  explorer's import button), or **Detect databases in Docker…** in the
  command palette (⌘⇧P). It lists every database container, the saved ones
  marked as such, and shows why when Docker can't be reached.

## The dialog

Each database comes with a checkbox, its engine, the container's name, its
image and its port. They are all selected at first; **Select all** selects or
clears every row. **Import** saves the selected ones; **Not now** closes it.

**Don't ask again about these** (on by default) remembers the containers that
were shown and not imported, by container name, engine and port, so the
dialog doesn't come back at every start. A new container, or the same name
with another engine or port, is offered again. The Import connections dialog
always lists them all.

## What it reads

DBine runs the container CLI with short time limits and only reads: `docker
ps -q`, then `docker container inspect` for the running containers, and
`docker context inspect` to know where the daemon is. It never starts, stops
or changes a container. When there's no `docker` command it uses `podman`,
which takes the same commands. The CLI already knows where the daemon is on
each system and runtime (Docker Desktop's named pipe on Windows, the sockets
of Colima and OrbStack, the current context, `DOCKER_HOST`).

The Flathub build can't run the host's CLI, so it doesn't detect containers.

A container is offered when:

- it is **running**;
- it **publishes a port on the host** that is its engine's port inside the
  container (`-p 5433:5432` for PostgreSQL). An admin console or an exporter
  next to a database publishes other ports, so it isn't taken for one;
- its **image** says which engine it runs (table below). An image DBine
  doesn't know is recognized by a port only one engine uses (5432
  PostgreSQL, 3306 MySQL, 1433 SQL Server, 1521 Oracle, 27017 MongoDB, 6379
  Redis, 9042 Cassandra, 7687 Neo4j, 5984 CouchDB, 26257 CockroachDB, 8123
  ClickHouse, 9200 Elasticsearch, 6333 Qdrant, 19530 Milvus).

## The connection it creates

- **Name:** the container's name.
- **Folder:** `Docker`, created if it isn't there.
- **Host:** `localhost`, or the address the port is published on when it
  isn't every address (`127.0.0.1`). When the Docker context points to
  another machine (`tcp://` or `ssh://`), that machine.
- **Port:** the published port.
- **User, password and database:** from the variables the image documents
  (table below). What the image doesn't say is asked when you connect.
- **Passwords** go to the system keychain like any saved password. They
  aren't shown in the dialog nor written to the logs.
- **Already saved:** a saved connection with the same engine, host and port
  (`localhost`, `127.0.0.1` and `::1` count as the same host) means it's
  already in DBine. A connection through an SSH tunnel doesn't count: its
  `localhost` is another machine.
- **Encryption:** there's no certificate for `localhost` that a client could
  verify, so a container's connection uses what its image serves:
  - The images that serve no TLS get the engine's "TLS if the server offers
    it" mode when it has one (PostgreSQL `sslmode=prefer`, MySQL
    `ssl-mode=PREFERRED`), and no TLS otherwise.
  - The images that serve TLS with a self-signed certificate get TLS without
    checking it:
    - SQL Server: `Encrypt=Mandatory` and `TrustServerCertificate`.
    - Elasticsearch 8 with security on: `https` and `verification_mode=none`.
    - OpenSearch with its security plugin.
    - The Cosmos DB emulator.

  Every other connection keeps the secure defaults (see
  [tls-options.md](tls-options.md)).

## Engines and images

The image is matched without its registry or tag: `docker.io/library/postgres:16`
is `postgres`. The first row that names the image and has its port published
wins, so a more specific image comes before the general one.

| Engine | Images | Port inside the container | User, password and database |
|---|---|---|---|
| PostgreSQL | `postgres`, `postgis/postgis`, `pgvector/pgvector`, `paradedb/paradedb`, `citusdata/citus`, `supabase/postgres`, `bitnami/postgresql`, `apache/age`, AlloyDB Omni and other images with `postgres` in their name | 5432 | `POSTGRES_USER` (or `postgres`), `POSTGRES_PASSWORD`, `POSTGRES_DB` (or the user); Bitnami's `POSTGRESQL_USERNAME`, `POSTGRESQL_PASSWORD`, `POSTGRESQL_DATABASE` |
| TimescaleDB | `timescale/timescaledb`, `timescale/timescaledb-ha` | 5432 | As PostgreSQL |
| Greenplum | images with `greenplum` in their name | 5432 | As PostgreSQL, user `gpadmin` |
| CockroachDB | `cockroachdb/cockroach` | 26257 | `COCKROACH_USER` (or `root`), `COCKROACH_PASSWORD`, `COCKROACH_DATABASE` (or `defaultdb`) |
| YugabyteDB | `yugabytedb/yugabyte` | 5433 | `YSQL_USER` (or `yugabyte`), `YSQL_PASSWORD`, `YSQL_DB` (or `yugabyte`) |
| Materialize | `materialize/materialized` | 6875 | `materialize` / database `materialize` |
| RisingWave | `risingwavelabs/risingwave` | 4566 | `root` / database `dev` |
| CrateDB | `crate` | 5432 | `crate` / database `doc` |
| openGauss | `opengauss/opengauss`, `enmotech/opengauss` | 5432 | `gaussdb`, `GS_PASSWORD` |
| MySQL | `mysql`, `mysql/mysql-server`, Oracle's `mysql/community-server`, `bitnami/mysql`, `percona`, `percona/percona-server` | 3306 | `root` with `MYSQL_ROOT_PASSWORD`; else `MYSQL_USER` with `MYSQL_PASSWORD`; database `MYSQL_DATABASE` |
| MariaDB | `mariadb`, `bitnami/mariadb` | 3306 | As MySQL, with the `MARIADB_*` variables first |
| TiDB | `pingcap/tidb` | 4000 | `root` |
| SingleStore | `singlestore/cluster-in-a-box`, `singlestoredb-dev` | 3306 | `root`, `ROOT_PASSWORD` |
| StarRocks | `starrocks/allin1-ubuntu` and the other `starrocks/*` | 9030 | `root` |
| Apache Doris | `apache/doris` | 9030 | `root` |
| OceanBase | `oceanbase/oceanbase-ce` | 2881 | `root@test`, `OB_TENANT_PASSWORD` |
| Databend | `datafuselabs/databend` | 3307 | `QUERY_DEFAULT_USER` (or `root`), `QUERY_DEFAULT_PASSWORD` |
| Manticore Search | `manticoresearch/manticore` | 9306 | — |
| GreptimeDB | `greptime/greptimedb` | 4002 | — |
| SQL Server | `mcr.microsoft.com/mssql/server`, `azure-sql-edge` | 1433 | `sa`, `MSSQL_SA_PASSWORD` or `SA_PASSWORD` |
| Babelfish | images with `babelfish` in their name | 1433 | `sa`, as SQL Server |
| Oracle | `gvenzl/oracle-free`, `gvenzl/oracle-xe`, `container-registry.oracle.com/database/free`, `…/express`, `…/enterprise` | 1521 | `APP_USER` with `APP_USER_PASSWORD`, else `system` with `ORACLE_PASSWORD` or `ORACLE_PWD`. Service: `ORACLE_DATABASE` or `ORACLE_PDB`, else the image's own (`FREEPDB1`, `XEPDB1`, `XE` for 11g, `ORCLPDB1`) |
| MongoDB | `mongo`, `mongodb/mongodb-community-server`, `mongodb/mongodb-atlas-local`, `bitnami/mongodb`, `percona/percona-server-mongodb` | 27017 | `MONGO_INITDB_ROOT_USERNAME` / `_PASSWORD` (authentication database `admin`), `MONGO_INITDB_DATABASE`; Atlas local's `MONGODB_INITDB_ROOT_*`; Bitnami's `MONGODB_ROOT_USER` / `MONGODB_ROOT_PASSWORD` or `MONGODB_USERNAME` / `MONGODB_PASSWORD` / `MONGODB_DATABASE` |
| FerretDB | `ferretdb/ferretdb` | 27017 | — |
| Redis | `redis`, `redis/redis-stack`, `redis/redis-stack-server`, `bitnami/redis`, `eqalpha/keydb`, `microsoft/garnet` | 6379 | `--requirepass` in the command or in `REDIS_ARGS`; Bitnami's `REDIS_PASSWORD` |
| Valkey | `valkey/valkey`, `bitnami/valkey` | 6379 | `--requirepass`; `VALKEY_PASSWORD` |
| Dragonfly | `dragonflydb/dragonfly` | 6379 | `DFLY_requirepass` or `--requirepass` |
| etcd | `quay.io/coreos/etcd`, `bitnami/etcd` | 2379 | `root` with Bitnami's `ETCD_ROOT_PASSWORD` |
| ClickHouse | `clickhouse/clickhouse-server`, `clickhouse`, `bitnami/clickhouse` | 8123 | `CLICKHOUSE_USER` (or `default`), `CLICKHOUSE_PASSWORD`, `CLICKHOUSE_DB`; Bitnami's `CLICKHOUSE_ADMIN_*` |
| Trino | `trinodb/trino` | 8080 | `trino` |
| Starburst | `starburstdata/*` | 8080 | `admin` |
| Presto | `prestodb/presto` | 8080 | `presto` |
| Dremio | `dremio/dremio-oss` | 9047 | — (created in Dremio's first-run page) |
| Apache Drill | `apache/drill` | 8047 | — |
| SAP HANA | `saplabs/hanaexpress` | 39017 (tenant `HXE`), 39041, 39013 (`SYSTEMDB`) | `SYSTEM`, `--master-password` in the command |
| Db2 | `icr.io/db2_community/db2`, `ibmcom/db2` | 50000 | `DB2INSTANCE` (or `db2inst1`), `DB2INST1_PASSWORD`, `DBNAME` |
| MonetDB | `monetdb/monetdb` | 50000 | `monetdb`, `MDB_DB_ADMIN_PASS`, the first of `MDB_CREATE_DBS` (or `monetdb`) |
| Exasol | `exasol/docker-db` | 8563 | `sys` |
| Vertica | `vertica/vertica-ce`, `opentext/vertica-ce` | 5433 | `APP_DB_USER` (or `dbadmin`), `APP_DB_PASSWORD`, `VERTICA_DB_NAME` (or `VMart`) |
| Firebird | `firebirdsql/firebird`, `jacobalberty/firebird` | 3050 | `SYSDBA` with `FIREBIRD_ROOT_PASSWORD` or `ISC_PASSWORD`, else `FIREBIRD_USER` / `FIREBIRD_PASSWORD`; `FIREBIRD_DATABASE` in the image's data folder |
| Informix | `icr.io/informix/informix-developer-database`, `ibmcom/informix-developer-database` | 9088 | `informix`, server `informix` |
| Apache Ignite | `apacheignite/ignite` | 10800 | — |
| Apache Ignite 3 | `apacheignite/ignite3` | 10800 | — |
| InterSystems IRIS | `intersystems/iris-community`, `intersystemsdc/iris-community` | 1972 | `_SYSTEM`, namespace `USER` |
| CUBRID | `cubrid/cubrid` | 33000 | `dba`, `CUBRID_DB` (or `demodb`) |
| Mimer SQL | `mimersql/mimersql_*` | 1360 | `SYSADM`, `MIMER_SYSADM_PASSWORD` |
| Altibase | `altibase/altibase` | 20300 | `sys` |
| HeavyDB | `heavyai/heavyai-ce-*`, `omnisci/*` | 6274 | `admin`, database `heavyai` |
| Apache Kyuubi | `apache/kyuubi` | 10009 | — |
| Apache Impala | images with `impala` in their name | 21050 | — |
| Apache Hive | `apache/hive` | 10000 | — |
| Virtuoso | `openlink/virtuoso-opensource-7` | 1111 | `dba`, `DBA_PASSWORD` |
| Machbase | `machbase/*` | 5656 | `sys` |
| ksqlDB | `confluentinc/ksqldb-server`, `confluentinc/cp-ksqldb-server` | 8088 | — |
| Cassandra | `cassandra`, `bitnami/cassandra`, `datastax/dse-server` | 9042 | Bitnami's `CASSANDRA_USER` (or `cassandra`) and `CASSANDRA_PASSWORD`; the official image has no login |
| ScyllaDB | `scylladb/scylla` | 9042 | As Cassandra |
| Elasticsearch | `elasticsearch`, `docker.elastic.co/elasticsearch/elasticsearch`, `bitnami/elasticsearch` | 9200 | `elastic`, `ELASTIC_PASSWORD`, unless security is off (`xpack.security.enabled=false`, versions before 8, Bitnami's default) |
| OpenSearch | `opensearchproject/opensearch` | 9200 | `admin`, `OPENSEARCH_INITIAL_ADMIN_PASSWORD`, unless `DISABLE_SECURITY_PLUGIN=true` |
| Open Distro | `amazon/opendistro-for-elasticsearch` | 9200 | `admin` |
| Apache Solr | `solr` | 8983 | — |
| Neo4j | `neo4j`, `bitnami/neo4j` | 7687 | `NEO4J_AUTH` (`user/password`, or `none`); Bitnami's `NEO4J_PASSWORD` |
| Memgraph | `memgraph/memgraph`, `memgraph/memgraph-mage`, `memgraph/memgraph-platform` | 7687 | `MEMGRAPH_USER`, `MEMGRAPH_PASSWORD` |
| OrientDB | `orientdb` | 2480 | `root`, `ORIENTDB_ROOT_PASSWORD` |
| CouchDB | `couchdb`, `apache/couchdb`, `bitnami/couchdb` | 5984 | `COUCHDB_USER`, `COUCHDB_PASSWORD` |
| Couchbase | `couchbase`, `couchbase/server` | 8093 | — (created in Couchbase's setup) |
| Cosmos DB | `mcr.microsoft.com/cosmosdb/linux/azure-cosmos-emulator` | 8081 | The account key is asked (the emulator's is in Microsoft's documentation) |
| DynamoDB | `amazon/dynamodb-local` | 8000 | The endpoint (`http://localhost:<port>`) and the region `AWS_REGION` (or `us-east-1`); the credentials are your AWS ones. DynamoDB Local keeps tables per key and region unless it runs with `-sharedDb`. |
| InfluxDB 2 | `influxdb` (2.x tags) | 8086 | `DOCKER_INFLUXDB_INIT_ADMIN_TOKEN` as the token, `DOCKER_INFLUXDB_INIT_ORG`, `DOCKER_INFLUXDB_INIT_BUCKET` |
| InfluxDB 1.x | `influxdb:1.*` | 8086 | `INFLUXDB_ADMIN_USER` / `INFLUXDB_ADMIN_PASSWORD` (or `INFLUXDB_USER` / `INFLUXDB_USER_PASSWORD`), `INFLUXDB_DB` |
| InfluxDB 3 | `influxdb:3-*`, `influxdb3-core` | 8181 | — (tokens are created with its CLI) |
| Apache IoTDB | `apache/iotdb` | 18080 (REST) | `root` |
| TDengine | `tdengine/tdengine` | 6041 | `root` |
| Qdrant | `qdrant/qdrant` | 6333 | `QDRANT__SERVICE__API_KEY` as the API key |
| Milvus | `milvusdb/milvus` | 19530 | — |
| Weaviate | `semitechnologies/weaviate`, `cr.weaviate.io/semitechnologies/weaviate` | 8080 | The first of `AUTHENTICATION_APIKEY_ALLOWED_KEYS` when `AUTHENTICATION_APIKEY_ENABLED=true` |
| Chroma | `chromadb/chroma`, `chroma-core/chroma` | 8000 | `CHROMA_SERVER_AUTHN_CREDENTIALS` with token authentication |
| Ahnlich | `deven96/ahnlich-db` | 1369 | — |
| Ahnlich AI | `deven96/ahnlich-ai` | 1370 | — |
| libSQL | `tursodatabase/libsql-server` | 8080 | — (`http://localhost:<port>`) |

The engines that aren't detected, and why, are in
[engine-support.md](engine-support.md#databases-in-local-containers).
