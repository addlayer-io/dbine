//! "Propiedades" of a namespace (`Session::database_properties`): where the
//! connection points and, per table, its version and history, the Lance file
//! format, its rows and files. What can be changed is each table's
//! configuration (Lance's key-value config, where the auto cleanup of old
//! versions lives) and its schema's metadata, each a JSON object of texts;
//! the change is `ALTER TABLE … REPLACE CONFIG / METADATA`, which leaves
//! exactly the keys given.

use crate::maint;
use crate::query::lance_err;
use crate::LanceSession;
use dbine_driver::{DatabaseProperties, Error, Field, FieldKind, PropertyInfo, Result};
use std::collections::BTreeMap;

/// Tables whose configuration and metadata the form offers, at most.
pub const MAX_EDITABLE: usize = 50;
const CONFIG: &str = "config:";
const METADATA: &str = "metadata:";

/// A JSON object of texts, keys in order ("{}" when empty).
pub fn json_text(map: &std::collections::HashMap<String, String>) -> String {
    let sorted: BTreeMap<&String, &String> = map.iter().collect();
    if sorted.is_empty() {
        "{}".into()
    } else {
        serde_json::to_string_pretty(&sorted).unwrap_or_else(|_| "{}".into())
    }
}

/// The pairs of a form's JSON object, every value a text.
fn pairs(key: &str, text: &str) -> Result<Vec<(String, String)>> {
    let bad = |why: &str| Error::Query(format!("«{key}»: {why}"));
    let v: serde_json::Value =
        serde_json::from_str(text.trim()).map_err(|e| bad(&format!("JSON no válido ({e})")))?;
    let obj = v
        .as_object()
        .ok_or_else(|| bad("tiene que ser un objeto JSON, {\"clave\": \"valor\"}"))?;
    obj.iter()
        .map(|(k, v)| match v.as_str() {
            Some(s) => Ok((k.clone(), s.to_string())),
            None => Err(bad(&format!(
                "el valor de «{k}» tiene que ser un texto entre comillas"
            ))),
        })
        .collect()
}

/// The statements that apply `changes` (`config:<table>` and
/// `metadata:<table>`, each the whole JSON object it becomes).
pub fn alter_script(changes: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::new();
    for (key, value) in changes {
        let (what, table) = if let Some(t) = key.strip_prefix(CONFIG) {
            ("CONFIG", t)
        } else if let Some(t) = key.strip_prefix(METADATA) {
            ("METADATA", t)
        } else {
            return Err(Error::Query(format!(
                "«{key}» no es una propiedad que LanceDB cambie: se cambian la configuración y los metadatos de cada tabla."
            )));
        };
        if table.is_empty() {
            return Err(Error::Query(format!("«{key}» no nombra una tabla.")));
        }
        out.push_str(&format!(
            "ALTER TABLE {} REPLACE {what} {};\n",
            dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, table),
            maint::pairs_text(&pairs(key, value)?)
        ));
    }
    Ok(out)
}

impl LanceSession {
    pub(crate) async fn properties(&self) -> Result<DatabaseProperties> {
        let mut p = DatabaseProperties::default();
        let fact = |group: &str, label: &str, value: String| PropertyInfo {
            group: group.into(),
            label: label.into(),
            value,
        };
        for (label, value) in self.place_facts() {
            p.info.push(fact("", &label, value));
        }
        let (facts, cut) = self.all_facts().await?;
        p.info.push(fact("", "Tablas", facts.len().to_string()));
        p.info.push(fact(
            "",
            "Filas",
            facts.iter().map(|f| f.rows).sum::<u64>().to_string(),
        ));
        p.info.push(fact(
            "",
            "Tamaño (bytes)",
            facts.iter().map(|f| f.bytes).sum::<u64>().to_string(),
        ));
        if cut {
            p.info.push(fact(
                "",
                "Nota",
                format!(
                    "se muestran las primeras {} tablas",
                    crate::facts::MAX_TABLES
                ),
            ));
        }
        for (i, f) in facts.iter().enumerate() {
            let t = self.open(&f.name).await?;
            let g = f.name.as_str();
            p.info.push(fact(g, "Versión", f.version.to_string()));
            let versions = t.list_versions().await.map_err(lance_err)?;
            p.info
                .push(fact(g, "Versiones guardadas", versions.len().to_string()));
            if let Some(first) = versions.iter().min_by_key(|v| v.version) {
                p.info.push(fact(g, "Creada", first.timestamp.to_rfc3339()));
            }
            if let Some(last) = versions.iter().max_by_key(|v| v.version) {
                p.info
                    .push(fact(g, "Último cambio", last.timestamp.to_rfc3339()));
            }
            if let Ok(tags) = t.tags().await {
                if let Ok(list) = tags.list().await {
                    p.info.push(fact(g, "Etiquetas", list.len().to_string()));
                }
            }
            p.info.push(fact(g, "Filas", f.rows.to_string()));
            p.info.push(fact(g, "Fragmentos", f.fragments.to_string()));
            p.info.push(fact(g, "Tamaño (bytes)", f.bytes.to_string()));
            let Some(n) = t.as_native() else {
                continue;
            };
            let m = n.manifest().await.map_err(lance_err)?;
            p.info.push(fact(
                g,
                "Formato de archivo",
                format!(
                    "{} {}",
                    m.data_storage_format.file_format, m.data_storage_format.version
                ),
            ));
            let bases: Vec<String> = m.base_paths.values().map(|b| b.path.clone()).collect();
            if !bases.is_empty() {
                p.info
                    .push(fact(g, "Clon superficial de", bases.join(", ")));
            }
            if i >= MAX_EDITABLE {
                continue;
            }
            // Fields take static texts: each distinct one is kept once.
            let intern = dbine_driver::serde_static::intern;
            let config_key = intern(&format!("{CONFIG}{}", f.name));
            let metadata_key = intern(&format!("{METADATA}{}", f.name));
            let group = intern(&f.name);
            p.fields.push(
                Field::new(config_key, "Configuración (JSON)", FieldKind::Textarea)
                    .group(group)
                    .help("La configuración de Lance de la tabla, cada valor un texto. lance.auto_cleanup.interval (cada cuántas versiones) y lance.auto_cleanup.older_than (desde qué antigüedad, como 14days) borran solas las versiones viejas sin etiqueta. Se guarda exactamente lo que queda acá."),
            );
            p.values.insert(config_key.into(), json_text(&m.config));
            p.warnings.insert(
                config_key.into(),
                "La configuración cambia cómo LanceDB escribe y limpia la tabla: con lance.auto_cleanup.*, las versiones viejas sin etiqueta se borran solas y ya no se pueden restaurar.".into(),
            );
            let md = t.schema().await.map_err(lance_err)?.metadata().clone();
            p.fields.push(
                Field::new(metadata_key, "Metadatos del esquema (JSON)", FieldKind::Textarea)
                    .group(group)
                    .help("Los metadatos del esquema de la tabla, cada valor un texto. Se guarda exactamente lo que queda acá."),
            );
            p.values.insert(metadata_key.into(), json_text(&md));
            p.warnings.insert(
                metadata_key.into(),
                "Otros programas leen estos metadatos (LanceDB en Python guarda ahí sus funciones de embeddings): borrar una clave puede cambiar cómo la usan.".into(),
            );
        }
        Ok(p)
    }

    pub(crate) async fn alter_properties(
        &mut self,
        changes: &BTreeMap<String, String>,
    ) -> Result<()> {
        let script = alter_script(changes)?;
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden cambiar las propiedades.".into(),
            ));
        }
        let mut out = dbine_driver::QueryOutcome::default();
        for line in script.lines().filter(|l| !l.trim().is_empty()) {
            self.run_statement(line, 0, &mut out).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_replaces_each_map() {
        let changes: BTreeMap<String, String> = [
            (
                "config:My T".to_string(),
                r#"{"b": "2", "a'x": "1"}"#.to_string(),
            ),
            ("metadata:t".to_string(), "{}".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            alter_script(&changes).unwrap(),
            "ALTER TABLE \"My T\" REPLACE CONFIG ('a''x' = '1', 'b' = '2');\nALTER TABLE \"t\" REPLACE METADATA ();\n"
        );
        for bad in [
            ("config:t", "[]"),
            ("config:t", r#"{"a": 1}"#),
            ("config:", "{}"),
            ("quota", "{}"),
        ] {
            let c: BTreeMap<String, String> = [(bad.0.to_string(), bad.1.to_string())]
                .into_iter()
                .collect();
            assert!(alter_script(&c).is_err(), "{bad:?}");
        }
        let m: std::collections::HashMap<String, String> = [
            ("b".to_string(), "2".to_string()),
            ("a".to_string(), "1".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(json_text(&m), "{\n  \"a\": \"1\",\n  \"b\": \"2\"\n}");
        assert_eq!(json_text(&Default::default()), "{}");
    }
}
