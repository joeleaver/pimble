//! Rows and cells, and summary rows and groups (contract section 4b).

use super::*;

impl<'a, 'doc> SheetsTxn<'a, 'doc> {
    // ── Rows ─────────────────────────────────────────────────────────────

    /// A new row holding `cells` (by column id; a column left out is blank).
    pub fn add_row(&mut self, table: &str, placement: Placement, cells: &[(String, Stored)]) -> Result<String> {
        let mut ids = self.add_rows(table, placement, &[cells.to_vec()])?;
        Ok(ids.remove(0))
    }

    /// Many rows in one placement, keeping their order. Every column named
    /// is checked before anything is written.
    pub fn add_rows(&mut self, table: &str, placement: Placement, rows: &[Vec<(String, Stored)>]) -> Result<Vec<String>> {
        let t = self.table_map(table)?;
        let columns: HashSet<String> = child_map(self.txn, &t, COLUMNS)
            .map(|m| m.keys(self.txn).map(|k| k.to_string()).collect())
            .unwrap_or_default();
        for cells in rows {
            if let Some((c, _)) = cells.iter().find(|(c, _)| !columns.contains(c)) {
                return Err(SheetError::NoColumn(c.clone()));
            }
        }
        let keys = self.row_order_keys(&t, None, &placement, rows.len())?;
        let rows_map = self.sub_map(&t, ROWS);
        let mut ids = Vec::with_capacity(rows.len());
        for (cells, key) in rows.iter().zip(keys) {
            let id = new_id();
            let row: MapRef = rows_map.insert(self.txn, id.clone(), MapPrelim::default());
            row.insert(self.txn, ORDER, key);
            let cell_map: MapRef = row.insert(self.txn, CELLS, MapPrelim::default());
            for (column, value) in cells {
                cell_map.insert(self.txn, column.clone(), stored_to_any(value));
            }
            ids.push(id);
        }
        Ok(ids)
    }

    /// Set one cell, or with `None` remove its entry (the cell is blank).
    pub fn set_cell(&mut self, table: &str, row: &str, column: &str, value: Option<&Stored>) -> Result<()> {
        let t = self.table_map(table)?;
        self.column_map(&t, column)?;
        let r = self.row_map(&t, row)?;
        let cells = self.sub_map(&r, CELLS);
        match value {
            Some(v) => {
                cells.insert(self.txn, column.to_string(), stored_to_any(v));
            }
            None => {
                cells.remove(self.txn, column);
            }
        }
        Ok(())
    }

    pub fn move_row(&mut self, table: &str, row: &str, placement: Placement) -> Result<()> {
        let t = self.table_map(table)?;
        let r = self.row_map(&t, row)?;
        let keys = self.row_order_keys(&t, Some(row), &placement, 1)?;
        r.insert(self.txn, ORDER, keys[0].clone());
        Ok(())
    }

    pub fn delete_row(&mut self, table: &str, row: &str) -> Result<()> {
        let t = self.table_map(table)?;
        self.row_map(&t, row)?;
        if let Some(rows) = child_map(self.txn, &t, ROWS) {
            rows.remove(self.txn, row);
        }
        Ok(())
    }

    // ── Summary rows and groups (contract section 4b) ────────────────────

    /// A new summary row. `name` `None` picks "Total", then "Total 2", and so
    /// on; `cells` is what each column shows (by column id).
    pub fn add_summary_row(&mut self, table: &str, name: Option<&str>, cells: &[(String, SummaryCell)], placement: Placement) -> Result<String> {
        let t = self.table_map(table)?;
        for (column, _) in cells {
            self.column_map(&t, column)?;
        }
        let name = match name {
            Some(n) => self.check_summary_row_name(&t, n, None)?,
            None => {
                let taken = self.summary_row_names(&t, None);
                let mut n = 1;
                loop {
                    let candidate = if n == 1 { "Total".to_string() } else { format!("Total {n}") };
                    if !taken.iter().any(|t| same_name(t, &candidate)) {
                        break candidate;
                    }
                    n += 1;
                }
            }
        };
        let keys = self.summary_row_order_keys(&t, None, &placement)?;
        let id = new_id();
        let m: MapRef = t.insert(self.txn, format!("{SUMMARY_ROW_PREFIX}{id}"), MapPrelim::default());
        m.insert(self.txn, NAME, name);
        m.insert(self.txn, ORDER, keys);
        let cell_map: MapRef = m.insert(self.txn, CELLS, MapPrelim::default());
        for (column, cell) in cells {
            cell_map.insert(self.txn, column.clone(), cell.to_stored());
        }
        Ok(id)
    }

    pub fn rename_summary_row(&mut self, table: &str, summary_row: &str, name: &str) -> Result<()> {
        let t = self.table_map(table)?;
        let m = self.summary_row_map(&t, summary_row)?;
        let name = self.check_summary_row_name(&t, name, Some(summary_row))?;
        m.insert(self.txn, NAME, name);
        Ok(())
    }

    /// What one column of a summary row shows; `None` shows nothing.
    pub fn set_summary_cell(&mut self, table: &str, summary_row: &str, column: &str, cell: Option<&SummaryCell>) -> Result<()> {
        let t = self.table_map(table)?;
        self.column_map(&t, column)?;
        let m = self.summary_row_map(&t, summary_row)?;
        let cells = self.sub_map(&m, CELLS);
        match cell {
            Some(c) => {
                cells.insert(self.txn, column.to_string(), c.to_stored());
            }
            None => {
                cells.remove(self.txn, column);
            }
        }
        Ok(())
    }

    pub fn move_summary_row(&mut self, table: &str, summary_row: &str, placement: Placement) -> Result<()> {
        let t = self.table_map(table)?;
        let m = self.summary_row_map(&t, summary_row)?;
        let key = self.summary_row_order_keys(&t, Some(summary_row), &placement)?;
        m.insert(self.txn, ORDER, key);
        Ok(())
    }

    pub fn delete_summary_row(&mut self, table: &str, summary_row: &str) -> Result<()> {
        let t = self.table_map(table)?;
        self.summary_row_map(&t, summary_row)?;
        t.remove(self.txn, &format!("{SUMMARY_ROW_PREFIX}{summary_row}"));
        Ok(())
    }

    /// Group the table's rows by `column`, or with `None` ungroup them.
    pub fn set_group_by(&mut self, table: &str, column: Option<&str>) -> Result<()> {
        let t = self.table_map(table)?;
        match column {
            Some(c) => {
                self.column_map(&t, c)?;
                t.insert(self.txn, GROUP_BY, c.to_string());
            }
            None => {
                t.remove(self.txn, GROUP_BY);
            }
        }
        Ok(())
    }

    /// Draw the table rotated (its fields down the left), or not (contract
    /// section 4c).
    pub fn set_rotated(&mut self, table: &str, rotated: bool) -> Result<()> {
        let t = self.table_map(table)?;
        if rotated {
            t.insert(self.txn, ROTATED, true);
        } else {
            t.remove(self.txn, ROTATED);
        }
        Ok(())
    }

    pub(super) fn summary_row_map(&self, table: &MapRef, id: &str) -> Result<MapRef> {
        match table.get(self.txn, &format!("{SUMMARY_ROW_PREFIX}{id}")) {
            Some(Out::YMap(m)) => Ok(m),
            _ => Err(SheetError::NoSummaryRow(id.to_string())),
        }
    }

    /// `(order, id)` of the table's summary rows, sorted.
    pub(super) fn summary_row_siblings(&self, table: &MapRef) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = table
            .iter(self.txn)
            .filter_map(|(k, v)| match (k.strip_prefix(SUMMARY_ROW_PREFIX), v) {
                (Some(id), Out::YMap(m)) => Some((get_string(self.txn, &m, ORDER).unwrap_or_default(), id.to_string())),
                _ => None,
            })
            .collect();
        out.sort();
        out
    }

    fn summary_row_order_keys(&self, table: &MapRef, except: Option<&str>, placement: &Placement) -> Result<String> {
        let siblings = self.summary_row_siblings(table);
        Ok(place(siblings, except, placement, 1, |id| SheetError::NoSummaryRow(id.to_string()))?.remove(0))
    }

    fn summary_row_names(&self, table: &MapRef, except: Option<&str>) -> Vec<String> {
        table
            .iter(self.txn)
            .filter_map(|(k, v)| match (k.strip_prefix(SUMMARY_ROW_PREFIX), v) {
                (Some(id), Out::YMap(m)) if Some(id) != except => get_string(self.txn, &m, NAME),
                _ => None,
            })
            .collect()
    }

    fn check_summary_row_name(&self, table: &MapRef, name: &str, except: Option<&str>) -> Result<String> {
        let name = column_name_from(name);
        if name.is_empty() {
            return Err(SheetError::EmptySummaryRowName);
        }
        if ["all", "data", "headers", "this row"].contains(&name.to_lowercase().as_str()) {
            return Err(SheetError::ReservedSummaryRowName(name));
        }
        if self.summary_row_names(table, except).iter().any(|n| same_name(n, &name)) {
            let table_name = get_string(self.txn, table, NAME).unwrap_or_default();
            return Err(SheetError::DuplicateSummaryRow { table: table_name, name });
        }
        Ok(name)
    }
}
