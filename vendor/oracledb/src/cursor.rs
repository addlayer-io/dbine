//-----------------------------------------------------------------------------
// Copyright (c) 2026, Oracle and/or its affiliates.
//
// This software is dual-licensed to you under the Universal Permissive License
// (UPL) 1.0 as shown at https://oss.oracle.com/licenses/upl and Apache License
// 2.0 as shown at http://www.apache.org/licenses/LICENSE-2.0. You may choose
// either license.
//
// If you elect to accept the software under the Apache License, Version 2.0,
// the following applies:
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//    https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//-----------------------------------------------------------------------------

//-----------------------------------------------------------------------------
// cursor.rs
//
// Defines the structure representing cursors.
//-----------------------------------------------------------------------------

use std::collections::VecDeque;
use std::sync::Arc;

use crate::error::Error;
use crate::metadata::Metadata;
use crate::response::Response;
use crate::row::{DbRow, Row};
use crate::statement::Statement;

/// Represents a set of rows retrieved from the database by calling
/// [Connection::query()](`crate::Connection::query`) or
/// [Connection::query_named()](`crate::Connection::query_named`). This struct
/// implements the Iterator trait.
pub struct Cursor {
    statement: Statement,
    column_info: Arc<Vec<Metadata>>,
    rows: VecDeque<DbRow>,
    last_row: Option<DbRow>,
    end_of_fetch: bool,
}

impl Cursor {
    /// Fetches more rows from the database.
    fn get_more_rows(&mut self) -> Result<(), Error> {
        let last_row = self.last_row.take();
        self.set_from_response(self.statement.fetch(last_row)?);
        Ok(())
    }

    /// Sets the state of the cursor from the database response.
    fn set_from_response(&mut self, mut response: Response) {
        self.end_of_fetch = response.is_end_of_fetch();
        if let Some(rows) = response.take_rows() {
            self.rows = rows.into();
        } else {
            self.rows.clear();
        }
    }

    /// Creates a new cursor.
    pub(crate) fn new(statement: Statement) -> Self {
        let metadata = statement.out_metadata().to_vec();
        Self {
            statement,
            column_info: Arc::new(metadata),
            rows: VecDeque::<DbRow>::new(),
            last_row: None,
            end_of_fetch: false,
        }
    }

    /// Sets the state of the cursor from the initial database response.
    pub(crate) fn set_from_initial_response(&mut self, response: Response) {
        self.rows.clear();
        self.last_row = None;
        self.set_from_response(response);
    }

    /// Returns the columns associated with the cursor. If the cursor does not
    /// reference a query, the returned slice will be empty.
    pub fn columns(&self) -> &[Metadata] {
        &self.column_info
    }

    /// Returns the sql associated with the cursor.
    pub fn sql(&self) -> &str {
        self.statement.sql()
    }

    /// PATCH(dbine): the number of rows each fetch asks the database for
    /// from now on, once the columns are known (the execute fetched the
    /// first rows with the statement's own size). A size from the row's
    /// width needs the description, which only the execute brings.
    pub fn set_fetch_array_size(&mut self, value: u32) {
        self.statement.set_fetch_array_size(value.max(1));
    }
}

impl Iterator for Cursor {
    type Item = Result<Row, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rows.is_empty()
            && !self.end_of_fetch
            && let Err(e) = self.get_more_rows()
        {
            return Some(Err(e));
        }
        if let Some(row) = self.rows.pop_front() {
            if self.rows.is_empty() {
                self.last_row = Some(row.clone());
            }
            Some(Ok(Row::new(&self.column_info, row)))
        } else {
            None
        }
    }
}
