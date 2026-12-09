//! Databases: create and drop them (`databases/create`, `databases/drop`)
//! and their "Propiedades" (`databases/describe`, `databases/alter`,
//! `databases/drop_properties`). A database's properties are the ones
//! Milvus documents (replicas, resource groups, quotas, the forced denials
//! and the time zone), each a form field, plus the rest as JSON: Milvus
//! keeps any key it's given.
//!
//! A collection's own properties (TTL, mmap…) are in its designer.

use crate::{MilvusSession, PREFIX};
use dbine_driver::{DatabaseProperties, Error, Field, FieldKind, PropertyInfo, Result};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// The other properties' field: a JSON object.
pub const OTHER: &str = "properties";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Count,
    Number,
    Bool,
    Text,
}

/// `(property, label, kind, help)`.
const KNOWN: &[(&str, &str, Kind, &str)] = &[
    ("database.replica.number", "Réplicas", Kind::Count, "Cuántas réplicas en memoria tiene cada colección de la base al cargarse (database.replica.number). Vacío: lo que pida cada carga."),
    ("database.resource_groups", "Grupos de recursos", Kind::Text, "Los grupos de recursos donde se cargan sus colecciones, separados por comas (database.resource_groups)."),
    ("database.max.collections", "Máximo de colecciones", Kind::Count, "Cuántas colecciones puede tener la base (database.max.collections). Vacío: el límite del servidor."),
    ("database.diskQuota.mb", "Cuota de disco (MB)", Kind::Number, "Lo que pueden ocupar sus datos en MB (database.diskQuota.mb); pasada, Milvus rechaza las escrituras."),
    ("database.force.deny.writing", "Escrituras bloqueadas", Kind::Bool, "Con true, Milvus rechaza toda escritura en la base (database.force.deny.writing)."),
    ("database.force.deny.reading", "Lecturas bloqueadas", Kind::Bool, "Con true, Milvus rechaza toda consulta y búsqueda en la base (database.force.deny.reading)."),
    ("timezone", "Zona horaria", Kind::Text, "La zona horaria de los campos Timestamptz de sus colecciones (timezone), por ejemplo America/Argentina/Buenos_Aires. Vacío: UTC."),
];

/// The fields of a database's properties, for creating one and for
/// "Propiedades".
pub fn fields() -> Vec<Field> {
    let mut out: Vec<Field> = KNOWN
        .iter()
        .map(|(key, label, kind, help)| {
            let f = match kind {
                Kind::Count | Kind::Number => Field::new(key, label, FieldKind::Number),
                Kind::Bool => Field::new(
                    key,
                    label,
                    FieldKind::Select(vec![("", "—"), ("true", "Sí"), ("false", "No")]),
                ),
                Kind::Text => Field::new(key, label, FieldKind::Text),
            };
            f.help(help)
        })
        .collect();
    out.push(
        Field::new(OTHER, "Otras propiedades (JSON)", FieldKind::Textarea)
            .help("Otras propiedades de la base como un objeto JSON de textos, por ejemplo {\"clave\": \"valor\"}; una clave en null se borra.")
            .advanced(),
    );
    out
}

fn known(key: &str) -> Option<Kind> {
    KNOWN
        .iter()
        .find(|(k, ..)| *k == key)
        .map(|(_, _, kind, _)| *kind)
}

/// A documented property's kind, as "Comparar configuración" names it.
pub(crate) fn kind_text(key: &str) -> Option<&'static str> {
    Some(match known(key)? {
        Kind::Count => "integer",
        Kind::Number => "real",
        Kind::Bool => "bool",
        Kind::Text => "string",
    })
}

/// The value of `key`, checked.
pub(crate) fn checked(key: &str, value: &str) -> Result<String> {
    let v = value.trim();
    let ok = match known(key) {
        Some(Kind::Count) => v.parse::<u64>().is_ok(),
        Some(Kind::Number) => v.parse::<f64>().is_ok_and(|n| n.is_finite() && n >= 0.0),
        Some(Kind::Bool) => matches!(v, "true" | "false"),
        Some(Kind::Text) | None => true,
    };
    if !ok {
        return Err(Error::Query(format!(
            "La propiedad «{key}» no acepta «{v}»."
        )));
    }
    Ok(v.to_string())
}

/// What the form's `changes` set and drop: the known fields by key (an
/// empty one is dropped), the rest from [`OTHER`] (a JSON object; a key
/// set to `null` is dropped).
fn plan(changes: &BTreeMap<String, String>) -> Result<(Obj, Vec<String>)> {
    let mut set = Obj::new();
    let mut drop = Vec::new();
    for (key, value) in changes {
        if key == OTHER {
            if value.trim().is_empty() {
                continue;
            }
            let Ok(J::Obj(others)) = J::parse(value.trim()) else {
                return Err(Error::Query(
                    "«Otras propiedades» tiene que ser un objeto JSON, por ejemplo {\"clave\": \"valor\"}.".into(),
                ));
            };
            for (k, v) in others {
                if known(&k).is_some() {
                    return Err(Error::Query(format!(
                        "«{k}» tiene su propio campo: cambialo ahí y sacalo de «Otras propiedades»."
                    )));
                }
                match v {
                    J::Null => drop.push(k),
                    v => set.push((k, J::Str(v.text()))),
                }
            }
            continue;
        }
        if known(key).is_none() {
            return Err(Error::Query(format!(
                "«{key}» no es una propiedad de una base de Milvus que DBine cambie: ponela en «Otras propiedades»."
            )));
        }
        if value.trim().is_empty() {
            drop.push(key.clone());
        } else {
            set.push((key.clone(), J::Str(checked(key, value)?)));
        }
    }
    Ok((set, drop))
}

pub(crate) fn db_body(database: &str, rest: Vec<(&str, J)>) -> J {
    let mut o: Obj = vec![("dbName".into(), J::Str(database.into()))];
    o.extend(rest.into_iter().map(|(k, v)| (k.to_string(), v)));
    J::Obj(o)
}

pub(crate) fn request(endpoint: &str, body: &J) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", body.pretty())
}

/// `databases/create` with the options given (the empty ones left out).
pub fn create_script(name: &str, options: &BTreeMap<String, String>) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Query("La base necesita un nombre.".into()));
    }
    let (set, _) = plan(options)?;
    let mut rest = Vec::new();
    if !set.is_empty() {
        rest.push(("properties", J::Obj(set)));
    }
    Ok(request("databases/create", &db_body(name, rest)))
}

/// The requests that apply `changes` to `database`.
pub fn alter_script(database: &str, changes: &BTreeMap<String, String>) -> Result<String> {
    let (set, drop) = plan(changes)?;
    let mut out = Vec::new();
    if !set.is_empty() {
        out.push(request(
            "databases/alter",
            &db_body(database, vec![("properties", J::Obj(set))]),
        ));
    }
    if !drop.is_empty() {
        out.push(request(
            "databases/drop_properties",
            &db_body(
                database,
                vec![(
                    "propertyKeys",
                    J::Arr(drop.into_iter().map(J::Str).collect()),
                )],
            ),
        ));
    }
    Ok(out.join("\n\n"))
}

/// The properties of a database's `databases/describe` data.
pub fn pairs(describe: &J) -> Vec<(String, String)> {
    describe
        .get("properties")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| Some((p.get("key")?.text(), p.get("value")?.text())))
        .collect()
}

/// "Propiedades": `describe`, the database's `databases/describe` data;
/// `collections`, how many it has.
pub fn properties(version: &str, describe: &J, collections: Option<usize>) -> DatabaseProperties {
    let mut p = DatabaseProperties {
        fields: fields(),
        ..Default::default()
    };
    let fact = |label: &str, value: String| PropertyInfo {
        group: String::new(),
        label: label.into(),
        value,
    };
    p.info.push(fact("Versión", version.to_string()));
    if let Some(id) = describe.get("dbID") {
        p.info.push(fact("Identificador", id.text()));
    }
    if let Some(n) = collections {
        p.info.push(fact("Colecciones", n.to_string()));
    }
    let mut others = Obj::new();
    for (k, v) in pairs(describe) {
        if known(&k).is_some() {
            p.values.insert(k, v);
        } else {
            others.push((k, J::Str(v)));
        }
    }
    p.values.insert(
        OTHER.into(),
        if others.is_empty() {
            String::new()
        } else {
            J::Obj(others).pretty()
        },
    );
    p.warnings.insert(
        "database.force.deny.writing".into(),
        "Con true, toda escritura en la base falla hasta que se vuelva a false.".into(),
    );
    p.warnings.insert(
        "database.force.deny.reading".into(),
        "Con true, toda consulta y búsqueda en la base falla hasta que se vuelva a false.".into(),
    );
    p
}

impl MilvusSession {
    /// `refusal` is the whole sentence, so each one is translated as is.
    fn writes(&self, refusal: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(refusal.into()));
        }
        Ok(())
    }

    /// Runs the requests of a script (`POST …` blocks), stopping at the
    /// first error.
    pub(crate) async fn run_script(&self, script: &str) -> Result<()> {
        for block in script.split("\n\n").filter(|b| !b.trim().is_empty()) {
            let (line, body) = block.split_once('\n').unwrap_or((block, "{}"));
            let path = line.trim().trim_start_matches("POST").trim();
            let body = J::parse(body.trim())
                .map_err(|_| Error::Query(format!("Cuerpo JSON inválido en {path}")))?;
            let db = body
                .get("dbName")
                .map(J::text)
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| self.database.clone());
            self.send(path, &body.compact(), &db).await?;
        }
        self.forget_specs();
        Ok(())
    }

    pub(crate) async fn database_create(
        &self,
        name: &str,
        options: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.writes("Conexión de solo lectura: no se puede crear una base.")?;
        self.run_script(&create_script(name, options)?).await
    }

    pub(crate) async fn database_drop(&self, name: &str) -> Result<()> {
        self.writes("Conexión de solo lectura: no se puede borrar una base.")?;
        self.run_script(&request(
            "databases/drop",
            &db_body(name.trim(), Vec::new()),
        ))
        .await
    }

    async fn describe_database(&self, database: &str) -> Result<J> {
        self.data("databases/describe", &db_body(database, Vec::new()))
            .await
    }

    pub(crate) async fn database_properties_of(
        &self,
        database: &str,
    ) -> Result<DatabaseProperties> {
        let d = self.describe_database(database).await?;
        let collections = self
            .send(&format!("{PREFIX}/collections/list"), "{}", database)
            .await
            .ok()
            .and_then(|a| a.get("data").and_then(J::as_arr).map(<[J]>::len));
        Ok(properties(&self.version, &d, collections))
    }

    pub(crate) async fn alter_database_of(
        &self,
        database: &str,
        changes: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.writes("Conexión de solo lectura: no se pueden cambiar las propiedades de una base.")?;
        self.run_script(&alter_script(database, changes)?).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn bodies(script: &str) -> Vec<(String, String)> {
        script
            .split("\n\n")
            .map(|b| {
                let (l, body) = b.split_once('\n').unwrap();
                (l.to_string(), J::parse(body).unwrap().compact())
            })
            .collect()
    }

    #[test]
    fn create_a_database_with_its_properties() {
        let s = create_script(
            " docs ",
            &map(&[
                ("database.max.collections", "10"),
                ("database.force.deny.writing", ""),
                ("timezone", "UTC"),
            ]),
        )
        .unwrap();
        assert_eq!(
            bodies(&s),
            [(
                "POST /v2/vectordb/databases/create".to_string(),
                r#"{"dbName":"docs","properties":{"database.max.collections":"10","timezone":"UTC"}}"#.to_string()
            )]
        );
        assert_eq!(
            bodies(&create_script("d", &BTreeMap::new()).unwrap())[0].1,
            r#"{"dbName":"d"}"#
        );
        assert!(create_script(" ", &BTreeMap::new()).is_err());
        let bad = create_script("d", &map(&[("database.max.collections", "-1")]))
            .unwrap_err()
            .to_string();
        assert!(bad.contains("database.max.collections"), "{bad}");
        assert!(create_script("d", &map(&[("database.force.deny.reading", "sí")])).is_err());
        assert!(create_script("d", &map(&[("nope", "1")])).is_err());
    }

    #[test]
    fn alter_sets_and_drops() {
        let s = alter_script(
            "docs",
            &map(&[
                ("database.max.collections", ""),
                ("database.diskQuota.mb", "512.5"),
                (
                    OTHER,
                    r#"{"custom.a": "1", "custom.c": 3, "custom.b": null}"#,
                ),
            ]),
        )
        .unwrap();
        assert_eq!(
            bodies(&s),
            [
                (
                    "POST /v2/vectordb/databases/alter".to_string(),
                    r#"{"dbName":"docs","properties":{"database.diskQuota.mb":"512.5","custom.a":"1","custom.c":"3"}}"#.to_string()
                ),
                (
                    "POST /v2/vectordb/databases/drop_properties".to_string(),
                    r#"{"dbName":"docs","propertyKeys":["database.max.collections","custom.b"]}"#.to_string()
                ),
            ]
        );
        // Nothing to do.
        assert_eq!(alter_script("docs", &map(&[(OTHER, " ")])).unwrap(), "");
        // A known key goes in its own field.
        assert!(alter_script("docs", &map(&[(OTHER, r#"{"timezone":"UTC"}"#)])).is_err());
        assert!(alter_script("docs", &map(&[(OTHER, "[1]")])).is_err());
    }

    #[test]
    fn properties_of_a_database() {
        let d = J::parse(r#"{"dbID":7,"dbName":"docs","properties":[{"key":"database.replica.number","value":"2"},{"key":"custom.a","value":"x"}]}"#).unwrap();
        let p = properties("Milvus 2.6.27", &d, Some(3));
        assert_eq!(
            p.values.get("database.replica.number").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            J::parse(p.values.get(OTHER).unwrap()).unwrap().compact(),
            r#"{"custom.a":"x"}"#
        );
        assert!(p.fields.iter().any(|f| f.key == "timezone"));
        let info = |l: &str| {
            p.info
                .iter()
                .find(|i| i.label == l)
                .map(|i| i.value.clone())
        };
        assert_eq!(info("Colecciones").as_deref(), Some("3"));
        assert_eq!(info("Identificador").as_deref(), Some("7"));
        assert!(p.warnings.contains_key("database.force.deny.writing"));
        let empty = properties(
            "Milvus",
            &J::parse(r#"{"dbName":"x","properties":[]}"#).unwrap(),
            None,
        );
        assert_eq!(empty.values.get(OTHER).map(String::as_str), Some(""));
    }
}
