//! Column types as the console, the designer and the definition write them.
//!
//! LanceDB SQL has no type layer of its own: a column is its Arrow type, and
//! the SQL names (`BIGINT`, `VARCHAR`, `DOUBLE`…) are spellings of them. A
//! vector, which SQL has no name for, is written as a fixed-size array of its
//! element, `FLOAT[768]`, as DuckDB writes the same Arrow type. Any type
//! without a SQL name keeps Arrow's own spelling (`Timestamp(ns, "UTC")`,
//! `LargeUtf8`, `Dictionary(Int32, Utf8)`), which reads back as the same type.

use dbine_driver::{VectorElement, VectorMeta};
use lancedb::arrow::arrow_schema::{DataType, Field, Fields, TimeUnit};
use std::sync::Arc;

/// The element name inside `[]`, `T[n]` and `STRUCT(…)`; also the name a
/// column of that type gets.
pub fn type_text(dt: &DataType) -> String {
    match dt {
        DataType::Null => "NULL".into(),
        DataType::Boolean => "BOOLEAN".into(),
        DataType::Int8 => "TINYINT".into(),
        DataType::Int16 => "SMALLINT".into(),
        DataType::Int32 => "INT".into(),
        DataType::Int64 => "BIGINT".into(),
        DataType::UInt8 => "UTINYINT".into(),
        DataType::UInt16 => "USMALLINT".into(),
        DataType::UInt32 => "UINT".into(),
        DataType::UInt64 => "UBIGINT".into(),
        DataType::Float16 => "FLOAT16".into(),
        DataType::Float32 => "FLOAT".into(),
        DataType::Float64 => "DOUBLE".into(),
        DataType::Utf8 => "VARCHAR".into(),
        DataType::Binary => "BINARY".into(),
        DataType::Date32 => "DATE".into(),
        DataType::Time64(TimeUnit::Microsecond) => "TIME".into(),
        DataType::Timestamp(TimeUnit::Microsecond, None) => "TIMESTAMP".into(),
        DataType::Decimal128(p, s) => format!("DECIMAL({p},{s})"),
        DataType::FixedSizeList(f, n) if plain_item(f) => {
            format!("{}[{n}]", type_text(f.data_type()))
        }
        DataType::List(f) if plain_item(f) => format!("{}[]", type_text(f.data_type())),
        DataType::Struct(fields) if fields.iter().all(|f| f.metadata().is_empty()) => {
            let inner: Vec<String> = fields
                .iter()
                .map(|f| {
                    let mut s = format!("{} {}", quote_field(f.name()), type_text(f.data_type()));
                    if !f.is_nullable() {
                        s.push_str(" NOT NULL");
                    }
                    s
                })
                .collect();
            format!("STRUCT({})", inner.join(", "))
        }
        other => other.to_string(),
    }
}

/// A list item the short spellings can write: named `item`, nullable and
/// without metadata, as Arrow and Lance make them.
fn plain_item(f: &Field) -> bool {
    f.name() == "item" && f.is_nullable() && f.metadata().is_empty()
}

fn quote_field(name: &str) -> String {
    let plain = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// A type as written in a CREATE TABLE, an ADD COLUMN or the designer:
/// a SQL name, `T[n]` (a vector), `T[]`, `STRUCT(name T, …)`, or Arrow's
/// own spelling of any type.
pub fn parse_type(text: &str) -> Result<DataType, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("falta el tipo".into());
    }
    if let Some(inner) = t.strip_suffix(']') {
        let open = inner
            .rfind('[')
            .ok_or_else(|| format!("tipo no válido: {t}"))?;
        let item = parse_type(&inner[..open])?;
        let size = inner[open + 1..].trim();
        let field = Arc::new(Field::new("item", item, true));
        if size.is_empty() {
            return Ok(DataType::List(field));
        }
        let n: i32 = size
            .parse()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("la dimensión de {t} tiene que ser un entero positivo"))?;
        return Ok(DataType::FixedSizeList(field, n));
    }
    let upper = t.to_ascii_uppercase();
    let words: Vec<&str> = upper.split_whitespace().collect();
    let head = upper
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or("");
    let args = || -> Vec<i64> {
        t.find('(')
            .and_then(|i| t[i + 1..].strip_suffix(')'))
            .map(|a| {
                a.split(',')
                    .filter_map(|n| n.trim().parse::<i64>().ok())
                    .collect()
            })
            .unwrap_or_default()
    };
    let simple = match words.join(" ").as_str() {
        "DOUBLE PRECISION" => Some(DataType::Float64),
        "TIMESTAMP WITH TIME ZONE" => Some(utc()),
        "TIMESTAMP WITHOUT TIME ZONE" => Some(DataType::Timestamp(TimeUnit::Microsecond, None)),
        _ => None,
    };
    if let Some(s) = simple {
        return Ok(s);
    }
    // Only these SQL names take arguments; `Timestamp(ns, "UTC")` and the
    // like are Arrow's spellings.
    let takes_args = matches!(
        head,
        "DECIMAL"
            | "NUMERIC"
            | "VARCHAR"
            | "CHAR"
            | "CHARACTER"
            | "NVARCHAR"
            | "VARBINARY"
            | "STRUCT"
    );
    let sql = match head {
        _ if t.contains('(') && !takes_args => None,
        "NULL" => Some(DataType::Null),
        "BOOLEAN" | "BOOL" => Some(DataType::Boolean),
        "TINYINT" | "INT8" => Some(DataType::Int8),
        "SMALLINT" | "INT16" | "INT2" => Some(DataType::Int16),
        "INT" | "INTEGER" | "INT32" | "INT4" => Some(DataType::Int32),
        "BIGINT" | "INT64" => Some(DataType::Int64),
        "UTINYINT" | "UINT8" => Some(DataType::UInt8),
        "USMALLINT" | "UINT16" => Some(DataType::UInt16),
        "UINT" | "UINTEGER" | "UINT32" => Some(DataType::UInt32),
        "UBIGINT" | "UINT64" => Some(DataType::UInt64),
        "FLOAT16" | "HALF" => Some(DataType::Float16),
        "FLOAT" | "REAL" | "FLOAT32" | "FLOAT4" => Some(DataType::Float32),
        "DOUBLE" | "FLOAT64" | "FLOAT8" => Some(DataType::Float64),
        "VARCHAR" | "TEXT" | "STRING" | "CHAR" | "CHARACTER" | "NVARCHAR" => Some(DataType::Utf8),
        "BINARY" | "BYTEA" | "BLOB" | "VARBINARY" => Some(DataType::Binary),
        "DATE" => Some(DataType::Date32),
        "TIME" => Some(DataType::Time64(TimeUnit::Microsecond)),
        "TIMESTAMP" | "DATETIME" => Some(DataType::Timestamp(TimeUnit::Microsecond, None)),
        "TIMESTAMPTZ" => Some(utc()),
        "DECIMAL" | "NUMERIC" => {
            let a = args();
            let p = a.first().copied().unwrap_or(38);
            let s = a.get(1).copied().unwrap_or(0);
            let p = u8::try_from(p).ok().filter(|p| (1..=38).contains(p));
            let s = i8::try_from(s).ok();
            match (p, s) {
                (Some(p), Some(s)) => Some(DataType::Decimal128(p, s)),
                _ => return Err(format!("precisión o escala no válidas: {t}")),
            }
        }
        "STRUCT" if t.ends_with(')') => {
            let open = t.find('(').unwrap_or(0);
            return parse_struct(&t[open + 1..t.len() - 1]);
        }
        _ => None,
    };
    if let Some(dt) = sql {
        return Ok(dt);
    }
    t.parse::<DataType>()
        .map_err(|_| format!("tipo no reconocido: {t}"))
}

fn utc() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
}

/// `a INT, "b c" VARCHAR NOT NULL, …`, split at the commas outside
/// parentheses, brackets and quotes.
fn parse_struct(body: &str) -> Result<DataType, String> {
    let mut fields = Vec::new();
    for part in split_top(body, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, rest) = split_name(part)?;
        let rest = rest.trim();
        let (ty, nullable) = match strip_suffix_ci(rest, "NOT NULL") {
            Some(t) => (t, false),
            None => (rest, true),
        };
        fields.push(Field::new(name, parse_type(ty)?, nullable));
    }
    Ok(DataType::Struct(Fields::from(fields)))
}

/// A leading name, bare or in double quotes, and what follows it.
pub fn split_name(s: &str) -> Result<(String, &str), String> {
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix('"') {
        let mut name = String::new();
        let mut chars = rest.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '"' {
                if matches!(chars.peek(), Some((_, '"'))) {
                    name.push('"');
                    chars.next();
                    continue;
                }
                return Ok((name, &rest[i + 1..]));
            }
            name.push(c);
        }
        return Err(format!("falta cerrar la comilla en {s}"));
    }
    let end = s
        .find(|c: char| c.is_whitespace())
        .ok_or_else(|| format!("falta el tipo de {s}"))?;
    Ok((s[..end].to_string(), &s[end..]))
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let n = s.len().checked_sub(suffix.len())?;
    (s.is_char_boundary(n) && s[n..].eq_ignore_ascii_case(suffix)).then(|| s[..n].trim_end())
}

/// `s` split at `sep` where it's outside quotes, parentheses and brackets.
pub fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' | '"' => quote = Some(c),
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                c if c == sep && depth == 0 => {
                    out.push(&s[start..i]);
                    start = i + c.len_utf8();
                }
                _ => {}
            },
        }
    }
    out.push(&s[start..]);
    out
}

/// A vector column: a fixed-size list of floats, or of bytes (the binary
/// vectors Lance searches by Hamming distance), with its length as the
/// dimension.
pub fn vector_meta(dt: &DataType) -> Option<VectorMeta> {
    let DataType::FixedSizeList(f, n) = dt else {
        return None;
    };
    let element = match f.data_type() {
        DataType::Float32 => VectorElement::F32,
        DataType::Float16 => VectorElement::F16,
        DataType::Float64 => VectorElement::F64,
        DataType::UInt8 => VectorElement::U8,
        DataType::Int8 => VectorElement::I8,
        _ => return None,
    };
    Some(VectorMeta::dense(u32::try_from(*n).ok(), element))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fsl(t: DataType, n: i32) -> DataType {
        DataType::FixedSizeList(Arc::new(Field::new("item", t, true)), n)
    }

    #[test]
    fn sql_names_for_the_types_sql_has() {
        assert_eq!(type_text(&DataType::Int64), "BIGINT");
        assert_eq!(type_text(&DataType::Utf8), "VARCHAR");
        assert_eq!(type_text(&DataType::Float64), "DOUBLE");
        assert_eq!(type_text(&DataType::Boolean), "BOOLEAN");
        assert_eq!(type_text(&DataType::UInt32), "UINT");
        assert_eq!(
            type_text(&DataType::Timestamp(TimeUnit::Microsecond, None)),
            "TIMESTAMP"
        );
        assert_eq!(type_text(&DataType::Decimal128(10, 2)), "DECIMAL(10,2)");
    }

    #[test]
    fn vectors_are_fixed_arrays_of_their_element() {
        assert_eq!(type_text(&fsl(DataType::Float32, 768)), "FLOAT[768]");
        assert_eq!(type_text(&fsl(DataType::Float16, 3)), "FLOAT16[3]");
        assert_eq!(type_text(&fsl(DataType::UInt8, 16)), "UTINYINT[16]");
        let list = DataType::List(Arc::new(Field::new("item", DataType::Utf8, true)));
        assert_eq!(type_text(&list), "VARCHAR[]");
    }

    #[test]
    fn every_text_reads_back_as_its_type() {
        let tz = DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()));
        let st = DataType::Struct(Fields::from(vec![
            Field::new("a", DataType::Int32, true),
            Field::new("b c", DataType::Utf8, true),
        ]));
        let dict = DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8));
        for t in [
            DataType::Int8,
            DataType::Int16,
            DataType::Int32,
            DataType::Int64,
            DataType::UInt8,
            DataType::UInt16,
            DataType::UInt64,
            DataType::Float16,
            DataType::Float32,
            DataType::Binary,
            DataType::LargeUtf8,
            DataType::LargeBinary,
            DataType::FixedSizeBinary(16),
            DataType::Date32,
            DataType::Date64,
            DataType::Time64(TimeUnit::Microsecond),
            DataType::Decimal128(38, 9),
            tz,
            st,
            dict,
            fsl(DataType::Float32, 4),
            fsl(DataType::Float64, 2),
            DataType::List(Arc::new(Field::new(
                "item",
                fsl(DataType::Float32, 2),
                true,
            ))),
        ] {
            let text = type_text(&t);
            assert_eq!(parse_type(&text), Ok(t.clone()), "{text}");
        }
    }

    #[test]
    fn sql_synonyms_and_case_are_accepted() {
        assert_eq!(parse_type("int"), Ok(DataType::Int32));
        assert_eq!(parse_type("Integer"), Ok(DataType::Int32));
        assert_eq!(parse_type("text"), Ok(DataType::Utf8));
        assert_eq!(parse_type("string"), Ok(DataType::Utf8));
        assert_eq!(parse_type("varchar(20)"), Ok(DataType::Utf8));
        assert_eq!(parse_type("real"), Ok(DataType::Float32));
        assert_eq!(parse_type("double precision"), Ok(DataType::Float64));
        assert_eq!(parse_type("bytea"), Ok(DataType::Binary));
        assert_eq!(parse_type(" float [ 3 ] "), Ok(fsl(DataType::Float32, 3)));
        assert_eq!(
            parse_type("timestamptz"),
            Ok(DataType::Timestamp(
                TimeUnit::Microsecond,
                Some("UTC".into())
            ))
        );
        assert_eq!(parse_type("numeric(5, 1)"), Ok(DataType::Decimal128(5, 1)));
        assert!(parse_type("vectorish").is_err());
        assert!(parse_type("FLOAT[0]").is_err());
    }

    #[test]
    fn vector_columns_carry_their_dimension_and_element() {
        assert_eq!(
            vector_meta(&fsl(DataType::Float32, 3)),
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(
            vector_meta(&fsl(DataType::Float16, 8)),
            Some(VectorMeta::dense(Some(8), VectorElement::F16))
        );
        assert_eq!(
            vector_meta(&fsl(DataType::UInt8, 4)),
            Some(VectorMeta::dense(Some(4), VectorElement::U8))
        );
        // A fixed list of integers or strings isn't an embedding.
        assert_eq!(vector_meta(&fsl(DataType::Int64, 3)), None);
        assert_eq!(vector_meta(&DataType::Float32), None);
        // Several vectors per row (multivectors) show as JSON.
        let multi = DataType::List(Arc::new(Field::new(
            "item",
            fsl(DataType::Float32, 2),
            true,
        )));
        assert_eq!(vector_meta(&multi), None);
    }
}
