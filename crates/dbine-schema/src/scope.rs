//! What a side of a comparison covers.
//!
//! A snapshot or a scripts folder may hold only part of a database: some
//! schemas, some kinds (a diagram's tables) or a list of objects (what the
//! script generator was given). Comparing it against a whole database must
//! not report everything it never took as "added" or "removed", so
//! [`crate::compare::compare`] leaves out whatever lies outside either side's
//! scope.

use crate::compare::CompareOptions;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One object, as a scope lists it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ObjectKey {
    #[serde(default)]
    pub schema: Option<String>,
    pub kind: String,
    pub name: String,
}

/// Everything, or only these. Written `"all"` or as a list in JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick<T> {
    All,
    Only(Vec<T>),
}

impl<T> Pick<T> {
    pub fn is_all(&self) -> bool {
        matches!(self, Pick::All)
    }

    fn any(&self, f: impl Fn(&T) -> bool) -> bool {
        match self {
            Pick::All => true,
            Pick::Only(v) => v.iter().any(f),
        }
    }
}

const ALL: &str = "all";

impl<T: Serialize> Serialize for Pick<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Pick::All => s.serialize_str(ALL),
            Pick::Only(v) => v.serialize(s),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Pick<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw<T> {
            Word(String),
            List(Vec<T>),
        }
        match Raw::<T>::deserialize(d)? {
            Raw::Word(w) if w == ALL => Ok(Pick::All),
            Raw::Word(w) => Err(serde::de::Error::custom(format!(
                "expected \"{ALL}\" or a list, found \"{w}\""
            ))),
            Raw::List(v) => Ok(Pick::Only(v)),
        }
    }
}

/// The schemas, kinds and objects a side covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub schemas: Pick<String>,
    pub kinds: Pick<String>,
    pub objects: Pick<ObjectKey>,
}

impl Scope {
    pub fn all() -> Scope {
        Scope {
            schemas: Pick::All,
            kinds: Pick::All,
            objects: Pick::All,
        }
    }

    pub fn is_all(&self) -> bool {
        self.schemas.is_all() && self.kinds.is_all() && self.objects.is_all()
    }

    /// Whether an object lies inside. Names and schemas compare the way the
    /// comparison pairs them (`ignore_case`); with `ignore_schema` the schema
    /// isn't checked. Kinds compare exactly.
    pub fn contains(
        &self,
        schema: Option<&str>,
        kind: &str,
        name: &str,
        o: &CompareOptions,
    ) -> bool {
        let same = |a: &str, b: &str| {
            if o.ignore_case {
                a.to_lowercase() == b.to_lowercase()
            } else {
                a == b
            }
        };
        let schema = schema.unwrap_or("");
        let schema_ok = |s: Option<&str>| o.ignore_schema || same(s.unwrap_or(""), schema);
        (o.ignore_schema || self.schemas.any(|s| same(s, schema)))
            && self.kinds.any(|k| k == kind)
            && self
                .objects
                .any(|k| k.kind == kind && same(&k.name, name) && schema_ok(k.schema.as_deref()))
    }
}
