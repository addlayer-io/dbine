//! Ahnlich's AI proxy, `ahnlich-ai` (port 1370): a second engine of this
//! crate. Its stores live in the DB server behind it, but each entry's key
//! is what the store's index model embeds (text, an image, an audio clip),
//! and each search embeds its input with the query model. Its language is
//! the AI agent's of `ahnlich-cli` ([`crate::dsl::ai`]).
//!
//! An entry is a row: its key (text, or bytes as `0x…` hex), the
//! similarity when ranked, and its value's fields. The key comes back only
//! from a store made with `STOREORIGINAL`; without it the proxy keeps only
//! the embedding, and entries can't be found or deleted by key.

use crate::client::Client;
use crate::dsl::ai::{self as adsl, AiCommand};
use crate::dsl::{self, Command, PUBLIC};
use crate::proto::ai::server as asv;
use crate::proto::db::{query as q, server as s};
use crate::{readonly, rows, schemas_of, steps, tls_fields, unsupported};
use dbine_driver::{
    kinds, ConnectionConfig, DriverInfo, Error, Family, Field, FieldKind, Language, ObjectKindInfo,
    QueryOutcome, Result, ScriptError, Session, TlsSupport,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use steps::Step;

mod edit;
mod ops;
mod session;
mod store;
mod sync;
mod transfer;

pub const DEFAULT_PORT: u16 = 1370;

pub struct AhnlichAi;

pub(crate) fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "ahnlich-ai",
        name: "Ahnlich AI",
        family: Family::Vector,
        language: Language::Redis,
        dialect: "ahnlich-ai",
        default_port: DEFAULT_PORT,
        fields: [
            Field::host().placeholder("localhost"),
            Field::port().default_value("1370"),
            Field::username()
                .help("Solo si el proxy pide autenticación (--enable-auth): un usuario de su archivo --auth-config."),
            Field {
                label: "Clave de API",
                ..Field::password()
            }
            .help("La clave de ese usuario. Vacía si el proxy no pide autenticación."),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([
            Field::new("schemas", "Esquemas", FieldKind::Text)
                .placeholder("analytics, tenant_1")
                .help("Los esquemas que muestra el árbol además de public, separados por comas: Ahnlich no los lista.")
                .advanced(),
            Field::read_only(),
        ])
        .collect(),
        databases_label: "",
        has_schemas: true,
        object_kinds: vec![ObjectKindInfo::new(
            kinds::COLLECTION,
            "Almacenes",
            true,
            true,
            true,
        )],
    })
}

pub const QUERY_HELP: &str = "Lenguaje del proxy de IA de Ahnlich (el de ahnlich-cli con --agent ai): un comando por línea o separados por «;». Cada entrada se guarda por lo que su modelo convierte en vector: un texto, o una imagen (/x seguido de sus bytes en hexadecimal).\n\
  LISTSTORES      GETSTORE <almacén>\n\
  CREATESTORE <almacén> QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (autor) STOREORIGINAL\n\
  SET (([el perro ladra], {autor: ana})) IN <almacén>\n\
  GETSIMN 5 WITH [un animal] USING cosinesimilarity IN <almacén> WHERE (autor = ana)\n\
  GETKEY ([el perro ladra]) IN <almacén>      GETPRED (autor = ana) IN <almacén>\n\
  LISTSTOREENTRIES <almacén> LIMIT 100        DELKEY ([el perro ladra]) IN <almacén>\n\
Los modelos: all-minilm-l6-v2, all-minilm-l12-v2, bge-base-en-v1.5, bge-large-en-v1.5, clip-vit-b32-text, jina-embeddings-v2-base-code, clap-text (texto); resnet-50, clip-vit-b32-image, buffalo-l, sface-yunet (imágenes); clap-audio (audio). \
Sin STOREORIGINAL el almacén no guarda la entrada original: no se puede ver, buscar por ella ni borrarla con DELKEY.";

pub struct AiSession {
    pub(crate) client: Client,
    read_only: bool,
    user: bool,
    version: String,
    schemas: Vec<String>,
    /// Each store's index model (by schema and name), read once until a
    /// command may change it.
    models: Mutex<HashMap<(String, String), i32>>,
}

/// What connecting to the DB as its AI proxy answers.
const DB_NOT_AI: &str = "esta es la base de Ahnlich (ahnlich-db), no su proxy de IA: conectate a ella como Ahnlich, o al proxy (ahnlich-ai), por defecto en el puerto 1370";

/// Opens a session on the AI proxy.
pub(crate) async fn connect(cfg: &ConnectionConfig) -> Result<Box<dyn Session>> {
    let client = Client::connect(cfg, &tls_fields(), DEFAULT_PORT)
        .await?
        .for_ai();
    let info = match client.info_server().await {
        Ok(i) => i,
        // The DB answers its own service only: said as such.
        Err(e) => {
            let db = Client::connect(cfg, &tls_fields(), DEFAULT_PORT).await?;
            match db.info_server().await {
                Ok(_) => return Err(Error::Connect(DB_NOT_AI.into())),
                Err(_) => return Err(e),
            }
        }
    };
    let info = info
        .info
        .ok_or_else(|| Error::Connect("el servidor no dijo qué es (INFOSERVER vacío)".into()))?;
    if rows::server_type(&info) != "AI" {
        return Err(Error::Connect(DB_NOT_AI.into()));
    }
    Ok(Box::new(AiSession {
        client,
        read_only: cfg.read_only,
        user: cfg
            .username
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty()),
        version: format!("Ahnlich AI {}", info.version),
        schemas: schemas_of(cfg),
        models: Mutex::new(HashMap::new()),
    }))
}

/// What a run of `text` changes on the AI proxy, for the editor's
/// confirmation on a production connection: each statement [`reads`]
/// refuses, and one that doesn't parse.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    Some(
        dsl::statements(text)
            .into_iter()
            .filter_map(|p| {
                let stmt = &text[p.start..p.end];
                let writes = adsl::parse(stmt).map_or(true, |c| !reads(&c));
                writes.then(|| dbine_driver::Change {
                    keyword: readonly::first_word(stmt),
                    start: p.start,
                    end: p.end,
                    line: p.line,
                })
            })
            .collect(),
    )
}

/// Whether `c` only reads.
pub fn reads(c: &AiCommand) -> bool {
    match c {
        AiCommand::Shared(c) => readonly::allows(c),
        AiCommand::GetKey(_) | AiCommand::GetSimN(_) => true,
        _ => false,
    }
}

/// The commands a read-only connection runs, for its message.
pub const READS: &str = "PING, INFOSERVER, LISTCLIENTS, LISTSTORES, LISTSTOREENTRIES, GETSTORE, GETKEY, GETPRED y GETSIMN";

impl AiSession {
    /// The index model of a store (its key's input), read once.
    pub(crate) async fn index_model(&self, store: &str, schema: Option<&str>) -> Option<i32> {
        let k = (schema.unwrap_or(PUBLIC).to_string(), store.to_string());
        if let Some(m) = self
            .models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&k)
        {
            return Some(*m);
        }
        let m = self.get_store(store, schema).await.ok()?.index_model;
        self.models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(k, m);
        Some(m)
    }

    pub(crate) async fn get_store(
        &self,
        store: &str,
        schema: Option<&str>,
    ) -> Result<asv::AiStoreInfo> {
        self.client
            .call(
                "GetStore",
                q::GetStore {
                    store: store.to_string(),
                    schema: schema.map(str::to_string),
                },
            )
            .await
    }

    /// Every store of `schema`, by name.
    pub(crate) async fn stores_of(&self, schema: &str) -> Result<Vec<asv::AiStoreInfo>> {
        let schema = (schema != PUBLIC).then_some(schema);
        let list: asv::StoreList = self
            .client
            .call(
                "ListStores",
                q::ListStores {
                    schema: schema.map(str::to_string),
                },
            )
            .await?;
        let mut stores = list.stores;
        stores.sort_by_key(|s| s.name.to_lowercase());
        Ok(stores)
    }

    /// The key's type for the entries of `store`.
    async fn key_type(&self, store: &str, schema: Option<&str>) -> &'static str {
        self.index_model(store, schema)
            .await
            .map_or("string", adsl::input_type)
    }

    async fn run(&self, cmd: AiCommand, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        if self.read_only && !reads(&cmd) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {}. Solo se permiten los comandos que leen: {READS}.",
                cmd.keyword()
            )));
        }
        if !reads(&cmd) {
            self.models
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        let c = &self.client;
        match cmd {
            AiCommand::CreateStore(r) => {
                let _: s::Unit = c.call("CreateStore", r).await?;
                out.info("Almacén creado.");
            }
            AiCommand::Set(r) => {
                let set: s::Set = c.call("Set", r).await?;
                crate::upserted(out, set);
            }
            AiCommand::GetKey(r) => {
                let ty = self.key_type(&r.store, r.schema.as_deref()).await;
                let got: asv::Entries = c.call("GetKey", r).await?;
                store::push_entries(out, &got.entries, ty, false, max_rows);
            }
            AiCommand::DelKey(r) => {
                let del: s::Del = c.call("DelKey", r).await?;
                out.push_affected(del.deleted_count);
            }
            AiCommand::GetSimN(r) => {
                let ty = self.key_type(&r.store, r.schema.as_deref()).await;
                let got: asv::Entries = c.call("GetSimN", r).await?;
                store::push_entries(out, &got.entries, ty, true, max_rows);
            }
            AiCommand::Upsert(r) => {
                let set: s::Set = c.call("Upsert", r).await?;
                crate::upserted(out, set);
            }
            AiCommand::PurgeStores => {
                let del: s::Del = c
                    .call("PurgeStores", crate::proto::ai::query::PurgeStores {})
                    .await?;
                out.info(crate::dropped_stores(del.deleted_count));
            }
            AiCommand::Shared(cmd) => self.run_shared(cmd, max_rows, out).await?,
        }
        Ok(())
    }

    /// A command the DB has too: the same request, the AI proxy's answer.
    async fn run_shared(
        &self,
        cmd: Command,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let c = &self.client;
        match cmd {
            Command::Ping => {
                let _: s::Pong = c.ping().await?;
                out.info("PONG");
            }
            Command::InfoServer => {
                let info = c.info_server().await?.info.unwrap_or_default();
                rows::push_server(out, &info);
            }
            Command::ListClients => {
                let list = c.list_clients().await?;
                rows::push_clients(out, &list.clients, max_rows);
            }
            Command::ListStores(r) => {
                let list: asv::StoreList = c.call("ListStores", r).await?;
                let mut stores = list.stores;
                stores.sort_by_key(|s| s.name.to_lowercase());
                store::push_stores(out, &stores, max_rows);
            }
            Command::GetStore(r) => {
                let info: asv::AiStoreInfo = c.call("GetStore", r).await?;
                store::push_stores(out, &[info], max_rows);
            }
            Command::ListStoreEntries(r) => {
                let ty = self.key_type(&r.store, r.schema.as_deref()).await;
                let page: asv::Entries = c.call("ListStoreEntries", r).await?;
                store::push_entries(out, &page.entries, ty, false, max_rows);
                if let Some(next) = page.next_cursor {
                    out.info(format!(
                        "Hay más entradas: la página siguiente se pide con CURSOR {next}."
                    ));
                }
            }
            Command::GetPred(r) => {
                let ty = self.key_type(&r.store, r.schema.as_deref()).await;
                let got: asv::Entries = c.call("GetPred", r).await?;
                store::push_entries(out, &got.entries, ty, false, max_rows);
            }
            Command::DelPred(r) => {
                let del: s::Del = c.call("DelPred", r).await?;
                out.push_affected(del.deleted_count);
            }
            Command::ClearStore(r) => {
                let del: s::Del = c.call("ClearStore", r).await?;
                out.push_affected(del.deleted_count);
            }
            Command::DropStore(r) => {
                let del: s::Del = c.call("DropStore", r).await?;
                out.info(crate::dropped_stores(del.deleted_count));
            }
            Command::DropSchema(r) => {
                let del: s::Del = c.call("DropSchema", r).await?;
                out.info(crate::dropped_stores(del.deleted_count));
            }
            Command::CreatePredIndex(r) => {
                let made: s::CreateIndex = c.call("CreatePredIndex", r).await?;
                out.info(format!("Índices creados: {}.", made.created_indexes));
            }
            Command::CreateNonLinearAlgorithmIndex(r) => {
                let made: s::CreateIndex = c.call("CreateNonLinearAlgorithmIndex", r).await?;
                out.info(format!("Índices creados: {}.", made.created_indexes));
            }
            Command::DropPredIndex(r) => {
                let del: s::Del = c.call("DropPredIndex", r).await?;
                out.info(crate::dropped_indexes(del.deleted_count));
            }
            Command::DropNonLinearAlgorithmIndex(r) => {
                let del: s::Del = c.call("DropNonLinearAlgorithmIndex", r).await?;
                out.info(crate::dropped_indexes(del.deleted_count));
            }
            // The AI proxy's own forms are read by `dsl::ai`.
            other => {
                return Err(Error::Query(format!(
                    "{} se escribe como en el proxy de IA: con la entrada entre corchetes, por ejemplo [el perro ladra].",
                    other.keyword()
                )))
            }
        }
        Ok(())
    }

    /// The whole script, command by command.
    async fn execute_all(&self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let statements = dsl::statements(text);
        if statements.is_empty() {
            return Err(Error::Query("No hay ningún comando para ejecutar.".into()));
        }
        let own = out.current_statement.is_none();
        for (i, p) in statements.iter().enumerate() {
            let step = Step::start(out, own, i, p.start, p.line);
            let stmt = &text[p.start..p.end];
            let r = match adsl::parse(stmt) {
                Ok(cmd) => self.run(cmd, max_rows, out).await,
                Err(e) => Err(Error::from(
                    ScriptError::new(e.message)
                        .at_offset(e.at)
                        .at_line(steps::line_at(stmt, e.at)),
                )),
            };
            step.end(out, r)?;
        }
        Ok(())
    }
}

/// What the protocol doesn't offer, as the DB's.
pub(crate) fn not_here<T>(reason: &str) -> Result<T> {
    unsupported::err(reason)
}

pub(crate) fn arc() -> Arc<dyn dbine_driver::Driver> {
    Arc::new(AhnlichAi)
}

#[cfg(test)]
mod production_tests {
    use super::*;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let s = "LISTSTORES\nGETPRED (a = b) IN docs\nDELKEY ([a]) IN docs\nGETSIMN 2 WITH [perro] USING cosinesimilarity IN docs\npurgestores\nGETKEY ([a]) IN docs";
        assert_eq!(change_lines(changes(s)), [3, 5]);
        assert_eq!(
            change_lines(changes("PING\nGETKEY ([a]) IN docs")),
            Vec::<u32>::new()
        );
    }
}
