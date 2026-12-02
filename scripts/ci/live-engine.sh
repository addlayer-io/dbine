#!/usr/bin/env bash
# One engine's live tests (the driver's #[ignore] tests) against servers started here in Docker, for
# CI's `live-engines` job:
#
#   scripts/ci/live-engine.sh postgres
#
# The servers listen on the ports the tests know (the same as the dbine-test-* containers a developer
# runs, see each tests/*.rs header), so it runs only in CI, where nothing else uses them: on a computer,
# run the suites against your own containers. Passwords are test-only; the TLS servers come from
# scripts/tls-test-servers.sh and serve the throwaway certificates in tests/tls/.
#
# Left out: tests that need a cloud account (AWS, Microsoft Entra ID) and variants no container here
# starts (each of those skips itself when its variable isn't set).
set -euo pipefail

engine=${1:?usage: live-engine.sh <engine>}
if [[ -z ${CI:-} ]]; then
  echo "live-engine.sh runs in CI only: it takes the ports of the dbine-test-* containers." >&2
  exit 2
fi
cd "$(dirname "$0")/../.."

# start <name> <docker run args…>
start() {
  local name=dbine-test-ci-$1
  shift
  docker run -d --name "$name" "$@" >/dev/null
  echo "started $name"
}

# ready <label> <command…>: waits up to 6 minutes for the command to succeed.
ready() {
  local label=$1
  shift
  for _ in $(seq 1 180); do
    if "$@" >/dev/null 2>&1; then
      echo "$label is ready"
      return 0
    fi
    sleep 2
  done
  echo "$label didn't start in time"
  docker ps -a --filter name=dbine-test- --format '{{.Names}}\t{{.Status}}'
  return 1
}

# resp_ping <port>: a Redis-protocol server answers PING there.
resp_ping() { printf 'PING\r\n' | nc -w 2 localhost "$1" | grep -q PONG; }

# The TLS servers of scripts/tls-test-servers.sh, with the CA's certificate and self-signed.
tls_servers() {
  scripts/tls-test-servers.sh up "$@"
  CERT=selfsigned scripts/tls-test-servers.sh up "$@"
}

run_tests() {
  cargo test -p "dbine-driver-$1" --tests --no-fail-fast -- --ignored --test-threads=1 \
    --skip cloud_auth_tests::live_ --skip entra::tests::live_
}

TLS_PW='Dbine-Tls-2026'

case $engine in
  postgres)
    start postgres -p 25010:5432 -e POSTGRES_PASSWORD=pw postgres:16 \
      -c shared_preload_libraries=pg_stat_statements
    start cockroach -p 26014:26257 cockroachdb/cockroach:latest start-single-node --insecure
    tls_servers postgres
    ready postgres docker exec dbine-test-ci-postgres pg_isready -U postgres
    ready cockroach docker exec dbine-test-ci-cockroach ./cockroach sql --insecure -e 'SELECT 1'
    ready postgres-tls docker exec dbine-test-tls-postgres pg_isready -U postgres
    ready postgres-tls-ss docker exec dbine-test-tls-ss-postgres pg_isready -U postgres
    export DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres
    export DBINE_TEST_COCKROACH_URL=postgres://root@localhost:26014/defaultdb
    export DBINE_TEST_COCKROACHDB_URL=postgres://root@localhost:26014/defaultdb
    run_tests postgres
    ;;
  mysql)
    start mysql -p 25011:3306 -e MYSQL_ROOT_PASSWORD=pw mysql:8
    start mariadb -p 25012:3306 -e MARIADB_ROOT_PASSWORD=pw mariadb:11
    start mariadb-notls -p 26600:3306 -e MARIADB_ROOT_PASSWORD=pw mariadb:11 --skip-ssl
    tls_servers mysql mariadb
    ready mysql docker exec dbine-test-ci-mysql mysqladmin ping -h 127.0.0.1 -ppw --silent
    ready mariadb docker exec dbine-test-ci-mariadb healthcheck.sh --connect --innodb_initialized
    ready mariadb-notls docker exec dbine-test-ci-mariadb-notls healthcheck.sh --connect --innodb_initialized
    for n in tls-mysql tls-ss-mysql; do
      ready "$n" docker exec "dbine-test-$n" mysqladmin ping -h 127.0.0.1 "-p$TLS_PW" --silent
    done
    for n in tls-mariadb tls-ss-mariadb; do
      ready "$n" docker exec "dbine-test-$n" healthcheck.sh --connect --innodb_initialized
    done
    export DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011
    export DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012
    run_tests mysql
    ;;
  sqlserver)
    # The Agent on: the scheduler, the jobs and the lineage of jobs need it.
    start sqlserver -p 25013:1433 -e ACCEPT_EULA=Y -e 'MSSQL_SA_PASSWORD=Pw_12345!' \
      -e MSSQL_AGENT_ENABLED=true mcr.microsoft.com/mssql/server:2022-latest
    tls_servers sqlserver
    ready sqlserver docker exec dbine-test-ci-sqlserver /opt/mssql-tools18/bin/sqlcmd -C \
      -S localhost -U sa -P 'Pw_12345!' -Q 'SELECT 1'
    for n in tls-sqlserver tls-ss-sqlserver; do
      ready "$n" docker exec "dbine-test-$n" /opt/mssql-tools18/bin/sqlcmd -C \
        -S localhost -U sa -P "$TLS_PW" -Q 'SELECT 1'
    done
    export 'DBINE_TEST_SQLSERVER_URL=mssql://sa:Pw_12345!@localhost:25013'
    export 'DBINE_TEST_SQLSERVER_AGENT_URL=mssql://sa:Pw_12345!@localhost:25013'
    run_tests sqlserver
    ;;
  mongodb)
    start mongodb -p 25201:27017 -e MONGO_INITDB_ROOT_USERNAME=root \
      -e MONGO_INITDB_ROOT_PASSWORD=secret mongo:7
    start ferretdb -p 25203:27017 -e POSTGRES_USER=root -e POSTGRES_PASSWORD=secret \
      ghcr.io/ferretdb/ferretdb-eval:2
    ready mongodb docker exec dbine-test-ci-mongodb mongosh --quiet -u root -p secret \
      --eval 'db.runCommand({ ping: 1 })'
    ready ferretdb docker exec dbine-test-ci-mongodb mongosh --quiet \
      'mongodb://root:secret@172.17.0.1:25203/' --eval 'db.runCommand({ ping: 1 })'
    export 'DBINE_TEST_MONGODB_URL=mongodb://root:secret@localhost:25201/?authSource=admin'
    export DBINE_TEST_FERRETDB_URL=mongodb://root:secret@localhost:25203/
    run_tests mongodb
    ;;
  redis)
    # Redis 7 and its family: 6.2 (no COMMAND DOCS), 8 (query engine, vector sets), Valkey, Valkey
    # with search, Dragonfly.
    start redis -p 25400:6379 redis:7
    start redis6 -p 25406:6379 redis:6.2
    start redis8 -p 27203:6379 redis:8
    start valkey -p 25401:6379 valkey/valkey:latest
    start valkey-search -p 27204:6379 valkey/valkey-bundle:latest
    start dragonfly -p 25407:6379 docker.dragonflydb.io/dragonflydb/dragonfly:latest \
      --proactor_threads=1 --maxmemory=512mb
    for p in 25400 25406 27203 25401 27204 25407; do ready "redis-family:$p" resp_ping "$p"; done
    export DBINE_TEST_REDIS_URL=redis://localhost:25400
    export DBINE_TEST_REDIS6_URL=redis://localhost:25406
    export DBINE_TEST_REDIS8_URL=redis://localhost:27203
    export DBINE_TEST_VALKEY_URL=redis://localhost:25401
    export DBINE_TEST_VALKEY_SEARCH_URL=redis://localhost:27204
    export DBINE_TEST_DRAGONFLY_URL=redis://localhost:25407
    run_tests redis
    ;;
  oracle)
    start oracle -p 25601:1521 -e ORACLE_PASSWORD=Secret123 -e APP_USER=dbine \
      -e APP_USER_PASSWORD=dbine gvenzl/oracle-free:23-slim
    ready oracle docker exec dbine-test-ci-oracle healthcheck.sh
    # The vector memory pool (HNSW indexes, tests/vectors.rs) takes a restart; the Data Pump grants
    # (tests/backup.rs) bring CREATE USER and DROP USER too, which tests/vectors.rs uses.
    docker exec -i dbine-test-ci-oracle sqlplus -s / as sysdba <<'SQL'
ALTER SYSTEM SET vector_memory_size = 128M SCOPE = SPFILE;
SHUTDOWN IMMEDIATE
STARTUP
ALTER PLUGGABLE DATABASE ALL OPEN;
WHENEVER SQLERROR EXIT FAILURE
ALTER SESSION SET CONTAINER = FREEPDB1;
GRANT READ, WRITE ON DIRECTORY DATA_PUMP_DIR TO dbine;
GRANT DATAPUMP_EXP_FULL_DATABASE, DATAPUMP_IMP_FULL_DATABASE TO dbine;
SQL
    ready oracle docker exec dbine-test-ci-oracle healthcheck.sh
    export DBINE_TEST_ORACLE_URL=oracle://dbine:dbine@localhost:25601/FREEPDB1
    export DBINE_TEST_ORACLE_ADMIN_URL=oracle://system:Secret123@localhost:25601/FREEPDB1
    export DBINE_TEST_ORACLE_SYSDBA_URL=oracle://sys:Secret123@localhost:25601/FREE
    run_tests oracle
    ;;
  elasticsearch)
    # path.repo: the snapshot tests run on these same servers.
    start elasticsearch -p 25520:9200 -e discovery.type=single-node -e xpack.security.enabled=false \
      -e path.repo=/tmp/snaps -e 'ES_JAVA_OPTS=-Xms512m -Xmx512m' \
      docker.elastic.co/elasticsearch/elasticsearch:8.15.3
    start opensearch -p 25521:9200 -e discovery.type=single-node -e DISABLE_SECURITY_PLUGIN=true \
      -e DISABLE_INSTALL_DEMO_CONFIG=true -e path.repo=/tmp/snaps \
      -e 'OPENSEARCH_JAVA_OPTS=-Xms512m -Xmx512m' opensearchproject/opensearch:2.17.1
    ready elasticsearch curl -sf 'http://localhost:25520/_cluster/health?wait_for_status=yellow'
    ready opensearch curl -sf 'http://localhost:25521/_cluster/health?wait_for_status=yellow'
    export DBINE_TEST_ELASTICSEARCH_URL=http://localhost:25520
    export DBINE_TEST_OPENSEARCH_URL=http://localhost:25521
    export DBINE_TEST_ES_BACKUP_URL=http://localhost:25520
    export DBINE_TEST_OS_BACKUP_URL=http://localhost:25521
    run_tests elasticsearch
    ;;
  neo4j)
    # Only the suite that needs this one server: the rest also take Memgraph, TLS or Enterprise.
    start neo4j -p 17687:7687 -e NEO4J_AUTH=neo4j/dbine-test-pass neo4j:5
    ready neo4j docker exec dbine-test-ci-neo4j cypher-shell -u neo4j -p dbine-test-pass 'RETURN 1'
    export DBINE_TEST_NEO4J_URL=neo4j:dbine-test-pass@localhost:17687
    cargo test -p dbine-driver-neo4j --test hostile_names -- --ignored
    # The ids a migration reads with a label's properties (Neo4j's half of tests/transfer.rs's).
    cargo test -p dbine-driver-neo4j --test transfer -- --ignored --exact transfer_ids_neo4j
    ;;
  qdrant)
    # One server without a key and one with an API key and a read-only key
    # (crates/drivers/qdrant/tests/integration.rs, `the_api_key`).
    start qdrant -p 25061:6333 qdrant/qdrant:latest
    start qdrant-key -p 25063:6333 -e QDRANT__SERVICE__API_KEY=test-key-123 \
      -e QDRANT__SERVICE__READ_ONLY_API_KEY=read-key-456 qdrant/qdrant:latest
    ready qdrant curl -sf http://localhost:25061/readyz
    ready qdrant-key curl -sf http://localhost:25063/readyz
    export DBINE_TEST_QDRANT_URL=http://localhost:25061
    export DBINE_TEST_QDRANT_KEY_URL=http://localhost:25063
    run_tests qdrant
    ;;
  helixdb)
    # In memory, no key (a local server asks for none): every test makes its own dbine_it_* /
    # dbine_op_* labels and drops their elements and indexes (crates/drivers/helixdb/tests/*.rs).
    start helixdb -p 25096:8080 ghcr.io/helixdb/helixdb:latest
    ready helixdb curl -sf http://localhost:25096/readyz
    export DBINE_TEST_HELIXDB_URL=http://localhost:25096
    run_tests helixdb
    ;;
  chroma)
    # One server without a key, and one behind nginx that asks for a token, as Chroma Cloud asks
    # for its key: Chroma's own server checks none (crates/drivers/chroma/tests/integration.rs,
    # `the_token`, whose header has this setup).
    start chroma -p 25064:8000 chromadb/chroma:latest
    start chroma-key -p 25069:8080 chromadb/chroma:latest
    conf=$(mktemp)
    cat >"$conf" <<'EOF'
events {}
http {
  map $http_authorization $bearer_ok { "Bearer test-token-123" 1; default 0; }
  map $http_x_chroma_token $xtoken_ok { "test-token-123" 1; default 0; }
  server {
    listen 8080;
    location / {
      set $ok "${bearer_ok}${xtoken_ok}";
      if ($ok = "00") {
        add_header Content-Type application/json always;
        return 401 '{"error":"AuthError","message":"Unauthorized"}';
      }
      proxy_pass http://127.0.0.1:8000;
    }
  }
}
EOF
    chmod 644 "$conf"
    start chroma-key-proxy --network container:dbine-test-ci-chroma-key \
      -v "$conf:/etc/nginx/nginx.conf:ro" nginx:alpine
    ready chroma curl -sf http://localhost:25064/api/v2/heartbeat
    ready chroma-key curl -sf -H 'X-Chroma-Token: test-token-123' http://localhost:25069/api/v2/heartbeat
    export DBINE_TEST_CHROMA_URL=http://localhost:25064
    export DBINE_TEST_CHROMA_KEY_URL=http://localhost:25069
    run_tests chroma
    ;;
  pinecone)
    # Pinecone Local, the emulator (the real service needs an account): its control plane on 25076
    # and each index it makes on one of the next ports (it holds as many indexes as ports are
    # published). It speaks the API up to 2025-01, so the requests the driver writes for 2026-04 and
    # for 2026-07 (document indexes) are also checked against Pinecone's own OpenAPI specs, served by
    # Prism (crates/drivers/pinecone/tests/spec.rs).
    start pinecone -e PORT=25076 -e PINECONE_HOST=127.0.0.1 -p 25076-25079:25076-25079 \
      ghcr.io/pinecone-io/pinecone-local:latest
    git clone --depth 1 https://github.com/pinecone-io/pinecone-api.git /tmp/pinecone-api
    prism() {
      start "prism-$1" -p "$2:4010" -v /tmp/pinecone-api:/specs:ro stoplight/prism:5.14.3 \
        mock -h 0.0.0.0 -p 4010 "/specs/$3.oas.yaml"
    }
    prism control 25088 2026-04/db_control_2026-04
    prism data 25089 2026-04/db_data_2026-04
    prism control07 25090 2026-07/db_control_2026-07
    prism data07 25091 2026-07/db_data_2026-07
    ready pinecone curl -sf -H 'Api-Key: test-key' http://localhost:25076/indexes
    for p in 25088 25089 25090 25091; do ready "prism:$p" curl -s -o /dev/null "http://localhost:$p/"; done
    export DBINE_TEST_PINECONE_URL=http://localhost:25076
    export DBINE_TEST_PINECONE_SPEC_CONTROL=http://localhost:25088
    export DBINE_TEST_PINECONE_SPEC_DATA=http://localhost:25089
    export DBINE_TEST_PINECONE_SPEC07_CONTROL=http://localhost:25090
    export DBINE_TEST_PINECONE_SPEC07_DATA=http://localhost:25091
    run_tests pinecone
    ;;
  milvus)
    # The latest stable 2.6 (`latest` is a 3.0 nightly), standalone with its embedded etcd: one
    # server without authentication, with its management port, and one with it (user root,
    # password Milvus) (crates/drivers/milvus/tests/integration.rs and operations.rs).
    milvus=(--security-opt seccomp:unconfined -e ETCD_USE_EMBED=true
      -e ETCD_DATA_DIR=/var/lib/milvus/etcd -e COMMON_STORAGETYPE=local -e DEPLOY_MODE=STANDALONE)
    start milvus -p 25065:19530 -p 25066:9091 "${milvus[@]}" \
      milvusdb/milvus:v2.6.27 milvus run standalone
    start milvus-key -p 25070:19530 "${milvus[@]}" -e COMMON_SECURITY_AUTHORIZATIONENABLED=true \
      milvusdb/milvus:v2.6.27 milvus run standalone
    ready milvus curl -sf http://localhost:25066/healthz
    ready milvus-key bash -c "curl -sf -X POST -H 'Content-Type: application/json' \
      -H 'Authorization: Bearer root:Milvus' -d '{}' \
      http://localhost:25070/v2/vectordb/collections/list | grep -q '\"code\":0'"
    export DBINE_TEST_MILVUS_URL=http://localhost:25065
    export DBINE_TEST_MILVUS_ADMIN=http://localhost:25066
    export DBINE_TEST_MILVUS_KEY_URL=http://localhost:25070
    run_tests milvus
    ;;
  ahnlich)
    # One server without authentication, one with a user and its key, which Ahnlich serves
    # only over TLS (crates/drivers/ahnlich/tests/auth.rs): a throwaway self-signed certificate
    # for localhost and 127.0.0.1, and an auth file with the key's SHA-256, made here.
    certs=$(mktemp -d)
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=localhost \
      -keyout "$certs/server.key" -out "$certs/server.crt" \
      -addext basicConstraints=critical,CA:FALSE \
      -addext keyUsage=critical,digitalSignature,keyEncipherment \
      -addext extendedKeyUsage=serverAuth \
      -addext subjectAltName=DNS:localhost,IP:127.0.0.1 2>/dev/null
    printf '[users]\nana = "%s"\n\n[security]\nmin_key_length = 16\n' \
      "$(printf %s dbine-test-key-123456 | sha256sum | cut -d' ' -f1)" >"$certs/auth.toml"
    chmod 755 "$certs"
    chmod 644 "$certs"/*
    start ahnlich -p 25080:1369 ghcr.io/deven96/ahnlich-db:latest \
      "ahnlich-db run --host 0.0.0.0 --port 1369"
    start ahnlich-key -p 25085:1369 -v "$certs:/certs:ro" ghcr.io/deven96/ahnlich-db:latest \
      "ahnlich-db run --host 0.0.0.0 --port 1369 --enable-auth --auth-config /certs/auth.toml --tls-cert /certs/server.crt --tls-key /certs/server.key"
    # The AI proxy, with its own DB behind it and only the model the tests use
    # (all-minilm-l6-v2, about 90 MB, downloaded when it starts).
    docker network create dbine-test-ci-ahnlich >/dev/null
    start ahnlich-ai-db --network dbine-test-ci-ahnlich ghcr.io/deven96/ahnlich-db:latest \
      "ahnlich-db run --host 0.0.0.0 --port 1369"
    start ahnlich-ai --network dbine-test-ci-ahnlich -p 25081:1370 ghcr.io/deven96/ahnlich-ai:latest \
      "ahnlich-ai run --host 0.0.0.0 --port 1370 --db-host dbine-test-ci-ahnlich-ai-db --supported-models all-minilm-l6-v2"
    ready ahnlich nc -z 127.0.0.1 25080
    ready ahnlich-key nc -z 127.0.0.1 25085
    ready ahnlich-ai sh -c 'docker logs dbine-test-ci-ahnlich-ai 2>&1 | grep -q "Authentication disabled for AI server" && nc -z 127.0.0.1 25081'
    export DBINE_TEST_AHNLICH_AI_URL=127.0.0.1:25081
    export DBINE_TEST_AHNLICH_URL=127.0.0.1:25080
    export DBINE_TEST_AHNLICH_KEY_URL=127.0.0.1:25085
    export DBINE_TEST_AHNLICH_KEY_CA=$certs/server.crt
    run_tests ahnlich
    ;;
  weaviate)
    # One server with anonymous access, the backup-filesystem module and Prometheus on its own port,
    # and one with API keys and RBAC, both with their gRPC port, which the driver reads through
    # (crates/drivers/weaviate/tests/integration.rs and operations.rs). The backup test empties its
    # backups from the first one's folder. Then the suite again against a server with GraphQL off
    # (DISABLE_GRAPHQL, as new Weaviate Cloud clusters come): every read must go over gRPC.
    weaviate_anonymous() {
      start "$1" -p "$2:8080" -p "$3:50051" -p "$4:2112" "${@:5}" \
        -e AUTHENTICATION_ANONYMOUS_ACCESS_ENABLED=true -e DEFAULT_VECTORIZER_MODULE=none \
        -e PERSISTENCE_DATA_PATH=/var/lib/weaviate -e ENABLE_MODULES=backup-filesystem \
        -e BACKUP_FILESYSTEM_PATH=/tmp/backups -e CLUSTER_HOSTNAME=node1 \
        -e PROMETHEUS_MONITORING_ENABLED=true cr.weaviate.io/semitechnologies/weaviate:latest
    }
    weaviate_anonymous weaviate 25067 25068 25075
    start weaviate-key -p 25074:8080 -p 25092:50051 \
      -e AUTHENTICATION_ANONYMOUS_ACCESS_ENABLED=false -e AUTHENTICATION_APIKEY_ENABLED=true \
      -e AUTHENTICATION_APIKEY_ALLOWED_KEYS=admin-key-123,read-key-456 \
      -e AUTHENTICATION_APIKEY_USERS=admin,reader -e AUTHORIZATION_RBAC_ENABLED=true \
      -e AUTHORIZATION_RBAC_ROOT_USERS=admin -e DEFAULT_VECTORIZER_MODULE=none \
      -e PERSISTENCE_DATA_PATH=/var/lib/weaviate -e CLUSTER_HOSTNAME=node1 \
      cr.weaviate.io/semitechnologies/weaviate:latest
    ready weaviate curl -sf http://localhost:25067/v1/.well-known/ready
    ready weaviate-key curl -sf http://localhost:25074/v1/.well-known/ready
    export DBINE_TEST_WEAVIATE_URL=http://localhost:25067
    export DBINE_TEST_WEAVIATE_GRPC_PORT=25068
    export DBINE_TEST_WEAVIATE_KEY_URL=http://localhost:25074
    export DBINE_TEST_WEAVIATE_KEY_GRPC_PORT=25092
    export DBINE_TEST_WEAVIATE_METRICS_PORT=25075
    export DBINE_TEST_WEAVIATE_CONTAINER=dbine-test-ci-weaviate
    run_tests weaviate
    echo "Weaviate without GraphQL"
    weaviate_anonymous weaviate-nogql 25093 25094 25095 -e DISABLE_GRAPHQL=true
    ready weaviate-nogql curl -sf http://localhost:25093/v1/.well-known/ready
    test "$(curl -s -o /dev/null -w '%{http_code}' -X POST -H 'content-type: application/json' \
      -d '{"query": "{ __typename }"}' http://localhost:25093/v1/graphql)" = 422
    export DBINE_TEST_WEAVIATE_URL=http://localhost:25093
    export DBINE_TEST_WEAVIATE_GRPC_PORT=25094
    export DBINE_TEST_WEAVIATE_METRICS_PORT=25095
    export DBINE_TEST_WEAVIATE_CONTAINER=dbine-test-ci-weaviate-nogql
    run_tests weaviate
    ;;
  *)
    echo "unknown engine: $engine" >&2
    exit 2
    ;;
esac
