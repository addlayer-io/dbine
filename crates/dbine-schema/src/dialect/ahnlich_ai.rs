//! Ahnlich's AI proxy (`ahnlich-ai`): a store is the table and an entry a
//! row, as the driver reads one (`database_schema`) and writes one
//! (`table_ddl`):
//!
//! - `key` is what the store's index model turns into a vector: text
//!   (`string`), or an image or audio clip (`image`, `audio`). The proxy
//!   finds an entry by that original input (`GETKEY`, `DELKEY`).
//! - The value's fields are text or bytes, as in the DB ([`super::ahnlich`]).
//! - The models (`query_model`, `index_model`), whether the store keeps its
//!   inputs (`store_original`) and its algorithm indexes
//!   (`algorithm_indexes`, of the keys' vectors) are the table's options.
//!
//! Decisions:
//!
//! - **The key** is a text column the model embeds: one named `key`, else
//!   the source's key when it's one text column, else the first text column;
//!   without text, the first binary column, as images. It's renamed `key`,
//!   and the store keeps its inputs (`STOREORIGINAL`), which `GETKEY`,
//!   `DELKEY`, editing and the sync need. A table without either can't be a
//!   store: said.
//! - **The model** is `all-minilm-l6-v2` for text (English, 384 numbers)
//!   and `resnet-50` for images, said: it's an option to change.
//! - **Vectors of another engine** aren't the proxy's: it stores what its
//!   model makes of each key, and a vector made by another model can't be
//!   loaded as one. They stay as text fields (their numbers), and their
//!   vector indexes are left out (the DB dialect, `ahnlich`, keeps them).
//! - **The source's key**, when it isn't the input, stays as fields with a
//!   predicate index each; everything else is text, as in the DB.

use super::{ahnlich, Caps, Dialect, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::{KeyDef, TableSchema, VectorIndex};
use std::collections::HashSet;

pub struct AhnlichAi;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: AhnlichAi = AhnlichAi;
    (driver_id == "ahnlich-ai").then_some(&D as &dyn Dialect)
}

const KEY: &str = ahnlich::KEY;

/// The source columns the conversion made text from something else
/// (numbers, dates, JSON, vectors…): their target is `string` too, but
/// they aren't text a model reads.
fn not_text(report: &Report) -> HashSet<String> {
    report
        .issues
        .iter()
        .filter(|i| matches!(i.code, IssueCode::TypeChanged | IssueCode::TypeApproximated))
        .filter_map(|i| i.object.clone())
        .collect()
}

fn source_of(t: &TableSchema, column: &str) -> String {
    t.columns
        .iter()
        .find(|c| c.name == column)
        .and_then(|c| c.options.get(crate::convert::ORIGIN))
        .cloned()
        .unwrap_or_else(|| column.to_string())
}

/// The column each entry is keyed by, and whether it's an image.
fn key_input(t: &TableSchema, report: &Report) -> Option<(String, bool)> {
    let not_text = not_text(report);
    let text: Vec<&str> = t
        .columns
        .iter()
        .filter(|c| c.data_type == "string" && !not_text.contains(&source_of(t, &c.name)))
        .map(|c| c.name.as_str())
        .collect();
    let pk = match t.primary_key.as_ref().map(|k| k.columns.as_slice()) {
        Some([c]) => Some(c.as_str()),
        _ => None,
    };
    text.iter()
        .find(|c| **c == KEY)
        .or_else(|| text.iter().find(|c| Some(**c) == pk))
        .or_else(|| text.first())
        .map(|c| (c.to_string(), false))
        .or_else(|| {
            t.columns
                .iter()
                .find(|c| c.data_type == "image")
                .map(|c| (c.name.clone(), true))
        })
}

impl Dialect for AhnlichAi {
    fn id(&self) -> &'static str {
        "ahnlich-ai"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        match t.name.as_str() {
            "string" | "" => L::Text { unicode: true },
            "image" | "audio" => L::Blob,
            _ => L::Other {
                native: t.raw.clone(),
            },
        }
    }

    /// As the DB's ([`super::ahnlich`]), but a vector is a text field.
    fn render_type(&self, t: &L) -> Rendered {
        match t {
            L::Vector { .. } => Rendered::exact("string").with(
                Severity::Warning,
                IssueCode::TypeApproximated,
                format!(
                    "{}: el proxy de IA guarda lo que su modelo hace de cada clave, no vectores de otro modelo: queda como campo de texto, con sus números, sin índice vectorial.",
                    t.describe()
                ),
            ),
            other => ahnlich::Ahnlich.render_type(other),
        }
    }

    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            // Its algorithm indexes are of the keys' vectors: an option.
            vector_indexes: false,
            vectors: false,
            ..ahnlich::Ahnlich.caps()
        }
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        use IssueCode::*;
        use Severity::*;
        let table = t.name.clone();
        t.kind = dbine_driver::kinds::COLLECTION.into();
        let name = ahnlich::store_name(&t.name);
        if name != t.name {
            report.push(
                Info,
                IdentifierRenamed,
                &table,
                Some(&table),
                format!("Nombre de almacén válido para Ahnlich: «{name}»."),
            );
            t.name = name;
        }
        let chosen = key_input(t, report);
        if let Some((c, _)) = &chosen {
            let source = source_of(t, c);
            let said = |i: &crate::issue::Issue| {
                i.code == NullabilityChanged && i.object.as_deref() == Some(source.as_str())
            };
            let not_null = report.issues.iter().any(said);
            report.issues.retain(|i| !said(i));
            if !not_null {
                report.push(Warning, NullabilityChanged, &table, Some(&source), format!("«{source}» admite nulos en el origen, y una fila sin clave no puede ser una entrada del proxy de IA: la copia se detiene en la primera."));
            }
        }
        ahnlich::reserved_fields(
            t,
            chosen
                .as_ref()
                .map(|(c, _)| c.as_str())
                .filter(|c| *c == KEY),
            &table,
            report,
        );
        let Some((c, image)) = chosen else {
            report.push(Dropped, TableChanged, &table, None, "El proxy de IA identifica cada entrada por un texto o una imagen que su modelo convierte en vector, y esta tabla no tiene columnas de texto ni binarias: el almacén no se puede crear.");
            return;
        };
        if c != KEY {
            ahnlich::rename_column(t, &c, KEY);
            report.push(Info, IdentifierRenamed, &table, Some(&c), format!("«{c}» es lo que el modelo convierte en vector, la clave de cada entrada: pasa a llamarse «key»."));
        }
        // The source's key, when it isn't the input: fields, indexed.
        let old = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
        let fields: Vec<String> = old.into_iter().filter(|x| x != KEY).collect();
        if !fields.is_empty() {
            report.push(Warning, PrimaryKeyDropped, &table, None, format!("El proxy de IA identifica cada entrada por su clave, «key», no por la del origen ({}): queda como campos de texto, con un índice de predicado por campo.", fields.join(", ")));
        }
        t.primary_key = Some(KeyDef {
            name: None,
            columns: vec![KEY.into()],
        });
        if let Some(k) = t.columns.iter_mut().find(|x| x.name == KEY) {
            k.nullable = false;
        }
        ahnlich::indexes(t, Some(KEY), &table, report);
        for col in fields {
            if t.columns.iter().any(|x| x.name == col)
                && !t.indexes.iter().any(|i| i.columns == [col.clone()])
            {
                t.indexes.push(dbine_driver::IndexDef {
                    name: col.clone(),
                    columns: vec![col],
                    ..Default::default()
                });
            }
        }
        let model = if image {
            "resnet-50"
        } else {
            "all-minilm-l6-v2"
        };
        for k in ["query_model", "index_model"] {
            t.options.entry(k.into()).or_insert_with(|| model.into());
        }
        t.options
            .entry("store_original".into())
            .or_insert_with(|| "true".into());
        report.push(Info, OptionAdded, &table, None, format!(
            "El almacén usa el modelo {model} ({}) para sus claves y sus búsquedas, y guarda cada entrada original (STOREORIGINAL), que GETKEY, DELKEY, la edición y la sincronización necesitan: los modelos se cambian en las opciones del almacén.",
            if image { "imágenes, vectores de 2048 números" } else { "textos en inglés, vectores de 384 números" }
        ));
    }

    fn vector_index(
        &self,
        _v: &VectorIndex,
        _ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        Err("el proxy de IA indexa los vectores que su modelo hace de cada clave, no los de otra columna".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn its_types_and_caps() {
        let p = |s: &str| AhnlichAi.parse_type(&parse(s));
        assert_eq!(p("string"), L::Text { unicode: true });
        assert_eq!(p("image"), L::Blob);
        let v = AhnlichAi.render_type(&L::Vector {
            dims: Some(3),
            element: dbine_driver::VectorElement::F32,
            sparse: false,
        });
        assert_eq!(v.native, "string");
        assert_eq!(v.notes[0].code, IssueCode::TypeApproximated);
        assert!(!AhnlichAi.caps().vectors && !AhnlichAi.vector_is_key());
        assert!(crate::dialect::for_driver("ahnlich-ai").is_some());
    }
}
