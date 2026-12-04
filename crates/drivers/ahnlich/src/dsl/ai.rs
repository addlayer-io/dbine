//! The AI proxy's command language (`ahnlich-cli ahnlich --agent ai`), read
//! into `ahnlich-ai`'s requests, and the helpers that write it back. An AI
//! store embeds what it's given with its models: a key is text (or an image
//! or audio clip, `/x…`, `/a…`), between brackets where the DB's language
//! has a vector.
//!
//! ```text
//! CREATESTORE docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) STOREORIGINAL
//! SET (([el perro ladra], {lang: es}), ([the cat sleeps], {lang: en})) IN docs PREPROCESSACTION modelpreprocessing
//! GETSIMN 2 WITH [un animal] USING cosinesimilarity IN docs WHERE (lang = es)
//! GETKEY ([el perro ladra]) IN docs      DELKEY ([el perro ladra]) IN docs
//! ```
//!
//! Every other command (`LISTSTORES`, `GETSTORE`, `GETPRED`, `DROPSTORE`,
//! the index commands…) is the DB's, the same request ([`super::parse`]).
//! `PREPROCESSACTION` is optional (DBine's addition): without it the model
//! prepares the input (`modelpreprocessing`).

use super::{
    clip, name, schema_clause, Command, Counted, ParseError, P, R, SCHEMA_NAME, STORE_NAME,
};
use crate::proto::ai::query as aq;
use crate::proto::ai::{AiModel, PreprocessAction};
use crate::proto::keyval::{AiStoreEntry, StoreInput};
use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};

const CLOSEST_ENTRIES: Counted = Counted {
    missing: "se esperaba cuántas entradas devolver, un número entero",
    zero: "la cantidad de entradas a devolver tiene que ser mayor que cero",
};

/// A statement of the AI proxy, read.
#[derive(Debug, Clone, PartialEq)]
pub enum AiCommand {
    /// A command the DB server has too: the same request.
    Shared(Command),
    CreateStore(aq::CreateStore),
    Set(aq::Set),
    GetKey(aq::Keys),
    DelKey(aq::Keys),
    GetSimN(aq::GetSimN),
    Upsert(aq::Upsert),
    PurgeStores,
}

/// The commands only the AI proxy has (or reads its own way).
const OWN: &[&str] = &[
    "CREATESTORE",
    "SET",
    "GETKEY",
    "DELKEY",
    "GETSIMN",
    "UPSERT",
    "PURGESTORES",
];

/// The DB's commands the AI proxy also takes.
const SHARED: &[&str] = &[
    "PING",
    "INFOSERVER",
    "LISTCLIENTS",
    "LISTSTORES",
    "LISTSTOREENTRIES",
    "GETSTORE",
    "GETPRED",
    "DELPRED",
    "DROPSTORE",
    "CLEARSTORE",
    "DROPSCHEMA",
    "CREATEPREDINDEX",
    "DROPPREDINDEX",
    "CREATENONLINEARALGORITHMINDEX",
    "DROPNONLINEARALGORITHMINDEX",
];

/// The models, as the CLI names them.
pub const MODELS: &[(&str, AiModel)] = &[
    ("all-minilm-l6-v2", AiModel::AllMiniLmL6V2),
    ("all-minilm-l12-v2", AiModel::AllMiniLmL12V2),
    ("bge-base-en-v1.5", AiModel::BgeBaseEnV15),
    ("bge-large-en-v1.5", AiModel::BgeLargeEnV15),
    ("resnet-50", AiModel::Resnet50),
    ("clip-vit-b32-image", AiModel::ClipVitB32Image),
    ("clip-vit-b32-text", AiModel::ClipVitB32Text),
    ("buffalo-l", AiModel::BuffaloL),
    ("sface-yunet", AiModel::SfaceYunet),
    ("clap-audio", AiModel::ClapAudio),
    ("clap-text", AiModel::ClapText),
    (
        "jina-embeddings-v2-base-code",
        AiModel::JinaEmbeddingsV2BaseCode,
    ),
];

/// A model's name (`all-minilm-l6-v2`).
pub fn model_name(m: i32) -> &'static str {
    MODELS
        .iter()
        .find(|(_, x)| *x as i32 == m)
        .map_or("all-minilm-l6-v2", |(n, _)| n)
}

/// What a model takes as input: `string`, `image` or `audio` (the key
/// column's type).
pub fn input_type(m: i32) -> &'static str {
    match AiModel::try_from(m) {
        Ok(
            AiModel::Resnet50 | AiModel::ClipVitB32Image | AiModel::BuffaloL | AiModel::SfaceYunet,
        ) => "image",
        Ok(AiModel::ClapAudio) => "audio",
        _ => "string",
    }
}

impl AiCommand {
    pub fn keyword(&self) -> &'static str {
        match self {
            AiCommand::Shared(c) => c.keyword(),
            AiCommand::CreateStore(_) => "CREATESTORE",
            AiCommand::Set(_) => "SET",
            AiCommand::GetKey(_) => "GETKEY",
            AiCommand::DelKey(_) => "DELKEY",
            AiCommand::GetSimN(_) => "GETSIMN",
            AiCommand::Upsert(_) => "UPSERT",
            AiCommand::PurgeStores => "PURGESTORES",
        }
    }
}

fn input_of(v: MetadataValue) -> StoreInput {
    use crate::proto::keyval::store_input::Value as Iv;
    StoreInput {
        value: v.value.map(|x| match x {
            Mv::RawString(s) => Iv::RawString(s),
            Mv::Image(b) => Iv::Image(b),
            Mv::Audio(b) => Iv::Audio(b),
        }),
    }
}

/// An input as a value (the same oneof), to write it.
pub fn value_of(i: &StoreInput) -> MetadataValue {
    use crate::proto::keyval::store_input::Value as Iv;
    MetadataValue {
        value: i.value.clone().map(|x| match x {
            Iv::RawString(s) => Mv::RawString(s),
            Iv::Image(b) => Mv::Image(b),
            Iv::Audio(b) => Mv::Audio(b),
        }),
    }
}

impl P<'_> {
    /// `[text]`, `[/x…]` or `[/a…]`.
    fn input(&mut self) -> R<StoreInput> {
        self.expect(
            b'[',
            "se esperaba la entrada entre corchetes, por ejemplo [el perro ladra]",
        )?;
        let v = self.value()?;
        self.expect(b']', "se esperaba «]» al final de la entrada")?;
        Ok(input_of(v))
    }

    /// `([a], [b])`.
    fn inputs(&mut self) -> R<Vec<StoreInput>> {
        self.expect(
            b'(',
            "se esperaban las entradas entre paréntesis, por ejemplo ([el perro ladra])",
        )?;
        let mut out = vec![self.input()?];
        while self.eat(b',') {
            out.push(self.input()?);
        }
        self.expect(b')', "se esperaba «)»")?;
        Ok(out)
    }

    fn model(&mut self) -> R<i32> {
        self.ws();
        let start = self.i;
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_alphanumeric() || b"-_.".contains(&self.b[self.i]))
        {
            self.i += 1;
        }
        let w = self.s[start..self.i].to_ascii_lowercase();
        match MODELS.iter().find(|(n, _)| *n == w) {
            Some((_, m)) => Ok(*m as i32),
            None => {
                self.i = start;
                let names: Vec<&str> = MODELS.iter().map(|(n, _)| *n).collect();
                Err(self.err(format!("se esperaba un modelo: {}", names.join(", "))))
            }
        }
    }

    /// `PREPROCESSACTION nopreprocessing | modelpreprocessing`, when it
    /// comes now.
    fn preprocess(&mut self, out: &mut i32) -> R<()> {
        if !self.kw("preprocessaction") {
            return Ok(());
        }
        let at = self.i;
        *out = match self.word().map(str::to_ascii_lowercase).as_deref() {
            Some("nopreprocessing") => PreprocessAction::NoPreprocessing as i32,
            Some("modelpreprocessing") => PreprocessAction::ModelPreprocessing as i32,
            _ => {
                self.i = at;
                return Err(self.err("se esperaba nopreprocessing o modelpreprocessing"));
            }
        };
        Ok(())
    }

    fn no_execution_provider(&mut self) -> R<()> {
        if self.kw("executionprovider") {
            return Err(self.err(
                "DBine no elige el proveedor de ejecución (EXECUTIONPROVIDER): el proxy usa el que tiene configurado",
            ));
        }
        Ok(())
    }

    fn ai_command(&mut self) -> R<AiCommand> {
        self.ws();
        let at = self.i;
        let word = self.word().map(str::to_ascii_uppercase).unwrap_or_default();
        if SHARED.contains(&word.as_str()) {
            self.i = at;
            return Ok(AiCommand::Shared(self.command()?));
        }
        if !OWN.contains(&word.as_str()) {
            self.i = at;
            let mut all: Vec<&str> = SHARED.iter().chain(OWN).copied().collect();
            all.sort_unstable();
            return Err(self.err(if word.is_empty() {
                "se esperaba un comando del proxy de IA de Ahnlich, por ejemplo LISTSTORES"
                    .to_string()
            } else {
                format!(
                    "«{word}» no es un comando del proxy de IA de Ahnlich. Los comandos: {}.",
                    all.join(", ")
                )
            }));
        }
        let preprocess = PreprocessAction::ModelPreprocessing as i32;
        Ok(match word.as_str() {
            "PURGESTORES" => AiCommand::PurgeStores,
            "UPSERT" => {
                self.expect(
                    b'(',
                    "se esperaba (entrada nueva o NONE, valores nuevos o NONE)",
                )?;
                let new_input = if self.kw("none") {
                    None
                } else {
                    Some(self.input()?)
                };
                self.expect(b',', "se esperaba «,»")?;
                let new_value = if self.kw("none") {
                    None
                } else {
                    Some(self.store_value()?)
                };
                if new_input.is_none() && new_value.is_none() {
                    return Err(
                        self.err("UPSERT cambia la entrada, los valores o ambos: no los dos NONE")
                    );
                }
                self.expect(b')', "se esperaba «)»")?;
                self.expect_kw("where")?;
                let condition = Some(self.condition()?);
                let (store, mut schema) = self.in_store()?;
                let mut r = aq::Upsert {
                    store,
                    condition,
                    new_input,
                    new_value,
                    preprocess_action: preprocess,
                    schema: None,
                };
                self.preprocess(&mut r.preprocess_action)?;
                self.no_execution_provider()?;
                self.late_schema(&mut schema)?;
                r.schema = schema;
                AiCommand::Upsert(r)
            }
            "GETKEY" | "DELKEY" => {
                let keys = self.inputs()?;
                let (store, schema) = self.in_store()?;
                let r = aq::Keys {
                    store,
                    keys,
                    schema,
                };
                if word == "GETKEY" {
                    AiCommand::GetKey(r)
                } else {
                    AiCommand::DelKey(r)
                }
            }
            "GETSIMN" => {
                let closest_n = self.uint(&CLOSEST_ENTRIES)?;
                self.expect_kw("with")?;
                let search_input = Some(self.input()?);
                self.expect_kw("using")?;
                let algorithm = self.algorithm()? as i32;
                let mut r = aq::GetSimN {
                    closest_n,
                    search_input,
                    algorithm,
                    preprocess_action: preprocess,
                    ..Default::default()
                };
                self.preprocess(&mut r.preprocess_action)?;
                self.no_execution_provider()?;
                let (store, mut schema) = self.in_store()?;
                r.store = store;
                if self.kw("where") {
                    r.condition = Some(self.condition()?);
                }
                self.late_schema(&mut schema)?;
                r.schema = schema;
                AiCommand::GetSimN(r)
            }
            "SET" => {
                self.expect(
                    b'(',
                    "se esperaban las entradas entre paréntesis, por ejemplo (([el perro ladra], {lang: es}))",
                )?;
                let mut inputs = Vec::new();
                loop {
                    self.expect(b'(', "se esperaba una entrada: ([texto], {valores})")?;
                    let key = self.input()?;
                    self.expect(b',', "se esperaba «,» entre la entrada y sus valores")?;
                    let value = self.store_value()?;
                    self.expect(b')', "se esperaba «)» al final de la entrada")?;
                    inputs.push(AiStoreEntry {
                        key: Some(key),
                        value: Some(value),
                    });
                    if self.eat(b')') {
                        break;
                    }
                    self.expect(b',', "se esperaba «,» entre entradas o «)»")?;
                }
                let (store, mut schema) = self.in_store()?;
                let mut r = aq::Set {
                    store,
                    inputs,
                    preprocess_action: preprocess,
                    schema: None,
                };
                self.preprocess(&mut r.preprocess_action)?;
                self.no_execution_provider()?;
                self.late_schema(&mut schema)?;
                r.schema = schema;
                AiCommand::Set(r)
            }
            _ => {
                // CREATESTORE
                let error_if_exists = !self.if_not_exists();
                let store = self.name(&STORE_NAME)?;
                self.expect_kw("querymodel")?;
                let query_model = self.model()?;
                self.expect_kw("indexmodel")?;
                let index_model = self.model()?;
                let mut r = aq::CreateStore {
                    store,
                    query_model,
                    index_model,
                    error_if_exists,
                    ..Default::default()
                };
                loop {
                    if r.predicates.is_empty() && self.kw("predicates") {
                        r.predicates = self.keys()?;
                    } else if r.non_linear_indices.is_empty() && self.kw("nonlinearalgorithmindex")
                    {
                        r.non_linear_indices = self.indexes()?;
                    } else if !r.store_original && self.kw("storeoriginal") {
                        r.store_original = true;
                    } else if r.schema.is_none() && self.kw("schema") {
                        r.schema = Some(self.name(&SCHEMA_NAME)?);
                    } else {
                        break;
                    }
                }
                AiCommand::CreateStore(r)
            }
        })
    }
}

/// Reads one statement of the AI proxy.
pub fn parse(text: &str) -> Result<AiCommand, ParseError> {
    let mut p = P {
        s: text,
        b: text.as_bytes(),
        i: 0,
    };
    let cmd = p.ai_command()?;
    p.ws();
    if !p.eof() {
        return Err(p.err(format!(
            "sobra texto después del comando: «{}»",
            clip(&text[p.i..], 40)
        )));
    }
    Ok(cmd)
}

/// `[text]` of an input.
pub fn input(i: &StoreInput) -> String {
    format!("[{}]", super::value(&value_of(i)))
}

/// `SET` of `entries` into `store`.
pub fn set_text(entries: &[AiStoreEntry], store: &str, schema: Option<&str>) -> String {
    let list: Vec<String> = entries
        .iter()
        .map(|e| {
            format!(
                "({}, {})",
                input(e.key.as_ref().unwrap_or(&StoreInput::default())),
                super::store_value(e.value.as_ref().unwrap_or(&Default::default()))
            )
        })
        .collect();
    format!(
        "SET ({}) {}",
        list.join(", "),
        super::in_store(store, schema)
    )
}

/// `DELKEY` of `keys` in `store`.
pub fn delkey_text(keys: &[StoreInput], store: &str, schema: Option<&str>) -> String {
    let list: Vec<String> = keys.iter().map(input).collect();
    format!(
        "DELKEY ({}) {}",
        list.join(", "),
        super::in_store(store, schema)
    )
}

/// `GETKEY` of these inputs, written as [`delkey_text`] writes them.
pub fn getkey_text(keys: &[StoreInput], store: &str, schema: Option<&str>) -> String {
    let list: Vec<String> = keys.iter().map(input).collect();
    format!(
        "GETKEY ({}) {}",
        list.join(", "),
        super::in_store(store, schema)
    )
}

/// The `CREATESTORE` of `r`.
pub fn create_text(r: &aq::CreateStore) -> String {
    let mut text = format!(
        "CREATESTORE {}{} QUERYMODEL {} INDEXMODEL {}",
        if r.error_if_exists {
            ""
        } else {
            "IF NOT EXISTS "
        },
        name(&r.store),
        model_name(r.query_model),
        model_name(r.index_model)
    );
    if !r.predicates.is_empty() {
        let keys: Vec<String> = r.predicates.iter().map(|k| name(k)).collect();
        text.push_str(&format!(" PREDICATES ({})", keys.join(", ")));
    }
    if !r.non_linear_indices.is_empty() {
        let mut all: Vec<_> = r.non_linear_indices.iter().collect();
        all.sort_by_key(|i| {
            matches!(
                i.index,
                Some(crate::proto::algorithm::nonlinear::non_linear_index::Index::Hnsw(_))
            )
        });
        let list: Vec<String> = all.into_iter().map(super::index).collect();
        text.push_str(&format!(" NONLINEARALGORITHMINDEX ({})", list.join(", ")));
    }
    if r.store_original {
        text.push_str(" STOREORIGINAL");
    }
    text.push_str(&schema_clause(r.schema.as_deref()));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::keyval::store_input::Value as Iv;

    fn text(s: &str) -> StoreInput {
        StoreInput {
            value: Some(Iv::RawString(s.into())),
        }
    }

    /// The editor's AI snippets (web/src/composables/snippets.ts), their
    /// fields filled with their defaults.
    #[test]
    fn the_editor_s_snippets_parse() {
        for c in [
            "LISTSTORES",
            "INFOSERVER",
            "LISTSTOREENTRIES store LIMIT 100",
            "GETSIMN 5 WITH [a text] USING cosinesimilarity IN store",
            "GETSIMN 5 WITH [a text] USING cosinesimilarity IN store WHERE (field = value)",
            "GETKEY ([a text]) IN store",
            "GETPRED (field = value) IN store",
            "SET (([a text], {field: value})) IN store",
            "DELKEY ([a text]) IN store",
            "CREATESTORE store QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (field) STOREORIGINAL",
            "CREATEPREDINDEX (field) IN store",
        ] {
            assert!(parse(c).is_ok(), "{c}: {:?}", parse(c));
        }
    }

    #[test]
    fn the_ai_commands() {
        match parse("CREATESTORE IF NOT EXISTS docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL bge-base-en-v1.5 PREDICATES (lang) NONLINEARALGORITHMINDEX (hnsw {distance: cosine}) STOREORIGINAL SCHEMA t").unwrap() {
            AiCommand::CreateStore(r) => {
                assert!(!r.error_if_exists && r.store_original);
                assert_eq!(r.query_model, AiModel::AllMiniLmL6V2 as i32);
                assert_eq!(r.index_model, AiModel::BgeBaseEnV15 as i32);
                assert_eq!(r.predicates, ["lang"]);
                assert_eq!(r.schema.as_deref(), Some("t"));
                assert_eq!(
                    create_text(&r),
                    "CREATESTORE IF NOT EXISTS docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL bge-base-en-v1.5 PREDICATES (lang) NONLINEARALGORITHMINDEX (hnsw {distance: cosine}) STOREORIGINAL SCHEMA t"
                );
            }
            other => panic!("{other:?}"),
        }
        match parse("SET (([el perro ladra], {lang: es}), ([\"a, b\"], {})) IN docs PREPROCESSACTION nopreprocessing").unwrap() {
            AiCommand::Set(r) => {
                assert_eq!(r.inputs.len(), 2);
                assert_eq!(r.inputs[0].key, Some(text("el perro ladra")));
                assert_eq!(r.inputs[1].key, Some(text("a, b")));
                assert_eq!(r.preprocess_action, PreprocessAction::NoPreprocessing as i32);
                assert_eq!(
                    set_text(&r.inputs, &r.store, None),
                    "SET (([el perro ladra], {lang: es}), ([\"a, b\"], {})) IN docs"
                );
            }
            other => panic!("{other:?}"),
        }
        match parse(
            "GETSIMN 3 WITH [un animal] USING cosinesimilarity IN docs WHERE (lang = es) SCHEMA t",
        )
        .unwrap()
        {
            AiCommand::GetSimN(r) => {
                assert_eq!(r.closest_n, 3);
                assert_eq!(r.search_input, Some(text("un animal")));
                assert!(r.condition.is_some());
                assert_eq!(
                    r.preprocess_action,
                    PreprocessAction::ModelPreprocessing as i32
                );
                assert_eq!(r.schema.as_deref(), Some("t"));
            }
            other => panic!("{other:?}"),
        }
        match parse("DELKEY ([a], [/x00ff]) IN docs").unwrap() {
            AiCommand::DelKey(r) => {
                assert_eq!(r.keys.len(), 2);
                assert_eq!(r.keys[1].value, Some(Iv::Image(vec![0, 255])));
                assert_eq!(
                    delkey_text(&r.keys, "docs", None),
                    "DELKEY ([a], [/x00ff]) IN docs"
                );
            }
            other => panic!("{other:?}"),
        }
        // The DB's commands, the same requests.
        assert!(matches!(
            parse("LISTSTORES").unwrap(),
            AiCommand::Shared(Command::ListStores(_))
        ));
        assert!(matches!(
            parse("GETPRED (a = b) IN docs").unwrap(),
            AiCommand::Shared(Command::GetPred(_))
        ));
        assert!(matches!(
            parse("purgestores").unwrap(),
            AiCommand::PurgeStores
        ));
        // Errors, placed.
        let e = parse("CREATESTORE docs QUERYMODEL gpt-9 INDEXMODEL x").unwrap_err();
        assert!(e.message.contains("all-minilm-l6-v2"), "{}", e.message);
        assert_eq!(e.at, 28);
        match parse("UPSERT ([el perro duerme], NONE) WHERE (lang = es) IN docs PREPROCESSACTION modelpreprocessing").unwrap() {
            AiCommand::Upsert(r) => {
                assert_eq!(r.new_input, Some(text("el perro duerme")));
                assert!(r.new_value.is_none() && r.condition.is_some());
            }
            other => panic!("{other:?}"),
        }
        assert!(parse("UPSERT (NONE, NONE) WHERE (a = b) IN docs").is_err());
        assert!(
            parse("GETSIMN 1 WITH [x] USING cosinesimilarity EXECUTIONPROVIDER cuda IN d").is_err()
        );
        // Whole sentences, not a noun put into a frame.
        assert_eq!(
            parse("GETSIMN 0 WITH [x] USING cosinesimilarity IN d")
                .unwrap_err()
                .message,
            "la cantidad de entradas a devolver tiene que ser mayor que cero"
        );
        assert_eq!(
            parse("SET (([x] {a: b})) IN d").unwrap_err().message,
            "se esperaba «,» entre la entrada y sus valores"
        );
        assert_eq!(input_type(AiModel::Resnet50 as i32), "image");
        assert_eq!(input_type(AiModel::ClapAudio as i32), "audio");
        assert_eq!(input_type(AiModel::BgeBaseEnV15 as i32), "string");
    }
}
