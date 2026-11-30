use super::*;
use reqwest::Url;

/// A password with every character the formats escape.
const NASTY: &str = "p;w={x}@:/% '\"q";

fn cfg(driver: &str, host: &str, port: u16, db: &str, user: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        database: db.into(),
        username: Some(user.into()),
        ..Default::default()
    }
}

fn conn_of(c: &ConnectionConfig) -> Conn {
    let info = dbine_drivers::find(&c.driver).map(|d| d.info());
    Conn::new("Ventas", c, info, "")
}

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn text(c: &Conn, format: &str, fill: &Fill) -> String {
    build(c, format, fill)
        .unwrap_or_else(|| panic!("{} has no {format}", c.driver))
        .text
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

// ---------------------------------------------------------------------------
// Escaping.

#[test]
fn escapes_per_format() {
    assert_eq!(pct("a b/@:%"), "a%20b%2F%40%3A%25");
    assert_eq!(decode(&pct(NASTY)), NASTY);
    assert_eq!(ado_val("plain"), "plain");
    assert_eq!(ado_val("a;b"), "\"a;b\"");
    assert_eq!(ado_val("a=b"), "\"a=b\"");
    assert_eq!(ado_val("say \"hi\""), "'say \"hi\"'");
    assert_eq!(ado_val("it's \"x\""), "\"it's \"\"x\"\"\"");
    assert_eq!(ado_val(" pad"), "\" pad\"");
    assert_eq!(odbc_val("plain"), "plain");
    assert_eq!(odbc_val("a;b}c"), "{a;b}}c}");
    assert_eq!(odbc_val("x@y"), "x@y");
    assert_eq!(odbc_val("a=b"), "{a=b}");
    assert_eq!(libpq_val("plain"), "plain");
    assert_eq!(libpq_val("a b'c\\"), "'a b\\'c\\\\'");
    assert_eq!(libpq_val(""), "''");
    assert_eq!(mssql_jdbc_val("a;b}"), "{a;b}}}");
    assert_eq!(prop_val("a=b:c\\ #"), "a\\=b\\:c\\\\ #");
    assert_eq!(prop_val("#x"), "\\#x");
}

// ---------------------------------------------------------------------------
// Placeholders, the mask and the values.

#[test]
fn placeholder_mask_and_password() {
    let c = conn_of(&cfg("postgres", "db.example.com", 5432, "ventas", "app"));
    let ph = text(&c, "uri", &Fill::Placeholder);
    assert_eq!(
        ph,
        "postgresql://app:${DB_PASSWORD}@db.example.com:5432/ventas"
    );
    let masked = text(&c, "uri", &Fill::Masked);
    assert!(
        masked.contains(MASK) && !masked.contains("DB_PASSWORD"),
        "{masked}"
    );
    let v = values(&[("password", NASTY)]);
    let built = build(&c, "uri", &Fill::Values(&v)).unwrap();
    assert!(built.secret);
    let url = Url::parse(&built.text).unwrap();
    assert_eq!(decode(url.password().unwrap()), NASTY);
    assert_eq!(url.username(), "app");
    assert_eq!(url.host_str(), Some("db.example.com"));
    assert_eq!(url.path(), "/ventas");
    // Without a password to put: no secret, no placeholder.
    let none = BTreeMap::new();
    let bare = build(&c, "uri", &Fill::Values(&none)).unwrap();
    assert!(!bare.secret);
    assert_eq!(bare.text, "postgresql://app@db.example.com:5432/ventas");
    let ph = build(&c, "uri", &Fill::Placeholder).unwrap();
    assert!(!ph.secret);
}

#[test]
fn saved_secret_options_never_show() {
    let mut x = cfg("postgres", "db.example.com", 5432, "ventas", "app");
    x.password = Some("hunter2-pw".into());
    for (k, v) in [
        ("password", "hunter2-opt"),
        ("token", "hunter2-tok"),
        ("ssh.password", "hunter2-ssh"),
        ("ssh.enabled", "true"),
        ("ssh.host", "bastion"),
        ("extra", "PWD=hunter2-extra"),
    ] {
        x.options.insert(k.into(), v.into());
    }
    let c = conn_of(&x);
    for fill in [Fill::Placeholder, Fill::Masked] {
        for b in build_all(&c, &fill) {
            assert!(!b.text.contains("hunter2"), "{}: {}", b.id, b.text);
        }
    }
}

#[test]
fn every_format_escapes_the_password() {
    let v = values(&[("password", NASTY)]);
    // URIs: the password parses back.
    for (driver, port, format) in [
        ("postgres", 5432, "uri"),
        ("postgres", 5432, "go"),
        ("mysql", 3306, "uri"),
        ("mysql", 3306, "node"),
        ("sqlserver", 1433, "go"),
        ("redis", 6379, "uri"),
        ("mongodb", 27017, "uri"),
        ("clickhouse", 8123, "uri"),
        ("postgres", 5432, "sqlalchemy"),
        ("mysql", 3306, "sqlalchemy"),
        ("oracle", 1521, "go"),
    ] {
        let mut x = cfg(driver, "db.example.com", port, "d", "app");
        x.options.insert("service".into(), "ORCL".into());
        let t = text(&conn_of(&x), format, &Fill::Values(&v));
        let url = Url::parse(&t).unwrap_or_else(|e| panic!("{driver} {format}: {e}: {t}"));
        assert_eq!(
            decode(url.password().unwrap_or("")),
            NASTY,
            "{driver} {format}: {t}"
        );
    }
    let pg = conn_of(&cfg("postgres", "db.example.com", 5432, "d", "app"));
    assert!(
        text(&pg, "adonet", &Fill::Values(&v)).contains(&format!("Password={};", ado_val(NASTY)))
    );
    assert!(text(&pg, "odbc", &Fill::Values(&v)).contains("PWD={p;w={x}}@:/% '\"q};"));
    assert!(text(&pg, "libpq", &Fill::Values(&v)).contains("password='p;w={x}@:/% \\'\"q'"));
    let jdbc = Url::parse(&text(&pg, "jdbc", &Fill::Values(&v))["jdbc:".len()..]).unwrap();
    assert_eq!(
        jdbc.query_pairs().find(|(k, _)| k == "password").unwrap().1,
        NASTY
    );
    let ms = conn_of(&cfg("sqlserver", "db.example.com", 1433, "d", "app"));
    assert!(text(&ms, "jdbc", &Fill::Values(&v)).contains("password={p;w={x}}@:/% '\"q}"));
    let node: Value = serde_json::from_str(&text(&ms, "node", &Fill::Values(&v))).unwrap();
    assert_eq!(node["password"], NASTY);
    // JDBC with the credentials as properties.
    let db2 = conn_of(&cfg("db2", "db.example.com", 50000, "SAMPLE", "app"));
    let t = text(&db2, "jdbc", &Fill::Values(&v));
    assert_eq!(
        t,
        format!(
            "jdbc:db2://db.example.com:50000/SAMPLE\nuser=app\npassword={}",
            prop_val(NASTY)
        )
    );
}

// ---------------------------------------------------------------------------
// TLS.

#[test]
fn ssl_mapping() {
    let mut x = cfg("postgres", "h", 5432, "d", "u");
    assert!(!text(&conn_of(&x), "uri", &Fill::Placeholder).contains("sslmode"));
    x.encrypt = true;
    let c = conn_of(&x);
    assert!(text(&c, "uri", &Fill::Placeholder).ends_with("?sslmode=verify-full"));
    assert!(text(&c, "adonet", &Fill::Placeholder).contains("SSL Mode=VerifyFull;"));
    assert!(text(&c, "sqlalchemy", &Fill::Placeholder).contains("sslmode=verify-full"));
    x.trust_server_certificate = true;
    let c = conn_of(&x);
    assert!(text(&c, "uri", &Fill::Placeholder).ends_with("?sslmode=require"));
    assert!(text(&c, "libpq", &Fill::Placeholder).contains("sslmode=require"));

    let mut m = cfg("mysql", "h", 3306, "d", "u");
    m.encrypt = true;
    let c = conn_of(&m);
    assert!(text(&c, "jdbc", &Fill::Placeholder).contains("sslMode=VERIFY_IDENTITY"));
    assert!(text(&c, "go", &Fill::Placeholder).contains("tls=true"));
    assert!(text(&c, "adonet", &Fill::Placeholder).contains("SslMode=VerifyFull"));
    m.trust_server_certificate = true;
    assert!(text(&conn_of(&m), "go", &Fill::Placeholder).contains("tls=skip-verify"));
    let mut mdb = cfg("mariadb", "h", 3306, "d", "u");
    mdb.encrypt = true;
    assert!(text(&conn_of(&mdb), "jdbc", &Fill::Placeholder)
        .starts_with("jdbc:mariadb://h:3306/d?user=u&password=${DB_PASSWORD}&sslMode=verify-full"));

    let ms = conn_of(&cfg("sqlserver", "h", 1433, "d", "u"));
    let ado = text(&ms, "adonet", &Fill::Placeholder);
    assert!(
        ado.contains("Encrypt=False;TrustServerCertificate=True;"),
        "{ado}"
    );
    let az = conn_of(&cfg("azuresql", "x.database.windows.net", 1433, "d", "u"));
    let ado = text(&az, "adonet", &Fill::Placeholder);
    assert!(
        ado.contains("Encrypt=True;") && !ado.contains("TrustServerCertificate"),
        "{ado}"
    );
    assert!(text(&az, "odbc", &Fill::Placeholder).contains("Encrypt=yes;"));
    assert!(text(&az, "go", &Fill::Placeholder).contains("encrypt=true"));
}

// ---------------------------------------------------------------------------
// Sign-in methods.

#[test]
fn sql_server_sign_in() {
    let mut x = cfg("sqlserver", "srv\\SQLEXPRESS", 1433, "d", "");
    x.options.insert("auth".into(), "windows_integrated".into());
    let c = conn_of(&x);
    let ado = text(&c, "adonet", &Fill::Placeholder);
    assert!(
        ado.starts_with("Server=srv\\SQLEXPRESS;Database=d;Integrated Security=True;"),
        "{ado}"
    );
    assert!(!ado.contains("Password"));
    assert!(text(&c, "jdbc", &Fill::Placeholder)
        .starts_with("jdbc:sqlserver://srv;instanceName=SQLEXPRESS;databaseName=d;"));
    assert!(build(&c, "sqlalchemy", &Fill::Placeholder).is_none());

    let mut sp = cfg("azuresql", "x.database.windows.net", 1433, "d", "");
    sp.options.insert("auth".into(), "entra_sp".into());
    sp.options
        .insert("client_id".into(), "11111111-2222".into());
    sp.options.insert("tenant_id".into(), "tttt".into());
    let c = conn_of(&sp);
    let v = values(&[("client_secret", "s;cret")]);
    let ado = text(&c, "adonet", &Fill::Values(&v));
    assert!(ado.contains("Authentication=Active Directory Service Principal;User ID=11111111-2222;Password=\"s;cret\";"), "{ado}");
    assert!(text(&c, "odbc", &Fill::Placeholder).contains(
        "Authentication=ActiveDirectoryServicePrincipal;UID=11111111-2222;PWD=${DB_CLIENT_SECRET};"
    ));
    let node: Value = serde_json::from_str(&text(&c, "node", &Fill::Values(&v))).unwrap();
    assert_eq!(node["authentication"]["options"]["clientSecret"], "s;cret");
    assert!(text(&c, "go", &Fill::Placeholder).contains("fedauth=ActiveDirectoryServicePrincipal"));
}

#[test]
fn iam_token_is_never_a_password() {
    let mut x = cfg("postgres", "x.rds.amazonaws.com", 5432, "d", "app");
    x.options.insert("auth".into(), "aws_iam".into());
    let c = conn_of(&x);
    assert!(c.iam);
    let v = values(&[("password", "not-this")]);
    for b in build_all(&c, &Fill::Values(&v)) {
        assert!(!b.text.contains("not-this"), "{}: {}", b.id, b.text);
    }
    assert!(text(&c, "uri", &Fill::Values(&v)).contains("${DB_IAM_TOKEN}"));
    let dsql = conn_of(&cfg("dsql", "abc.dsql.us-east-1.on.aws", 0, "", ""));
    assert_eq!(text(&dsql, "uri", &Fill::Placeholder), "postgresql://admin:${DB_IAM_TOKEN}@abc.dsql.us-east-1.on.aws:5432/postgres?sslmode=verify-full");
}

// ---------------------------------------------------------------------------
// Tunnels: the string points to the database server.

#[test]
fn tunnel_uses_the_real_host() {
    let mut x = cfg("mysql", "db.internal", 3306, "d", "u");
    x.options.insert("ssh.enabled".into(), "true".into());
    x.options
        .insert("ssh.host".into(), "bastion.example.com".into());
    let c = conn_of(&x);
    for b in build_all(&c, &Fill::Placeholder) {
        assert!(
            b.text.contains("db.internal")
                && !b.text.contains("bastion")
                && !b.text.contains("127.0.0.1"),
            "{}: {}",
            b.id,
            b.text
        );
    }
}

// ---------------------------------------------------------------------------
// Samples.

#[test]
fn samples() {
    let ph = &Fill::Placeholder;
    let pg = conn_of(&cfg("postgres", "h", 5432, "d", "u"));
    assert_eq!(
        text(&pg, "libpq", ph),
        "host=h port=5432 dbname=d user=u password=${DB_PASSWORD}"
    );
    assert_eq!(
        text(&pg, "adonet", ph),
        "Host=h;Port=5432;Database=d;Username=u;Password=${DB_PASSWORD};"
    );
    assert_eq!(
        text(&pg, "jdbc", ph),
        "jdbc:postgresql://h:5432/d?user=u&password=${DB_PASSWORD}"
    );
    assert_eq!(
        text(&pg, "sqlalchemy", ph),
        "postgresql+psycopg://u:${DB_PASSWORD}@h:5432/d"
    );
    assert_eq!(
        text(&pg, "odbc", ph),
        "DRIVER={PostgreSQL Unicode};SERVER=h;PORT=5432;DATABASE=d;UID=u;PWD=${DB_PASSWORD};"
    );
    let rs = conn_of(&cfg("redshift", "r.example.com", 0, "dev", "u"));
    assert!(text(&rs, "jdbc", ph).starts_with("jdbc:redshift://r.example.com:5439/dev?"));

    let my = conn_of(&cfg("mysql", "h", 3306, "d", "u"));
    assert_eq!(
        text(&my, "go", ph),
        "u:${DB_PASSWORD}@tcp(h:3306)/d?parseTime=true"
    );
    // A database name can't redirect the DSN (and its password) to another address.
    let evil = conn_of(&cfg("mysql", "h", 3306, "x)@tcp(evil:3306)/d?a", "u"));
    assert_eq!(
        text(&evil, "go", ph),
        "u:${DB_PASSWORD}@tcp(h:3306)/x%29%40tcp%28evil%3A3306%29%2Fd%3Fa?parseTime=true"
    );
    assert_eq!(
        text(&my, "adonet", ph),
        "Server=h;Port=3306;Database=d;User ID=u;Password=${DB_PASSWORD};"
    );

    let ms = conn_of(&cfg("sqlserver", "h", 1433, "d", "sa"));
    assert_eq!(text(&ms, "adonet", ph), "Server=tcp:h,1433;Database=d;User ID=sa;Password=${DB_PASSWORD};Encrypt=False;TrustServerCertificate=True;");
    assert_eq!(
        text(&ms, "go", ph),
        "sqlserver://sa:${DB_PASSWORD}@h:1433?database=d&encrypt=disable"
    );
    assert_eq!(
        text(&ms, "sqlalchemy", ph),
        "mssql+pymssql://sa:${DB_PASSWORD}@h:1433/d"
    );

    let mut ora = cfg("oracle", "h", 1521, "", "scott");
    ora.options.insert("service".into(), "FREEPDB1".into());
    let ora = conn_of(&ora);
    assert_eq!(text(&ora, "easyconnect", ph), "h:1521/FREEPDB1");
    assert_eq!(
        text(&ora, "jdbc", ph),
        "jdbc:oracle:thin:@//h:1521/FREEPDB1\nuser=scott\npassword=${DB_PASSWORD}"
    );
    assert_eq!(
        text(&ora, "oracledb", ph),
        "scott/${DB_PASSWORD}@h:1521/FREEPDB1"
    );
    let v = values(&[("password", "a/b")]);
    assert_eq!(
        text(&ora, "oracledb", &Fill::Values(&v)),
        "scott/\"a/b\"@h:1521/FREEPDB1"
    );
    assert_eq!(
        text(&ora, "adonet", ph),
        "User Id=scott;Password=${DB_PASSWORD};Data Source=h:1521/FREEPDB1;"
    );

    let lite = conn_of(&cfg("sqlite", "/data/my db.sqlite", 0, "", ""));
    assert_eq!(text(&lite, "uri", ph), "file:/data/my%20db.sqlite");
    assert_eq!(text(&lite, "adonet", ph), "Data Source=/data/my db.sqlite;");
    assert_eq!(
        text(&lite, "sqlalchemy", ph),
        "sqlite:////data/my db.sqlite"
    );

    let mut mongo = cfg("mongodb", "m1.example.com", 27017, "app", "u");
    mongo.options.insert("auth_source".into(), "admin".into());
    mongo.encrypt = true;
    let mongo = conn_of(&mongo);
    assert_eq!(
        text(&mongo, "uri", ph),
        "mongodb://u:${DB_PASSWORD}@m1.example.com:27017/app?authSource=admin&tls=true"
    );
    let srv = conn_of(&cfg(
        "mongodb",
        "mongodb+srv://cluster0.abc.mongodb.net/?retryWrites=true",
        0,
        "app",
        "u",
    ));
    // The host's own options are left out (they may hold credentials).
    assert_eq!(
        text(&srv, "uri", ph),
        "mongodb+srv://u:${DB_PASSWORD}@cluster0.abc.mongodb.net/app"
    );
    let saved = values(&[("connection_string", "mongodb://x:y@z/")]);
    assert_eq!(text(&srv, "uri", &Fill::Values(&saved)), "mongodb://x:y@z/");

    let mut redis = cfg("redis", "r", 6380, "2", "");
    redis.encrypt = true;
    assert_eq!(
        text(&conn_of(&redis), "uri", ph),
        "rediss://:${DB_PASSWORD}@r:6380/2"
    );

    let mut sf = cfg("snowflake", "", 0, "DB", "u");
    sf.options.insert("account".into(), "xy12345".into());
    sf.options.insert("warehouse".into(), "WH".into());
    let sf = conn_of(&sf);
    assert_eq!(text(&sf, "go", ph), "u:${DB_TOKEN}@xy12345/DB?warehouse=WH");
    assert!(text(&sf, "jdbc", ph).starts_with("jdbc:snowflake://xy12345.snowflakecomputing.com/?db=DB&warehouse=WH\nuser=u\npassword=${DB_TOKEN}"));

    let ch = conn_of(&cfg("clickhouse", "c", 0, "default", "u"));
    assert_eq!(
        text(&ch, "uri", ph),
        "http://u:${DB_PASSWORD}@c:8123/?database=default"
    );

    let cos = conn_of(&cfg(
        "cosmosdb",
        "https://acct.documents.azure.com:443/",
        0,
        "db",
        "",
    ));
    assert_eq!(
        text(&cos, "azure", ph),
        "AccountEndpoint=https://acct.documents.azure.com:443/;AccountKey=${DB_ACCOUNT_KEY};"
    );

    let mut odbc = cfg("odbc", "", 0, "", "u");
    odbc.options.insert("dsn".into(), "Sales DSN".into());
    assert_eq!(
        text(&conn_of(&odbc), "odbc", ph),
        "DSN=Sales DSN;UID=u;PWD=${DB_PASSWORD};"
    );
    let raw = conn_of(&cfg("odbc", "", 0, "", ""));
    assert_eq!(text(&raw, "odbc", ph), "${DB_CONNECTION_STRING}");
    assert_eq!(
        text(
            &raw,
            "odbc",
            &Fill::Values(&values(&[("connection_string", "Driver={X};PWD=1;")]))
        ),
        "Driver={X};PWD=1;"
    );
}

/// Every engine gets at least one format, and docs/connection-strings.md
/// lists each one by name.
#[test]
fn every_engine_has_a_format_and_is_documented() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/connection-strings.md"
    ))
    .unwrap();
    let doc = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut missing = Vec::new();
    let mut undocumented = Vec::new();
    for info in dbine_drivers::infos() {
        let mut x = cfg(info.id, "db.example.com", 0, "d", "u");
        for (k, v) in [
            ("account", "acct"),
            ("project_id", "p"),
            ("instance", "i"),
            ("service", "S"),
            ("odbc_driver", "Some Driver"),
            ("dsn", "D"),
            ("region", "us-east-1"),
            ("warehouse", "w"),
        ] {
            x.options.insert(k.into(), v.into());
        }
        let c = conn_of(&x);
        if build_all(&c, &Fill::Placeholder).is_empty() {
            missing.push(info.id);
        }
        if !doc.contains(&format!("| {} |", info.name)) {
            undocumented.push(info.name);
        }
    }
    assert!(missing.is_empty(), "engines without a format: {missing:?}");
    assert!(
        undocumented.is_empty(),
        "engines not in docs/connection-strings.md: {undocumented:?}"
    );
}

#[test]
fn helixdb_python_and_node() {
    let mut x = cfg("helixdb", "https://gw.example.com", 0, "", "");
    x.options.insert("api_key".into(), "hx-secret".into());
    x.options.insert("database_id".into(), "db-1".into());
    let c = conn_of(&x);
    assert_eq!(
        text(&c, "uri", &Fill::Placeholder),
        "https://gw.example.com"
    );
    assert_eq!(
        text(&c, "helixdb_py", &Fill::Placeholder),
        "Client(\"https://gw.example.com\").with_api_key(\"${DB_API_KEY}\")"
    );
    assert_eq!(
        text(&c, "node", &Fill::Placeholder),
        "Client.server(\"https://gw.example.com\").withApiKey(\"${DB_API_KEY}\").withDatabaseId(\"db-1\")"
    );
    for fill in [Fill::Placeholder, Fill::Masked] {
        for b in build_all(&c, &fill) {
            assert!(!b.text.contains("hx-secret"), "{}: {}", b.id, b.text);
        }
    }
    // A local server, on its port; without a database id.
    let local = conn_of(&cfg("helixdb", "http://localhost", 6969, "", ""));
    assert!(text(&local, "helixdb_py", &Fill::Placeholder)
        .starts_with("Client(\"http://localhost:6969\")"));
    assert!(!text(&local, "node", &Fill::Placeholder).contains("withDatabaseId"));
}

#[test]
fn pinecone_control_plane_python_and_node() {
    let mut x = cfg("pinecone", "", 0, "", "");
    x.options.insert("api_key".into(), "pcsk-secret".into());
    let c = conn_of(&x);
    // api.pinecone.io by default: the clients need only the key.
    assert_eq!(
        text(&c, "uri", &Fill::Placeholder),
        "https://api.pinecone.io"
    );
    assert_eq!(
        text(&c, "pinecone", &Fill::Placeholder),
        "Pinecone(api_key=\"${DB_API_KEY}\")"
    );
    let node: Value = serde_json::from_str(&text(&c, "node", &Fill::Placeholder)).unwrap();
    assert_eq!(node, json!({"apiKey": "${DB_API_KEY}"}));
    for fill in [Fill::Placeholder, Fill::Masked] {
        for b in build_all(&c, &fill) {
            assert!(!b.text.contains("pcsk-secret"), "{}: {}", b.id, b.text);
        }
    }
    // Pinecone Local: its control plane goes to the clients too.
    let mut local = cfg("pinecone", "http://localhost:5080", 0, "", "");
    local.options.insert("api_key".into(), "k".into());
    let c = conn_of(&local);
    assert_eq!(text(&c, "uri", &Fill::Placeholder), "http://localhost:5080");
    assert_eq!(
        text(&c, "pinecone", &Fill::Placeholder),
        "Pinecone(api_key=\"${DB_API_KEY}\", host=\"http://localhost:5080\")"
    );
    let node: Value = serde_json::from_str(&text(&c, "node", &Fill::Placeholder)).unwrap();
    assert_eq!(node["controllerHostUrl"], json!("http://localhost:5080"));
}

#[test]
fn power_bi_xmla_rest_and_python() {
    let mut x = cfg("powerbi", "", 0, "Finanzas › Ventas; 2026", "");
    x.options.insert("auth_mode".into(), "entra_sp".into());
    x.options
        .insert("tenant".into(), "contoso.onmicrosoft.com".into());
    x.options.insert(
        "client_id".into(),
        "11111111-2222-3333-4444-555555555555".into(),
    );
    x.options
        .insert("client_secret".into(), "hunter2-secret".into());
    let c = conn_of(&x);
    assert_eq!(
        text(&c, "xmla", &Fill::Placeholder),
        "Data Source=powerbi://api.powerbi.com/v1.0/myorg/Finanzas;Initial Catalog=\"Ventas; 2026\";"
    );
    assert_eq!(
        text(&c, "rest", &Fill::Placeholder),
        "POST https://api.powerbi.com/v1.0/myorg/groups/{groupId}/datasets/{datasetId}/executeQueries\nAuthorization: Bearer ${DB_ACCESS_TOKEN}"
    );
    let py = text(&c, "python", &Fill::Placeholder);
    assert!(
        py.contains("ClientSecretCredential(\"contoso.onmicrosoft.com\", \"11111111-2222-3333-4444-555555555555\", \"${DB_CLIENT_SECRET}\")")
            && py.contains("\"https://analysis.windows.net/powerbi/api/.default\""),
        "{py}"
    );
    // The saved secret never shows; the copied value does, as a literal.
    for fill in [Fill::Placeholder, Fill::Masked] {
        for b in build_all(&c, &fill) {
            assert!(!b.text.contains("hunter2"), "{}: {}", b.id, b.text);
        }
    }
    let v = values(&[("client_secret", NASTY)]);
    let built = build(&c, "python", &Fill::Values(&v)).unwrap();
    assert!(built.secret && built.text.contains(&python::py_lit(NASTY)));
    // My workspace: no XMLA, the REST path without a group; another cloud.
    let mut me = cfg("powerbi", "", 0, "Mi área de trabajo › Personal", "");
    me.options.insert("cloud".into(), "gcc".into());
    let c = conn_of(&me);
    assert!(build(&c, "xmla", &Fill::Placeholder).is_none());
    assert!(text(&c, "rest", &Fill::Placeholder).starts_with(
        "POST https://api.powerbigov.us/v1.0/myorg/datasets/{datasetId}/executeQueries"
    ));
    assert!(text(&c, "python", &Fill::Placeholder).contains("InteractiveBrowserCredential()"));
}

#[test]
fn power_bi_service_principal_certificate_in_python() {
    let mut x = cfg("powerbi", "", 0, "Finanzas › Ventas", "");
    for (k, v) in [
        ("auth_mode", "entra_sp_cert"),
        ("tenant", "contoso.onmicrosoft.com"),
        ("client_id", "app-1"),
        ("client_certificate", "/certs/sp.pfx"),
    ] {
        x.options.insert(k.into(), v.into());
    }
    let c = conn_of(&x);
    assert!(
        text(&c, "python", &Fill::Placeholder).contains(
            "azure.identity.CertificateCredential(\"contoso.onmicrosoft.com\", \"app-1\", \"/certs/sp.pfx\", password=\"${DB_CLIENT_CERTIFICATE_PASSWORD}\")"
        )
    );
    // The password where secrets go, and none when the file has none.
    let v = values(&[("client_certificate_password", "hunter2")]);
    let built = build(&c, "python", &Fill::Values(&v)).unwrap();
    assert!(
        built.text.contains("password=\"hunter2\""),
        "{}",
        built.text
    );
    assert!(!text(&c, "python", &Fill::Masked).contains("hunter2"));
    let none = BTreeMap::new();
    assert!(text(&c, "python", &Fill::Values(&none)).contains(
        "CertificateCredential(\"contoso.onmicrosoft.com\", \"app-1\", \"/certs/sp.pfx\")"
    ));
}

#[test]
fn kdb_handle_and_pykx() {
    let mut x = cfg("kdb", "db.example.com", 0, "", "u");
    x.options.insert("tcps".into(), "false".into());
    let c = conn_of(&x);
    // The default port; the password where secrets go.
    assert_eq!(
        text(&c, "hopen", &Fill::Values(&values(&[("password", "pw")]))),
        "`:db.example.com:5000:u:pw"
    );
    assert_eq!(
        text(&c, "hopen", &Fill::Placeholder),
        "`$\":db.example.com:5000:u:${DB_PASSWORD}\""
    );
    assert!(!text(&c, "hopen", &Fill::Masked).contains("pw"));
    assert_eq!(
        text(&c, "pykx", &Fill::Placeholder),
        "kx.SyncQConnection(host=\"db.example.com\", port=5000, username=\"u\", password=\"${DB_PASSWORD}\")"
    );
    // Without a password the handle stays a symbol; a nasty one is a
    // string, escaped for q and for Python.
    let none = BTreeMap::new();
    assert_eq!(
        text(&c, "hopen", &Fill::Values(&none)),
        "`:db.example.com:5000:u"
    );
    let nasty = values(&[("password", NASTY)]);
    let b = build(&c, "hopen", &Fill::Values(&nasty)).unwrap();
    assert!(b.secret);
    assert_eq!(b.text, "`$\":db.example.com:5000:u:p;w={x}@:/% '\\\"q\"");
    let p = text(&c, "pykx", &Fill::Values(&nasty));
    assert!(p.ends_with("password=\"p;w={x}@:/% '\\\"q\")"), "{p}");
    // No user: neither user nor password.
    let anon = conn_of(&cfg("kdb", "h", 6000, "", ""));
    assert_eq!(text(&anon, "hopen", &Fill::Placeholder), "`:h:6000");
    assert_eq!(
        text(&anon, "pykx", &Fill::Placeholder),
        "kx.SyncQConnection(host=\"h\", port=6000)"
    );
    // TLS: `tcps://` and `tls=True`; unverified says so.
    let mut t = cfg("kdb", "h", 5001, "", "u");
    t.options.insert("tcps".into(), "true".into());
    t.options.insert("SSL_VERIFY_SERVER".into(), "true".into());
    let c = conn_of(&t);
    let b = build(&c, "hopen", &Fill::Values(&none)).unwrap();
    assert_eq!(b.text, "`:tcps://h:5001:u");
    assert!(b.notes.is_empty());
    assert!(text(&c, "pykx", &Fill::Values(&none)).ends_with(", tls=True)"));
    t.options.insert("SSL_VERIFY_SERVER".into(), "false".into());
    let b = build(&conn_of(&t), "pykx", &Fill::Values(&none)).unwrap();
    assert_eq!(b.notes, vec![note("tls_unverified", &[])]);
}

#[test]
fn kdb_snippets_keep_control_characters_inside_the_literals() {
    // A CR or LF in a password or host would end the line in a REPL that
    // reads one line at a time; every control byte stays escaped.
    let mut x = cfg("kdb", "h\nx", 5000, "", "u\u{1}v");
    x.options.insert("tcps".into(), "false".into());
    let c = conn_of(&x);
    let pw = values(&[("password", "a\nb\rc\td\u{1}e\u{7f}f\\g\"h'i")]);
    for id in ["hopen", "pykx"] {
        let t = text(&c, id, &Fill::Values(&pw));
        assert!(!t.chars().any(char::is_control), "{id}: {t:?}");
    }
    assert_eq!(
        text(&c, "hopen", &Fill::Values(&pw)),
        "`$\":h\\nx:5000:u\\001v:a\\nb\\rc\\td\\001e\\177f\\\\g\\\"h'i\""
    );
    assert_eq!(
        text(&c, "pykx", &Fill::Values(&pw)),
        "kx.SyncQConnection(host=\"h\\nx\", port=5000, username=\"u\\x01v\", password=\"a\\nb\\rc\\td\\x01e\\x7ff\\\\g\\\"h'i\")"
    );
    // Other control bytes are three octal digits, as q reads `\ddd`.
    assert_eq!(super::q_str("\u{0}\u{1b}\u{1f} é"), "\\000\\033\\037 é");
}

// ---------------------------------------------------------------------------
// TLS: the saved bools (legacy) and the engine's own options.

/// The four `(encrypt, trust)` combinations, as `[ff, ft, tf, tt]`.
const COMBOS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)];

fn legacy(driver: &str, port: u16, user: &str, (encrypt, trust): (bool, bool)) -> Conn {
    let mut x = cfg(driver, "h", port, "d", user);
    x.encrypt = encrypt;
    x.trust_server_certificate = trust;
    conn_of(&x)
}

/// A connection whose driver also declares `fields` (the engine's own TLS
/// options), with `options` saved.
fn native(
    x: &ConnectionConfig,
    fields: Vec<dbine_driver::Field>,
    options: &[(&str, &str)],
) -> Conn {
    let mut info = dbine_drivers::find(&x.driver).unwrap().info().clone();
    info.fields.extend(fields);
    let mut x = x.clone();
    for (k, v) in options {
        x.options.insert(k.to_string(), v.to_string());
    }
    Conn::new("Ventas", &x, Some(&info), "")
}

fn pg_sslmode_field() -> dbine_driver::Field {
    use dbine_driver::TlsLevel::*;
    dbine_driver::Field::tls_mode(
        "sslmode",
        "sslmode",
        &[
            ("disable", "disable", Off),
            ("allow", "allow", Optional),
            ("prefer", "prefer", Optional),
            ("require", "require", Unverified),
            ("verify-ca", "verify-ca", VerifyCa),
            ("verify-full", "verify-full", VerifyFull),
        ],
        "verify-full",
        ["", "", "verify-full", "require"],
    )
}

#[test]
fn legacy_tls_exports_what_it_always_did() {
    let ph = &Fill::Placeholder;
    let pg = ["", "", "?sslmode=verify-full", "?sslmode=require"];
    let ado = [
        "Encrypt=False;TrustServerCertificate=True;",
        "Encrypt=False;TrustServerCertificate=True;",
        "Encrypt=True;",
        "Encrypt=True;TrustServerCertificate=True;",
    ];
    for (i, combo) in COMBOS.into_iter().enumerate() {
        let c = legacy("postgres", 5432, "u", combo);
        assert_eq!(
            text(&c, "uri", ph),
            format!("postgresql://u:${{DB_PASSWORD}}@h:5432/d{}", pg[i]),
            "{combo:?}"
        );
        let m = legacy("sqlserver", 1433, "sa", combo);
        assert_eq!(
            text(&m, "adonet", ph),
            format!(
                "Server=tcp:h,1433;Database=d;User ID=sa;Password=${{DB_PASSWORD}};{}",
                ado[i]
            ),
            "{combo:?}"
        );
    }
}

#[test]
fn postgres_exports_its_saved_sslmode() {
    let ph = &Fill::Placeholder;
    let x = cfg("postgres", "h", 5432, "d", "u");
    for (mode, npgsql) in [
        ("disable", "Disable"),
        ("prefer", "Prefer"),
        ("verify-ca", "VerifyCA"),
        ("verify-full", "VerifyFull"),
    ] {
        let c = native(&x, vec![pg_sslmode_field()], &[("sslmode", mode)]);
        assert!(
            text(&c, "uri", ph).ends_with(&format!("/d?sslmode={mode}")),
            "{mode}"
        );
        assert!(text(&c, "libpq", ph).contains(&format!("sslmode={mode}")));
        assert!(text(&c, "adonet", ph).contains(&format!("SSL Mode={npgsql};")));
    }
    // Not saved yet: the legacy table (encrypt, verified → verify-full; no
    // TLS → nothing, the client's default).
    let mut old = x.clone();
    old.encrypt = true;
    let c = native(&old, vec![pg_sslmode_field()], &[]);
    assert!(text(&c, "uri", ph).ends_with("?sslmode=verify-full"));
    let c = native(&x, vec![pg_sslmode_field()], &[]);
    assert!(!text(&c, "uri", ph).contains("sslmode"));
    // The engine's own CA option.
    let c = native(
        &x,
        vec![
            pg_sslmode_field(),
            dbine_driver::Field::tls_ca_file("sslrootcert", "sslrootcert"),
        ],
        &[("sslmode", "verify-ca"), ("sslrootcert", "/certs/ca.pem")],
    );
    assert!(text(&c, "uri", ph).contains("sslrootcert=%2Fcerts%2Fca.pem"));
}

#[test]
fn mysql_exports_every_tls_level() {
    use dbine_driver::TlsLevel::*;
    let ph = &Fill::Placeholder;
    let field = dbine_driver::Field::tls_mode(
        "ssl-mode",
        "ssl-mode",
        &[
            ("DISABLED", "DISABLED", Off),
            ("PREFERRED", "PREFERRED", Optional),
            ("REQUIRED", "REQUIRED", Unverified),
            ("VERIFY_CA", "VERIFY_CA", VerifyCa),
            ("VERIFY_IDENTITY", "VERIFY_IDENTITY", VerifyFull),
        ],
        "VERIFY_IDENTITY",
        ["", "", "VERIFY_IDENTITY", "REQUIRED"],
    );
    let x = cfg("mysql", "h", 3306, "d", "u");
    for (mode, ado, go) in [
        ("DISABLED", "Disabled", "false"),
        ("PREFERRED", "Preferred", "preferred"),
        ("REQUIRED", "Required", "skip-verify"),
        ("VERIFY_CA", "VerifyCA", "true"),
        ("VERIFY_IDENTITY", "VerifyFull", "true"),
    ] {
        let c = native(&x, vec![field.clone()], &[("ssl-mode", mode)]);
        assert!(
            text(&c, "uri", ph).ends_with(&format!("?ssl-mode={mode}")),
            "{mode}"
        );
        assert!(text(&c, "adonet", ph).contains(&format!("SslMode={ado};")));
        assert!(
            text(&c, "go", ph).starts_with(&format!("u:${{DB_PASSWORD}}@tcp(h:3306)/d?tls={go}&"))
        );
    }
    let c = native(&x, vec![field], &[("ssl-mode", "PREFERRED")]);
    assert!(!text(&c, "node", ph).contains("ssl="));
}

#[test]
fn sql_server_exports_encrypt_trust_and_host_name() {
    use dbine_driver::TlsLevel::*;
    let ph = &Fill::Placeholder;
    let fields = || {
        vec![
            dbine_driver::Field::tls_mode(
                "Encrypt",
                "Encrypt",
                &[
                    ("Optional", "Optional", Optional),
                    ("Mandatory", "Mandatory", VerifyFull),
                    ("Strict", "Strict", VerifyFull),
                ],
                "Mandatory",
                ["Optional", "Optional", "Mandatory", "Mandatory"],
            ),
            dbine_driver::Field::tls_skip_verify(
                "TrustServerCertificate",
                "TrustServerCertificate",
                false,
                ["true", "true", "false", "true"],
            ),
            dbine_driver::Field::tls_server_name("HostNameInCertificate", "HostNameInCertificate"),
        ]
    };
    let x = cfg("sqlserver", "h", 1433, "d", "sa");
    // A new connection saves both options.
    let c = native(
        &x,
        fields(),
        &[("Encrypt", "Strict"), ("TrustServerCertificate", "false")],
    );
    assert!(text(&c, "adonet", ph).ends_with("Encrypt=Strict;"));
    assert!(text(&c, "jdbc", ph).contains(";encrypt=strict;"));
    assert!(text(&c, "go", ph).contains("encrypt=strict"));

    let c = native(
        &x,
        fields(),
        &[("Encrypt", "Mandatory"), ("TrustServerCertificate", "true")],
    );
    let b = build(&c, "adonet", ph).unwrap();
    assert!(b
        .text
        .ends_with("Encrypt=True;TrustServerCertificate=True;"));
    assert!(b.notes.iter().any(|n| n.code == "tls_unverified"));

    // Legacy TLS has no keyword: the string is the same, with a note.
    let c = native(
        &x,
        fields(),
        &[("Encrypt", "Mandatory"), ("LegacyTls", "true")],
    );
    for kind in ["adonet", "jdbc", "odbc"] {
        let b = build(&c, kind, ph).unwrap();
        assert!(!b.text.contains("LegacyTls"), "{kind}: {}", b.text);
        assert!(b.notes.iter().any(|n| n.code == "legacy_tls"), "{kind}");
    }
    let c = native(&x, fields(), &[("Encrypt", "Mandatory")]);
    assert!(!build(&c, "adonet", ph)
        .unwrap()
        .notes
        .iter()
        .any(|n| n.code == "legacy_tls"));

    let c = native(&x, fields(), &[("Encrypt", "Optional")]);
    assert!(text(&c, "adonet", ph).ends_with("Encrypt=Optional;TrustServerCertificate=True;"));
    assert!(text(&c, "odbc", ph).contains("Encrypt=optional;"));

    let c = native(
        &x,
        fields(),
        &[
            ("Encrypt", "Mandatory"),
            ("TrustServerCertificate", "false"),
            ("HostNameInCertificate", "db.example.com"),
        ],
    );
    let ado = text(&c, "adonet", ph);
    assert!(
        ado.ends_with("Encrypt=True;HostNameInCertificate=db.example.com;"),
        "{ado}"
    );
    assert!(text(&c, "jdbc", ph).contains(";hostNameInCertificate=db.example.com"));
}

#[test]
fn python_export_uses_the_same_sslmode() {
    let x = cfg("postgres", "h", 5432, "d", "u");
    let mut info = dbine_drivers::find("postgres").unwrap().info().clone();
    info.fields.push(pg_sslmode_field());
    let mut y = x.clone();
    y.options.insert("sslmode".into(), "verify-ca".into());
    let p = PyConn::new("k", "Ventas", &y, Some(&info), "");
    assert_eq!(libpq_sslmode(&p.tls, false).as_deref(), Some("verify-ca"));
    // A legacy connection that verifies: verify-full, as the copied strings
    // (it used to export `require`).
    let mut old = x;
    old.encrypt = true;
    let p = PyConn::new(
        "k",
        "Ventas",
        &old,
        dbine_drivers::find("postgres").map(|d| d.info()),
        "",
    );
    assert_eq!(libpq_sslmode(&p.tls, false).as_deref(), Some("verify-full"));
}

/// Chroma: the URL, chromadb's HttpClient and the JS client's options; the
/// key always in a header, as the form says which.
#[test]
fn chroma_url_python_and_node() {
    let mut x = cfg("chroma", "chroma.example.com", 8001, "docs", "");
    x.options.insert("tenant".into(), "acme".into());
    x.options.insert("ssl".into(), "false".into());
    let c = conn_of(&x);
    assert_eq!(
        text(&c, "uri", &Fill::Placeholder),
        "http://chroma.example.com:8001"
    );
    let py = text(&c, "chromadb", &Fill::Placeholder);
    assert!(
        py.starts_with("chromadb.HttpClient(host=\"chroma.example.com\", port=8001, ssl=False, headers={\"X-Chroma-Token\": ")
            && py.ends_with(", tenant=\"acme\", database=\"docs\")"),
        "{py}"
    );
    let node = text(&c, "node", &Fill::Placeholder);
    assert!(
        node.contains("\"host\": \"chroma.example.com\"")
            && node.contains("\"port\": 8001")
            && node.contains("\"ssl\": false")
            && node.contains("\"X-Chroma-Token\""),
        "{node}"
    );
    // Chroma Cloud with the key as a bearer; the saved key never shows.
    let mut x = cfg("chroma", "https://api.trychroma.com", 0, "", "");
    x.options
        .insert("auth_header".into(), "authorization".into());
    let c = conn_of(&x);
    let py = text(&c, "chromadb", &Fill::Placeholder);
    assert!(
        py.contains("port=443, ssl=True") && py.contains("{\"Authorization\": \"Bearer "),
        "{py}"
    );
    let v = values(&[("api_key", "ck-secret")]);
    assert!(text(&c, "chromadb", &Fill::Values(&v)).contains("\"Bearer ck-secret\""));
    for b in build_all(&c, &Fill::Masked) {
        assert!(!b.text.contains("ck-secret"), "{}: {}", b.id, b.text);
    }
}

#[test]
fn faiss_folder_and_index_file() {
    let ph = &Fill::Placeholder;
    let folder = conn_of(&cfg("faiss", "/data/indices", 0, "", ""));
    assert_eq!(text(&folder, "path", ph), "/data/indices");
    assert_eq!(
        text(&folder, "python", ph),
        "{p: faiss.read_index(p) for p in glob.glob(os.path.join(\"/data/indices\", \"*.faiss\"))}"
    );
    let file = conn_of(&cfg("faiss", "/data/docs.faiss", 0, "", ""));
    assert_eq!(
        text(&file, "python", ph),
        "faiss.read_index(\"/data/docs.faiss\")"
    );
}

#[test]
fn lancedb_directory_and_cloud() {
    let ph = &Fill::Placeholder;
    let local = conn_of(&cfg("lancedb", "/data/lance", 0, "", ""));
    assert_eq!(text(&local, "uri", ph), "/data/lance");
    assert_eq!(
        text(&local, "python", ph),
        "lancedb.connect(\"/data/lance\")"
    );
    let mut x = cfg("lancedb", "db://ventas", 0, "", "");
    x.options.insert("api_key".into(), "sk-secret".into());
    x.options.insert("region".into(), "eu-west-1".into());
    let cloud = conn_of(&x);
    // The saved key never shows; the placeholder stands for it.
    let py = text(&cloud, "python", ph);
    assert_eq!(
        py,
        "lancedb.connect(\"db://ventas\", api_key=\"${DB_API_KEY}\", region=\"eu-west-1\")"
    );
    assert!(!text(&cloud, "node", ph).contains("sk-secret"));
    assert!(text(&cloud, "node", ph).contains("\"apiKey\": \"${DB_API_KEY}\""));
}

#[test]
fn milvus_uri_pymilvus_and_node() {
    let mut x = cfg("milvus", "http://127.0.0.1", 25065, "docs", "root");
    x.options.insert("secure".into(), "false".into());
    let c = conn_of(&x);
    let pw = values(&[("password", "Milvus")]);
    // The URI carries no credentials; the token is `user:password`.
    assert_eq!(
        text(&c, "uri", &Fill::Values(&pw)),
        "http://127.0.0.1:25065"
    );
    assert_eq!(
        text(&c, "pymilvus", &Fill::Values(&pw)),
        "MilvusClient(uri=\"http://127.0.0.1:25065\", token=\"root:Milvus\", db_name=\"docs\")"
    );
    let node: serde_json::Value =
        serde_json::from_str(&text(&c, "node", &Fill::Values(&pw))).unwrap();
    assert_eq!(
        node,
        serde_json::json!({"address": "http://127.0.0.1:25065", "token": "root:Milvus", "database": "docs"})
    );
    assert!(!text(&c, "pymilvus", &Fill::Masked).contains("Milvus\""));
    // Zilliz Cloud: an API key, no user.
    let mut z = cfg("milvus", "https://in03-x.cloud.zilliz.com", 443, "", "");
    z.username = None;
    let c = conn_of(&z);
    assert_eq!(
        text(
            &c,
            "pymilvus",
            &Fill::Values(&values(&[("api_key", "k-1")]))
        ),
        "MilvusClient(uri=\"https://in03-x.cloud.zilliz.com:443\", token=\"k-1\")"
    );
}

/// Ahnlich's AI proxy: the CLI's AI agent, the Node.js AI client and its
/// own default port.
#[test]
fn ahnlich_ai_has_its_own_cli_agent_and_node_client() {
    let ph = &Fill::Placeholder;
    let mut plain = cfg("ahnlich-ai", "ai.example.com", 25081, "", "");
    plain.options.insert("tls".into(), "false".into());
    let c = conn_of(&plain);
    assert_eq!(text(&c, "uri", ph), "http://ai.example.com:25081");
    assert_eq!(
        text(&c, "cli", ph),
        "ahnlich-cli ahnlich --agent ai --host ai.example.com --port 25081"
    );
    assert_eq!(
        text(&c, "node", ph),
        "createAiClient(\"ai.example.com:25081\")"
    );
    // Its own default port.
    let mut d = cfg("ahnlich-ai", "ai.example.com", 0, "", "");
    d.options.insert("tls".into(), "false".into());
    assert_eq!(text(&conn_of(&d), "uri", ph), "http://ai.example.com:1370");
}

/// Ahnlich: its gRPC address (the Rust client's), its CLI without
/// authentication, Python's grpclib channel and the Node.js client; the
/// key goes in the `authorization` header, never in the address.
#[test]
fn ahnlich_address_cli_python_and_node() {
    let ph = &Fill::Placeholder;
    let mut plain = cfg("ahnlich", "db.example.com", 25080, "", "");
    plain.options.insert("tls".into(), "false".into());
    let c = conn_of(&plain);
    assert_eq!(text(&c, "uri", ph), "http://db.example.com:25080");
    assert_eq!(
        text(&c, "cli", ph),
        "ahnlich-cli ahnlich --agent db --host db.example.com --port 25080"
    );
    assert_eq!(
        text(&c, "python", ph),
        "channel = Channel(host=\"db.example.com\", port=25080)"
    );
    assert_eq!(
        text(&c, "node", ph),
        "createDbClient(\"db.example.com:25080\")"
    );
    // With a user (the server's --enable-auth), which needs TLS: the CLI
    // can't send either.
    let mut auth = cfg("ahnlich", "db.example.com", 0, "", "ana");
    auth.options.insert("tls".into(), "true".into());
    auth.options
        .insert("ca_cert".into(), "/etc/ahnlich/ca.crt".into());
    let c = conn_of(&auth);
    assert_eq!(text(&c, "uri", ph), "https://db.example.com:1369");
    assert!(build(&c, "cli", ph).is_none());
    assert_eq!(
        text(&c, "python", ph),
        "channel = Channel(host=\"db.example.com\", port=1369, ssl=ssl.create_default_context(cafile=\"/etc/ahnlich/ca.crt\"))\nmetadata = {\"authorization\": \"Bearer ana:${DB_PASSWORD}\"}"
    );
    assert_eq!(
        text(&c, "node", ph),
        "createDbClient(\"db.example.com:1369\", {\n  caCert: fs.readFileSync(\"/etc/ahnlich/ca.crt\"),\n  auth: { username: \"ana\", apiKey: \"${DB_PASSWORD}\" },\n})"
    );
    let uri = build(&c, "uri", ph).unwrap();
    assert!(uri.notes.iter().any(|n| n.code == "credentials_apart"));
}

#[test]
fn weaviate_url_and_python() {
    let mut x = cfg("weaviate", "db.example.com", 0, "", "");
    x.options.insert("api_key".into(), "k-123".into());
    let c = conn_of(&x);
    assert_eq!(
        text(&c, "uri", &Fill::Placeholder),
        "http://db.example.com:8080"
    );
    let py = text(&c, "weaviate_client", &Fill::Placeholder);
    assert!(
        py.starts_with("weaviate.connect_to_custom(http_host=\"db.example.com\", http_port=8080, http_secure=False, grpc_host=\"db.example.com\", grpc_port=50051, grpc_secure=False, auth_credentials=Auth.api_key("),
        "{py}"
    );
    // Weaviate Cloud: its own call, with the cluster's URL.
    let mut x = cfg(
        "weaviate",
        "https://abc.c0.europe-west3.gcp.weaviate.cloud",
        443,
        "",
        "",
    );
    x.options.insert("api_key".into(), "k-123".into());
    let c = conn_of(&x);
    let py = text(&c, "weaviate_client", &Fill::Placeholder);
    assert!(
        py.starts_with("weaviate.connect_to_weaviate_cloud(cluster_url=\"https://abc.c0.europe-west3.gcp.weaviate.cloud:443\", auth_credentials=Auth.api_key("),
        "{py}"
    );
    // The key never shows in the URL, nor saved in a preview.
    for fill in [Fill::Placeholder, Fill::Masked] {
        for b in build_all(&c, &fill) {
            assert!(!b.text.contains("k-123"), "{}: {}", b.id, b.text);
        }
    }
    // Without a key: anonymous.
    let c = conn_of(&cfg("weaviate", "localhost", 8080, "", ""));
    let none = values(&[]);
    let built = build(&c, "weaviate_client", &Fill::Values(&none)).unwrap();
    assert!(!built.text.contains("auth_credentials"), "{}", built.text);
    // The connection's gRPC port and server, as the driver reads through them.
    let mut x = cfg("weaviate", "localhost", 25067, "", "");
    x.options.insert("grpc_port".into(), "25068".into());
    let built = build(&conn_of(&x), "weaviate_client", &Fill::Values(&none)).unwrap();
    assert!(
        built
            .text
            .contains("grpc_host=\"localhost\", grpc_port=25068,"),
        "{}",
        built.text
    );
    let mut x = cfg("weaviate", "rest.example.com", 0, "", "");
    x.options
        .insert("grpc_host".into(), "grpc.example.com:9443".into());
    let built = build(&conn_of(&x), "weaviate_client", &Fill::Values(&none)).unwrap();
    assert!(
        built
            .text
            .contains("grpc_host=\"grpc.example.com\", grpc_port=9443,"),
        "{}",
        built.text
    );
}
