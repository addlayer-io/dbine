//! The embeddings map ("Mapa de embeddings", docs/vectors.md): the first
//! rows of a table read on a read-only session of their own
//! (`vmap:<map_id>`, which `cancel_query` stops), their vectors projected
//! and clustered by `dbine_vecmap`. Every number is about that sample,
//! which the UI says, never about the whole table.

use crate::commands::chart::{read, Stop};
use crate::commands::schema::driver_of;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_driver::ObjectRef;
use dbine_vecmap::{MapRequest, MAX_POINTS};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::State;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorMapArgs {
    pub connection_id: String,
    pub database: String,
    pub object: ObjectRef,
    /// The vector column.
    pub column: String,
    /// How many rows to read (3 to `MAX_POINTS`).
    pub sample: usize,
    pub request: MapRequest,
    /// The column each point is named by (absent: the first that isn't a vector).
    #[serde(default)]
    pub label_column: Option<String>,
    /// The column the points are coloured by.
    #[serde(default)]
    pub color_column: Option<String>,
    /// Names this map's session, so `cancel_query("vmap:<id>")` stops it.
    pub map_id: String,
}

#[derive(Serialize)]
pub struct VectorMap {
    pub points: Vec<[f32; 3]>,
    pub clusters: Option<Vec<i32>>,
    pub neighbors: Vec<Vec<u32>>,
    /// Each point's name (its label column's value).
    pub labels: Vec<String>,
    /// Each point's value in the colour column (empty without one).
    pub colors: Vec<Value>,
    /// Rows read.
    pub read: usize,
    /// Rows left out: no vector (NULL) or one of other dimensions.
    pub skipped: usize,
}

/// A vector cell (`[1,2]` text or a JSON array) as numbers.
fn cell_vector(v: &Value) -> Option<Vec<f32>> {
    let nums = match v {
        Value::String(t) => dbine_driver::vector::parse(t)?,
        other => dbine_driver::vector::parse_value(other)?,
    };
    Some(nums.into_iter().map(|x| x as f32).collect())
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::String(s) => s.clone(),
        o => o.to_string(),
    }
}

/// The rows' vectors in `col` (all of the first one's dimensions), with the
/// indexes of the rows kept.
fn vectors(rows: &[Vec<Value>], col: usize) -> (Vec<Vec<f32>>, Vec<usize>) {
    let mut out = Vec::new();
    let mut kept = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(v) = row.get(col).and_then(cell_vector) else {
            continue;
        };
        if out.first().is_some_and(|f: &Vec<f32>| f.len() != v.len()) {
            continue;
        }
        out.push(v);
        kept.push(i);
    }
    (out, kept)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn vector_map(
    state: State<'_, AppState>,
    args: VectorMapArgs,
) -> CommandResult<VectorMap> {
    let driver = driver_of(&state, &args.connection_id)?;
    let sample = args.sample.clamp(3, MAX_POINTS);
    let key = format!("vmap:{}", args.map_id);
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let outcome = {
        let mut s = entry.session.lock().await;
        let browse = s.browse_query(&args.object, sample as u32);
        let stop = Stop {
            cancel: &entry.cancel,
            cancelled: &entry.cancelled,
            interrupter: entry.interrupter.as_ref(),
        };
        read(
            driver.as_ref(),
            &mut **s,
            &browse,
            &browse,
            sample,
            None,
            None,
            &stop,
        )
        .await
    };
    let result = async {
        let (out, _) = outcome?;
        let r = out
            .results
            .into_iter()
            .find(|r| !r.columns.is_empty())
            .ok_or_else(|| CommandError::BadRequest("la tabla no devolvió filas".into()))?;
        let at = |name: &str| r.columns.iter().position(|c| c.name == name);
        let col = at(&args.column).ok_or_else(|| {
            CommandError::BadRequest(format!("la tabla no tiene la columna {}", args.column))
        })?;
        let label = args.label_column.as_deref().and_then(at).or_else(|| {
            r.columns
                .iter()
                .position(|c| c.vector.is_none() && c.name != args.column)
        });
        let color = args.color_column.as_deref().and_then(at);
        let (vecs, kept) = vectors(&r.rows, col);
        let read = r.rows.len();
        let labels = kept
            .iter()
            .map(|i| label.map_or_else(|| (i + 1).to_string(), |l| text(&r.rows[*i][l])))
            .collect();
        let colors = color.map_or_else(Vec::new, |c| {
            kept.iter().map(|i| r.rows[*i][c].clone()).collect()
        });
        let req = args.request.clone();
        let entry2 = Arc::clone(&entry);
        let map =
            tokio::task::spawn_blocking(move || dbine_vecmap::map(&vecs, &req, &entry2.cancelled))
                .await
                .map_err(|e| CommandError::BadRequest(e.to_string()))?
                .map_err(|e| match e {
                    dbine_vecmap::MapError::Cancelled => CommandError::Cancelled,
                    other => CommandError::BadRequest(other.to_string()),
                })?;
        Ok(VectorMap {
            points: map.points,
            clusters: map.clusters,
            neighbors: map.neighbors,
            labels,
            colors,
            read,
            skipped: read - kept.len(),
        })
    }
    .await;
    // The session was only for this map.
    state
        .sessions
        .remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
    if entry.cancelled.load(Ordering::SeqCst) {
        return Err(CommandError::Cancelled);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_keep_their_vectors_and_skip_nulls_and_other_sizes() {
        let rows = vec![
            vec![json!(1), json!("[1,0]")],
            vec![json!(2), Value::Null],
            vec![json!(3), json!([0.5, 0.5])],
            vec![json!(4), json!("[1,2,3]")],
            vec![json!(5), json!("not a vector")],
        ];
        let (v, kept) = vectors(&rows, 1);
        assert_eq!(v, vec![vec![1.0, 0.0], vec![0.5, 0.5]]);
        assert_eq!(kept, vec![0, 2]);
        assert_eq!(text(&json!(7)), "7");
        assert_eq!(text(&Value::Null), "NULL");
    }
}
