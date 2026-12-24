use super::super::{parse, CellResult, NotebookCell, StoredColumn, StoredStatement};
use super::*;
use dbine_driver::FieldKind;
use std::collections::BTreeMap;

/// Every secret value the tests put in a config: none may reach the export.
const MARK: &str = "ZQXSECRET";

fn cell(
    id: &str,
    kind: CellKind,
    source: &str,
    target: Option<NotebookTarget>,
    name: Option<&str>,
) -> NotebookCell {
    NotebookCell {
        id: id.into(),
        kind,
        source: source.into(),
        language: None,
        target,
        name: name.map(String::from),
        keep_result: true,
        chart: None,
        execution_count: None,
        result: None,
        raw: None,
        write: None,
        write_result: None,
    }
}

fn on(conn: &str) -> Option<NotebookTarget> {
    Some(NotebookTarget {
        connection: Some(conn.into()),
        ..Default::default()
    })
}

fn dataframes() -> Option<NotebookTarget> {
    Some(NotebookTarget {
        results: true,
        ..Default::default()
    })
}

fn empty_nb() -> Notebook {
    parse(r#"{"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[]}"#).unwrap()
}

/// A config with secrets everywhere they can be: the password, the driver's
/// secret options, the SSH tunnel's, a secret manager's definitions, ODBC's
/// extra attributes and a URL with credentials in the host.
fn cfg(
    driver: &str,
    host: &str,
    port: u16,
    database: &str,
    user: &str,
    opts: &[(&str, &str)],
) -> ConnectionConfig {
    let mut options: BTreeMap<String, String> = opts
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    options.insert("ssh.password".into(), format!("{MARK}-ssh"));
    options.insert("ssh.passphrase".into(), format!("{MARK}-passphrase"));
    options.insert("extra".into(), format!("PWD={MARK}-extra"));
    options.insert(
        "connection_string".into(),
        format!("Server=x;Password={MARK}-cs"),
    );
    options.insert("token".into(), format!("{MARK}-token"));
    options.insert("api_key".into(), format!("{MARK}-apikey"));
    options.insert(
        "source_token:password:token".into(),
        format!("{MARK}-vault-token"),
    );
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        database: database.into(),
        username: Some(user.into()),
        password: Some(format!("{MARK}-password")),
        options,
        ..Default::default()
    }
}

fn conn(name: &str, c: ConnectionConfig) -> PyConn {
    let info = dbine_drivers::find(&c.driver).map(|d| d.info());
    PyConn::new(&format!("id-{name}"), name, &c, info, "")
}

fn sources(v: &Value) -> Vec<String> {
    v["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            c["source"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap())
                .collect::<String>()
        })
        .collect()
}

/// The notebook the task names: PostgreSQL, SQL Server, MySQL, Oracle,
/// MongoDB, SQLite, DuckDB, a DataFrame SQL join and text cells.
fn multi_engine() -> (Notebook, HashMap<String, PyConn>) {
    let mut nb = empty_nb();
    nb.cells = vec![
        cell("intro", CellKind::Markdown, "# Ventas por región\n\nCruce de **cinco** motores.", None, None),
        cell("pg", CellKind::Sql, "SELECT region, sum(total) AS total\nFROM ventas\nWHERE fecha > now() - interval '1 day' AND hora = '10:30'\nGROUP BY region", on("Ventas PG"), Some("ventas")),
        cell("ms", CellKind::Sql, "SELECT id, nombre FROM dbo.clientes WHERE nombre LIKE N'%\"x\"%'", on("CRM MSSQL"), Some("clientes")),
        cell("my", CellKind::Sql, "SELECT * FROM pedidos", on("Pedidos MySQL"), Some("pedidos")),
        cell("ora", CellKind::Sql, "SELECT * FROM hr.employees", on("RRHH Oracle"), Some("empleados")),
        cell("mongo", CellKind::Sql, "db.regiones.find({\"activo\": true}, {\"_id\": 0}).sort({\"nombre\": 1}).limit(50)", on("Mongo"), Some("regiones")),
        cell("lite", CellKind::Sql, "SELECT * FROM zonas", on("Zonas SQLite"), Some("zonas")),
        cell("duck", CellKind::Sql, "SELECT * FROM metas", on("Metas DuckDB"), Some("metas")),
        cell("note", CellKind::Markdown, "Ahora el cruce:", None, None),
        cell(
            "join",
            CellKind::Sql,
            "SELECT c.nombre, v.region, v.total\nFROM ventas v\nJOIN clientes c ON c.id = v.cliente\nJOIN read_csv('datos/metas.csv') m ON m.region = v.region",
            dataframes(),
            Some("cruce"),
        ),
    ];
    let mut conns = HashMap::new();
    let pg = conn(
        "Ventas PG",
        cfg(
            "postgres",
            "pg.example.com",
            5432,
            "ventas",
            "app",
            &[("auth", "password")],
        ),
    );
    let ms = conn(
        "CRM MSSQL",
        cfg("sqlserver", "sql.example.com", 1433, "crm", "sa", &[]),
    );
    let my = conn(
        "Pedidos MySQL",
        cfg("mysql", "my.example.com", 3306, "tienda", "root", &[]),
    );
    let ora = conn(
        "RRHH Oracle",
        cfg(
            "oracle",
            "ora.example.com",
            1521,
            "",
            "hr",
            &[("connect_by", "service"), ("service", "ORCLPDB1")],
        ),
    );
    let mongo = conn("Mongo", cfg("mongodb", &format!("mongodb+srv://u:{MARK}-uri@cluster0.example.net/?authSource=admin&tlsCertificateKeyFilePassword={MARK}-q"), 0, "geo", "lector", &[("auth_source", "admin")]));
    let lite = conn(
        "Zonas SQLite",
        cfg("sqlite", "/data/zonas.db", 0, "", "", &[]),
    );
    let duck = conn(
        "Metas DuckDB",
        cfg("duckdb", "/data/metas.duckdb", 0, "", "", &[]),
    );
    for (id, c) in [
        ("pg", pg),
        ("ms", ms),
        ("my", my),
        ("ora", ora),
        ("mongo", mongo),
        ("lite", lite),
        ("duck", duck),
    ] {
        conns.insert(id.to_string(), c);
    }
    (nb, conns)
}

#[test]
fn exports_a_multi_engine_notebook() {
    let (nb, conns) = multi_engine();
    let text = python(&nb, &conns, &PyExport::default());
    assert!(!text.contains(MARK), "a secret got out:\n{text}");
    let v: Value = serde_json::from_str(&text).expect("valid JSON");
    let all = sources(&v).join("\n----\n");

    // The setup: one client per connection, passwords from the environment.
    assert!(
        all.contains("from sqlalchemy import URL, create_engine, text"),
        "{all}"
    );
    assert!(all.contains("engine_ventas_pg = create_engine(\n    URL.create(\n        \"postgresql+psycopg\",\n        username=\"app\",\n        password=os.environ[\"DBINE_VENTAS_PG_PASSWORD\"],\n        host=\"pg.example.com\",\n        port=5432,\n        database=\"ventas\","), "{all}");
    assert!(all.contains("\"mssql+pymssql\""));
    assert!(all.contains("\"mysql+pymysql\""));
    assert!(
        all.contains("\"oracle+oracledb\"")
            && all.contains("query={\"service_name\": \"ORCLPDB1\"}")
    );
    assert!(all.contains("mongo_mongo = MongoClient(host=\"mongodb+srv://cluster0.example.net/\", username=\"lector\", password=os.environ[\"DBINE_MONGO_PASSWORD\"], authSource=\"admin\")[\"geo\"]"), "{all}");
    assert!(all.contains("\"sqlite\",\n        database=\"/data/zonas.db\","));
    assert!(
        all.contains("duck_metas_duckdb = duckdb.connect(\"/data/metas.duckdb\", read_only=True)")
    );

    // The cells.
    assert!(all.contains("ventas = pd.read_sql(text(\"\"\"SELECT region, sum(total) AS total\nFROM ventas\nWHERE fecha > now() - interval '1 day' AND hora = '10:30'\nGROUP BY region\"\"\"), engine_ventas_pg)\nventas"), "{all}");
    assert!(all.contains("clientes = pd.read_sql(text(\"\"\"SELECT id, nombre FROM dbo.clientes WHERE nombre LIKE N'%\"x\"%'\"\"\"), engine_crm_mssql)"), "{all}");
    assert!(all.contains("regiones = pd.DataFrame(list(mongo_mongo[\"regiones\"].find({\"activo\": True}, {\"_id\": 0}).sort([(\"nombre\", 1)]).limit(50)))"), "{all}");
    assert!(all.contains(
        "zonas = pd.read_sql(text(\"\"\"SELECT * FROM zonas\"\"\"), engine_zonas_sqlite)"
    ));
    assert!(all.contains("metas = duck_metas_duckdb.sql(\"\"\"SELECT * FROM metas\"\"\").df()"));
    assert!(all.contains("cruce = duckdb.sql(\"\"\"SELECT c.nombre, v.region, v.total\nFROM ventas v\nJOIN clientes c ON c.id = v.cliente\nJOIN read_csv('datos/metas.csv') m ON m.region = v.region\"\"\").df()\ncruce"), "{all}");

    // Instructions: packages and variables.
    let intro = &sources(&v)[0];
    assert!(intro.starts_with("# Ventas por región (Python)"), "{intro}");
    for p in [
        "pandas",
        "sqlalchemy",
        "\"psycopg[binary]\"",
        "pymssql",
        "pymysql",
        "oracledb",
        "pymongo",
        "duckdb",
    ] {
        assert!(intro.contains(p), "{p} missing from {intro}");
    }
    for e in [
        "DBINE_VENTAS_PG_PASSWORD",
        "DBINE_CRM_MSSQL_PASSWORD",
        "DBINE_PEDIDOS_MYSQL_PASSWORD",
        "DBINE_RRHH_ORACLE_PASSWORD",
        "DBINE_MONGO_PASSWORD",
    ] {
        assert!(
            intro.contains(&format!("`{e}`")),
            "{e} missing from {intro}"
        );
    }
    assert!(!intro.contains("ZONAS_SQLITE"), "SQLite has no password");
    // Text cells stay Markdown.
    let md: Vec<&Value> = v["cells"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["cell_type"] == "markdown")
        .collect();
    assert_eq!(md.len(), 3);
    assert!(sources(&v)
        .iter()
        .any(|s| s == "# Ventas por región\n\nCruce de **cinco** motores."));
}

#[test]
fn the_ipynb_has_nbformat_4_5_shape() {
    let (nb, conns) = multi_engine();
    let v: Value = serde_json::from_str(&python(&nb, &conns, &PyExport::default())).unwrap();
    assert_eq!(v["nbformat"], 4);
    assert_eq!(v["nbformat_minor"], 5);
    assert_eq!(v["metadata"]["kernelspec"]["name"], "python3");
    assert_eq!(v["metadata"]["language_info"]["name"], "python");
    assert!(v["metadata"].get("dbine").is_none(), "not a DBine notebook");
    let mut ids = HashSet::new();
    for c in v["cells"].as_array().unwrap() {
        let id = c["id"].as_str().unwrap();
        assert!(
            !id.is_empty()
                && id.len() <= 64
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'),
            "{id}"
        );
        assert!(ids.insert(id.to_string()), "duplicate id {id}");
        assert!(c["metadata"].is_object());
        assert!(c["source"].as_array().unwrap().iter().all(Value::is_string));
        match c["cell_type"].as_str().unwrap() {
            "code" => {
                assert!(
                    c["outputs"].as_array().unwrap().is_empty(),
                    "clean notebook"
                );
                assert!(c["execution_count"].is_null());
            }
            "markdown" => assert!(c.get("outputs").is_none()),
            t => panic!("cell type {t}"),
        }
    }
}

#[test]
fn previews_only_when_asked() {
    let (mut nb, conns) = multi_engine();
    nb.cells[1].execution_count = Some(3);
    nb.cells[1].result = Some(CellResult {
        results: vec![StoredStatement {
            columns: vec![StoredColumn {
                name: "region".into(),
                type_name: String::new(),
                vector: None,
            }],
            rows: (0..5).map(|i| vec![json!(format!("r{i}"))]).collect(),
            rows_total: 5,
            rows_kept: 5,
            truncated: false,
            rows_affected: None,
            statement: None,
        }],
        messages: vec![],
        error: None,
        ran_at: "2026-10-18T14:32:05Z".into(),
        duration_ms: 12,
        engine: Some("postgres".into()),
        target_label: Some("Ventas PG › ventas".into()),
        truncated: false,
        params: None,
    });
    let clean: Value = serde_json::from_str(&python(&nb, &conns, &PyExport::default())).unwrap();
    assert!(clean["cells"].as_array().unwrap().iter().all(|c| c
        .get("outputs")
        .is_none_or(|o| o.as_array().unwrap().is_empty())));
    let opts = PyExport {
        previews: true,
        limits: PreviewLimits::new(Some(2), None),
        ..Default::default()
    };
    let with: Value = serde_json::from_str(&python(&nb, &conns, &opts)).unwrap();
    let pg = with["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "pg")
        .unwrap();
    assert_eq!(pg["execution_count"], 3);
    let out = &pg["outputs"][0];
    assert_eq!(out["output_type"], "execute_result");
    assert_eq!(out["metadata"], json!({}));
    let html = out["data"]["text/html"].as_str().unwrap();
    assert!(
        html.contains("r1") && !html.contains("r2"),
        "the preview limits apply: {html}"
    );
}

#[test]
fn no_driver_leaks_a_secret_and_every_one_is_mapped_or_explained() {
    let mut table = Vec::new();
    for d in dbine_drivers::all() {
        let info = d.info();
        let mut c = ConnectionConfig {
            driver: info.id.into(),
            ..Default::default()
        };
        for f in &info.fields {
            let secret = format!("{MARK}-{}", f.key);
            let plain = match f.kind {
                FieldKind::Bool => "true".to_string(),
                FieldKind::Number => "1234".to_string(),
                _ => format!("v_{}", f.key),
            };
            let value = if f.secret { secret } else { plain };
            match f.key {
                "host" => {
                    c.host = if f.secret {
                        value
                    } else {
                        "db.example.com".into()
                    }
                }
                "port" => c.port = 1234,
                "database" => c.database = value,
                "username" => c.username = Some(value),
                "password" => c.password = Some(value),
                "encrypt" => c.encrypt = true,
                "trust_server_certificate" | "read_only" => {}
                k => {
                    c.options.insert(k.to_string(), value);
                }
            }
        }
        for (k, v) in [
            ("ssh.enabled", "true"),
            ("ssh.host", "bastion.example.com"),
            ("ssh.user", "jump"),
            ("ssh.password", "ZQXSECRET-ssh"),
            ("ssh.passphrase", "ZQXSECRET-pp"),
        ] {
            c.options.insert(k.into(), v.into());
        }
        c.options.insert(
            "secret_sources".into(),
            format!(r#"{{"password":{{"kind":"vault","address":"https://vault.example.com","path":"kv/data/{MARK}-path","key":"password"}}}}"#),
        );
        let pc = PyConn::new("id", &format!("Conn {}", info.id), &c, Some(info), "");
        let mut nb = empty_nb();
        nb.cells = vec![cell("q", CellKind::Sql, "SELECT 1", on("x"), Some("q"))];
        let text = python(
            &nb,
            &HashMap::from([("q".to_string(), pc.clone())]),
            &PyExport::default(),
        );
        assert!(!text.contains(MARK), "{} leaks a secret:\n{text}", info.id);
        let v: Value = serde_json::from_str(&text).unwrap();
        let q = sources(&v).into_iter().last().unwrap();
        let (what, reason) = mapping_of(&pc);
        if reason.is_some() || what.contains("commented") {
            assert!(
                q.starts_with("# TODO: not exported as Python"),
                "{}: {q}",
                info.id
            );
        } else if !["pymongo", "requests", "ahnlich-client-py", "faiss-cpu"]
            .contains(&what.as_str())
        {
            assert!(
                q.starts_with("q = ") && q.ends_with("\nq"),
                "{}: {q}",
                info.id
            );
        }
        table.push(format!(
            "{} | {what} | {}",
            info.id,
            reason.unwrap_or_default()
        ));
    }
    // `cargo test … -- --nocapture` prints the mapping (docs/notebooks.md).
    table.sort();
    println!("{}", table.join("\n"));
}

#[test]
fn hosts_and_options_lose_their_credentials() {
    assert_eq!(
        strip_url_credentials("https://elastic:pw@es.example.com:9200/x?token=abc#f"),
        "https://es.example.com:9200/x"
    );
    assert_eq!(
        strip_url_credentials("mongodb+srv://u:p@c.example.net/?authSource=admin"),
        "mongodb+srv://c.example.net/"
    );
    assert_eq!(strip_url_credentials("/data/a.db"), "/data/a.db");
    let c = cfg(
        "postgres",
        "pg",
        5432,
        "d",
        "u",
        &[
            ("schema", "token=abc"),
            ("role", "analyst"),
            ("endpoint_url", "https://k:s@ep.example.com/?sig=1"),
        ],
    );
    let pc = conn("x", c);
    assert_eq!(pc.options.get("role").map(String::as_str), Some("analyst"));
    assert!(
        !pc.options.contains_key("schema"),
        "a value that looks like a credential is dropped"
    );
    assert_eq!(
        pc.options.get("endpoint_url").map(String::as_str),
        Some("https://ep.example.com/")
    );
    assert!(
        !pc.options.contains_key("token")
            && !pc.options.contains_key("extra")
            && !pc.options.contains_key("connection_string")
    );
}

#[test]
fn tunnels_secret_managers_and_cloud_sign_in_become_notes() {
    let mut c = cfg(
        "postgres",
        "10.0.0.5",
        5432,
        "ventas",
        "app",
        &[
            ("auth", "aws_iam"),
            ("ssh.enabled", "true"),
            ("ssh.host", "bastion.example.com"),
            ("ssh.user", "ops"),
        ],
    );
    c.options.insert(
        "secret_sources".into(),
        format!(r#"{{"password":{{"kind":"aws","secret":"prod/{MARK}"}}}}"#),
    );
    let mut nb = empty_nb();
    nb.cells = vec![cell("q", CellKind::Sql, "SELECT 1", on("Prod"), Some("q"))];
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("Prod", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK));
    let v: Value = serde_json::from_str(&text).unwrap();
    let intro = &sources(&v)[0];
    assert!(
        intro.contains("ssh -N -L 5432:10.0.0.5:5432 ops@bastion.example.com -p 22"),
        "{intro}"
    );
    assert!(intro.contains("signs in with AWS IAM"), "{intro}");
    assert!(intro.contains("secret manager"), "{intro}");
}

#[test]
fn power_bi_cells_run_dax_through_execute_queries() {
    let c = cfg(
        "powerbi",
        "",
        0,
        "Finanzas › Ventas 2026",
        "",
        &[
            ("auth_mode", "entra_sp"),
            ("tenant", "contoso.onmicrosoft.com"),
        ],
    );
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        "EVALUATE SUMMARIZECOLUMNS('Fecha'[Año], \"Ventas\", [Total ventas])",
        on("PBI"),
        Some("ventas"),
    )];
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("PBI", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK));
    let v: Value = serde_json::from_str(&text).unwrap();
    let all = sources(&v).join("\n");
    for want in [
        "azure.identity.ClientSecretCredential(\"contoso.onmicrosoft.com\"",
        "https://api.powerbi.com/v1.0/myorg",
        "https://analysis.windows.net/powerbi/api/.default",
        ".workspace = \"Finanzas\"",
        ".model = \"Ventas 2026\"",
        "def dax_frame(",
        "ventas = dax_frame(pbi_pbi, ",
    ] {
        assert!(all.contains(want), "{want}\n{all}");
    }
    // A service principal's certificate: the file's path (a local path isn't
    // copied into the notebook) and its optional password from the
    // environment.
    let c = cfg(
        "powerbi",
        "",
        0,
        "Finanzas › Ventas 2026",
        "",
        &[
            ("auth_mode", "entra_sp_cert"),
            ("tenant", "contoso.onmicrosoft.com"),
            ("client_certificate", "/certs/sp.pfx"),
        ],
    );
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("PBI", c))]),
        &PyExport::default(),
    );
    let v: Value = serde_json::from_str(&text).unwrap();
    let all = sources(&v).join("\n");
    assert!(
        all.contains("azure.identity.CertificateCredential(\"contoso.onmicrosoft.com\", ")
            && all.contains(
                "_CLIENT_CERTIFICATE\"], password=os.environ.get(\"DBINE_PBI_CLIENT_CERTIFICATE_PASSWORD\"))"
            )
            && !all.contains("/certs/sp.pfx"),
        "{all}"
    );
}

#[test]
fn unmappable_and_unresolved_cells_are_commented() {
    let mut nb = empty_nb();
    nb.cells = vec![
        cell(
            "m",
            CellKind::Sql,
            "db.c.find({activo: true})",
            on("Mongo"),
            Some("relaxed"),
        ),
        cell("u", CellKind::Sql, "SELECT 1", on("Otra"), Some("lejos")),
        cell(
            "k",
            CellKind::Sql,
            "SELECT * FROM s EMIT CHANGES;",
            on("Ksql"),
            Some("stream"),
        ),
        cell(
            "e",
            CellKind::Sql,
            "PUT /idx\n{\"settings\": {}}",
            on("Es"),
            Some("crea"),
        ),
        cell(
            "s",
            CellKind::Sql,
            "GET /ventas/_search\n{\"query\": {\"match_all\": {}}}",
            on("Es"),
            Some("busca"),
        ),
        cell(
            "r",
            CellKind::Sql,
            "SET a 1\nGET a",
            on("Redis"),
            Some("kv"),
        ),
    ];
    let conns = HashMap::from([
        (
            "m".to_string(),
            conn("Mongo", cfg("mongodb", "m", 27017, "d", "", &[])),
        ),
        (
            "k".to_string(),
            conn("Ksql", cfg("ksqldb", "k", 8088, "", "", &[])),
        ),
        (
            "e".to_string(),
            conn(
                "Es",
                cfg("elasticsearch", "es.example.com", 9200, "", "elastic", &[]),
            ),
        ),
        (
            "s".to_string(),
            conn(
                "Es",
                cfg("elasticsearch", "es.example.com", 9200, "", "elastic", &[]),
            ),
        ),
        (
            "r".to_string(),
            conn("Redis", cfg("redis", "r", 6379, "2", "", &[])),
        ),
    ]);
    let v: Value = serde_json::from_str(&python(&nb, &conns, &PyExport::default())).unwrap();
    let s = sources(&v);
    let find = |id: &str| -> String {
        v["cells"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["id"] == id)
            .map(|i| s[i].clone())
            .unwrap()
    };
    assert!(
        find("m")
            .starts_with("# TODO: not exported as Python (Mongo): only `db.<collection>.find(…)`"),
        "{}",
        find("m")
    );
    assert!(find("m").ends_with("# db.c.find({activo: true})"));
    assert!(
        find("u").starts_with("# TODO: this cell runs on «Otra», which isn't set up"),
        "{}",
        find("u")
    );
    assert!(
        find("k").contains("ksqlDB has no maintained Python client"),
        "{}",
        find("k")
    );
    assert!(
        find("e").contains("`PUT /idx` changes data"),
        "{}",
        find("e")
    );
    assert_eq!(find("s"), "busca = http_frame(http_es, \"GET\", \"/ventas/_search\", {\"query\": {\"match_all\": {}}})\nbusca");
    assert_eq!(
        find("r"),
        "kv = redis_frame(rds_redis, \"\"\"SET a 1\nGET a\"\"\")\nkv"
    );
    assert!(s[1].contains("rds_redis = redis.Redis(host=\"r\", port=6379, db=2, password=os.environ.get(\"DBINE_REDIS_PASSWORD\"), decode_responses=True)"), "{}", s[1]);
    assert!(s[1].contains("def http_frame(") && s[1].contains("def redis_frame("));
}

#[test]
fn mongo_shell_calls_that_map() {
    let MongoCall::Aggregate { coll, pipeline } = mongo_call(
        "// total\ndb.getCollection(\"ventas 2026\").aggregate([{\"$group\": {\"_id\": \"$r\"}}]);",
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(coll, "ventas 2026");
    assert_eq!(pipeline, json!([{"$group": {"_id": "$r"}}]));
    assert!(mongo_call("db.c.find({}).explain()").is_none());
    assert!(mongo_call("db.c.insertOne({\"a\": 1})").is_none());
    assert!(mongo_call("db.c.find({}); db.d.find({})").is_none());
    // Extended JSON goes through bson's json_util.
    let mut imports = BTreeSet::new();
    let a = mongo_arg(&json!({"_id": {"$oid": "65f0c0ffee"}}), &mut imports);
    assert_eq!(
        a,
        "json_util.loads(\"{\\\"_id\\\":{\\\"$oid\\\":\\\"65f0c0ffee\\\"}}\")"
    );
    assert!(imports.contains("from bson import json_util"));
}

#[test]
fn python_literals_and_binds() {
    assert_eq!(py_lit("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
    assert_eq!(
        py_block("SELECT \"\"\"x\"\"\" FROM t WHERE a = '\\'"),
        "\"\"\"SELECT \"\"\\\"x\"\"\\\" FROM t WHERE a = '\\\\'\"\"\""
    );
    assert_eq!(py_block("SELECT \"a\""), "\"\"\"SELECT \"a\\\"\"\"\"");
    let none = HashSet::new();
    assert_eq!(
        escape_binds("SELECT x::int, ':a', t.b, '10:30' WHERE y = :y", &none),
        "SELECT x::int, '\\:a', t.b, '10:30' WHERE y = \\:y"
    );
    assert_eq!(
        escape_binds("WHERE y = :y AND z = :z", &HashSet::from(["y".to_string()])),
        "WHERE y = :y AND z = \\:z"
    );
    assert_eq!(slug("Ventas PG (prod) — año"), "ventas_pg_prod_ano");
    assert_eq!(env_var("Ventas PG", "PASSWORD"), "DBINE_VENTAS_PG_PASSWORD");
    assert_eq!(slug("1º"), "c_1");
}

#[test]
fn parameters_go_first_and_are_bound() {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        "SELECT * FROM v WHERE region = :region AND t::date > '2026-01-01'",
        on("Ventas PG"),
        Some("v"),
    )];
    let conns = HashMap::from([(
        "q".to_string(),
        conn("Ventas PG", cfg("postgres", "pg", 5432, "d", "u", &[])),
    )]);
    let opts = PyExport {
        parameters: vec![("region".into(), json!("norte"))],
        ..Default::default()
    };
    let v: Value = serde_json::from_str(&python(&nb, &conns, &opts)).unwrap();
    let p = &v["cells"][1];
    assert_eq!(p["metadata"]["tags"], json!(["parameters"]));
    assert_eq!(sources(&v)[1], "region = \"norte\"");
    assert!(sources(&v)[3].contains("v = pd.read_sql(text(\"\"\"SELECT * FROM v WHERE region = :region AND t::date > '2026-01-01'\"\"\"), engine_ventas_pg, params={\"region\": region})"), "{}", sources(&v)[3]);
}

/// The notebook's own parameters (`{{name}}`): their defaults in the
/// parameters cell, `:name` binds in SQLAlchemy cells; another client's
/// cell says it doesn't map them.
#[test]
fn notebook_parameters_become_binds() {
    use crate::notebook::params::{NotebookParameter, ParamType};
    let mut nb = empty_nb();
    nb.parameters = vec![
        NotebookParameter {
            name: "region".into(),
            kind: ParamType::Text,
            default: Some(json!("norte")),
            description: None,
            required: false,
            options: vec![],
        },
        NotebookParameter {
            name: "tope".into(),
            kind: ParamType::Number,
            default: None,
            description: None,
            required: true,
            options: vec![],
        },
    ];
    nb.cells = vec![
        cell(
            "q",
            CellKind::Sql,
            "SELECT * FROM v WHERE region = {{region}} LIMIT {{ tope }}",
            on("Ventas PG"),
            Some("v"),
        ),
        cell(
            "m",
            CellKind::Sql,
            "db.c.find({\"r\": {{region}}})",
            on("Mongo"),
            Some("m"),
        ),
    ];
    let conns = HashMap::from([
        (
            "q".to_string(),
            conn("Ventas PG", cfg("postgres", "pg", 5432, "d", "u", &[])),
        ),
        (
            "m".to_string(),
            conn("Mongo", cfg("mongodb", "mongo", 27017, "geo", "u", &[])),
        ),
    ]);
    let opts = PyExport {
        parameters: parameters(&nb),
        ..Default::default()
    };
    let v: Value = serde_json::from_str(&python(&nb, &conns, &opts)).unwrap();
    let s = sources(&v);
    assert_eq!(s[1], "region = \"norte\"\ntope = None");
    let all = s.join("\n");
    assert!(all.contains("WHERE region = :region LIMIT :tope\"\"\"), engine_ventas_pg, params={\"region\": region, \"tope\": tope})"), "{all}");
    assert!(all.contains("only mapped to SQLAlchemy binds"), "{all}");
}

/// A credential's default (or a connection string) is never written into
/// the exported file: `None`, and where to set it from.
#[test]
fn credential_parameter_defaults_are_not_exported() {
    use crate::notebook::params::{NotebookParameter, ParamType};
    let p = |name: &str, default: Value| NotebookParameter {
        name: name.into(),
        kind: ParamType::Text,
        default: Some(default),
        description: None,
        required: false,
        options: vec![],
    };
    let mut nb = empty_nb();
    nb.parameters = vec![
        p("db_password", json!("hunter2-secret")),
        p("api_token", json!("tok-123-secret")),
        p("origen", json!("Server=db;User Id=sa;Password=pw-secret;")),
        p("region", json!("norte")),
    ];
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        "SELECT {{db_password}}, {{api_token}}, {{origen}}, {{region}}",
        on("Ventas PG"),
        Some("v"),
    )];
    let conns = HashMap::from([(
        "q".to_string(),
        conn("Ventas PG", cfg("postgres", "pg", 5432, "d", "u", &[])),
    )]);
    let opts = PyExport {
        parameters: parameters(&nb),
        ..Default::default()
    };
    let text = python(&nb, &conns, &opts);
    assert!(!text.contains("secret"), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let s = sources(&v);
    let lines: Vec<&str> = s[1].lines().collect();
    assert!(
        lines[0].starts_with("db_password = None  # a credential"),
        "{}",
        s[1]
    );
    assert!(
        lines[0].ends_with("os.environ[\"DB_PASSWORD\"]"),
        "{}",
        s[1]
    );
    assert!(lines[1].starts_with("api_token = None  #"), "{}", s[1]);
    assert_eq!(lines[2], "origen = None");
    assert_eq!(lines[3], "region = \"norte\"");
}

#[test]
fn dataframe_names_that_clash_are_registered() {
    let mut nb = empty_nb();
    nb.cells = vec![
        cell("a", CellKind::Sql, "SELECT 1 AS x", on("Lite"), Some("pd")),
        cell(
            "b",
            CellKind::Sql,
            "SELECT * FROM pd JOIN st_read('mapa.geojson') g ON true",
            dataframes(),
            Some("geo"),
        ),
    ];
    let conns = HashMap::from([(
        "a".to_string(),
        conn("Lite", cfg("sqlite", "/tmp/a.db", 0, "", "", &[])),
    )]);
    let v: Value = serde_json::from_str(&python(&nb, &conns, &PyExport::default())).unwrap();
    let s = sources(&v);
    assert!(s[2].starts_with("pd_df = pd.read_sql("), "{}", s[2]);
    assert_eq!(s[3], "duckdb.register(\"pd\", pd_df)\ngeo = duckdb.sql(\"\"\"SELECT * FROM pd JOIN st_read('mapa.geojson') g ON true\"\"\").df()\ngeo");
    assert!(
        s[1].contains("duckdb.sql(\"INSTALL spatial; LOAD spatial\")"),
        "{}",
        s[1]
    );
}

/// DBine's DuckDB extension repository (Settings › General) goes into the
/// export before the DataFrame SQL cells' INSTALL, as an escaped literal.
#[test]
fn dataframe_sql_installs_from_the_extension_repository() {
    let mut nb = empty_nb();
    nb.cells = vec![
        cell("a", CellKind::Sql, "SELECT 1 AS x", on("Lite"), Some("pd")),
        cell(
            "b",
            CellKind::Sql,
            "SELECT * FROM pd JOIN st_read('mapa.geojson') g ON true",
            dataframes(),
            Some("geo"),
        ),
    ];
    let conns = HashMap::from([(
        "a".to_string(),
        conn("Lite", cfg("sqlite", "/tmp/a.db", 0, "", "", &[])),
    )]);
    let opts = PyExport {
        extension_repository: Some("/srv/it's \"ext\"".into()),
        ..Default::default()
    };
    let v: Value = serde_json::from_str(&python(&nb, &conns, &opts)).unwrap();
    let s = sources(&v);
    let set = "duckdb.sql(\"SET custom_extension_repository = '/srv/it''s \\\"ext\\\"'; \
               SET autoinstall_extension_repository = '/srv/it''s \\\"ext\\\"'\")";
    let at_set = s[1].find(set).unwrap_or_else(|| panic!("{}", s[1]));
    let at_install = s[1]
        .find("duckdb.sql(\"INSTALL spatial; LOAD spatial\")")
        .unwrap_or_else(|| panic!("{}", s[1]));
    assert!(at_set < at_install, "{}", s[1]);
    assert!(
        s[0].contains("DuckDB installs its extensions from `/srv/it's \"ext\"`"),
        "{}",
        s[0]
    );

    // Without one, DuckDB's own: no SET.
    let plain = python(&nb, &conns, &PyExport::default());
    assert!(!plain.contains("custom_extension_repository"), "{plain}");

    // With no DataFrame SQL cell there's no DuckDB of the notebook's own to set.
    nb.cells.truncate(1);
    let only_sql = python(&nb, &conns, &opts);
    assert!(
        !only_sql.contains("custom_extension_repository"),
        "{only_sql}"
    );
}

#[test]
fn plain_charts_become_pandas_plots() {
    let mut nb = empty_nb();
    let mut c = cell(
        "a",
        CellKind::Sql,
        "SELECT region, total FROM v",
        on("Lite"),
        Some("v"),
    );
    c.chart = Some(json!({ "view": "chart", "charts": [
        { "title": "Por región", "type": "bar", "x": "region", "y": ["total"], "agg": "sum", "sort": "value", "split": null },
        { "title": "", "type": "heatmap", "x": "region", "y": ["total"], "agg": "sum" },
        { "title": "", "type": "line", "x": "region", "y": ["total"], "agg": "none" }
    ]}));
    nb.cells = vec![c];
    let conns = HashMap::from([(
        "a".to_string(),
        conn("Lite", cfg("sqlite", "/tmp/a.db", 0, "", "", &[])),
    )]);
    let v: Value = serde_json::from_str(&python(&nb, &conns, &PyExport::default())).unwrap();
    let s = sources(&v);
    assert_eq!(
        s[3],
        "v.groupby(\"region\")[[\"total\"]].sum().sort_values(\"total\", ascending=False).plot(kind=\"bar\", title=\"Por región\")\nv.set_index(\"region\")[[\"total\"]].plot(kind=\"line\")"
    );
    assert!(s[0].contains("matplotlib"));
}

/// Writes the multi-engine notebook's SQLite + DuckDB + DataFrame SQL part
/// to `DBINE_PY_EXPORT_OUT` (a path), to run it with Jupyter:
/// `DBINE_PY_EXPORT_OUT=/tmp/x.ipynb DBINE_PY_EXPORT_DIR=/tmp cargo test -p dbine python_export_file -- --ignored`.
#[test]
#[ignore]
fn python_export_file() {
    let out = std::env::var("DBINE_PY_EXPORT_OUT").expect("DBINE_PY_EXPORT_OUT");
    let dir = std::env::var("DBINE_PY_EXPORT_DIR").expect("DBINE_PY_EXPORT_DIR");
    let mut nb = empty_nb();
    nb.cells = vec![
        cell("t", CellKind::Markdown, "# Prueba local", None, None),
        cell("a", CellKind::Sql, "SELECT id, nombre FROM clientes WHERE nombre <> ':x'", on("Lite"), Some("clientes")),
        cell("b", CellKind::Sql, "SELECT cliente, sum(total) AS total FROM ventas GROUP BY cliente", on("Duck"), Some("ventas")),
        cell("c", CellKind::Sql, "SELECT c.nombre, v.total, m.meta\nFROM clientes c\nJOIN ventas v ON v.cliente = c.id\nJOIN read_csv('metas.csv') m ON m.cliente = c.id\nORDER BY c.nombre", dataframes(), Some("cruce")),
        cell("d", CellKind::Sql, "SELECT count(*) AS n FROM cruce", dataframes(), Some("total")),
    ];
    let conns = HashMap::from([
        (
            "a".to_string(),
            conn(
                "Lite",
                cfg("sqlite", &format!("{dir}/crm.db"), 0, "", "", &[]),
            ),
        ),
        (
            "b".to_string(),
            conn(
                "Duck",
                cfg("duckdb", &format!("{dir}/ventas.duckdb"), 0, "", "", &[]),
            ),
        ),
    ]);
    std::fs::write(out, python(&nb, &conns, &PyExport::default())).unwrap();
}

/// Writes a notebook of Weaviate cells (a SEARCH, an AGGREGATE, a GraphQL
/// query and a REST read) on `DBINE_TEST_WEAVIATE_URL` and its gRPC port
/// (`DBINE_TEST_WEAVIATE_GRPC_PORT`) to `DBINE_PY_EXPORT_OUT`, to run it
/// against the server: its collection is the caller's.
#[test]
#[ignore]
fn python_export_weaviate_file() {
    let out = std::env::var("DBINE_PY_EXPORT_OUT").expect("DBINE_PY_EXPORT_OUT");
    let url = std::env::var("DBINE_TEST_WEAVIATE_URL").expect("DBINE_TEST_WEAVIATE_URL");
    let port = std::env::var("DBINE_TEST_WEAVIATE_GRPC_PORT").unwrap_or_else(|_| "25068".into());
    let class = std::env::var("DBINE_PY_EXPORT_CLASS").unwrap_or_else(|_| "DbinePyExport".into());
    let mut nb = empty_nb();
    nb.cells = vec![
        cell(
            "s",
            CellKind::Sql,
            &format!("SEARCH\n{{\"collection\": \"{class}\", \"limit\": 5, \"nearVector\": {{\"vector\": [1, 0, 0]}}, \"metadata\": {{\"distance\": true, \"vector\": true}}}}"),
            on("W"),
            Some("cercanos"),
        ),
        cell(
            "a",
            CellKind::Sql,
            &format!("AGGREGATE {{\"collection\": \"{class}\", \"objectsCount\": true, \"aggregations\": [{{\"property\": \"n\", \"int\": {{\"mean\": true}}}}]}}"),
            on("W"),
            Some("cuantos"),
        ),
        cell(
            "r",
            CellKind::Sql,
            &format!("GET /v1/objects?class={class}&limit=5&include=vector"),
            on("W"),
            Some("objetos"),
        ),
    ];
    let c = cfg("weaviate", &url, 0, "", "", &[("grpc_port", &port)]);
    let conns = HashMap::from([
        ("s".to_string(), conn("W", c.clone())),
        ("a".to_string(), conn("W", c.clone())),
        ("r".to_string(), conn("W", c)),
    ]);
    std::fs::write(out, python(&nb, &conns, &PyExport::default())).unwrap();
}

/// Writes the multi-engine notebook and one with a cell per driver next to
/// `DBINE_PY_EXPORT_OUT`, to validate them with nbformat and compile their
/// cells with Python.
#[test]
#[ignore]
fn python_export_files_for_validation() {
    let out = std::env::var("DBINE_PY_EXPORT_OUT").expect("DBINE_PY_EXPORT_OUT");
    let (nb, conns) = multi_engine();
    std::fs::write(
        format!("{out}.multi.ipynb"),
        python(&nb, &conns, &PyExport::default()),
    )
    .unwrap();
    let mut nb = empty_nb();
    let mut conns = HashMap::new();
    for (i, d) in dbine_drivers::all().iter().enumerate() {
        let info = d.info();
        let id = format!("d{i}");
        let src = match info.language {
            dbine_driver::Language::Json
                if info.id.contains("mongo")
                    || info.id == "documentdb"
                    || info.id == "ferretdb" =>
            {
                "db.c.aggregate([{\"$match\": {\"a\": {\"$gt\": 1}}}])"
            }
            dbine_driver::Language::Json => "GET /x/_search\n{\"query\": {\"match_all\": {}}}",
            dbine_driver::Language::Redis => "GET a",
            dbine_driver::Language::Graphql => "{ Get { X(limit: 1) { _additional { id } } } }",
            _ => "SELECT 1",
        };
        nb.cells.push(cell(
            &id,
            CellKind::Sql,
            src,
            on(info.id),
            Some(&format!("q_{}", slug(info.id))),
        ));
        let mut c = cfg(
            info.id,
            "db.example.com",
            0,
            "db1",
            "user1",
            &[
                ("service", "S1"),
                ("warehouse", "wh"),
                ("account", "acct"),
                ("odbc_driver", "Some Driver"),
                ("dsn", "MyDsn"),
                ("project_id", "p1"),
                ("instance", "i1"),
                ("region", "eu-west-1"),
            ],
        );
        c.encrypt = i % 2 == 0;
        conns.insert(id, conn(&format!("Conn {}", info.id), c));
    }
    std::fs::write(
        format!("{out}.all.ipynb"),
        python(&nb, &conns, &PyExport::default()),
    )
    .unwrap();
}

#[test]
fn write_cells_export_as_a_comment_that_writes_nothing() {
    let (mut nb, conns) = multi_engine();
    let mut w = cell("w", CellKind::Write, "", None, None);
    w.write = Some(crate::notebook::WriteCell {
        source: Some("cruce".into()),
        target: on("CRM MSSQL"),
        schema: Some("dbo".into()),
        table: Some("resumen".into()),
        mode: dbine_driver::WriteMode::Upsert,
        keys: vec!["nombre".into()],
        ..Default::default()
    });
    nb.cells.push(w);
    let v: Value = serde_json::from_str(&python(&nb, &conns, &PyExport::default())).unwrap();
    let all = sources(&v);
    let code = all
        .iter()
        .find(|s| s.contains("to_sql"))
        .expect("the write cell");
    // Every line is a comment: running the notebook writes nothing.
    assert!(
        code.lines()
            .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#')),
        "{code}"
    );
    assert!(
        code.contains(
            "cruce.to_sql(\"resumen\", engine, schema=\"dbo\", if_exists=\"append\", index=False)"
        ),
        "{code}"
    );
    assert!(code.contains("staging table"), "{code}");
}

/// One Qdrant cell on «Vectores», exported.
fn qdrant_export(source: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("cercanos"),
    )];
    let c = cfg(
        "qdrant",
        "qdrant.example.com",
        6333,
        "",
        "",
        &[("https", "true")],
    );
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

#[test]
fn qdrant_exports_with_its_api_key_from_the_environment() {
    let (v, cell) = qdrant_export(
        "POST /collections/docs/points/query\n{\"query\": [0.1, 0.2], \"limit\": 5, \"with_payload\": true}",
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "http_vectores = requests.Session()",
        "http_vectores.base_url = \"https://qdrant.example.com:6333\"",
        // The key, when there is one, from the environment: never the saved one.
        "if os.environ.get(\"DBINE_VECTORES_API_KEY\"):\n    http_vectores.headers[\"api-key\"] = os.environ[\"DBINE_VECTORES_API_KEY\"]",
        "def qdrant_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(!setup.contains("def http_frame("), "{setup}");
    assert!(all[0].contains("DBINE_VECTORES_API_KEY"), "{}", all[0]);
    assert_eq!(
        cell,
        "cercanos = qdrant_frame(http_vectores, \"POST\", \"/collections/docs/points/query\", {\"query\": [0.1, 0.2], \"limit\": 5, \"with_payload\": True})\ncercanos"
    );
    let (what, reason) = mapping_of(&conn("Vectores", cfg("qdrant", "q", 6333, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("requests", None));
}

/// A URL host reaches the server the driver reaches: the drivers built on
/// the Elasticsearch crate's `http::base_url` (and InfluxDB's) add the port
/// field to a URL without one; CouchDB and Cosmos DB take the URL as typed.
#[test]
fn a_url_host_exports_the_port_its_driver_uses() {
    let base = |driver: &str, host: &str, port: u16| {
        super::http_base(&conn("X", cfg(driver, host, port, "", "", &[])))
    };
    for driver in [
        "qdrant",
        "elasticsearch",
        "opensearch",
        "solr",
        "influxdb",
        "influxdb3",
    ] {
        assert_eq!(
            base(driver, "https://xyz.cloud.qdrant.io/", 6333),
            "https://xyz.cloud.qdrant.io:6333",
            "{driver}"
        );
        // A port in the URL wins, and no port field leaves the URL alone.
        assert_eq!(
            base(driver, "https://h.example.com:9243", 9200),
            "https://h.example.com:9243",
            "{driver}"
        );
        assert_eq!(
            base(driver, "https://h.example.com", 0),
            "https://h.example.com",
            "{driver}"
        );
    }
    // The Elasticsearch crate and InfluxDB read an IPv6 address's port
    // after its `]`, and put the port field before the path.
    for driver in [
        "qdrant",
        "elasticsearch",
        "opensearch",
        "solr",
        "influxdb",
        "influxdb3",
    ] {
        assert_eq!(
            base(driver, "http://[::1]/solr", 8983),
            "http://[::1]:8983/solr",
            "{driver}"
        );
        assert_eq!(
            base(driver, "http://[::1]:8984/solr", 8983),
            "http://[::1]:8984/solr",
            "{driver}"
        );
    }
    for driver in ["couchdb", "cosmosdb"] {
        assert_eq!(
            base(driver, "https://h.example.com/", 5984),
            "https://h.example.com",
            "{driver}"
        );
    }
}

/// Every read the driver's read-only connections run
/// (crates/drivers/qdrant/src/readonly.rs) is exported.
#[test]
fn qdrant_reads_are_exported() {
    for (m, p) in [
        ("GET", "/collections"),
        ("GET", "/collections/demo"),
        ("GET", "/collections/demo/points/1"),
        ("GET", "/aliases"),
        ("GET", "/collections/demo/aliases"),
        ("GET", "/telemetry"),
        ("GET", "/collections/demo/snapshots"),
        ("POST", "/collections/demo/points"),
        ("POST", "/collections/demo/points/scroll"),
        ("POST", "/collections/demo/points/count"),
        ("POST", "/collections/demo/points/query"),
        ("POST", "/collections/demo/points/query/batch"),
        ("POST", "/collections/demo/points/query/groups"),
        ("POST", "/collections/demo/points/search"),
        ("POST", "/collections/demo/points/search/batch"),
        ("POST", "/collections/demo/points/search/groups"),
        ("POST", "/collections/demo/points/search/matrix/pairs"),
        ("POST", "/collections/demo/points/search/matrix/offsets"),
        ("POST", "/collections/demo/points/recommend"),
        ("POST", "/collections/demo/points/recommend/batch"),
        ("POST", "/collections/demo/points/recommend/groups"),
        ("POST", "/collections/demo/points/discover"),
        ("POST", "/collections/demo/points/discover/batch"),
        ("POST", "/collections/demo/facet"),
        ("post", "/collections/demo/points/scroll/?timeout=5"),
    ] {
        let (method, path, body) =
            http_request(&format!("{m} {p}\n{{\"limit\": 10}}"), Http::Qdrant, "")
                .unwrap_or_else(|e| panic!("{m} {p}: {e}"));
        assert_eq!(
            (method.as_str(), path.as_str(), body),
            (
                m.to_ascii_uppercase().as_str(),
                p,
                Some(json!({"limit": 10}))
            )
        );
    }
    // The console adds the leading slash: the check sees the path the driver gets.
    let (_, cell) = qdrant_export("POST collections/demo/points/scroll\n{\"limit\": 10}");
    assert_eq!(
        cell,
        "cercanos = qdrant_frame(http_vectores, \"POST\", \"/collections/demo/points/scroll\", {\"limit\": 10})\ncercanos"
    );
}

/// The export's list of `POST` reads is the driver's.
#[test]
fn qdrant_reads_are_the_drivers_allowlist() {
    let driver = include_str!("../../../crates/drivers/qdrant/src/readonly.rs");
    let list = driver
        .split("const POST_READS: &[&str] = &[")
        .nth(1)
        .and_then(|s| s.split("];").next())
        .expect("POST_READS in readonly.rs");
    let names: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
    assert_eq!(names, QDRANT_POST_READS);
}

#[test]
fn qdrant_writes_are_refused() {
    for (m, p) in [
        ("PUT", "/collections/demo"),
        ("PATCH", "/collections/demo"),
        ("DELETE", "/collections/demo"),
        ("PUT", "/collections/demo/points?wait=true"),
        ("POST", "/collections/demo/points/delete"),
        ("POST", "/collections/demo/points/payload"),
        ("PUT", "/collections/demo/points/payload"),
        ("POST", "/collections/demo/points/payload/delete"),
        ("POST", "/collections/demo/points/payload/clear"),
        ("PUT", "/collections/demo/points/vectors"),
        ("POST", "/collections/demo/points/vectors/delete"),
        ("POST", "/collections/demo/points/batch"),
        ("PUT", "/collections/demo/index"),
        ("POST", "/collections/demo/snapshots"),
        ("POST", "/collections/demo/snapshots/upload"),
        ("PUT", "/collections/demo/snapshots/recover"),
        ("POST", "/collections/aliases"),
        ("POST", "/snapshots"),
        ("POST", "/collections/demo/cluster"),
        ("HEAD", "/collections"),
    ] {
        assert_eq!(
            http_request(&format!("{m} {p}\n{{}}"), Http::Qdrant, ""),
            Err(format!(
                "`{m} {p}` changes data or settings: it isn't run from the exported notebook"
            ))
        );
    }
    let (_, cell) = qdrant_export(
        "PUT /collections/demo/points?wait=true\n{\"points\": [{\"id\": 1, \"vector\": [1, 0]}]}",
    );
    assert!(
        cell.starts_with("# TODO: not exported as Python (Vectores): `PUT /collections/demo/points?wait=true` changes data or settings")
            && cell.lines().all(|l| l.starts_with('#')),
        "{cell}"
    );
    // The other engines' checks don't take Qdrant's reads.
    for (src, flavor) in [
        ("POST /collections/demo/points/scroll", Http::Elastic),
        ("POST /collections/demo/facet", Http::OpenSearch),
        ("POST /collections/demo/points/count", Http::Solr),
        ("POST /collections/demo/points", Http::Couch),
    ] {
        assert!(
            http_request(src, flavor, "db").is_err(),
            "{flavor:?}: {src}"
        );
    }
}

/// Paths a URL parser could read another way are refused whatever the
/// method, as the driver's read-only check does.
#[test]
fn qdrant_paths_with_dot_segments_are_refused() {
    for (m, p) in [
        ("POST", "/collections/demo/points/scroll/../delete"),
        ("GET", "/collections/demo/../../snapshots/x?y"),
        ("GET", "/collections/.."),
        ("POST", "/collections/demo/points/./delete"),
        ("POST", "/collections/demo/points/%2e%2e/delete"),
        ("POST", "/collections/demo%2Fpoints/delete"),
        ("POST", "/collections/demo\\points/delete"),
        ("POST", "//collections/demo/points/scroll"),
        ("POST", "/collections//points/scroll"),
        ("POST", "/collections/demo/points/scroll#x"),
        ("GET", "/"),
    ] {
        let err = http_request(&format!("{m} {p}"), Http::Qdrant, "").unwrap_err();
        assert_eq!(
            err,
            format!("`{m} {p}` has a path a URL parser could read another way (`.` or `..`, `%`, `\\`, `#` or an empty segment): it isn't run from the exported notebook")
        );
    }
    let (_, cell) = qdrant_export("GET /collections/demo/../../snapshots");
    assert!(
        cell.starts_with("# TODO: not exported as Python (Vectores): `GET /collections/demo/../../snapshots` has a path")
            && cell.lines().all(|l| l.starts_with('#')),
        "{cell}"
    );
}

/// One Chroma cell on «Vectores», exported.
fn chroma_export(source: &str, opts: &[(&str, &str)], database: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("cercanos"),
    )];
    let c = cfg("chroma", "chroma.example.com", 8000, database, "", opts);
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

/// The token from the environment, in the header the connection uses; the
/// tenant and the database as the connection has them (the key's, from
/// `/auth/identity`, when it doesn't).
#[test]
fn chroma_exports_with_its_token_tenant_and_database() {
    let (v, cell) = chroma_export(
        "POST /collections/docs/query\n{\"query_embeddings\": [[0.1, 0.2]], \"n_results\": 5}",
        &[("ssl", "true"), ("tenant", "acme")],
        "docs_db",
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "import urllib.parse",
        "http_vectores = requests.Session()",
        "http_vectores.base_url = \"https://chroma.example.com:8000\"",
        "http_vectores.tenant = \"acme\"",
        "http_vectores.database = \"docs_db\"",
        // The key, when there is one, from the environment: never the saved one.
        "if os.environ.get(\"DBINE_VECTORES_API_KEY\"):\n    http_vectores.headers[\"X-Chroma-Token\"] = os.environ[\"DBINE_VECTORES_API_KEY\"]",
        "def chroma_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(!setup.contains("def http_frame("), "{setup}");
    assert!(all[0].contains("DBINE_VECTORES_API_KEY"), "{}", all[0]);
    assert_eq!(
        cell,
        "cercanos = chroma_frame(http_vectores, \"POST\", \"/collections/docs/query\", {\"query_embeddings\": [[0.1, 0.2]], \"n_results\": 5})\ncercanos"
    );
    // A proxy that reads Authorization: Bearer; no tenant or database.
    let (v, _) = chroma_export("GET /collections", &[("auth_header", "authorization")], "");
    let setup = &sources(&v)[1];
    for want in [
        "http_vectores.base_url = \"http://chroma.example.com:8000\"",
        "http_vectores.tenant = None",
        "http_vectores.database = None",
        "    http_vectores.headers[\"Authorization\"] = \"Bearer \" + os.environ[\"DBINE_VECTORES_API_KEY\"]",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    let (what, reason) = mapping_of(&conn("Vectores", cfg("chroma", "c", 8000, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("requests", None));
}

/// Every read the driver's read-only connections run
/// (crates/drivers/chroma/src/readonly.rs) is exported, by name or by id,
/// relative to the connection or as Chroma's own paths.
#[test]
fn chroma_reads_are_exported() {
    for (m, p) in [
        ("GET", "/collections"),
        ("GET", "/collections/docs"),
        ("GET", "/collections/docs/count"),
        ("GET", "/collections_count"),
        ("GET", "/databases"),
        ("GET", "/heartbeat"),
        ("GET", "/auth/identity"),
        ("POST", "/collections/docs/get"),
        ("POST", "/collections/docs/query"),
        ("POST", "/collections/docs/search"),
        ("POST", "/api/v2/tenants/t/databases/d/collections/docs/get"),
        (
            "post",
            "/collections/d41160cb-665e-4df2-9404-a4e4b3a97773/get/?x=1",
        ),
    ] {
        let (method, path, body) =
            http_request(&format!("{m} {p}\n{{\"limit\": 10}}"), Http::Chroma, "")
                .unwrap_or_else(|e| panic!("{m} {p}: {e}"));
        assert_eq!(
            (method.as_str(), path.as_str(), body),
            (
                m.to_ascii_uppercase().as_str(),
                p,
                Some(json!({"limit": 10}))
            )
        );
    }
    // The console adds the leading slash.
    let (_, cell) = chroma_export("POST collections/docs/get\n{\"limit\": 3}", &[], "");
    assert_eq!(
        cell,
        "cercanos = chroma_frame(http_vectores, \"POST\", \"/collections/docs/get\", {\"limit\": 3})\ncercanos"
    );
}

/// The export's list of `POST` reads is the driver's.
#[test]
fn chroma_reads_are_the_drivers_allowlist() {
    let driver = include_str!("../../../crates/drivers/chroma/src/readonly.rs");
    let list = driver
        .split("const POST_READS: &[&str] = &[")
        .nth(1)
        .and_then(|s| s.split("];").next())
        .expect("POST_READS in readonly.rs");
    let names: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
    assert_eq!(names, CHROMA_POST_READS);
}

#[test]
fn chroma_writes_and_odd_paths_are_refused() {
    for (m, p) in [
        ("POST", "/collections"),
        ("PUT", "/collections/docs"),
        ("DELETE", "/collections/docs"),
        ("POST", "/collections/docs/add"),
        ("POST", "/collections/docs/upsert"),
        ("POST", "/collections/docs/update"),
        ("POST", "/collections/docs/delete"),
        ("POST", "/collections/docs/fork"),
        ("POST", "/collections/docs/functions/attach"),
        ("POST", "/databases"),
        ("DELETE", "/databases/x"),
        ("POST", "/tenants"),
        ("PATCH", "/tenants/acme"),
        ("POST", "/reset"),
        ("HEAD", "/collections"),
        ("POST", "/collections/docs/get/x"),
    ] {
        assert_eq!(
            http_request(&format!("{m} {p}\n{{}}"), Http::Chroma, ""),
            Err(format!(
                "`{m} {p}` changes data or settings: it isn't run from the exported notebook"
            )),
            "{m} {p}"
        );
    }
    for (m, p) in [
        ("POST", "/collections/docs/get/../delete"),
        ("POST", "/collections/docs/%2e%2e/delete"),
        ("POST", "/collections//get"),
        ("POST", "/collections/docs\\delete"),
        ("GET", "/"),
    ] {
        let err = http_request(&format!("{m} {p}"), Http::Chroma, "").unwrap_err();
        assert!(
            err.contains("a URL parser could read another way"),
            "{m} {p}: {err}"
        );
    }
    let (_, cell) = chroma_export(
        "POST /collections/docs/upsert\n{\"ids\": [\"a\"], \"embeddings\": [[1, 0]]}",
        &[],
        "",
    );
    assert!(
        cell.starts_with("# TODO: not exported as Python (Vectores): `POST /collections/docs/upsert` changes data or settings")
            && cell.lines().all(|l| l.starts_with('#')),
        "{cell}"
    );
}

/// One Pinecone cell on «Vectores» (namespace `database`), exported.
fn pinecone_export(
    source: &str,
    host: &str,
    database: &str,
    opts: &[(&str, &str)],
) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "p",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("cercanos"),
    )];
    let c = cfg("pinecone", host, 0, database, "", opts);
    let text = python(
        &nb,
        &HashMap::from([("p".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

#[test]
fn pinecone_exports_with_its_api_key_from_the_environment() {
    let (v, cell) = pinecone_export(
        "POST /indexes/movies/query\n{\"vector\": [0.1, 0.2], \"topK\": 5, \"includeMetadata\": true}",
        "",
        "",
        &[],
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "http_vectores = requests.Session()",
        // No control plane: Pinecone's own, as the driver does.
        "http_vectores.base_url = \"https://api.pinecone.io\"",
        // The key from the environment, never the saved one.
        "http_vectores.headers[\"Api-Key\"] = os.environ[\"DBINE_VECTORES_API_KEY\"]",
        "http_vectores.headers[\"X-Pinecone-API-Version\"] = \"2026-04\"",
        "http_vectores.private = False",
        "def pinecone_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(!setup.contains("def http_frame("), "{setup}");
    assert!(!setup.contains("def qdrant_frame("), "{setup}");
    assert!(all[0].contains("DBINE_VECTORES_API_KEY"), "{}", all[0]);
    assert_eq!(
        cell,
        "cercanos = pinecone_frame(http_vectores, \"POST\", \"/indexes/movies/query\", {\"vector\": [0.1, 0.2], \"topK\": 5, \"includeMetadata\": True})\ncercanos"
    );
    let (what, reason) = mapping_of(&conn("Vectores", cfg("pinecone", "", 0, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("requests", None));
}

/// Pinecone Local or a private endpoint: the control plane as typed, the
/// API version the connection asks for, each index's private host, and the
/// certificate check as the connection says.
#[test]
fn pinecone_exports_the_connections_control_plane_and_version() {
    let (v, _) = pinecone_export(
        "GET /indexes",
        "http://127.0.0.1:25076/",
        "",
        &[("api_version", "2025-01"), ("private_endpoints", "true")],
    );
    let setup = &sources(&v)[1];
    for want in [
        "http_vectores.base_url = \"http://127.0.0.1:25076\"",
        "http_vectores.headers[\"X-Pinecone-API-Version\"] = \"2025-01\"",
        "http_vectores.private = True",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    let (v, _) = pinecone_export(
        "GET /indexes",
        "pinecone.internal.example.com",
        "",
        &[
            ("https", "true"),
            ("ssl_verify", "false"),
            ("ssl_ca_certs", "/etc/ca.pem"),
        ],
    );
    let setup = &sources(&v)[1];
    assert!(
        setup.contains("http_vectores.base_url = \"https://pinecone.internal.example.com:443\""),
        "{setup}"
    );
    assert!(setup.contains("http_vectores.verify = False"), "{setup}");
    // Verified against a CA of its own.
    let (v, _) = pinecone_export(
        "GET /indexes",
        "pinecone.internal.example.com",
        "",
        &[("https", "true"), ("ssl_ca_certs", "/etc/ca.pem")],
    );
    let setup = &sources(&v)[1];
    assert!(
        setup.contains("http_vectores.verify = \"/etc/ca.pem\""),
        "{setup}"
    );
}

/// The tab's namespace goes where the driver puts it: in the body of a
/// search, a write or a fetch by metadata, in the query of a fetch or a
/// list, unless the request names one; the default namespace adds none.
#[test]
fn pinecone_cells_take_the_connections_namespace() {
    let ns = |src: &str, db: &str| pinecone_export(src, "", db, &[]).1;
    assert_eq!(
        ns("POST /indexes/movies/query\n{\"topK\": 3}", "en"),
        "cercanos = pinecone_frame(http_vectores, \"POST\", \"/indexes/movies/query\", {\"topK\": 3, \"namespace\": \"en\"})\ncercanos"
    );
    assert_eq!(
        ns("POST /indexes/movies/query\n{\"topK\": 3, \"namespace\": \"fr\"}", "en"),
        "cercanos = pinecone_frame(http_vectores, \"POST\", \"/indexes/movies/query\", {\"topK\": 3, \"namespace\": \"fr\"})\ncercanos"
    );
    assert_eq!(
        ns("GET /indexes/movies/vectors/list?limit=5&fetch=true", "en es"),
        "cercanos = pinecone_frame(http_vectores, \"GET\", \"/indexes/movies/vectors/list?limit=5&fetch=true&namespace=en%20es\")\ncercanos"
    );
    assert_eq!(
        ns("GET /indexes/movies/vectors/fetch?ids=a&namespace=x", "en"),
        "cercanos = pinecone_frame(http_vectores, \"GET\", \"/indexes/movies/vectors/fetch?ids=a&namespace=x\")\ncercanos"
    );
    // The stats and the control plane take no namespace.
    assert_eq!(
        ns("POST /indexes/movies/describe_index_stats", "en"),
        "cercanos = pinecone_frame(http_vectores, \"POST\", \"/indexes/movies/describe_index_stats\")\ncercanos"
    );
    assert_eq!(
        ns("POST /indexes/movies/query\n{\"topK\": 3}", "__default__"),
        "cercanos = pinecone_frame(http_vectores, \"POST\", \"/indexes/movies/query\", {\"topK\": 3})\ncercanos"
    );
}

/// Every read the driver's read-only connections run
/// (crates/drivers/pinecone/src/readonly.rs) is exported, and the document
/// indexes' searches, fetches and lists (API 2026-07).
#[test]
fn pinecone_reads_are_exported() {
    for (m, p) in [
        ("GET", "/indexes"),
        ("GET", "/indexes/movies"),
        ("GET", "/collections"),
        ("GET", "/backups"),
        ("GET", "/restore-jobs"),
        ("GET", "/indexes/movies/backups"),
        ("GET", "/indexes/movies/vectors/fetch?ids=a"),
        ("GET", "/indexes/movies/vectors/list?limit=5&fetch=true"),
        ("GET", "/indexes/movies/namespaces"),
        ("GET", "/indexes/movies/bulk/imports"),
        ("POST", "/indexes/movies/query"),
        ("POST", "/indexes/movies/describe_index_stats"),
        ("POST", "/indexes/movies/vectors/fetch_by_metadata"),
        ("POST", "/indexes/movies/records/namespaces/en/search"),
        ("POST", "/indexes/docs/namespaces/en/documents/search"),
        ("POST", "/indexes/docs/namespaces/en/documents/fetch"),
        (
            "POST",
            "/indexes/docs/namespaces/__default__/documents/list",
        ),
        ("post", "/indexes/movies/query/"),
    ] {
        let (method, path, body) =
            http_request(&format!("{m} {p}\n{{\"topK\": 10}}"), Http::Pinecone, "")
                .unwrap_or_else(|e| panic!("{m} {p}: {e}"));
        assert_eq!(
            (method.as_str(), path.as_str(), body),
            (
                m.to_ascii_uppercase().as_str(),
                p,
                Some(json!({"topK": 10}))
            )
        );
    }
    // The console adds the leading slash.
    let (_, cell) = pinecone_export("GET indexes/movies", "", "", &[]);
    assert_eq!(
        cell,
        "cercanos = pinecone_frame(http_vectores, \"GET\", \"/indexes/movies\")\ncercanos"
    );
}

/// A document index's browse (DBine's `fetch=true&limit=` on
/// `documents/list`) lists and fetches in the export too, and the 2026-07
/// paths go with that version.
#[test]
fn pinecone_document_browse_lists_and_fetches() {
    let browse = "POST /indexes/docs/namespaces/en/documents/list?fetch=true&limit=500\n{}";
    let (method, path, _) = http_request(browse, Http::Pinecone, "").unwrap();
    assert_eq!(
        (method.as_str(), path.as_str()),
        (
            "POST",
            "/indexes/docs/namespaces/en/documents/list?fetch=true&limit=500"
        )
    );
    for needed in [
        "parts[-2:] == [\"documents\", \"list\"]",
        "\"/documents/fetch\"",
        "\"pagination_token\"",
        "parts[2] == \"namespace-aliases\"",
    ] {
        assert!(PINECONE_HELPER.contains(needed), "{needed}");
    }
}

/// The export's list of `POST` reads is the driver's.
#[test]
fn pinecone_reads_are_the_drivers_allowlist() {
    let driver = include_str!("../../../crates/drivers/pinecone/src/readonly.rs");
    let list = driver
        .split("const POST_READS: &[&str] = &[")
        .nth(1)
        .and_then(|s| s.split("];").next())
        .expect("POST_READS in readonly.rs");
    let names: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
    assert_eq!(names, PINECONE_POST_READS);
}

#[test]
fn pinecone_writes_are_refused() {
    for (m, p) in [
        ("POST", "/indexes"),
        ("POST", "/indexes/create-for-model"),
        ("PATCH", "/indexes/movies"),
        ("DELETE", "/indexes/movies"),
        ("POST", "/indexes/movies/vectors/upsert"),
        ("POST", "/indexes/movies/vectors/update"),
        ("POST", "/indexes/movies/vectors/delete"),
        ("POST", "/indexes/movies/records/namespaces/en/upsert"),
        ("POST", "/indexes/movies/namespaces"),
        ("DELETE", "/indexes/movies/namespaces/en"),
        ("POST", "/indexes/movies/bulk/imports"),
        ("DELETE", "/indexes/movies/bulk/imports/1"),
        ("POST", "/indexes/movies/backups"),
        ("POST", "/indexes/movies/backup-schedules"),
        ("POST", "/backups/b1/create-index"),
        ("DELETE", "/backups/b1"),
        ("POST", "/collections"),
        ("DELETE", "/collections/c1"),
        ("POST", "/indexes/docs/namespaces/en/documents/upsert"),
        ("POST", "/indexes/docs/namespaces/en/documents/update"),
        ("POST", "/indexes/docs/namespaces/en/documents/delete"),
        ("POST", "/indexes/docs/namespace-aliases"),
        ("PUT", "/indexes/movies"),
        ("HEAD", "/indexes"),
    ] {
        assert_eq!(
            http_request(&format!("{m} {p}\n{{}}"), Http::Pinecone, ""),
            Err(format!(
                "`{m} {p}` changes data or settings: it isn't run from the exported notebook"
            )),
            "{m} {p}"
        );
    }
    let (_, cell) = pinecone_export(
        "POST /indexes/movies/vectors/upsert\n{\"vectors\": [{\"id\": \"a\", \"values\": [1, 0]}]}",
        "",
        "",
        &[],
    );
    assert!(
        cell.starts_with("# TODO: not exported as Python (Vectores): `POST /indexes/movies/vectors/upsert` changes data or settings")
            && cell.lines().all(|l| l.starts_with('#')),
        "{cell}"
    );
}

/// Paths a URL parser could read another way are refused whatever the
/// method, as the driver's read-only check does.
#[test]
fn pinecone_paths_with_dot_segments_are_refused() {
    for (m, p) in [
        ("POST", "/indexes/movies/query/../vectors/delete"),
        ("GET", "/indexes/movies/../../backups"),
        ("POST", "/indexes/movies/%2e%2e/vectors/delete"),
        ("POST", "/indexes//query"),
        ("POST", "/indexes/movies/query#x"),
        ("GET", "/"),
    ] {
        let err = http_request(&format!("{m} {p}"), Http::Pinecone, "").unwrap_err();
        assert_eq!(
            err,
            format!("`{m} {p}` has a path a URL parser could read another way (`.` or `..`, `%`, `\\`, `#` or an empty segment): it isn't run from the exported notebook")
        );
    }
}

/// A Faiss folder's console cells: a read is `faiss_frame` (which opens
/// the index with `faiss.read_index` and runs its method), a write stays a
/// comment with why.
#[test]
fn faiss_reads_are_faiss_methods_and_writes_are_commented() {
    let (v, cell) = lance_export(
        cfg("faiss", "/data/indices", 0, "", "", &[]),
        "search docs {\"vector\": [0.1, 0.2], \"k\": 3, \"nprobe\": 8}",
    );
    let all = sources(&v);
    for want in [
        "import faiss",
        "import numpy as np",
        "faiss_vectores = \"/data/indices\"",
        "def faiss_frame(folder, command, name, body):",
        "faiss.read_index_binary(path) if binary else faiss.read_index(path)",
    ] {
        assert!(all[1].contains(want), "{want}\n{}", all[1]);
    }
    assert_eq!(
        cell,
        "docs = faiss_frame(faiss_vectores, \"search\", \"docs\", {\"vector\": [0.1, 0.2], \"k\": 3, \"nprobe\": 8})\ndocs"
    );
    let (what, reason) = mapping_of(&conn("Vectores", cfg("faiss", "/x", 0, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("faiss-cpu", None));
    let (_, cell) = lance_export(
        cfg("faiss", "~/idx", 0, "", "", &[]),
        "# leer\nreconstruct_n \"mis docs\" {\"n\": 10}",
    );
    assert_eq!(
        cell,
        "docs = faiss_frame(faiss_vectores, \"reconstruct_n\", \"mis docs\", {\"n\": 10})\ndocs"
    );
    for (source, says) in [
        ("add docs {\"vectors\": [[1, 2]]}", "changes the index"),
        ("remove_ids docs {\"ids\": [1]}", "changes the index"),
        ("search docs {\"vector\": [1], \"exact\": true}", "nprobe"),
        ("buscar docs {}", "isn't a command"),
    ] {
        let (_, cell) = lance_export(cfg("faiss", "/data/indices", 0, "", "", &[]), source);
        assert!(
            cell.starts_with('#') && cell.contains(says),
            "{source}: {cell}"
        );
    }
}

/// A notebook of one LanceDB cell `source` on connection «Vectores» (`c`);
/// the export and its last cell. Nothing of the config's secrets in it.
fn lance_export(c: ConnectionConfig, source: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("docs"),
    )];
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

/// LanceDB's SQL as the console runs it is DataFusion's over the tables;
/// in Python, DuckDB runs it over each table's Lance dataset, with no access
/// to files (nothing is read from or written to anything else), and a
/// DataFrame comes out.
#[test]
fn lancedb_reads_run_on_duckdb_over_its_tables() {
    let (v, cell) = lance_export(
        cfg("lancedb", "/data/lance", 0, "", "", &[]),
        "SELECT id, title FROM docs WHERE id > 1",
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "import lancedb",
        "import duckdb",
        "lance_vectores = lancedb.connect(\"/data/lance\")",
        "def lancedb_frame(db, sql, namespace=None):",
        "duckdb.connect(config={\"enable_external_access\": False})",
        ".to_lance()",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert_eq!(
        cell,
        "docs = lancedb_frame(lance_vectores, \"\"\"SELECT id, title FROM docs WHERE id > 1\"\"\")\ndocs"
    );
    assert!(all[0].contains("lancedb"), "{}", all[0]);
    let (what, reason) = mapping_of(&conn("Vectores", cfg("lancedb", "/x", 0, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("lancedb + duckdb", None));
    // A namespace: its tables.
    let (_, cell) = lance_export(
        cfg("lancedb", "~/lance", 0, "sales/eu", "", &[]),
        "SELECT count(*) FROM orders",
    );
    assert_eq!(
        cell,
        "docs = lancedb_frame(lance_vectores, \"\"\"SELECT count(*) FROM orders\"\"\", namespace=[\"sales\", \"eu\"])\ndocs"
    );
}

/// The console's vector search (`ORDER BY distance(…) LIMIT k`) is LanceDB's
/// own search in Python too: the same column, vector, distance, prefilter
/// and options, and the columns asked for.
#[test]
fn lancedb_vector_searches_are_lancedbs_search() {
    let (v, cell) = lance_export(
        cfg("lancedb", "/data/lance", 0, "", "", &[]),
        "SELECT id, _distance FROM docs WHERE cat = 'a' ORDER BY distance(vec, [0.1, -0.2, 3e-1], 'metric=cosine,nprobes=20') LIMIT 5",
    );
    assert_eq!(
        cell,
        "docs = lance_vectores.open_table(\"docs\").search([0.1, -0.2, 3e-1], vector_column_name=\"vec\").distance_type(\"cosine\").where(\"cat = 'a'\", prefilter=True).nprobes(20).limit(5).to_pandas()[[\"id\", \"_distance\"]]\ndocs"
    );
    assert!(!sources(&v)[1].is_empty());
    let (_, cell) = lance_export(
        cfg("lancedb", "/data/lance", 0, "ns", "", &[]),
        "select * from \"My Docs\" order by distance(\"Vec\", [1, 0], 'use_index=false') limit 3 offset 2;",
    );
    assert_eq!(
        cell,
        "docs = lance_vectores.open_table(\"My Docs\", namespace_path=[\"ns\"]).search([1, 0], vector_column_name=\"Vec\").distance_type(\"l2\").bypass_vector_index().limit(3).offset(2).to_pandas()\ndocs"
    );
}

/// What isn't a read, or needs DBine's console (`fts()`, the per-row
/// distances outside a search), is a commented cell that says why.
#[test]
fn lancedb_writes_and_console_functions_are_commented() {
    for (source, says) in [
        ("INSERT INTO docs VALUES (1)", "changes data or structure"),
        ("DELETE FROM docs", "changes data or structure"),
        ("OPTIMIZE docs", "changes data or structure"),
        ("CREATE TABLE t (id BIGINT)", "changes data or structure"),
        (
            "SELECT * FROM fts('docs', '{\"match\": {\"column\": \"t\", \"terms\": \"cat\"}}')",
            "query_type=\"fts\"",
        ),
        (
            "SELECT id, cosine_distance(vec, [1, 0]) FROM docs",
            "LanceDB's console",
        ),
        ("EXPLAIN SELECT 1", "DataFusion's"),
    ] {
        let (_, cell) = lance_export(cfg("lancedb", "/data/lance", 0, "", "", &[]), source);
        assert!(
            cell.starts_with("# TODO: not exported as Python (Vectores)")
                && cell.lines().all(|l| l.starts_with('#'))
                && cell.contains(says),
            "{source}:\n{cell}"
        );
    }
}

/// LanceDB Cloud and Enterprise: the key from the environment, never the
/// saved one; the region and the server as the connection has them. A
/// bucket's storage options stay with the secrets: a note says where to
/// set them.
#[test]
fn lancedb_cloud_and_buckets_take_their_secrets_from_the_environment() {
    let (v, _) = lance_export(
        cfg(
            "lancedb",
            "db://my-db",
            0,
            "",
            "",
            &[
                ("region", "eu-west-1"),
                ("host_override", "https://lance.example.com"),
            ],
        ),
        "SELECT 1",
    );
    let all = sources(&v);
    assert!(
        all[1].contains("lance_vectores = lancedb.connect(\"db://my-db\", api_key=os.environ[\"DBINE_VECTORES_API_KEY\"], region=\"eu-west-1\", host_override=\"https://lance.example.com\")"),
        "{}",
        all[1]
    );
    assert!(all[0].contains("DBINE_VECTORES_API_KEY"), "{}", all[0]);
    let (v, _) = lance_export(cfg("lancedb", "s3://bucket/db", 0, "", "", &[]), "SELECT 1");
    let all = sources(&v);
    assert!(
        all[1].contains("lance_vectores = lancedb.connect(\"s3://bucket/db\")"),
        "{}",
        all[1]
    );
    assert!(all[0].contains("storage options"), "{}", all[0]);
}

/// Writes a LanceDB notebook on the folder `DBINE_PY_EXPORT_DIR` (a table
/// `docs`: `id`, `title`, `vec FLOAT[2]`; one `orders` in namespace
/// `sales`) to `DBINE_PY_EXPORT_OUT`, to run its cells with Python's
/// lancedb and duckdb.
#[test]
#[ignore]
fn lancedb_export_file() {
    let out = std::env::var("DBINE_PY_EXPORT_OUT").expect("DBINE_PY_EXPORT_OUT");
    let dir = std::env::var("DBINE_PY_EXPORT_DIR").expect("DBINE_PY_EXPORT_DIR");
    let mut nb = empty_nb();
    nb.cells = vec![
        cell("a", CellKind::Sql, "SELECT id, title FROM docs WHERE id > 1 ORDER BY id", on("Lance"), Some("docs")),
        cell("b", CellKind::Sql, "SELECT id, _distance FROM docs WHERE id > 0 ORDER BY distance(vec, [1.0, 0.0], 'metric=cosine') LIMIT 1", on("Lance"), Some("near")),
        cell("c", CellKind::Sql, "SELECT sum(total) AS t FROM orders", on("Ventas"), Some("ventas")),
        cell("d", CellKind::Sql, "SELECT count(*) AS n FROM docs JOIN near USING (id)", dataframes(), Some("both")),
    ];
    let conns = HashMap::from([
        (
            "a".to_string(),
            conn("Lance", cfg("lancedb", &dir, 0, "", "", &[])),
        ),
        (
            "b".to_string(),
            conn("Lance", cfg("lancedb", &dir, 0, "", "", &[])),
        ),
        (
            "c".to_string(),
            conn("Ventas", cfg("lancedb", &dir, 0, "sales", "", &[])),
        ),
    ]);
    std::fs::write(out, python(&nb, &conns, &PyExport::default())).unwrap();
}

/// One Milvus cell on «Vectores», exported (`user`: the connection's).
fn milvus_export(source: &str, user: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "m",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("cercanos"),
    )];
    let c = cfg(
        "milvus",
        "milvus.example.com",
        19530,
        "ventas",
        user,
        &[("secure", "true")],
    );
    let text = python(
        &nb,
        &HashMap::from([("m".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

#[test]
fn milvus_exports_with_its_credentials_from_the_environment() {
    let (v, cell) = milvus_export(
        "POST /v2/vectordb/entities/search\n{\"collectionName\": \"docs\", \"data\": [[0.1, 0.2]], \"annsField\": \"v\", \"limit\": 5}",
        "root",
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "http_vectores = requests.Session()",
        "http_vectores.base_url = \"https://milvus.example.com:19530\"",
        // The tab's database, sent as DB-Name unless the body names another.
        "http_vectores.db_name = \"ventas\"",
        // The key or token when there is one, else the user and its
        // password, from the environment: never the saved ones.
        "if os.environ.get(\"DBINE_VECTORES_API_KEY\"):\n    http_vectores.headers[\"Authorization\"] = \"Bearer \" + os.environ[\"DBINE_VECTORES_API_KEY\"]\nelse:\n    http_vectores.headers[\"Authorization\"] = \"Bearer \" + \"root\" + \":\" + os.environ[\"DBINE_VECTORES_PASSWORD\"]",
        "def milvus_frame(",
        "headers={\"DB-Name\": db}",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(
        !setup.contains("def http_frame(") && !setup.contains("def qdrant_frame("),
        "{setup}"
    );
    assert!(
        all[0].contains("DBINE_VECTORES_API_KEY") && all[0].contains("DBINE_VECTORES_PASSWORD"),
        "{}",
        all[0]
    );
    assert_eq!(
        cell,
        "cercanos = milvus_frame(http_vectores, \"entities/search\", {\"collectionName\": \"docs\", \"data\": [[0.1, 0.2]], \"annsField\": \"v\", \"limit\": 5})\ncercanos"
    );
    // Without a user: only the optional key.
    let (v, _) = milvus_export("POST /v2/vectordb/collections/list", "");
    let setup = &sources(&v)[1];
    assert!(
        !setup.contains("else:") && !setup.contains("PASSWORD"),
        "{setup}"
    );
    let (what, reason) = mapping_of(&conn("Vectores", cfg("milvus", "m", 19530, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("requests", None));
}

/// Every read of the driver's read-only connections is exported, by its
/// full or its short path; everything else is refused.
#[test]
fn milvus_reads_are_exported_and_writes_refused() {
    for e in MILVUS_READS {
        for p in [
            format!("/v2/vectordb/{e}"),
            format!("/{e}"),
            format!("v2/vectordb/{e}/"),
        ] {
            let (method, endpoint, body) = http_request(
                &format!("POST {p}\n{{\"collectionName\": \"docs\"}}"),
                Http::Milvus,
                "",
            )
            .unwrap_or_else(|err| panic!("{p}: {err}"));
            assert_eq!(
                (method.as_str(), endpoint.as_str(), body),
                ("POST", *e, Some(json!({"collectionName": "docs"})))
            );
        }
    }
    let (_, cell) = milvus_export(
        "post /v2/vectordb/entities/query\n{\"collectionName\": \"docs\", \"filter\": \"id > 0\"}",
        "",
    );
    assert_eq!(
        cell,
        "cercanos = milvus_frame(http_vectores, \"entities/query\", {\"collectionName\": \"docs\", \"filter\": \"id > 0\"})\ncercanos"
    );
    for (m, p) in [
        ("POST", "/v2/vectordb/entities/insert"),
        ("POST", "/v2/vectordb/entities/upsert"),
        ("POST", "/v2/vectordb/entities/delete"),
        ("POST", "/v2/vectordb/collections/create"),
        ("POST", "/v2/vectordb/collections/drop"),
        ("POST", "/v2/vectordb/collections/load"),
        ("POST", "/v2/vectordb/collections/release"),
        ("POST", "/v2/vectordb/collections/rename"),
        ("POST", "/v2/vectordb/indexes/create"),
        ("POST", "/v2/vectordb/databases/drop"),
        ("POST", "/v2/vectordb/users/create"),
        ("POST", "/v2/vectordb/roles/grant_privilege_v2"),
        ("POST", "/v2/vectordb/snapshots/create"),
        ("POST", "/v2/vectordb/jobs/import/create"),
        ("GET", "/v2/vectordb/collections/list"),
        ("POST", "/v1/vector/query"),
        ("POST", "/v2/other/collections/list"),
    ] {
        assert_eq!(
            http_request(&format!("{m} {p}\n{{}}"), Http::Milvus, ""),
            Err(format!(
                "`{m} {p}` changes data or settings: it isn't run from the exported notebook"
            )),
            "{m} {p}"
        );
    }
    for p in [
        "/v2/vectordb/../collections/list",
        "/v2/vectordb/entities%2Fquery",
        "/v2/vectordb//entities/query",
        "/v2/vectordb/entities/query?x=1",
    ] {
        let e = http_request(&format!("POST {p}\n{{}}"), Http::Milvus, "").unwrap_err();
        assert!(e.contains("URL parser"), "{p}: {e}");
    }
    let (_, cell) = milvus_export(
        "POST /v2/vectordb/entities/insert\n{\"collectionName\": \"docs\", \"data\": [{\"id\": 1}]}",
        "",
    );
    assert!(
        cell.starts_with("# TODO: not exported as Python (Vectores): `POST /v2/vectordb/entities/insert` changes data or settings")
            && cell.lines().all(|l| l.starts_with('#')),
        "{cell}"
    );
}

/// The export's list of reads is the driver's.
#[test]
fn milvus_reads_are_the_drivers_allowlist() {
    let driver = include_str!("../../../crates/drivers/milvus/src/readonly.rs");
    let list = driver
        .split("pub const READS: &[&str] = &[")
        .nth(1)
        .and_then(|s| s.split("];").next())
        .expect("READS in readonly.rs");
    let names: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
    assert_eq!(names, MILVUS_READS);
}

/// One Ahnlich cell on «Vectores», exported (user `ana`, TLS verified
/// against a CA file, or no user and no TLS).
fn ahnlich_export(source: &str, with_user: bool) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "a",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("cercanos"),
    )];
    let c = if with_user {
        cfg(
            "ahnlich",
            "ahnlich.example.com",
            1369,
            "",
            "ana",
            &[("tls", "true"), ("ca_cert", "/certs/ca.pem")],
        )
    } else {
        let mut c = cfg("ahnlich", "127.0.0.1", 25080, "", "", &[("tls", "false")]);
        c.username = None;
        c
    };
    let text = python(
        &nb,
        &HashMap::from([("a".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

#[test]
fn ahnlich_exports_its_reads_with_the_key_from_the_environment() {
    let (v, cell) = ahnlich_export(
        "GETSIMN 2 WITH [0.1, -2.5, 3e-2] USING cosinesimilarity IN docs WHERE ((lang IN (es, \"en, us\")) AND (img != /x00ff)) SCHEMA tenant",
        true,
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "from ahnlich_client_py.grpc.services.db_service import DbServiceStub",
        "ahnlich_vectores = DbServiceStub(Channel(host=\"ahnlich.example.com\", port=1369, ssl=ssl.create_default_context(cafile=\"/certs/ca.pem\")), metadata={\"authorization\": \"Bearer \" + \"ana\" + \":\" + os.environ[\"DBINE_VECTORES_PASSWORD\"]})",
        "def ahnlich_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(all[0].contains("ahnlich-client-py"), "{}", all[0]);
    assert!(all[0].contains("DBINE_VECTORES_PASSWORD"), "{}", all[0]);
    assert_eq!(
        cell,
        "cercanos = ahnlich_frame(await ahnlich_vectores.get_sim_n(ahnlich_query.GetSimN(store=\"docs\", search_input=ahnlich_keyval.StoreKey(key=[0.1, -2.5, 0.03]), closest_n=2, algorithm=ahnlich_algorithms.Algorithm.CosineSimilarity, condition=ahnlich_predicates.PredicateCondition(and_=ahnlich_predicates.AndCondition(left=ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate(in_=ahnlich_predicates.In(key=\"lang\", values=[ahnlich_metadata.MetadataValue(raw_string=\"es\"), ahnlich_metadata.MetadataValue(raw_string=\"en, us\")]))), right=ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate(not_equals=ahnlich_predicates.NotEquals(key=\"img\", value=ahnlich_metadata.MetadataValue(image=bytes.fromhex(\"00ff\"))))))), schema=\"tenant\")))\ncercanos"
    );
    let (what, reason) = mapping_of(&conn("Vectores", cfg("ahnlich", "h", 1369, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("ahnlich-client-py", None));
}

/// Without a user the server asks for nothing; without TLS, plain text.
#[test]
fn ahnlich_without_a_user_or_tls() {
    let (v, cell) = ahnlich_export(
        "LISTSTOREENTRIES \"my docs\" LIMIT 50 WHERE (lang = es)",
        false,
    );
    let setup = &sources(&v)[1];
    assert!(
        setup.contains("ahnlich_vectores = DbServiceStub(Channel(host=\"127.0.0.1\", port=25080))"),
        "{setup}"
    );
    assert!(!setup.contains("authorization"), "{setup}");
    assert_eq!(
        cell,
        "cercanos = ahnlich_frame(await ahnlich_vectores.list_store_entries(ahnlich_query.ListStoreEntries(store=\"my docs\", limit=50, condition=ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate(equals=ahnlich_predicates.Equals(key=\"lang\", value=ahnlich_metadata.MetadataValue(raw_string=\"es\")))))))\ncercanos"
    );
}

/// Every read the driver's read-only connections run
/// (crates/drivers/ahnlich/src/readonly.rs) is exported; a cell of several
/// keeps the last one's answer.
#[test]
fn ahnlich_reads_are_exported() {
    for (src, call) in [
        ("PING", "await ahnlich_vectores.ping(ahnlich_query.Ping())"),
        ("INFOSERVER", "await ahnlich_vectores.info_server(ahnlich_query.InfoServer())"),
        ("LISTCLIENTS", "await ahnlich_vectores.list_clients(ahnlich_query.ListClients())"),
        ("LISTSTORES", "await ahnlich_vectores.list_stores(ahnlich_query.ListStores())"),
        ("liststores schema a", "await ahnlich_vectores.list_stores(ahnlich_query.ListStores(schema=\"a\"))"),
        ("GETSTORE docs", "await ahnlich_vectores.get_store(ahnlich_query.GetStore(store=\"docs\"))"),
        ("LISTSTOREENTRIES docs LIMIT 2 CURSOR 0a1f", "await ahnlich_vectores.list_store_entries(ahnlich_query.ListStoreEntries(store=\"docs\", limit=2, cursor=\"0a1f\"))"),
        ("GETKEY ([1, 2], [3, 4]) IN docs", "await ahnlich_vectores.get_key(ahnlich_query.GetKey(store=\"docs\", keys=[ahnlich_keyval.StoreKey(key=[1.0, 2.0]), ahnlich_keyval.StoreKey(key=[3.0, 4.0])]))"),
        ("GETPRED ((a = x) OR (b NOT IN (1, 2))) IN docs", "await ahnlich_vectores.get_pred(ahnlich_query.GetPred(store=\"docs\", condition=ahnlich_predicates.PredicateCondition(or_=ahnlich_predicates.OrCondition(left=ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate(equals=ahnlich_predicates.Equals(key=\"a\", value=ahnlich_metadata.MetadataValue(raw_string=\"x\")))), right=ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate(not_in=ahnlich_predicates.NotIn(key=\"b\", values=[ahnlich_metadata.MetadataValue(raw_string=\"1\"), ahnlich_metadata.MetadataValue(raw_string=\"2\")]))))))))"),
        ("GETSIMN 1 WITH [0.5, 0.5] USING hnsw IN docs", "await ahnlich_vectores.get_sim_n(ahnlich_query.GetSimN(store=\"docs\", search_input=ahnlich_keyval.StoreKey(key=[0.5, 0.5]), closest_n=1, algorithm=ahnlich_algorithms.Algorithm.HNSW))"),
        ("GETSIMN 1 WITH [1] USING kdtree IN docs", "algorithm=ahnlich_algorithms.Algorithm.KDTree"),
        ("GETSIMN 1 WITH [1] USING euclideandistance IN docs", "algorithm=ahnlich_algorithms.Algorithm.EuclideanDistance"),
        ("GETSIMN 1 WITH [1] USING dotproductsimilarity IN docs", "algorithm=ahnlich_algorithms.Algorithm.DotProductSimilarity"),
    ] {
        let (_, cell) = ahnlich_export(src, false);
        assert!(cell.starts_with("cercanos = ahnlich_frame("), "{src}: {cell}");
        assert!(cell.contains(call), "{src}:\n{cell}\nwanted: {call}");
    }
    // Several reads: each one runs, the last one's answer is the frame.
    let (_, cell) = ahnlich_export("# the stores\nLISTSTORES; PING\nGETSTORE docs", false);
    assert_eq!(
        cell,
        "await ahnlich_vectores.list_stores(ahnlich_query.ListStores())\nawait ahnlich_vectores.ping(ahnlich_query.Ping())\ncercanos = ahnlich_frame(await ahnlich_vectores.get_store(ahnlich_query.GetStore(store=\"docs\")))\ncercanos"
    );
}

/// The export's reads are the driver's read-only allowlist.
#[test]
fn ahnlich_reads_are_the_drivers_allowlist() {
    let driver = include_str!("../../../crates/drivers/ahnlich/src/readonly.rs");
    let list = driver
        .split("pub const READS: &str = \"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("READS in readonly.rs");
    let names: Vec<&str> = list
        .split([',', ' '])
        .filter(|w| !w.is_empty() && *w != "y")
        .collect();
    assert_eq!(names, AHNLICH_READS);
}

#[test]
fn ahnlich_writes_and_bad_commands_are_refused() {
    for src in [
        "SET (([1, 2], {a: b})) IN docs",
        "UPSERT (NONE, {a: c}) WHERE (a = b) IN docs",
        "DELKEY ([1, 2]) IN docs",
        "DELPRED (a = b) IN docs",
        "DROPSTORE docs",
        "CLEARSTORE docs",
        "DROPSCHEMA a",
        "CREATESTORE docs DIMENSION 2",
        "CREATEPREDINDEX (a) IN docs",
        "DROPPREDINDEX (a) IN docs",
        "CREATENONLINEARALGORITHMINDEX (kdtree) IN docs",
        "DROPNONLINEARALGORITHMINDEX (kdtree) IN docs",
        "LISTSTORES\nDROPSTORE docs",
    ] {
        let (_, cell) = ahnlich_export(src, false);
        assert!(
            cell.starts_with("# TODO: not exported as Python (Vectores): `")
                && cell.contains("changes data or settings")
                && cell.lines().all(|l| l.starts_with('#')),
            "{src}: {cell}"
        );
    }
    for (src, says) in [
        ("GETSIMN 2 WITH [] USING cosinesimilarity IN docs", "empty"),
        ("GETKEY ([1, 2]) docs", "IN"),
        ("GETSIMN 2 WITH [1] USING manhattan IN docs", "algorithm"),
        ("GET x", "isn't one of Ahnlich's commands"),
        ("GETPRED (a ~ b) IN docs", "condition"),
        ("", "no command"),
    ] {
        let (_, cell) = ahnlich_export(src, false);
        assert!(
            cell.starts_with("# TODO: not exported as Python (Vectores): ") && cell.contains(says),
            "{src}: {cell}"
        );
    }
}

/// One cell on the AI proxy «Textos», exported (no user, no TLS).
fn ahnlich_ai_export(source: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "a",
        CellKind::Sql,
        source,
        on("Textos"),
        Some("hallados"),
    )];
    let mut c = cfg(
        "ahnlich-ai",
        "127.0.0.1",
        25081,
        "",
        "",
        &[("tls", "false")],
    );
    c.username = None;
    let text = python(
        &nb,
        &HashMap::from([("a".to_string(), conn("Textos", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

/// The AI proxy's reads: its text (or image) inputs as `StoreInput`s, through
/// its own service and query module; its writes refused.
#[test]
fn ahnlich_ai_exports_its_reads() {
    let (v, cell) = ahnlich_ai_export(
        "GETSIMN 2 WITH [\"a sleeping cat, really\"] USING cosinesimilarity PREPROCESSACTION nopreprocessing IN docs WHERE (lang = en)",
    );
    let setup = &sources(&v)[1];
    for want in [
        "from ahnlich_client_py.grpc.services.ai_service import AiServiceStub",
        "from ahnlich_client_py.grpc.ai import preprocess as ahnlich_preprocess, query as ahnlich_ai_query",
        "ahnlich_textos = AiServiceStub(Channel(host=\"127.0.0.1\", port=25081))",
        "def ahnlich_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert_eq!(
        cell,
        "hallados = ahnlich_frame(await ahnlich_textos.get_sim_n(ahnlich_ai_query.GetSimN(store=\"docs\", search_input=ahnlich_keyval.StoreInput(raw_string=\"a sleeping cat, really\"), closest_n=2, algorithm=ahnlich_algorithms.Algorithm.CosineSimilarity, preprocess_action=ahnlich_preprocess.PreprocessAction.NoPreprocessing, condition=ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate(equals=ahnlich_predicates.Equals(key=\"lang\", value=ahnlich_metadata.MetadataValue(raw_string=\"en\")))))))\nhallados"
    );
    let (_, cell) = ahnlich_ai_export("GETKEY ([el perro], [/x00ff]) IN docs");
    assert_eq!(
        cell,
        "hallados = ahnlich_frame(await ahnlich_textos.get_key(ahnlich_ai_query.GetKey(store=\"docs\", keys=[ahnlich_keyval.StoreInput(raw_string=\"el perro\"), ahnlich_keyval.StoreInput(image=bytes.fromhex(\"00ff\"))])))\nhallados"
    );
    let (_, cell) = ahnlich_ai_export("LISTSTORES; GETSTORE docs");
    assert!(
        cell.contains("await ahnlich_textos.get_store(ahnlich_ai_query.GetStore(store=\"docs\"))"),
        "{cell}"
    );
    for src in [
        "SET (([x], {a: b})) IN docs",
        "UPSERT ([x], NONE) WHERE (a = b) IN docs",
        "PURGESTORES",
        "DELKEY ([x]) IN docs",
        "CREATESTORE docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2",
    ] {
        let (_, cell) = ahnlich_ai_export(src);
        assert!(
            cell.contains("changes data or settings") && cell.lines().all(|l| l.starts_with('#')),
            "{src}: {cell}"
        );
    }
    let (what, reason) = mapping_of(&conn("Textos", cfg("ahnlich-ai", "h", 1370, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("ahnlich-client-py", None));
}

/// One Weaviate cell on «Vectores», exported.
fn weaviate_export(source: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "w",
        CellKind::Sql,
        source,
        on("Vectores"),
        Some("cercanos"),
    )];
    let c = cfg(
        "weaviate",
        "weaviate.example.com",
        8080,
        "",
        "",
        &[("https", "true")],
    );
    let text = python(
        &nb,
        &HashMap::from([("w".to_string(), conn("Vectores", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

#[test]
fn weaviate_exports_graphql_and_rest_reads_with_its_key_from_the_environment() {
    let q = "{ Get { Article(nearVector: {vector: [0.1, 0.2]}, limit: 5) { title _additional { id distance } } } }";
    let (v, cell) = weaviate_export(q);
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "http_vectores = requests.Session()",
        "http_vectores.base_url = \"https://weaviate.example.com:8080\"",
        // The key, when there is one, from the environment: never the saved one.
        "if os.environ.get(\"DBINE_VECTORES_API_KEY\"):\n    http_vectores.headers[\"Authorization\"] = \"Bearer \" + os.environ[\"DBINE_VECTORES_API_KEY\"]",
        "def weaviate_graphql(",
        "def weaviate_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(
        !setup.contains("def http_frame(") && !setup.contains("def qdrant_frame("),
        "{setup}"
    );
    assert!(all[0].contains("DBINE_VECTORES_API_KEY"), "{}", all[0]);
    // As a script, in a triple-quoted string: GraphQL's own quotes stay.
    assert_eq!(
        cell,
        format!(
            "cercanos = weaviate_graphql(http_vectores, {})\ncercanos",
            super::py_block(q)
        )
    );
    // A REST read.
    let (_, cell) = weaviate_export("GET /v1/objects?class=Article&limit=10&include=vector");
    assert_eq!(
        cell,
        "cercanos = weaviate_frame(http_vectores, \"GET\", \"/v1/objects?class=Article&limit=10&include=vector\")\ncercanos"
    );
    // GraphQL through REST is GraphQL.
    let (_, cell) = weaviate_export(
        "POST /v1/graphql\n{\"query\": \"{ Aggregate { Article { meta { count } } } }\"}",
    );
    assert_eq!(
        cell,
        "cercanos = weaviate_graphql(http_vectores, \"\"\"{ Aggregate { Article { meta { count } } } }\"\"\")\ncercanos"
    );
    let (what, reason) = mapping_of(&conn("Vectores", cfg("weaviate", "w", 8080, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("requests", None));
}

/// What the driver's read-only connections run (crates/drivers/weaviate/src/readonly.rs)
/// is exported, and nothing else.
#[test]
fn weaviate_reads_match_the_drivers_read_only_check() {
    for (m, p, b) in [
        ("GET", "/v1/schema", None),
        (
            "GET",
            "/v1/objects/Article/00000000-0000-0000-0000-000000000001",
            None,
        ),
        (
            "HEAD",
            "/v1/objects/Article/00000000-0000-0000-0000-000000000001",
            None,
        ),
        ("GET", "/v1/nodes?output=verbose", None),
        (
            "POST",
            "/v1/objects/validate",
            Some(json!({"class": "Article"})),
        ),
        (
            "POST",
            "/v1/authz/roles/viewer/has-permission",
            Some(json!({})),
        ),
        (
            "post",
            "/v1/graphql/batch",
            Some(json!([{"query": "{ Get { A { x } } }"}])),
        ),
    ] {
        let text = match &b {
            Some(b) => format!("{m} {p}\n{b}"),
            None => format!("{m} {p}"),
        };
        let got = super::weaviate_cell(&text).unwrap_or_else(|e| panic!("{m} {p}: {e}"));
        assert_eq!(
            got,
            super::WeaviateCell::Rest(m.to_ascii_uppercase(), p.to_string(), b),
            "{m} {p}"
        );
    }
    for (m, p, b) in [
        ("POST", "/v1/schema", "{}"),
        ("PUT", "/v1/schema/A", "{}"),
        ("DELETE", "/v1/schema/A", ""),
        ("POST", "/v1/objects", "{}"),
        ("PATCH", "/v1/objects/A/1", "{}"),
        ("POST", "/v1/batch/objects", "{}"),
        ("DELETE", "/v1/batch/objects", "{}"),
        ("POST", "/v1/backups/filesystem", "{}"),
        ("POST", "/v1/authz/roles", "{}"),
        (
            "POST",
            "/v1/graphql/batch",
            "[{\"query\": \"mutation { x }\"}]",
        ),
    ] {
        let err = super::weaviate_cell(&format!("{m} {p}\n{b}")).unwrap_err();
        assert_eq!(
            err,
            format!("`{m} {p}` changes data or settings: it isn't run from the exported notebook"),
            "{m} {p}"
        );
    }
    for p in [
        "/v1/objects/../schema",
        "/v1/objects/%2e%2e/batch",
        "//v1/schema",
        "/v1/schema#x",
    ] {
        let err = super::weaviate_cell(&format!("GET {p}")).unwrap_err();
        assert!(err.contains("could read another way"), "{p}: {err}");
    }
    // A GraphQL mutation or subscription: refused, as read-only connections do.
    for q in [
        "mutation { Delete { A } }",
        "subscription { x }",
        "{ Get { A { x } } }\nmutation M { y }",
    ] {
        let err = super::weaviate_cell(q).unwrap_err();
        assert!(err.contains("mutation or a subscription"), "{q}: {err}");
    }
    // A comment line on top stays the query's.
    assert_eq!(
        super::weaviate_cell("# the news\n{ Get { A { x } } }").unwrap(),
        super::WeaviateCell::Graphql("# the news\n{ Get { A { x } } }".into())
    );
    // One unit per cell.
    let err = super::weaviate_cell("GET /v1/schema\n\n{ Get { A { x } } }").unwrap_err();
    assert!(
        err.contains("one search, GraphQL query or REST request"),
        "{err}"
    );
    let (_, cell) = weaviate_export("DELETE /v1/schema/Article");
    assert!(
        cell.starts_with("# TODO: not exported as Python (Vectores): `DELETE /v1/schema/Article` changes data or settings")
            && cell.lines().all(|l| l.starts_with('#')),
        "{cell}"
    );
}

/// SEARCH and AGGREGATE cells (gRPC's requests as JSON) go through the
/// official client, weaviate-client v4, which searches over gRPC; GraphQL
/// and REST cells stay as they were.
#[test]
fn weaviate_exports_search_and_aggregate_through_the_official_client() {
    let req = "{\"collection\": \"Article\", \"limit\": 5,\n \"nearVector\": {\"vector\": [0.1, 0.2]}, \"metadata\": {\"distance\": true}}";
    let (v, cell) = weaviate_export(&format!("# the nearest\nSEARCH\n{req}"));
    assert_eq!(
        cell,
        format!(
            "cercanos = weaviate_search(http_vectores, {})\ncercanos",
            super::py_block(req)
        )
    );
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "import weaviate",
        "import struct",
        "from google.protobuf import json_format",
        // Its gRPC address: Weaviate's default port on the REST server.
        "http_vectores.grpc_address = (\"weaviate.example.com\", 50051)",
        "def weaviate_grpc(",
        "weaviate.connect_to_custom(",
        "grpc_secure=secure",
        "def weaviate_search(",
        "def weaviate_aggregate(",
        "def weaviate_value(",
        "req.uses_127_api = True",
        "_connection.grpc_search(req)",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert!(all[0].contains("weaviate-client"), "{}", all[0]);
    // On one line too; an AGGREGATE.
    let (_, cell) = weaviate_export("search {\"collection\": \"Article\"}");
    assert_eq!(
        cell,
        "cercanos = weaviate_search(http_vectores, \"\"\"{\"collection\": \"Article\"}\"\"\")\ncercanos"
    );
    let (_, cell) =
        weaviate_export("AGGREGATE\n{\"collection\": \"Article\", \"objectsCount\": true}");
    assert!(
        cell.starts_with("cercanos = weaviate_aggregate(http_vectores, "),
        "{cell}"
    );
    // Not one JSON object: not exported, with the reason.
    for (src, why) in [
        ("SEARCH [1]", "one JSON object"),
        ("SEARCH {\"collection\": \"A\"} {}", "split the cell"),
        ("SEARCH {\"collection\": \"A\"", "one JSON object"),
    ] {
        let err = super::weaviate_cell(src).unwrap_err();
        assert!(err.contains(why), "{src}: {err}");
    }
    // GraphQL and REST alone: no official client, its packages nor its helpers.
    let (v, _) = weaviate_export("{ Get { Article { title } } }");
    let all = sources(&v);
    assert!(!all[1].contains("def weaviate_search("), "{}", all[1]);
    assert!(!all[0].contains("weaviate-client"), "{}", all[0]);
}

/// The gRPC address as the driver works it out: Weaviate Cloud's own name
/// on 443, the connection's fields.
#[test]
fn weaviate_grpc_address_is_the_drivers() {
    let at = |host: &str, opts: &[(&str, &str)]| {
        super::weaviate_grpc_address(&conn("V", cfg("weaviate", host, 8080, "", "", opts)))
    };
    assert_eq!(at("localhost", &[]), ("localhost".into(), 50051));
    assert_eq!(
        at("https://xyz.c0.europe-west3.gcp.weaviate.cloud", &[]),
        ("grpc-xyz.c0.europe-west3.gcp.weaviate.cloud".into(), 443)
    );
    assert_eq!(
        at("abc.weaviate.network", &[]),
        ("abc.grpc.weaviate.network".into(), 443)
    );
    assert_eq!(
        at("db.example.com", &[("grpc_port", "25068")]),
        ("db.example.com".into(), 25068)
    );
    assert_eq!(
        at("db.example.com", &[("grpc_host", "grpc.example.com:9443")]),
        ("grpc.example.com".into(), 9443)
    );
}

/// The export's REST reads are the driver's.
#[test]
fn weaviate_reads_are_the_drivers_allowlist() {
    let driver = include_str!("../../../crates/drivers/weaviate/src/readonly.rs");
    for post in [
        "[\"v1\", \"graphql\"]",
        "[\"v1\", \"graphql\", \"batch\"]",
        "[\"v1\", \"objects\", \"validate\"]",
        "[\"v1\", \"authz\", \"roles\", _, \"has-permission\"]",
        "[\"v1\", \"search\", _, _] | [\"v1\", \"aggregate\", _]",
    ] {
        assert!(
            driver.contains(post),
            "{post} isn't in the driver's allowlist anymore"
        );
    }
}

fn helixdb_export(source: &str) -> (Value, String) {
    let mut nb = empty_nb();
    nb.cells = vec![cell(
        "q",
        CellKind::Sql,
        source,
        on("Grafo"),
        Some("cercanos"),
    )];
    let c = cfg(
        "helixdb",
        "gw.example.com",
        443,
        "",
        "",
        &[("https", "true"), ("database_id", "db-1")],
    );
    let text = python(
        &nb,
        &HashMap::from([("q".to_string(), conn("Grafo", c))]),
        &PyExport::default(),
    );
    assert!(!text.contains(MARK), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let last = sources(&v).into_iter().last().unwrap();
    (v, last)
}

#[test]
fn helixdb_exports_cypher_sql_and_native_reads_with_its_key_from_the_environment() {
    let (v, cell) = helixdb_export("MATCH (d:Doc) RETURN d.title AS t LIMIT 5;");
    let all = sources(&v);
    let setup = &all[1];
    for want in [
        "http_grafo = requests.Session()",
        "http_grafo.base_url = \"https://gw.example.com:443\"",
        "if os.environ.get(\"DBINE_GRAFO_API_KEY\"):\n    http_grafo.headers[\"Authorization\"] = \"Bearer \" + os.environ[\"DBINE_GRAFO_API_KEY\"]",
        "http_grafo.headers[\"X-Helix-Database-Id\"] = \"db-1\"",
        "def helixdb_frame(",
    ] {
        assert!(setup.contains(want), "{want}\n{setup}");
    }
    assert_eq!(
        cell,
        "cercanos = helixdb_frame(http_grafo, \"/v2/cypher\", {\"query\": \"MATCH (d:Doc) RETURN d.title AS t LIMIT 5\"})\ncercanos"
    );
    let (_, cell) = helixdb_export("SELECT title FROM Doc WHERE year > 2020");
    assert_eq!(
        cell,
        "cercanos = helixdb_frame(http_grafo, \"/v2/sql\", {\"query\": \"SELECT title FROM Doc WHERE year > 2020\"})\ncercanos"
    );
    let read =
        r#"{"request_type": "read", "query": {"read": {"entries": [], "returns": ["hits"]}}}"#;
    for src in [read.to_string(), format!("POST /v2/query\n{read}")] {
        let (_, cell) = helixdb_export(&src);
        assert_eq!(
            cell,
            "cercanos = helixdb_frame(http_grafo, \"/v2/query\", {\"request_type\": \"read\", \"query\": {\"read\": {\"entries\": [], \"returns\": [\"hits\"]}}})\ncercanos",
            "{src}"
        );
    }
    let (what, reason) = mapping_of(&conn("Grafo", cfg("helixdb", "h", 6969, "", "", &[])));
    assert_eq!((what.as_str(), reason), ("requests", None));
}

#[test]
fn helixdb_writes_are_refused() {
    for src in [
        "CREATE (:Doc {title: 'x'})",
        "MATCH (d:Doc) DETACH DELETE d",
        "MATCH (d:Doc) SET d.x = 1 RETURN d",
        "DELETE FROM Doc WHERE year = 1",
        "INSERT INTO Doc (title) VALUES ('x')",
        r#"{"request_type": "write", "query": {"write": {"entries": [], "returns": []}}}"#,
        "POST /v2/query\n{\"request_type\": \"read\", \"query\": {\"write\": {\"entries\": []}}}",
        "PUT /v2/query\n{}",
    ] {
        let (_, cell) = helixdb_export(src);
        assert!(
            cell.starts_with("# TODO: not exported as Python (Grafo):")
                && cell.contains("isn't run from the exported notebook")
                && cell.lines().all(|l| l.starts_with('#')),
            "{src}\n{cell}"
        );
    }
}
