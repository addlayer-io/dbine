//! Arrow values as the transfers' typed cells and back, after the Flight
//! SQL driver's (`crates/drivers/flightsql/src/transfer.rs`): lossless
//! cells out of every Arrow type, and record batches of a table's own
//! types built from any engine's cells (vectors from their JSON text into
//! fixed-size lists).

use crate::cells;
use dbine_driver::transfer::{Cell, RowBatch};
use dbine_driver::{Error, Result};
use lancedb::arrow::arrow_array::builder::{
    BinaryBuilder, BooleanBuilder, FixedSizeBinaryBuilder, Float64Builder, Int64Builder,
    LargeListBuilder, ListBuilder, NullBuilder, StringBuilder, UInt64Builder,
};
use lancedb::arrow::arrow_array::cast::AsArray;
use lancedb::arrow::arrow_array::types::*;
use lancedb::arrow::arrow_array::{
    Array, ArrayRef, BooleanArray, Date32Array, Date64Array, Decimal128Array, FixedSizeListArray,
    LargeListArray, ListArray, MapArray, RecordBatch, StructArray, Time32MillisecondArray,
    Time32SecondArray, Time64MicrosecondArray, Time64NanosecondArray, TimestampMicrosecondArray,
    TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray, UnionArray,
};
use lancedb::arrow::arrow_cast::display::{ArrayFormatter, FormatOptions};
use lancedb::arrow::arrow_cast::{self as arrow_cast, cast_with_options, CastOptions};
use lancedb::arrow::arrow_schema::{DataType, Field, FieldRef, SchemaRef, TimeUnit, UnionMode};
use serde_json::Value;
use std::sync::Arc;

/// Arrow's UUID extension type.
const EXTENSION: &str = "ARROW:extension:name";

/// A record batch as rows of cells.
pub(crate) fn batch_rows(b: &RecordBatch) -> Result<Vec<Vec<Cell>>> {
    let schema = b.schema();
    let mut rows: Vec<Vec<Cell>> = (0..b.num_rows())
        .map(|_| Vec::with_capacity(b.num_columns()))
        .collect();
    for (f, a) in schema.fields().iter().zip(b.columns()) {
        // Dictionaries (and run-end encoded columns) by their values.
        let a: ArrayRef = match a.data_type() {
            DataType::Dictionary(_, v) => arrow_cast::cast(a, v).map_err(Error::query)?,
            DataType::RunEndEncoded(_, v) => {
                arrow_cast::cast(a, v.data_type()).map_err(Error::query)?
            }
            _ => a.clone(),
        };
        let uuid = f
            .metadata()
            .get(EXTENSION)
            .is_some_and(|e| e == "arrow.uuid");
        for (r, row) in rows.iter_mut().enumerate() {
            row.push(
                to_cell(a.as_ref(), r, uuid)
                    .map_err(|e| Error::Query(format!("columna {}: {e}", f.name())))?,
            );
        }
    }
    Ok(rows)
}

/// Arrow's own text, for the types without a mapping of their own; a value
/// it can't format is an error (not its error message as text).
fn display(a: &dyn Array, row: usize) -> std::result::Result<String, String> {
    let f = ArrayFormatter::try_new(a, &FormatOptions::default()).map_err(|e| e.to_string())?;
    f.value(row).try_to_string().map_err(|e| e.to_string())
}

fn uuid_text(b: &[u8]) -> String {
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

// Dates, times and timestamps are formatted from their raw values (proleptic
// Gregorian, any year), not through chrono: its range ends at ±262,143
// years, it has no `24:00:00`, and without `chrono-tz` it can't place a
// named zone.

const NANOS_PER_DAY: i64 = 86_400_000_000_000;

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `YYYY-MM-DD`; years outside 0000–9999 signed (`-0043`, `+12000`), as
/// chrono and ISO 8601 write them. Year 0 is 1 BC.
fn date_text(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    if (0..=9999).contains(&y) {
        format!("{y:04}-{m:02}-{d:02}")
    } else {
        format!("{y:+05}-{m:02}-{d:02}")
    }
}

/// `HH:MM:SS[.fff|.ffffff|.fffffffff]` (up to `24:00:00`).
fn time_text(nanos: i64) -> String {
    let (s, f) = (
        nanos.div_euclid(1_000_000_000),
        nanos.rem_euclid(1_000_000_000),
    );
    let frac = if f == 0 {
        String::new()
    } else if f % 1_000_000 == 0 {
        format!(".{:03}", f / 1_000_000)
    } else if f % 1000 == 0 {
        format!(".{:06}", f / 1000)
    } else {
        format!(".{f:09}")
    };
    format!("{:02}:{:02}:{:02}{frac}", s / 3600, s / 60 % 60, s % 60)
}

fn unit_nanos(unit: &TimeUnit) -> i64 {
    match unit {
        TimeUnit::Second => 1_000_000_000,
        TimeUnit::Millisecond => 1_000_000,
        TimeUnit::Microsecond => 1000,
        TimeUnit::Nanosecond => 1,
    }
}

/// `v` units since the epoch as `YYYY-MM-DD HH:MM:SS[.f]`.
fn timestamp_text(v: i64, unit: &TimeUnit) -> String {
    let per_day = NANOS_PER_DAY / unit_nanos(unit);
    format!(
        "{} {}",
        date_text(v.div_euclid(per_day)),
        time_text(v.rem_euclid(per_day) * unit_nanos(unit))
    )
}

/// A zone's fixed offset in seconds: `+HH:MM`, `+HHMM`, `+HH`, `Z`, UTC.
/// Named zones (`America/Argentina/Buenos_Aires`) give `None`.
fn zone_offset(tz: &str) -> Option<i64> {
    let t = tz.trim();
    if matches!(
        t.to_ascii_uppercase().as_str(),
        "Z" | "UTC" | "GMT" | "ETC/UTC" | "ETC/GMT" | "ZULU" | "UNIVERSAL"
    ) {
        return Some(0);
    }
    parse_offset(t)
}

fn offset_text(secs: i64) -> String {
    let (sign, a) = if secs < 0 { ('-', -secs) } else { ('+', secs) };
    if a % 60 == 0 {
        format!("{sign}{:02}:{:02}", a / 3600, a / 60 % 60)
    } else {
        format!("{sign}{:02}:{:02}:{:02}", a / 3600, a / 60 % 60, a % 60)
    }
}

/// DuckDB's (and PostgreSQL's) infinite dates and timestamps: the type's
/// largest value and its negation (or its smallest).
fn infinite(v: i64, max: i64) -> Option<Cell> {
    if v == max {
        Some(Cell::Text("infinity".into()))
    } else if v == -max || v == -max - 1 {
        Some(Cell::Text("-infinity".into()))
    } else {
        None
    }
}

/// A timestamp: its wall-clock text, with the zone's offset when the type
/// has one (a named zone is written in UTC: the same instant).
fn timestamp_cell(v: i64, unit: &TimeUnit, tz: Option<&str>) -> Cell {
    if let Some(c) = infinite(v, i64::MAX) {
        return c;
    }
    let Some(tz) = tz else {
        return Cell::DateTime(timestamp_text(v, unit));
    };
    let off = zone_offset(tz).unwrap_or(0);
    let local = i128::from(v) + i128::from(off) * i128::from(1_000_000_000 / unit_nanos(unit));
    match i64::try_from(local) {
        Ok(local) => Cell::DateTimeTz(format!(
            "{}{}",
            timestamp_text(local, unit),
            offset_text(off)
        )),
        Err(_) => Cell::DateTimeTz(format!("{}+00:00", timestamp_text(v, unit))),
    }
}

/// A decimal's exact digits from its unscaled integer text.
fn decimal_text(unscaled: String, scale: i8) -> String {
    let (sign, digits) = match unscaled.strip_prefix('-') {
        Some(d) => ("-", d.to_string()),
        None => ("", unscaled),
    };
    if scale <= 0 {
        return if digits == "0" {
            digits
        } else {
            format!(
                "{sign}{digits}{}",
                "0".repeat(scale.unsigned_abs() as usize)
            )
        };
    }
    let scale = scale as usize;
    let digits = if digits.len() <= scale {
        format!("{}{digits}", "0".repeat(scale + 1 - digits.len()))
    } else {
        digits
    };
    let (int, frac) = digits.split_at(digits.len() - scale);
    format!("{sign}{int}.{frac}")
}

pub(crate) fn to_cell(a: &dyn Array, row: usize, uuid: bool) -> std::result::Result<Cell, String> {
    if a.is_null(row) {
        return Ok(Cell::Null);
    }
    Ok(match a.data_type() {
        DataType::Null => Cell::Null,
        DataType::Boolean => Cell::Bool(a.as_boolean().value(row)),
        DataType::Int8 => Cell::Int(a.as_primitive::<Int8Type>().value(row).into()),
        DataType::Int16 => Cell::Int(a.as_primitive::<Int16Type>().value(row).into()),
        DataType::Int32 => Cell::Int(a.as_primitive::<Int32Type>().value(row).into()),
        DataType::Int64 => Cell::Int(a.as_primitive::<Int64Type>().value(row)),
        DataType::UInt8 => Cell::Int(a.as_primitive::<UInt8Type>().value(row).into()),
        DataType::UInt16 => Cell::Int(a.as_primitive::<UInt16Type>().value(row).into()),
        DataType::UInt32 => Cell::Int(a.as_primitive::<UInt32Type>().value(row).into()),
        DataType::UInt64 => Cell::UInt(a.as_primitive::<UInt64Type>().value(row)),
        DataType::Float16 => Cell::Float(a.as_primitive::<Float16Type>().value(row).to_f64()),
        // Through its shortest text, so 1.1f stays 1.1.
        DataType::Float32 => {
            let f = a.as_primitive::<Float32Type>().value(row);
            Cell::Float(f.to_string().parse().unwrap_or(f64::from(f)))
        }
        DataType::Float64 => Cell::Float(a.as_primitive::<Float64Type>().value(row)),
        // From the unscaled integer: Arrow's text stops at the type's
        // precision, and DuckDB sends `HUGEINT` (39 digits) as (38, 0).
        DataType::Decimal32(_, s) => Cell::Decimal(decimal_text(
            a.as_primitive::<Decimal32Type>().value(row).to_string(),
            *s,
        )),
        DataType::Decimal64(_, s) => Cell::Decimal(decimal_text(
            a.as_primitive::<Decimal64Type>().value(row).to_string(),
            *s,
        )),
        DataType::Decimal128(_, s) => Cell::Decimal(decimal_text(
            a.as_primitive::<Decimal128Type>().value(row).to_string(),
            *s,
        )),
        DataType::Decimal256(_, s) => Cell::Decimal(decimal_text(
            a.as_primitive::<Decimal256Type>().value(row).to_string(),
            *s,
        )),
        DataType::Utf8 => Cell::Text(a.as_string::<i32>().value(row).to_string()),
        DataType::LargeUtf8 => Cell::Text(a.as_string::<i64>().value(row).to_string()),
        DataType::Utf8View => Cell::Text(a.as_string_view().value(row).to_string()),
        DataType::FixedSizeBinary(16) if uuid => {
            Cell::Uuid(uuid_text(a.as_fixed_size_binary().value(row)))
        }
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => cells::binary_at(a, row)
            .map(Cell::Bytes)
            .ok_or_else(|| format!("binario sin leer ({})", a.data_type()))?,
        DataType::Date32 => {
            let v = a.as_primitive::<Date32Type>().value(row);
            infinite(v.into(), i32::MAX.into()).unwrap_or_else(|| Cell::Date(date_text(v.into())))
        }
        DataType::Date64 => {
            let v = a.as_primitive::<Date64Type>().value(row);
            infinite(v, i64::MAX).unwrap_or_else(|| Cell::Date(date_text(v.div_euclid(86_400_000))))
        }
        DataType::Time32(TimeUnit::Second) => Cell::Time(time_text(
            i64::from(a.as_primitive::<Time32SecondType>().value(row)) * 1_000_000_000,
        )),
        DataType::Time32(_) => Cell::Time(time_text(
            i64::from(a.as_primitive::<Time32MillisecondType>().value(row)) * 1_000_000,
        )),
        DataType::Time64(TimeUnit::Microsecond) => Cell::Time(time_text(
            a.as_primitive::<Time64MicrosecondType>()
                .value(row)
                .saturating_mul(1000),
        )),
        DataType::Time64(_) => Cell::Time(time_text(
            a.as_primitive::<Time64NanosecondType>().value(row),
        )),
        DataType::Timestamp(unit, tz) => {
            let v = match unit {
                TimeUnit::Second => a.as_primitive::<TimestampSecondType>().value(row),
                TimeUnit::Millisecond => a.as_primitive::<TimestampMillisecondType>().value(row),
                TimeUnit::Microsecond => a.as_primitive::<TimestampMicrosecondType>().value(row),
                TimeUnit::Nanosecond => a.as_primitive::<TimestampNanosecondType>().value(row),
            };
            timestamp_cell(v, unit, tz.as_deref())
        }
        // A list of floats (a vector): its text, each number at its precision.
        DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(..)
            if cells::number_list_text(a, row).is_some() =>
        {
            Cell::Json(cells::number_list_text(a, row).unwrap_or_default())
        }
        DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::ListView(_)
        | DataType::LargeListView(_)
        | DataType::Struct(_)
        | DataType::Map(..) => Cell::Json(json(a, row)?.to_string()),
        // `{"member": value}`; a union has no nulls of its own: it is null
        // when its member's value is (DuckDB's NULL union).
        DataType::Union(fields, _) => {
            let u = a.as_union();
            let id = u.type_id(row);
            let (child, at) = (u.child(id), u.value_offset(row));
            if child.is_null(at) {
                Cell::Null
            } else {
                let name = fields
                    .iter()
                    .find(|(i, _)| *i == id)
                    .map(|(_, f)| f.name().clone())
                    .ok_or_else(|| format!("UNION sin el miembro {id}"))?;
                let mut o = serde_json::Map::new();
                o.insert(name, json(child.as_ref(), at)?);
                Cell::Json(Value::Object(o).to_string())
            }
        }
        _ => Cell::Text(display(a, row)?),
    })
}

/// A nested value as JSON (binaries whole, as `0x…`).
fn json(a: &dyn Array, row: usize) -> std::result::Result<Value, String> {
    if a.is_null(row) {
        return Ok(Value::Null);
    }
    let list = |values: ArrayRef| -> std::result::Result<Value, String> {
        Ok(Value::Array(
            (0..values.len())
                .map(|i| json(values.as_ref(), i))
                .collect::<std::result::Result<_, _>>()?,
        ))
    };
    Ok(match a.data_type() {
        DataType::List(_) => list(a.as_list::<i32>().value(row))?,
        DataType::LargeList(_) => list(a.as_list::<i64>().value(row))?,
        DataType::FixedSizeList(..) => list(a.as_fixed_size_list().value(row))?,
        DataType::Struct(fields) => {
            let s = a.as_struct();
            Value::Object(
                fields
                    .iter()
                    .zip(s.columns())
                    .map(|(f, c)| Ok((f.name().clone(), json(c.as_ref(), row)?)))
                    .collect::<std::result::Result<_, String>>()?,
            )
        }
        DataType::Map(..) => {
            let m = a.as_map();
            let entries = m.value(row);
            let (keys, values) = (entries.column(0), entries.column(1));
            let ks: Vec<Value> = (0..entries.len())
                .map(|i| json(keys.as_ref(), i))
                .collect::<std::result::Result<_, _>>()?;
            if ks.iter().all(Value::is_string) {
                Value::Object(
                    ks.into_iter()
                        .enumerate()
                        .map(|(i, k)| {
                            Ok((
                                k.as_str().unwrap_or_default().to_string(),
                                json(values.as_ref(), i)?,
                            ))
                        })
                        .collect::<std::result::Result<_, String>>()?,
                )
            } else {
                Value::Array(
                    ks.into_iter()
                        .enumerate()
                        .map(|(i, k)| Ok(Value::Array(vec![k, json(values.as_ref(), i)?])))
                        .collect::<std::result::Result<_, String>>()?,
                )
            }
        }
        _ => match to_cell(a, row, false)? {
            Cell::Int(i) => Value::from(i),
            Cell::UInt(u) => Value::from(u),
            Cell::Json(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
            c => c.to_json(),
        },
    })
}

// ---- cells → Arrow ----

/// A batch of rows as a record batch of `schema`'s types.
pub(crate) fn record_batch(
    schema: &SchemaRef,
    b: &RowBatch,
) -> std::result::Result<RecordBatch, String> {
    if let Some(bad) = b.rows.iter().find(|r| r.len() != schema.fields().len()) {
        return Err(format!(
            "la fila tiene {} valores y la carga {} columnas",
            bad.len(),
            schema.fields().len()
        ));
    }
    let mut arrays = Vec::with_capacity(schema.fields().len());
    for (i, f) in schema.fields().iter().enumerate() {
        let a = column(b.rows.iter().map(|r| &r[i]), b.len(), f)
            .map_err(|e| format!("columna {}: {e}", f.name()))?;
        arrays.push(a);
    }
    RecordBatch::try_new(schema.clone(), arrays).map_err(|e| e.to_string())
}

fn text_of(c: &Cell) -> Option<String> {
    Some(match c {
        Cell::Null => return None,
        Cell::Bool(b) => b.to_string(),
        Cell::Int(i) => i.to_string(),
        Cell::UInt(u) => u.to_string(),
        Cell::Float(f) => f.to_string(),
        Cell::Bytes(b) => String::from_utf8(b.clone())
            .unwrap_or_else(|_| b.iter().map(|x| format!("{x:02X}")).collect()),
        Cell::Decimal(s)
        | Cell::Text(s)
        | Cell::Date(s)
        | Cell::Time(s)
        | Cell::DateTime(s)
        | Cell::DateTimeTz(s)
        | Cell::Uuid(s)
        | Cell::Json(s) => s.clone(),
    })
}

fn int_of(c: &Cell) -> std::result::Result<Option<i64>, String> {
    Ok(match c {
        Cell::Null => None,
        Cell::Bool(b) => Some(*b as i64),
        Cell::Int(i) => Some(*i),
        Cell::UInt(u) => {
            Some(i64::try_from(*u).map_err(|_| format!("{u} no entra en un entero de 64 bits"))?)
        }
        Cell::Float(f) if f.fract() == 0.0 && f.abs() < 9.2e18 => Some(*f as i64),
        other => {
            let t = text_of(other).unwrap_or_default();
            let t = t.trim();
            Some(
                t.parse::<i64>()
                    .or_else(|_| t.strip_suffix(".0").unwrap_or(t).parse())
                    .map_err(|_| format!("«{t}» no es un entero"))?,
            )
        }
    })
}

fn float_of(c: &Cell) -> std::result::Result<Option<f64>, String> {
    Ok(match c {
        Cell::Null => None,
        Cell::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Cell::Int(i) => Some(*i as f64),
        Cell::UInt(u) => Some(*u as f64),
        Cell::Float(f) => Some(*f),
        other => {
            let t = text_of(other).unwrap_or_default();
            Some(
                t.trim()
                    .parse()
                    .map_err(|_| format!("«{t}» no es un número"))?,
            )
        }
    })
}

fn uuid_bytes(s: &str) -> Option<[u8; 16]> {
    let h: String = s.chars().filter(|c| *c != '-').collect();
    if h.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(h.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// `0x…` hex (how binaries travel inside JSON).
fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if !h.len().is_multiple_of(2) {
        return None;
    }
    (0..h.len())
        .step_by(2)
        .map(|i| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
        .collect()
}

fn strict() -> CastOptions<'static> {
    CastOptions {
        safe: false,
        ..Default::default()
    }
}

// Temporal text → raw values. The forms read here and other engines give:
// `[±]Y…-MM-DD[( |T)HH:MM[:SS[.f]]][Z|±HH[:MM[:SS]]][ BC]`, `infinity`
// and `-infinity`.

struct Moment {
    days: i64,
    /// Nanoseconds into the day (`24:00:00` included).
    nanos: i64,
    /// Seconds east of UTC, when the text has an offset.
    offset: Option<i64>,
}

fn digits(s: &str, min: usize, max: usize) -> Option<(i64, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n < min || n > max {
        return None;
    }
    Some((s[..n].parse().ok()?, &s[n..]))
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        2 if y.rem_euclid(4) == 0 && (y.rem_euclid(100) != 0 || y.rem_euclid(400) == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `±HH[:MM[:SS]]` or `±HHMM` (the whole text).
fn parse_offset(s: &str) -> Option<i64> {
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let s = &s[1..];
    let (h, rest) = digits(s, 2, 2)?;
    let (m, rest) = match rest.strip_prefix(':') {
        Some(r) => digits(r, 2, 2)?,
        None if rest.is_empty() => (0, rest),
        None => digits(rest, 2, 2)?,
    };
    let (sec, rest) = match rest.strip_prefix(':') {
        Some(r) => digits(r, 2, 2)?,
        None => (0, rest),
    };
    (rest.is_empty() && h <= 18 && m < 60 && sec < 60).then_some(sign * (h * 3600 + m * 60 + sec))
}

/// `HH:MM[:SS[.f]]` into nanoseconds, and what follows it.
fn parse_clock(s: &str) -> Option<(i64, &str)> {
    let (h, rest) = digits(s, 1, 2)?;
    let (m, rest) = digits(rest.strip_prefix(':')?, 2, 2)?;
    let (sec, mut rest) = match rest.strip_prefix(':') {
        Some(r) => digits(r, 2, 2)?,
        None => (0, rest),
    };
    let mut frac = 0i64;
    if let Some(r) = rest.strip_prefix('.') {
        let n = r.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        // Beyond nanoseconds: dropped (no Arrow type holds them).
        let f = &r[..n.min(9)];
        frac = f.parse::<i64>().ok()? * 10i64.pow(9 - f.len() as u32);
        rest = &r[n..];
    }
    let nanos = ((h * 60 + m) * 60 + sec) * 1_000_000_000 + frac;
    (m < 60 && sec < 60 && nanos <= NANOS_PER_DAY).then_some((nanos, rest))
}

fn parse_moment(text: &str) -> std::result::Result<Moment, String> {
    let bad = || format!("«{text}» no es una fecha u hora válida");
    let mut s = text.trim();
    let mut bc = false;
    for era in [" BC", " bc", " AD", " ad"] {
        if let Some(r) = s.strip_suffix(era) {
            bc = era.trim().eq_ignore_ascii_case("bc");
            s = r.trim_end();
        }
    }
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (y, rest) = digits(s, 1, 9).ok_or_else(bad)?;
    let (m, rest) = digits(rest.strip_prefix('-').ok_or_else(bad)?, 1, 2).ok_or_else(bad)?;
    let (d, rest) = digits(rest.strip_prefix('-').ok_or_else(bad)?, 1, 2).ok_or_else(bad)?;
    let y = if neg { -y } else { y };
    let y = if bc { 1 - y } else { y };
    let (m, d) = (m as u32, d as u32);
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return Err(bad());
    }
    let mut out = Moment {
        days: days_from_civil(y, m, d),
        nanos: 0,
        offset: None,
    };
    let rest = match rest.strip_prefix(['T', 't', ' ']) {
        Some(r) => {
            let (nanos, r) = parse_clock(r.trim_start()).ok_or_else(bad)?;
            out.nanos = nanos;
            r
        }
        None => rest,
    };
    let rest = rest.trim();
    if !rest.is_empty() {
        out.offset = Some(
            if rest.eq_ignore_ascii_case("z") || rest.eq_ignore_ascii_case("utc") {
                0
            } else {
                parse_offset(rest).ok_or_else(bad)?
            },
        );
    }
    Ok(out)
}

/// `infinity` / `-infinity` as DuckDB stores them (the type's largest
/// value and its negation; PostgreSQL's smallest is read back as well).
fn infinity(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "infinity" | "+infinity" => Some(true),
        "-infinity" => Some(false),
        _ => None,
    }
}

fn date_value(c: &Cell) -> std::result::Result<Option<i64>, String> {
    let Some(t) = text_of(c) else { return Ok(None) };
    if let Some(up) = infinity(&t) {
        return Ok(Some(if up {
            i32::MAX.into()
        } else {
            (-i32::MAX).into()
        }));
    }
    let m = parse_moment(&t)?;
    if m.nanos != 0 || m.offset.is_some_and(|o| o != 0) {
        return Err(format!("«{t}» tiene hora: no entra en una fecha"));
    }
    Ok(Some(m.days))
}

/// Units of `unit` since the epoch, UTC. Text without an offset is in
/// `zone` (the column's fixed offset, or UTC).
fn timestamp_value(
    c: &Cell,
    unit: &TimeUnit,
    zone: i64,
) -> std::result::Result<Option<i64>, String> {
    let Some(t) = text_of(c) else { return Ok(None) };
    if let Some(up) = infinity(&t) {
        return Ok(Some(if up { i64::MAX } else { -i64::MAX }));
    }
    let m = parse_moment(&t)?;
    let secs = i128::from(m.days) * 86_400 - i128::from(m.offset.unwrap_or(zone));
    let per = unit_nanos(unit);
    let v = (secs * 1_000_000_000 + i128::from(m.nanos)).div_euclid(i128::from(per));
    i64::try_from(v)
        .ok()
        .filter(|v| v.unsigned_abs() < i64::MAX as u64)
        .map(Some)
        .ok_or_else(|| format!("«{t}» está fuera del rango de la columna"))
}

fn time_value(c: &Cell) -> std::result::Result<Option<i64>, String> {
    let Some(t) = text_of(c) else { return Ok(None) };
    match parse_clock(t.trim()) {
        Some((n, "")) => Ok(Some(n)),
        _ => Err(format!("«{t}» no es una hora válida")),
    }
}

/// A decimal's text as its unscaled integer at `scale` (extra digits
/// rounded half away from zero, as SQL casts do), checked against
/// `precision` unless `any` (DuckDB's `HUGEINT` travels as (38, 0)).
fn decimal_value(
    text: &str,
    precision: u8,
    scale: i8,
    any: bool,
) -> std::result::Result<i128, String> {
    let bad = || format!("«{text}» no es un número decimal");
    let t = text.trim();
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (mantissa, exp) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], t[i + 1..].parse::<i32>().map_err(|_| bad())?),
        None => (t, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int.is_empty() && frac.is_empty()
        || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let digits = format!("{int}{frac}");
    // value = digits × 10^(exp − len(frac)); unscaled = value × 10^scale.
    let shift = exp - frac.len() as i32 + i32::from(scale);
    let digits = digits.trim_start_matches('0');
    let too_big = || format!("«{text}» no entra en DECIMAL({precision},{scale})");
    // Accumulated negative: i128::MIN has no positive counterpart.
    let mut v: i128 = 0;
    let keep = if shift >= 0 {
        digits.len()
    } else {
        digits.len().saturating_sub(shift.unsigned_abs() as usize)
    };
    for b in digits[..keep].bytes() {
        v = v
            .checked_mul(10)
            .and_then(|v| v.checked_sub(i128::from(b - b'0')))
            .ok_or_else(too_big)?;
    }
    if shift > 0 {
        for _ in 0..shift {
            v = v.checked_mul(10).ok_or_else(too_big)?;
        }
    } else if keep < digits.len() && digits.as_bytes()[keep] >= b'5' {
        v = v.checked_sub(1).ok_or_else(too_big)?;
    }
    if !any && precision < 39 && v.unsigned_abs() >= 10u128.pow(u32::from(precision)) {
        return Err(too_big());
    }
    if neg {
        Ok(v)
    } else {
        v.checked_neg().ok_or_else(too_big)
    }
}

/// One column of cells as an Arrow array of `field`'s type.
fn column<'a>(
    cells: impl Iterator<Item = &'a Cell>,
    len: usize,
    field: &Field,
) -> std::result::Result<ArrayRef, String> {
    let dt = field.data_type();
    let cast = |a: ArrayRef| -> std::result::Result<ArrayRef, String> {
        if a.data_type() == dt {
            Ok(a)
        } else {
            cast_with_options(&a, dt, &strict()).map_err(|e| e.to_string())
        }
    };
    match dt {
        DataType::Null => Ok(lancedb::arrow::arrow_array::new_null_array(dt, len)),
        DataType::Boolean => {
            let mut b = BooleanBuilder::with_capacity(len);
            for c in cells {
                match c {
                    Cell::Null => b.append_null(),
                    Cell::Bool(v) => b.append_value(*v),
                    other => match text_of(other)
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "1" | "true" | "t" | "yes" | "y" => b.append_value(true),
                        "0" | "false" | "f" | "no" | "n" => b.append_value(false),
                        t => return Err(format!("«{t}» no es un booleano")),
                    },
                }
            }
            Ok(Arc::new(b.finish()))
        }
        DataType::UInt64 => {
            let mut b = UInt64Builder::with_capacity(len);
            for c in cells {
                match c {
                    Cell::Null => b.append_null(),
                    Cell::UInt(u) => b.append_value(*u),
                    other => {
                        let t = text_of(other).unwrap_or_default();
                        b.append_value(
                            t.trim()
                                .parse()
                                .map_err(|_| format!("«{t}» no es un entero sin signo"))?,
                        )
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32 => {
            let mut b = Int64Builder::with_capacity(len);
            for c in cells {
                b.append_option(int_of(c)?);
            }
            cast(Arc::new(b.finish()))
        }
        DataType::Float16 | DataType::Float32 | DataType::Float64 => {
            let mut b = Float64Builder::with_capacity(len);
            for c in cells {
                b.append_option(float_of(c)?);
            }
            cast(Arc::new(b.finish()))
        }
        DataType::Decimal32(p, s) | DataType::Decimal64(p, s) | DataType::Decimal128(p, s) => {
            // DuckDB's HUGEINT over Flight SQL; a Lance decimal is checked.
            let any = false;
            let _ = field;
            let values = cells
                .map(|c| {
                    text_of(c)
                        .map(|t| decimal_value(&t, *p, *s, any))
                        .transpose()
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            // Unchecked: `HUGEINT` values past 38 digits are valid there.
            let a = Decimal128Array::from(values).with_data_type(DataType::Decimal128(*p, *s));
            cast(Arc::new(a))
        }
        DataType::Date32 => {
            let v = cells
                .map(|c| {
                    date_value(c)?
                        .map(|d| {
                            i32::try_from(d)
                                .map_err(|_| format!("{d} días está fuera del rango de la columna"))
                        })
                        .transpose()
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(Arc::new(Date32Array::from(v)))
        }
        DataType::Date64 => {
            let v = cells
                .map(|c| {
                    Ok(match date_value(c)? {
                        Some(d) if d == i64::from(i32::MAX) => Some(i64::MAX),
                        Some(d) if d == -i64::from(i32::MAX) => Some(-i64::MAX),
                        d => d.map(|d| d * 86_400_000),
                    })
                })
                .collect::<std::result::Result<Vec<_>, String>>()?;
            Ok(Arc::new(Date64Array::from(v)))
        }
        DataType::Time32(unit) | DataType::Time64(unit) => {
            let per = unit_nanos(unit);
            let v = cells
                .map(|c| Ok(time_value(c)?.map(|n| n / per)))
                .collect::<std::result::Result<Vec<_>, String>>()?;
            Ok(match dt {
                DataType::Time32(TimeUnit::Second) => Arc::new(Time32SecondArray::from(
                    v.into_iter()
                        .map(|x| x.map(|x| x as i32))
                        .collect::<Vec<_>>(),
                )),
                DataType::Time32(_) => Arc::new(Time32MillisecondArray::from(
                    v.into_iter()
                        .map(|x| x.map(|x| x as i32))
                        .collect::<Vec<_>>(),
                )),
                DataType::Time64(TimeUnit::Microsecond) => {
                    Arc::new(Time64MicrosecondArray::from(v))
                }
                _ => Arc::new(Time64NanosecondArray::from(v)),
            })
        }
        DataType::Timestamp(unit, tz) => {
            // Named zones only label the (UTC) values: nothing to convert.
            let zone = tz.as_deref().and_then(zone_offset).unwrap_or(0);
            let v = cells
                .map(|c| timestamp_value(c, unit, zone))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let tz = tz.clone();
            Ok(match unit {
                TimeUnit::Second => Arc::new(TimestampSecondArray::from(v).with_timezone_opt(tz)),
                TimeUnit::Millisecond => {
                    Arc::new(TimestampMillisecondArray::from(v).with_timezone_opt(tz))
                }
                TimeUnit::Microsecond => {
                    Arc::new(TimestampMicrosecondArray::from(v).with_timezone_opt(tz))
                }
                TimeUnit::Nanosecond => {
                    Arc::new(TimestampNanosecondArray::from(v).with_timezone_opt(tz))
                }
            })
        }
        DataType::FixedSizeBinary(16) => {
            let mut b = FixedSizeBinaryBuilder::with_capacity(len, 16);
            for c in cells {
                match c {
                    Cell::Null => b.append_null(),
                    Cell::Bytes(v) => b.append_value(v).map_err(|e| e.to_string())?,
                    other => {
                        let t = text_of(other).unwrap_or_default();
                        let v = uuid_bytes(&t)
                            .map(|u| u.to_vec())
                            .or_else(|| hex_bytes(&t).filter(|h| h.len() == 16))
                            .ok_or_else(|| format!("«{t}» no es un UUID"))?;
                        b.append_value(v).map_err(|e| e.to_string())?
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => {
            let mut b = BinaryBuilder::with_capacity(len, len * 16);
            for c in cells {
                match c {
                    Cell::Null => b.append_null(),
                    Cell::Bytes(v) => b.append_value(v),
                    Cell::Uuid(u) => {
                        b.append_value(uuid_bytes(u).ok_or_else(|| format!("«{u}» no es un UUID"))?)
                    }
                    other => b.append_value(text_of(other).unwrap_or_default().as_bytes()),
                }
            }
            cast(Arc::new(b.finish()))
        }
        DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::Struct(_)
        | DataType::Map(..)
        | DataType::Union(..) => {
            let values = cells
                .map(|c| match c {
                    Cell::Null => Ok(Value::Null),
                    Cell::Json(s) | Cell::Text(s) => {
                        serde_json::from_str(s).map_err(|_| format!("«{s}» no es JSON"))
                    }
                    other => Err(format!(
                        "«{}» no es JSON",
                        text_of(other).unwrap_or_default()
                    )),
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            nested(&values, field)
        }
        _ => {
            // Text and the rest: Arrow parses the cells' exact text into
            // the target type (strict: a value that doesn't fit is an
            // error, not a null).
            let mut b = StringBuilder::with_capacity(len, len * 16);
            for c in cells {
                b.append_option(text_of(c));
            }
            cast(Arc::new(b.finish()))
        }
    }
}

/// A JSON leaf as the cell it stands for (binaries come as `0x…`).
fn leaf_cell(v: &Value, dt: &DataType) -> Cell {
    match v {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Bool(*b),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Cell::Int(i),
            (None, Some(u)) => Cell::UInt(u),
            _ => match dt {
                DataType::Float16 | DataType::Float32 | DataType::Float64 => {
                    Cell::Float(n.as_f64().unwrap_or(f64::NAN))
                }
                _ => Cell::Text(n.to_string()),
            },
        },
        Value::String(s) => match dt {
            DataType::Binary
            | DataType::LargeBinary
            | DataType::BinaryView
            | DataType::FixedSizeBinary(_) => hex_bytes(s)
                .map(Cell::Bytes)
                .unwrap_or_else(|| Cell::Text(s.clone())),
            _ => Cell::Text(s.clone()),
        },
        other => Cell::Json(other.to_string()),
    }
}

/// The offsets and nulls of lists of these lengths (`None`: a null list),
/// taken from a list of nulls (arrow-buffer isn't a dependency of ours).
fn shape(lens: &[Option<usize>]) -> ListArray {
    let mut b = ListBuilder::new(NullBuilder::new());
    for l in lens {
        b.values().append_nulls(l.unwrap_or(0));
        b.append(l.is_some());
    }
    b.finish()
}

fn large_shape(lens: &[Option<usize>]) -> LargeListArray {
    let mut b = LargeListBuilder::new(NullBuilder::new());
    for l in lens {
        b.values().append_nulls(l.unwrap_or(0));
        b.append(l.is_some());
    }
    b.finish()
}

/// Nested JSON values (null for a null value) as an array of `field`'s
/// nested type: structs from objects, lists from arrays, maps from objects
/// or `[key, value]` pairs.
fn nested(values: &[Value], field: &Field) -> std::result::Result<ArrayRef, String> {
    let valid = || {
        BooleanArray::from(
            values
                .iter()
                .map(|v| (!v.is_null()).then_some(true))
                .collect::<Vec<_>>(),
        )
    };
    let items = |v: &Value| -> std::result::Result<Option<Vec<Value>>, String> {
        match v {
            Value::Null => Ok(None),
            Value::Array(a) => Ok(Some(a.clone())),
            other => Err(format!("«{other}» no es una lista")),
        }
    };
    match field.data_type() {
        DataType::Struct(fields) => {
            let mut children = Vec::with_capacity(fields.len());
            for f in fields.iter() {
                let child = values
                    .iter()
                    .map(|v| match v {
                        Value::Null => Ok(Value::Null),
                        Value::Object(o) => Ok(o.get(f.name()).cloned().unwrap_or(Value::Null)),
                        other => Err(format!("«{other}» no es un objeto")),
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                children.push(nested(&child, f)?);
            }
            let nulls = valid().nulls().cloned();
            Ok(Arc::new(
                StructArray::try_new(fields.clone(), children, nulls).map_err(|e| e.to_string())?,
            ))
        }
        DataType::List(f) | DataType::LargeList(f) => {
            let mut lens = Vec::with_capacity(values.len());
            let mut flat = Vec::new();
            for v in values {
                let it = items(v)?;
                lens.push(it.as_ref().map(Vec::len));
                flat.extend(it.unwrap_or_default());
            }
            let child = nested(&flat, f)?;
            Ok(match field.data_type() {
                DataType::List(_) => {
                    let (_, offsets, _, nulls) = shape(&lens).into_parts();
                    Arc::new(
                        ListArray::try_new(f.clone(), offsets, child, nulls)
                            .map_err(|e| e.to_string())?,
                    )
                }
                _ => {
                    let (_, offsets, _, nulls) = large_shape(&lens).into_parts();
                    Arc::new(
                        LargeListArray::try_new(f.clone(), offsets, child, nulls)
                            .map_err(|e| e.to_string())?,
                    )
                }
            })
        }
        DataType::FixedSizeList(f, n) => {
            let mut flat = Vec::new();
            for v in values {
                match items(v)? {
                    None => flat.extend(std::iter::repeat_n(Value::Null, *n as usize)),
                    Some(it) if it.len() == *n as usize => flat.extend(it),
                    Some(_) => return Err(format!("«{v}» no tiene {n} elementos")),
                }
            }
            let child = nested(&flat, f)?;
            let nulls = valid().nulls().cloned();
            Ok(Arc::new(
                FixedSizeListArray::try_new(f.clone(), *n, child, nulls)
                    .map_err(|e| e.to_string())?,
            ))
        }
        DataType::Map(entries, sorted) => {
            let DataType::Struct(kv) = entries.data_type() else {
                return Err(format!("mapa sin entradas: {}", field.data_type()));
            };
            if kv.len() != 2 {
                return Err(format!("mapa sin clave y valor: {}", field.data_type()));
            }
            let (mut keys, mut vals, mut lens) =
                (Vec::new(), Vec::new(), Vec::with_capacity(values.len()));
            for v in values {
                match v {
                    Value::Null => lens.push(None),
                    Value::Object(o) => {
                        lens.push(Some(o.len()));
                        for (k, x) in o {
                            keys.push(Value::String(k.clone()));
                            vals.push(x.clone());
                        }
                    }
                    Value::Array(pairs) => {
                        lens.push(Some(pairs.len()));
                        for p in pairs {
                            match p.as_array().map(Vec::as_slice) {
                                Some([k, x]) => {
                                    keys.push(k.clone());
                                    vals.push(x.clone());
                                }
                                _ => return Err(format!("«{p}» no es un par [clave, valor]")),
                            }
                        }
                    }
                    other => return Err(format!("«{other}» no es un mapa")),
                }
            }
            let children: Vec<ArrayRef> = vec![nested(&keys, &kv[0])?, nested(&vals, &kv[1])?];
            let entries_array =
                StructArray::try_new(kv.clone(), children, None).map_err(|e| e.to_string())?;
            let (_, offsets, _, nulls) = shape(&lens).into_parts();
            let f: FieldRef = entries.clone();
            Ok(Arc::new(
                MapArray::try_new(f, offsets, entries_array, nulls, *sorted)
                    .map_err(|e| e.to_string())?,
            ))
        }
        // From `{"member": value}` (as read); a null is the first member's
        // null, as DuckDB writes a NULL union.
        DataType::Union(fields, mode) => {
            let ids: Vec<i8> = fields.iter().map(|(i, _)| i).collect();
            if ids.is_empty() {
                return Err(format!("UNION sin miembros: {}", field.data_type()));
            }
            let names = || {
                fields
                    .iter()
                    .map(|(_, f)| f.name().as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let sparse = *mode == UnionMode::Sparse;
            let mut children: Vec<Vec<Value>> = vec![
                if sparse {
                    vec![Value::Null; values.len()]
                } else {
                    Vec::new()
                };
                ids.len()
            ];
            let (mut type_ids, mut offsets) = (
                Vec::with_capacity(values.len()),
                Vec::with_capacity(values.len()),
            );
            for (row, v) in values.iter().enumerate() {
                let (k, x) = match v {
                    Value::Null => (0, Value::Null),
                    Value::Object(o) if o.len() == 1 => {
                        let (key, x) = o.iter().next().ok_or_else(|| format!("«{v}» no es un valor de UNION"))?;
                        let k = fields.iter().position(|(_, f)| f.name() == key).ok_or_else(|| format!("«{v}»: el UNION no tiene el miembro {key} (tiene {})", names()))?;
                        (k, x.clone())
                    }
                    other => return Err(format!("«{other}» no es un valor de UNION: va un objeto con uno de sus miembros ({})", names())),
                };
                type_ids.push(ids[k]);
                if sparse {
                    children[k][row] = x;
                } else {
                    offsets.push(i32::try_from(children[k].len()).map_err(|e| e.to_string())?);
                    children[k].push(x);
                }
            }
            let arrays = fields
                .iter()
                .zip(children)
                .map(|((_, f), vals)| nested(&vals, f))
                .collect::<std::result::Result<Vec<ArrayRef>, String>>()?;
            let offsets = (!sparse).then(|| offsets.into());
            Ok(Arc::new(
                UnionArray::try_new(fields.clone(), type_ids.into(), offsets, arrays)
                    .map_err(|e| e.to_string())?,
            ))
        }
        dt => {
            let cells: Vec<Cell> = values.iter().map(|v| leaf_cell(v, dt)).collect();
            column(cells.iter(), cells.len(), field)
        }
    }
}
