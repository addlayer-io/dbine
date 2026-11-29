//! The whole database for schema compare, the ER diagram and the script
//! generator, and each table's row count from its manifest.

use crate::query::lance_err;
use crate::table;
use crate::LanceSession;
use dbine_driver::stats::RowEstimate;
use dbine_driver::{kinds, ObjectRef, Result, TableSchema};

impl LanceSession {
    pub(crate) async fn schema_of_all(&self) -> Result<Vec<TableSchema>> {
        let mut names = self.table_names().await?;
        names.sort_by_key(|n| n.to_lowercase());
        let mut out = Vec::with_capacity(names.len());
        for n in names {
            let t = self.open(&n).await?;
            let schema = t.schema().await.map_err(lance_err)?;
            let indexes = table::indexes(&t).await?;
            out.push(table::table_schema(&n, &schema, &indexes));
        }
        Ok(out)
    }

    pub(crate) async fn row_counts(&self) -> Result<Vec<RowEstimate>> {
        let mut out = Vec::new();
        for n in self.table_names().await? {
            let t = self.open(&n).await?;
            let rows = t.count_rows(None).await.map_err(lance_err)? as u64;
            out.push(RowEstimate {
                object: ObjectRef {
                    kind: kinds::TABLE.into(),
                    schema: None,
                    name: n,
                },
                rows,
            });
        }
        Ok(out)
    }
}
