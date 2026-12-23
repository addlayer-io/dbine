//! `inspect.json` is a recorded `docker inspect` of running containers, cut
//! to what is read and with made-up passwords (`pw-…`).

use super::*;
use dbine_driver::FieldKind;

fn fixture() -> Vec<Container> {
    parse_inspect(include_str!("inspect.json"))
}

fn by_name() -> HashMap<String, Candidate> {
    candidates(&fixture(), None)
        .into_iter()
        .map(|c| (c.name.clone(), c))
        .collect()
}

fn cfg<'a>(all: &'a HashMap<String, Candidate>, name: &str) -> &'a ConnectionConfig {
    &all.get(name)
        .unwrap_or_else(|| panic!("{name} not offered"))
        .config
}

#[test]
fn image_references() {
    let i = Image::parse("docker.io/library/postgres:16@sha256:abc");
    assert_eq!((i.repo.as_str(), i.tag.as_str()), ("postgres", "16"));
    let i = Image::parse("registry.acme.local:5000/team/app-db:3");
    assert_eq!((i.repo.as_str(), i.tag.as_str()), ("team/app-db", "3"));
    let i = Image::parse("container-registry.oracle.com/database/free");
    assert_eq!((i.repo.as_str(), i.tag.as_str()), ("database/free", ""));
    let i = Image::parse("localhost/my-pg");
    assert_eq!(i.repo, "my-pg");
    assert_eq!(Image::parse("sha256:5f1ab0e4a9c3").repo, "");
    assert_eq!(Image::parse("6d61d267a3b9").repo, "");
    assert!(Image::parse("crate:5.9").is("=crate"));
    assert!(!Image::parse("acme/crater").is("=crate"));
}

/// The engine of every image in the recording, and the host and port.
#[test]
fn engine_per_image() {
    let all = by_name();
    let expect = [
        ("shop-db", "postgres", "localhost", 55432),
        ("pg-default", "postgres", "127.0.0.1", 5433),
        ("geo", "postgres", "localhost", 5434),
        ("metrics", "timescaledb", "localhost", 5435),
        ("bitnami-pg", "postgres", "localhost", 5436),
        ("roach", "cockroachdb", "localhost", 26257),
        ("mysql-root", "mysql", "localhost", 3306),
        ("mysql-app", "mysql", "localhost", 3307),
        ("maria", "mariadb", "localhost", 3308),
        ("mssql", "sqlserver", "localhost", 1433),
        ("ora-free", "oracle", "localhost", 1521),
        ("ora-xe", "oracle", "localhost", 1522),
        ("mongo", "mongodb", "localhost", 27017),
        ("bitnami-mongo", "mongodb", "localhost", 27018),
        ("cache", "redis", "localhost", 6379),
        ("stack", "redis", "localhost", 6380),
        ("valkey", "valkey", "localhost", 6381),
        ("ch", "clickhouse", "localhost", 8123),
        ("cass", "cassandra", "localhost", 9042),
        ("scylla", "scylladb", "localhost", 9043),
        ("es8", "elasticsearch", "127.0.0.1", 9200),
        ("es8-open", "elasticsearch", "localhost", 9201),
        ("es7", "elasticsearch", "localhost", 9202),
        ("os", "opensearch", "localhost", 9203),
        ("graph", "neo4j", "localhost", 7687),
        ("graph-open", "neo4j", "localhost", 7688),
        ("mg", "memgraph", "localhost", 7689),
        ("couch", "couchdb", "localhost", 5984),
        ("influx2", "influxdb", "localhost", 8086),
        ("influx1", "influxdb1", "localhost", 8087),
        ("influx3", "influxdb3", "localhost", 8181),
        ("db2", "db2", "localhost", 50000),
        ("vectors", "qdrant", "localhost", 6333),
        ("weav", "weaviate", "localhost", 8080),
        ("chroma", "chroma", "localhost", 8000),
        ("milvus", "milvus", "localhost", 19530),
        ("fb", "firebird", "localhost", 3050),
        ("hxe", "hana", "localhost", 39017),
        // An image nothing knows, by its port alone.
        ("custom-pg", "postgres", "localhost", 6543),
        ("by-id", "redis", "localhost", 6390),
        ("v6-only", "postgres", "::1", 5441),
    ];
    for (name, driver, host, port) in expect {
        let c = cfg(&all, name);
        assert_eq!(
            (c.driver.as_str(), c.host.as_str(), c.port),
            (driver, host, port),
            "{name}"
        );
    }
    let dynamo = cfg(&all, "dynamo");
    assert_eq!(dynamo.driver, "dynamodb");
    assert_eq!(dynamo.option("endpoint_url"), Some("http://localhost:8001"));
    assert_eq!(dynamo.option("region"), Some("us-east-1"));
    assert_eq!(all.len(), expect.len() + 1, "{:?}", all.keys());
}

/// Admin consoles, exporters, unpublished or stopped databases and UDP
/// services aren't offered.
#[test]
fn only_running_published_databases() {
    let all = by_name();
    for name in [
        "mongo-express",
        "insight",
        "pg-exporter",
        "pg-internal",
        "pg-stopped",
        "dns",
    ] {
        assert!(!all.contains_key(name), "{name} offered");
    }
}

#[test]
fn every_candidate_goes_to_the_docker_folder_by_container_name() {
    for c in by_name().values() {
        assert_eq!(c.folder, vec![FOLDER.to_string()]);
        assert_eq!(c.key, c.name);
        assert!(c.unsupported.is_none());
        assert!(c.local_tls.is_some());
    }
    assert_eq!(by_name()["geo"].source_kind, "postgis/postgis:16-3.4");
}

/// The values of the variables are the passwords: never in what is shown.
#[test]
fn passwords_only_in_the_config() {
    for c in by_name().values() {
        for shown in [&c.key, &c.name, &c.source_kind]
            .into_iter()
            .chain(&c.folder)
            .chain(&c.notes)
            .chain(&c.tags)
        {
            assert!(
                !shown.contains("pw-") && !shown.contains("key-") && !shown.contains("tok-"),
                "{shown}"
            );
        }
    }
}

type Login<'a> = (&'a str, Option<&'a str>, Option<&'a str>, &'a str);

fn login_of(c: &ConnectionConfig) -> Login<'_> {
    (
        c.driver.as_str(),
        c.username.as_deref(),
        c.password.as_deref(),
        c.database.as_str(),
    )
}

/// The user, password and database each image's variables give.
#[test]
fn credentials_per_engine() {
    let all = by_name();
    let expect: &[(&str, Login)] = &[
        (
            "shop-db",
            ("postgres", Some("shop"), Some("pw-postgres"), "orders"),
        ),
        (
            "pg-default",
            ("postgres", Some("postgres"), Some("pw-default"), "postgres"),
        ),
        (
            "metrics",
            ("timescaledb", Some("postgres"), Some("pw-ts"), "postgres"),
        ),
        (
            "bitnami-pg",
            ("postgres", Some("app"), Some("pw-bitnami"), "appdb"),
        ),
        ("roach", ("cockroachdb", Some("root"), None, "defaultdb")),
        (
            "mysql-root",
            ("mysql", Some("root"), Some("pw-mysql-root"), "shop"),
        ),
        (
            "mysql-app",
            ("mysql", Some("app"), Some("pw-mysql-app"), "appdb"),
        ),
        ("maria", ("mariadb", Some("root"), Some("pw-maria"), "")),
        ("mssql", ("sqlserver", Some("sa"), Some("pw-Mssql1!"), "")),
        ("ora-free", ("oracle", Some("scott"), Some("pw-scott"), "")),
        ("ora-xe", ("oracle", Some("system"), Some("pw-ora-xe"), "")),
        ("mongo", ("mongodb", Some("admin"), Some("pw-mongo"), "")),
        (
            "bitnami-mongo",
            ("mongodb", Some("root"), Some("pw-bitnami-mongo"), ""),
        ),
        ("cache", ("redis", None, Some("pw-redis"), "")),
        ("stack", ("redis", None, Some("pw-stack"), "")),
        ("valkey", ("valkey", None, Some("pw-valkey"), "")),
        ("ch", ("clickhouse", Some("ana"), Some("pw-ch"), "events")),
        (
            "cass",
            ("cassandra", Some("cassandra"), Some("pw-cass"), ""),
        ),
        ("scylla", ("scylladb", None, None, "")),
        (
            "es8",
            ("elasticsearch", Some("elastic"), Some("pw-elastic"), ""),
        ),
        ("es8-open", ("elasticsearch", None, None, "")),
        ("es7", ("elasticsearch", None, None, "")),
        (
            "os",
            ("opensearch", Some("admin"), Some("pw-Opensearch1!"), ""),
        ),
        ("graph", ("neo4j", Some("neo4j"), Some("pw-neo4j"), "")),
        ("graph-open", ("neo4j", None, None, "")),
        ("couch", ("couchdb", Some("admin"), Some("pw-couch"), "")),
        ("influx2", ("influxdb", None, None, "sensors")),
        (
            "influx1",
            ("influxdb1", Some("admin"), Some("pw-influx1"), "telegraf"),
        ),
        ("db2", ("db2", Some("db2inst1"), Some("pw-db2"), "testdb")),
        (
            "fb",
            (
                "firebird",
                Some("SYSDBA"),
                Some("pw-firebird"),
                "/var/lib/firebird/data/app.fdb",
            ),
        ),
        ("hxe", ("hana", Some("SYSTEM"), Some("pw-Hana1"), "HXE")),
        (
            "custom-pg",
            ("postgres", Some("postgres"), Some("pw-custom"), "postgres"),
        ),
    ];
    for (name, login) in expect {
        assert_eq!(login_of(cfg(&all, name)), *login, "{name}");
    }
    // Options the images document besides the login.
    let o = |name: &str, key: &str| cfg(&all, name).option(key).map(str::to_string);
    assert_eq!(o("ora-free", "service").as_deref(), Some("FREEPDB1"));
    assert_eq!(o("ora-xe", "service").as_deref(), Some("XEPDB1"));
    assert_eq!(o("ora-xe", "connect_by").as_deref(), Some("service_name"));
    assert_eq!(o("mongo", "auth_source").as_deref(), Some("admin"));
    assert_eq!(o("influx2", "org").as_deref(), Some("acme"));
    assert_eq!(o("influx2", "token").as_deref(), Some("tok-influx"));
    assert_eq!(o("vectors", "api_key").as_deref(), Some("key-qdrant"));
    assert_eq!(o("weav", "api_key").as_deref(), Some("key-weaviate"));
    assert_eq!(o("chroma", "api_key"), None);
}

/// More of the images' variables, one container at a time.
#[test]
fn credentials_of_other_images() {
    let one = |image: &str, env: &[(&str, &str)], args: &[&str], port: u16| {
        let c = Container {
            name: "x".into(),
            image: image.into(),
            running: true,
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            args: args.iter().map(|a| a.to_string()).collect(),
            ports: vec![Published {
                container_port: port,
                host_ip: String::new(),
                host_port: 40000,
            }],
        };
        candidates(&[c], None).pop().expect(image).config
    };
    let c = one(
        "mariadb:10.11",
        &[("MYSQL_ROOT_PASSWORD", "pw-old")],
        &[],
        3306,
    );
    assert_eq!(login_of(&c), ("mariadb", Some("root"), Some("pw-old"), ""));
    let c = one(
        "mysql:8",
        &[("MYSQL_ALLOW_EMPTY_PASSWORD", "yes")],
        &[],
        3306,
    );
    assert_eq!(login_of(&c), ("mysql", Some("root"), None, ""));
    let c = one(
        "mcr.microsoft.com/azure-sql-edge",
        &[("MSSQL_SA_PASSWORD", "pw-edge")],
        &[],
        1433,
    );
    assert_eq!(login_of(&c), ("sqlserver", Some("sa"), Some("pw-edge"), ""));
    let c = one(
        "container-registry.oracle.com/database/free:latest",
        &[("ORACLE_PWD", "pw-free")],
        &[],
        1521,
    );
    assert_eq!(c.option("service"), Some("FREEPDB1"));
    assert_eq!(c.password.as_deref(), Some("pw-free"));
    let c = one(
        "gvenzl/oracle-xe:11",
        &[("ORACLE_PASSWORD", "pw-11")],
        &[],
        1521,
    );
    assert_eq!(c.option("service"), Some("XE"));
    let c = one(
        "gvenzl/oracle-free",
        &[("ORACLE_PASSWORD", "pw"), ("ORACLE_DATABASE", "SALES")],
        &[],
        1521,
    );
    assert_eq!(c.option("service"), Some("SALES"));
    let c = one(
        "mongodb/mongodb-atlas-local",
        &[
            ("MONGODB_INITDB_ROOT_USERNAME", "u"),
            ("MONGODB_INITDB_ROOT_PASSWORD", "pw-atlas"),
        ],
        &[],
        27017,
    );
    assert_eq!(login_of(&c), ("mongodb", Some("u"), Some("pw-atlas"), ""));
    let c = one(
        "bitnami/mongodb",
        &[
            ("MONGODB_USERNAME", "app"),
            ("MONGODB_PASSWORD", "pw-app"),
            ("MONGODB_DATABASE", "shop"),
        ],
        &[],
        27017,
    );
    assert_eq!(
        login_of(&c),
        ("mongodb", Some("app"), Some("pw-app"), "shop")
    );
    assert_eq!(c.option("auth_source"), Some("shop"));
    let c = one("bitnami/redis", &[("REDIS_PASSWORD", "pw-b")], &[], 6379);
    assert_eq!(c.password.as_deref(), Some("pw-b"));
    let c = one(
        "docker.dragonflydb.io/dragonflydb/dragonfly",
        &[("DFLY_requirepass", "pw-d")],
        &[],
        6379,
    );
    assert_eq!(login_of(&c), ("dragonfly", None, Some("pw-d"), ""));
    let c = one(
        "redis:7",
        &[],
        &["sh", "-c", "redis-server --requirepass 'pw-sh'"],
        6379,
    );
    assert_eq!(c.password.as_deref(), Some("pw-sh"));
    let c = one(
        "memgraph/memgraph",
        &[("MEMGRAPH_USER", "m"), ("MEMGRAPH_PASSWORD", "pw-m")],
        &[],
        7687,
    );
    assert_eq!(login_of(&c), ("memgraph", Some("m"), Some("pw-m"), ""));
    let c = one("bitnami/neo4j", &[("NEO4J_PASSWORD", "pw-n")], &[], 7687);
    assert_eq!(login_of(&c), ("neo4j", Some("neo4j"), Some("pw-n"), ""));
    let c = one(
        "cockroachdb/cockroach",
        &[
            ("COCKROACH_USER", "ana"),
            ("COCKROACH_PASSWORD", "pw-c"),
            ("COCKROACH_DATABASE", "bank"),
        ],
        &[],
        26257,
    );
    assert_eq!(
        login_of(&c),
        ("cockroachdb", Some("ana"), Some("pw-c"), "bank")
    );
    let c = one(
        "jacobalberty/firebird:v4",
        &[("ISC_PASSWORD", "pw-isc"), ("FIREBIRD_DATABASE", "a.fdb")],
        &[],
        3050,
    );
    assert_eq!(
        login_of(&c),
        (
            "firebird",
            Some("SYSDBA"),
            Some("pw-isc"),
            "/firebird/data/a.fdb"
        )
    );
    let c = one(
        "oceanbase/oceanbase-ce:4.4",
        &[("OB_TENANT_PASSWORD", "pw-ob")],
        &[],
        2881,
    );
    assert_eq!(
        login_of(&c),
        ("oceanbase", Some("root@test"), Some("pw-ob"), "")
    );
    let c = one(
        "ghcr.io/singlestore-labs/singlestoredb-dev",
        &[("ROOT_PASSWORD", "pw-s2")],
        &[],
        3306,
    );
    assert_eq!(
        login_of(&c),
        ("singlestore", Some("root"), Some("pw-s2"), "")
    );
    let c = one("bitnami/etcd", &[("ETCD_ROOT_PASSWORD", "pw-e")], &[], 2379);
    assert_eq!(login_of(&c), ("etcd", Some("root"), Some("pw-e"), ""));
    let c = one(
        "orientdb:3.2",
        &[("ORIENTDB_ROOT_PASSWORD", "pw-o")],
        &[],
        2480,
    );
    assert_eq!(login_of(&c), ("orientdb", Some("root"), Some("pw-o"), ""));
    let c = one(
        "mimersql/mimersql_v11.0",
        &[("MIMER_SYSADM_PASSWORD", "pw-mi")],
        &[],
        1360,
    );
    assert_eq!(login_of(&c), ("mimer", Some("SYSADM"), Some("pw-mi"), ""));
    let c = one(
        "openlink/virtuoso-opensource-7",
        &[("DBA_PASSWORD", "pw-v")],
        &[],
        1111,
    );
    assert_eq!(login_of(&c), ("virtuoso", Some("dba"), Some("pw-v"), ""));
    let c = one(
        "monetdb/monetdb:latest",
        &[("MDB_DB_ADMIN_PASS", "pw-mo"), ("MDB_CREATE_DBS", "a,b")],
        &[],
        50000,
    );
    assert_eq!(
        login_of(&c),
        ("monetdb", Some("monetdb"), Some("pw-mo"), "a")
    );
    let c = one(
        "chromadb/chroma",
        &[
            (
                "CHROMA_SERVER_AUTHN_PROVIDER",
                "chromadb.auth.token_authn.TokenAuthenticationServerProvider",
            ),
            ("CHROMA_SERVER_AUTHN_CREDENTIALS", "key-chroma"),
        ],
        &[],
        8000,
    );
    assert_eq!(c.option("api_key"), Some("key-chroma"));
    let c = one("ghcr.io/tursodatabase/libsql-server:latest", &[], &[], 8080);
    assert_eq!(
        (c.driver.as_str(), c.host.as_str(), c.port),
        ("libsql", "http://localhost:40000", 0)
    );
    let c = one(
        "mcr.microsoft.com/cosmosdb/linux/azure-cosmos-emulator",
        &[],
        &[],
        8081,
    );
    assert_eq!(
        (c.driver.as_str(), c.host.as_str()),
        ("cosmosdb", "https://localhost:40000/")
    );
    let c = one("trinodb/trino", &[], &[], 8080);
    assert_eq!(login_of(&c), ("trino", Some("trino"), None, ""));
    let c = one("apacheignite/ignite3", &[], &[], 10800);
    assert_eq!(c.driver, "ignite3");
}

#[test]
fn how_each_image_encrypts() {
    let all = by_name();
    let tls = |name: &str| all[name].local_tls;
    for name in ["mssql", "es8", "os"] {
        assert_eq!(tls(name), Some(LocalTls::Unverified), "{name}");
    }
    for name in [
        "shop-db",
        "mysql-root",
        "mongo",
        "es8-open",
        "es7",
        "graph",
        "ch",
    ] {
        assert_eq!(tls(name), Some(LocalTls::Plain), "{name}");
    }
}

#[test]
fn remote_daemons() {
    assert_eq!(remote_host("unix:///var/run/docker.sock"), None);
    assert_eq!(remote_host("npipe:////./pipe/docker_engine"), None);
    assert_eq!(remote_host("tcp://127.0.0.1:2375"), None);
    assert_eq!(
        remote_host("tcp://build.local:2376").as_deref(),
        Some("build.local")
    );
    assert_eq!(
        remote_host("ssh://ops@10.0.0.5:22").as_deref(),
        Some("10.0.0.5")
    );
    assert_eq!(
        remote_host("tcp://[fd00::5]:2376").as_deref(),
        Some("fd00::5")
    );
    let all: HashMap<_, _> = candidates(&fixture(), Some("build.local"))
        .into_iter()
        .map(|c| (c.name.clone(), c))
        .collect();
    assert_eq!(all["shop-db"].config.host, "build.local");
    assert_eq!(all["pg-default"].config.host, "build.local");
}

#[test]
fn bad_json_is_no_containers() {
    assert!(parse_inspect("").is_empty());
    assert!(parse_inspect("{\"message\":\"x\"}").is_empty());
    assert!(parse_inspect("[]").is_empty());
    // A container without the parts read is skipped, not a panic.
    assert!(candidates(&parse_inspect("[{}, {\"Name\": 5}]"), None).is_empty());
}

// set_local_tls, on fields shaped like the drivers' own.

fn sslmode() -> Field {
    Field::tls_mode(
        "sslmode",
        "sslmode",
        &[
            ("disable", "disable", TlsLevel::Off),
            ("allow", "allow", TlsLevel::Optional),
            ("prefer", "prefer", TlsLevel::Optional),
            ("require", "require", TlsLevel::Unverified),
            ("verify-full", "verify-full", TlsLevel::VerifyFull),
        ],
        "verify-full",
        ["prefer", "prefer", "require", "require"],
    )
}

fn base(driver: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: driver.into(),
        ..Default::default()
    }
}

#[test]
fn tls_prefers_what_the_server_offers() {
    let fields = vec![Field::new("host", "Host", FieldKind::Text), sslmode()];
    let mut c = base("postgres");
    set_local_tls(&mut c, &fields, LocalTls::Plain);
    assert_eq!(c.option("sslmode"), Some("prefer"));
    assert_eq!(c.tls_level(&fields), Some(TlsLevel::Optional));
    assert!(!c.encrypt);
}

#[test]
fn tls_off_without_an_optional_mode() {
    let fields = vec![Field::tls_switch(
        "ssl",
        "ssl",
        TlsLevel::VerifyFull,
        TlsLevel::Off,
        true,
        ["false", "false", "true", "true"],
    )];
    let mut c = base("mariadb");
    set_local_tls(&mut c, &fields, LocalTls::Plain);
    assert_eq!(c.option("ssl"), Some("false"));
    assert_eq!(c.tls_level(&fields), Some(TlsLevel::Off));
}

#[test]
fn tls_unverified_for_self_signed_images() {
    let fields = vec![
        Field::tls_mode(
            "Encrypt",
            "Encrypt",
            &[
                ("Optional", "Optional", TlsLevel::Optional),
                ("Mandatory", "Mandatory", TlsLevel::VerifyFull),
                ("Strict", "Strict", TlsLevel::VerifyFull),
            ],
            "Mandatory",
            ["Optional", "Optional", "Mandatory", "Mandatory"],
        ),
        Field::tls_skip_verify(
            "TrustServerCertificate",
            "TrustServerCertificate",
            false,
            ["false", "true", "false", "true"],
        ),
    ];
    let mut c = base("sqlserver");
    set_local_tls(&mut c, &fields, LocalTls::Unverified);
    assert_eq!(c.option("Encrypt"), Some("Mandatory"));
    assert_eq!(c.option("TrustServerCertificate"), Some("true"));
    assert_eq!(c.tls_level(&fields), Some(TlsLevel::Unverified));
    assert!(c.encrypt && c.trust_server_certificate);

    // A verification select instead of a checkbox (Elasticsearch).
    let fields = vec![
        Field::tls_mode(
            "protocol",
            "protocol",
            &[
                ("http", "http", TlsLevel::Off),
                ("https", "https", TlsLevel::VerifyFull),
            ],
            "https",
            ["http", "http", "https", "https"],
        ),
        Field::tls_verify(
            "verification_mode",
            "verification_mode",
            &[
                ("full", "full", TlsLevel::VerifyFull),
                ("certificate", "certificate", TlsLevel::VerifyCa),
                ("none", "none", TlsLevel::Unverified),
            ],
            "full",
            ["full", "full", "full", "none"],
        ),
    ];
    let mut c = base("elasticsearch");
    set_local_tls(&mut c, &fields, LocalTls::Unverified);
    assert_eq!(c.option("protocol"), Some("https"));
    assert_eq!(c.option("verification_mode"), Some("none"));
    assert_eq!(c.tls_level(&fields), Some(TlsLevel::Unverified));
}

/// Without a way to skip the certificate check it would always fail on the
/// image's self-signed certificate: the connection goes plain instead.
#[test]
fn tls_unverified_falls_back_without_a_skip() {
    // A mode with an unverified value of its own takes it (`require`).
    let fields = vec![sslmode()];
    let mut c = base("x");
    set_local_tls(&mut c, &fields, LocalTls::Unverified);
    assert_eq!(c.option("sslmode"), Some("require"));
    assert_eq!(c.tls_level(&fields), Some(TlsLevel::Unverified));
    // One whose only TLS value verifies can't be relaxed.
    let fields = vec![Field::tls_switch(
        "tls",
        "tls",
        TlsLevel::VerifyFull,
        TlsLevel::Off,
        true,
        ["false", "false", "true", "true"],
    )];
    let mut c = base("x");
    set_local_tls(&mut c, &fields, LocalTls::Unverified);
    assert_eq!(c.option("tls"), Some("false"));
}

/// An engine that is always TLS (Cosmos DB's emulator): only the skip.
#[test]
fn tls_skip_only() {
    let fields = vec![Field::tls_skip_verify(
        "DisableServerCertificateValidation",
        "x",
        false,
        ["false", "true", "false", "true"],
    )];
    let mut c = base("cosmosdb");
    set_local_tls(&mut c, &fields, LocalTls::Unverified);
    assert_eq!(c.option("DisableServerCertificateValidation"), Some("true"));
}
