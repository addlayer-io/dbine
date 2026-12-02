//! Arrow values as the UI's JSON cells, after the Flight SQL driver's:
//! integers checked for JS precision, binaries as `0x…`, dates and
//! timestamps as ISO text, nested values as JSON text, and vectors as the
//! canonical vector text (`[0.1,2]`) under a column marked with its
//! `VectorMeta`.

use crate::types;
use dbine_driver::{json_bytes, json_f64, json_i64, json_u64, ResultColumn};
use lancedb::arrow::arrow_array::cast::AsArray;
use lancedb::arrow::arrow_array::types::*;
use lancedb::arrow::arrow_array::{Array, RecordBatch};
use lancedb::arrow::arrow_schema::{DataType, Schema};
use serde_json::Value;

/// The result columns of a schema: each with its type text, vectors marked.
pub fn result_columns(schema: &Schema) -> Vec<ResultColumn> {
    schema
        .fields()
        .iter()
        .map(|f| {
            let c = ResultColumn::new(f.name().clone(), types::type_text(f.data_type()));
            match types::vector_meta(f.data_type()) {
                Some(v) => c.with_vector(v),
                None => c,
            }
        })
        .collect()
}

/// The rows of a batch as cells.
pub fn rows(batch: &RecordBatch) -> Vec<Vec<Value>> {
    (0..batch.num_rows())
        .map(|r| {
            batch
                .columns()
                .iter()
                .map(|c| cell(c.as_ref(), r))
                .collect()
        })
        .collect()
}

/// A list of numbers (fixed or not) as the vector text (`[0.1,2]`), each
/// number at its own precision; `None` when it isn't one or holds a null,
/// NaN or ±∞ (the vector text would write those as `null`).
pub fn number_list_text(a: &dyn Array, row: usize) -> Option<String> {
    let values = match a.data_type() {
        DataType::FixedSizeList(..) => a.as_fixed_size_list().value(row),
        DataType::List(_) => a.as_list::<i32>().value(row),
        DataType::LargeList(_) => a.as_list::<i64>().value(row),
        _ => return None,
    };
    if values.null_count() > 0 {
        return None;
    }
    let text = match values.data_type() {
        DataType::Float32 => dbine_driver::vector::text(
            values
                .as_primitive::<Float32Type>()
                .values()
                .iter()
                .copied(),
        ),
        DataType::Float64 => dbine_driver::vector::text(
            values
                .as_primitive::<Float64Type>()
                .values()
                .iter()
                .copied(),
        ),
        DataType::Float16 => dbine_driver::vector::text(
            values
                .as_primitive::<Float16Type>()
                .values()
                .iter()
                .map(|h| h.to_f32()),
        ),
        // Only fixed lists of bytes are vectors (Lance's binary vectors).
        DataType::UInt8 if matches!(a.data_type(), DataType::FixedSizeList(..)) => {
            dbine_driver::vector::text(values.as_primitive::<UInt8Type>().values().iter().copied())
        }
        DataType::Int8 if matches!(a.data_type(), DataType::FixedSizeList(..)) => {
            dbine_driver::vector::text(values.as_primitive::<Int8Type>().values().iter().copied())
        }
        _ => return None,
    };
    (!text.contains("null")).then_some(text)
}

fn display(a: &dyn Array, row: usize) -> Value {
    lancedb::arrow::arrow_cast::display::array_value_to_string(a, row)
        .map(Value::String)
        .unwrap_or(Value::Null)
}

/// One cell: integers checked for JS precision, binaries as `0x…`, dates
/// and timestamps as ISO text (`2024-01-31 13:45:00`), decimals as their
/// Arrow text, vectors as their text, and structs, lists and maps as JSON
/// text with each struct field under its name (see `nested`).
pub fn cell(a: &dyn Array, row: usize) -> Value {
    if a.is_null(row) {
        return Value::Null;
    }
    match a.data_type() {
        DataType::Null => Value::Null,
        DataType::Boolean => Value::Bool(a.as_boolean().value(row)),
        DataType::Int8 => json_i64(a.as_primitive::<Int8Type>().value(row) as i64),
        DataType::Int16 => json_i64(a.as_primitive::<Int16Type>().value(row) as i64),
        DataType::Int32 => json_i64(a.as_primitive::<Int32Type>().value(row) as i64),
        DataType::Int64 => json_i64(a.as_primitive::<Int64Type>().value(row)),
        DataType::UInt8 => json_u64(a.as_primitive::<UInt8Type>().value(row) as u64),
        DataType::UInt16 => json_u64(a.as_primitive::<UInt16Type>().value(row) as u64),
        DataType::UInt32 => json_u64(a.as_primitive::<UInt32Type>().value(row) as u64),
        DataType::UInt64 => json_u64(a.as_primitive::<UInt64Type>().value(row)),
        DataType::Float16 => json_f64(a.as_primitive::<Float16Type>().value(row).to_f64()),
        DataType::Float32 => json_f64(a.as_primitive::<Float32Type>().value(row) as f64),
        DataType::Float64 => json_f64(a.as_primitive::<Float64Type>().value(row)),
        DataType::Utf8 => Value::String(a.as_string::<i32>().value(row).to_string()),
        DataType::LargeUtf8 => Value::String(a.as_string::<i64>().value(row).to_string()),
        DataType::Utf8View => Value::String(a.as_string_view().value(row).to_string()),
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => binary_at(a, row)
            .map(|b| json_bytes(&b))
            .unwrap_or(Value::Null),
        DataType::Timestamp(..) => match display(a, row) {
            Value::String(s) => Value::String(s.replacen('T', " ", 1)),
            v => v,
        },
        DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(..)
            if number_list_text(a, row).is_some() =>
        {
            Value::String(number_list_text(a, row).unwrap_or_default())
        }
        DataType::Struct(_)
        | DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::Map(..) => Value::String(nested(a, row).to_string()),
        _ => display(a, row),
    }
}

/// A value as JSON, nested ones included: a struct as an object with its
/// field names, a list as an array, a map as an object keyed by the keys'
/// text; the scalars inside as `cell` shows them.
pub fn nested(a: &dyn Array, row: usize) -> Value {
    if a.is_null(row) {
        return Value::Null;
    }
    let items = |v: &dyn Array| Value::Array((0..v.len()).map(|i| nested(v, i)).collect());
    match a.data_type() {
        DataType::Struct(fields) => Value::Object(
            fields
                .iter()
                .zip(a.as_struct().columns())
                .map(|(f, c)| (f.name().clone(), nested(c.as_ref(), row)))
                .collect(),
        ),
        DataType::List(_) => items(a.as_list::<i32>().value(row).as_ref()),
        DataType::LargeList(_) => items(a.as_list::<i64>().value(row).as_ref()),
        DataType::FixedSizeList(..) => items(a.as_fixed_size_list().value(row).as_ref()),
        DataType::Map(..) => {
            let e = a.as_map().value(row);
            let (k, v) = (e.column(0), e.column(1));
            Value::Object(
                (0..e.len())
                    .map(|i| {
                        let key = match nested(k.as_ref(), i) {
                            Value::String(s) => s,
                            other => other.to_string(),
                        };
                        (key, nested(v.as_ref(), i))
                    })
                    .collect(),
            )
        }
        _ => cell(a, row),
    }
}

pub fn binary_at(a: &dyn Array, row: usize) -> Option<Vec<u8>> {
    if a.is_null(row) {
        return None;
    }
    Some(match a.data_type() {
        DataType::Binary => a.as_binary::<i32>().value(row).to_vec(),
        DataType::LargeBinary => a.as_binary::<i64>().value(row).to_vec(),
        DataType::BinaryView => a.as_binary_view().value(row).to_vec(),
        DataType::FixedSizeBinary(_) => a.as_fixed_size_binary().value(row).to_vec(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{VectorElement, VectorMeta};
    use lancedb::arrow::arrow_array::builder::{
        FixedSizeListBuilder, Float32Builder, UInt8Builder,
    };
    use lancedb::arrow::arrow_array::{
        ArrayRef, BinaryArray, Float16Array, Int64Array, StringArray, StructArray,
        TimestampMicrosecondArray,
    };
    use lancedb::arrow::arrow_schema::{Field, Fields, TimeUnit};
    use std::sync::Arc;

    fn vectors(rows: &[Option<[f32; 2]>]) -> ArrayRef {
        let mut b = FixedSizeListBuilder::new(Float32Builder::new(), 2);
        for r in rows {
            match r {
                Some(v) => {
                    b.values().append_slice(v);
                    b.append(true);
                }
                None => {
                    b.values().append_nulls(2);
                    b.append(false);
                }
            }
        }
        Arc::new(b.finish())
    }

    fn batch() -> RecordBatch {
        let mut bytes = FixedSizeListBuilder::new(UInt8Builder::new(), 2);
        bytes.values().append_slice(&[1, 255]);
        bytes.append(true);
        bytes.values().append_slice(&[0, 0]);
        bytes.append(true);
        let halfs = Float16Array::from(vec![half::f16::from_f32(0.5), half::f16::from_f32(-2.0)]);
        let half_vec = lancedb::arrow::arrow_array::FixedSizeListArray::new(
            Arc::new(Field::new("item", DataType::Float16, true)),
            1,
            Arc::new(halfs),
            None,
        );
        let meta = StructArray::new(
            Fields::from(vec![Field::new("tag", DataType::Utf8, true)]),
            vec![Arc::new(StringArray::from(vec![Some("a"), None])) as ArrayRef],
            None,
        );
        let cols: Vec<ArrayRef> = vec![
            Arc::new(Int64Array::from(vec![1, 9_007_199_254_740_993])),
            Arc::new(StringArray::from(vec![Some("x"), None])),
            vectors(&[Some([0.25, 1e-7]), None]),
            Arc::new(bytes.finish()),
            Arc::new(half_vec),
            Arc::new(BinaryArray::from(vec![&b"\x01\xff"[..], &b""[..]])),
            Arc::new(TimestampMicrosecondArray::from(vec![0, 1_000_000])),
            Arc::new(meta),
        ];
        let schema = Schema::new(
            cols.iter()
                .zip(["id", "name", "vec", "bits", "h", "raw", "at", "meta"])
                .map(|(c, n)| Field::new(n, c.data_type().clone(), true))
                .collect::<Vec<_>>(),
        );
        RecordBatch::try_new(Arc::new(schema), cols).unwrap()
    }

    #[test]
    fn columns_say_their_type_and_mark_vectors() {
        let b = batch();
        let cols = result_columns(&b.schema());
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "name", "vec", "bits", "h", "raw", "at", "meta"]
        );
        assert_eq!(cols[0].type_name, "BIGINT");
        assert_eq!(cols[2].type_name, "FLOAT[2]");
        assert_eq!(
            cols[2].vector,
            Some(VectorMeta::dense(Some(2), VectorElement::F32))
        );
        assert_eq!(
            cols[3].vector,
            Some(VectorMeta::dense(Some(2), VectorElement::U8))
        );
        assert_eq!(
            cols[4].vector,
            Some(VectorMeta::dense(Some(1), VectorElement::F16))
        );
        assert_eq!(cols[0].vector, None);
        assert_eq!(cols[6].type_name, "TIMESTAMP");
        let _ = TimeUnit::Microsecond;
    }

    #[test]
    fn cells_follow_the_ui_forms() {
        let rows = rows(&batch());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0], Value::from(1));
        // Past 2^53 an integer is text, so JS doesn't round it.
        assert_eq!(rows[1][0], Value::from("9007199254740993"));
        assert_eq!(rows[1][1], Value::Null);
        assert_eq!(rows[0][2], Value::from("[0.25,0.0000001]"));
        assert_eq!(rows[1][2], Value::Null);
        assert_eq!(rows[0][3], Value::from("[1,255]"));
        assert_eq!(rows[0][4], Value::from("[0.5]"));
        assert_eq!(rows[0][5], Value::from("0x01FF"));
        assert_eq!(rows[1][6], Value::from("1970-01-01 00:00:01"));
        assert_eq!(rows[0][7], Value::from(r#"{"tag":"a"}"#));
        assert_eq!(rows[1][7], Value::from(r#"{"tag":null}"#));
    }
}
