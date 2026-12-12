//! Columns: adding, naming, typing, sizing, ordering and deleting them.

use super::*;

impl<'a, 'doc> SheetsTxn<'a, 'doc> {
    /// A new column. The name goes through [`column_name_from`], then must be
    /// unique in the table, case-insensitively.
    pub fn add_column(&mut self, table: &str, name: &str, ty: ColumnType, placement: Placement) -> Result<String> {
        let t = self.table_map(table)?;
        let name = self.check_column_name(&t, name, None)?;
        let keys = self.column_order_keys(&t, None, &placement, 1)?;
        let columns = self.sub_map(&t, COLUMNS);
        let id = new_id();
        let c: MapRef = columns.insert(self.txn, id.clone(), MapPrelim::default());
        c.insert(self.txn, NAME, name);
        c.insert(self.txn, ORDER, keys[0].clone());
        write_type(self.txn, &c, &ty);
        Ok(id)
    }

    pub fn rename_column(&mut self, table: &str, column: &str, name: &str) -> Result<()> {
        let t = self.table_map(table)?;
        let c = self.column_map(&t, column)?;
        let name = self.check_column_name(&t, name, Some(column))?;
        c.insert(self.txn, NAME, name);
        Ok(())
    }

    /// Change a column's type: writes `type` and the fields it uses and
    /// removes the stale ones. Cells are left as they are; carrying values
    /// over is the caller's (it re-parses what was typed).
    pub fn set_column_type(&mut self, table: &str, column: &str, ty: ColumnType) -> Result<()> {
        let t = self.table_map(table)?;
        let c = self.column_map(&t, column)?;
        write_type(self.txn, &c, &ty);
        Ok(())
    }

    /// Set (or with `None`, clear) a column's width in pixels: one value on
    /// the column's map, last writer wins (contract "Layout"). The width is
    /// rounded to a whole pixel and kept to [`MIN_COLUMN_WIDTH`]..=[`MAX_COLUMN_WIDTH`].
    pub fn set_column_width(&mut self, table: &str, column: &str, width: Option<f64>) -> Result<()> {
        let t = self.table_map(table)?;
        let c = self.column_map(&t, column)?;
        match width.map(clamp_width) {
            Some(w) => {
                c.insert(self.txn, WIDTH, w);
            }
            None => {
                c.remove(self.txn, WIDTH);
            }
        }
        Ok(())
    }

    /// A summary's result column's width, by its key (see [`ResultKey`]): a
    /// result column has no map of its own, so its width is a value
    /// `width:<key>` on the table's map.
    pub fn set_result_width(&mut self, table: &str, key: &ResultKey, width: Option<f64>) -> Result<()> {
        let t = self.table_map(table)?;
        let k = format!("{WIDTH_PREFIX}{}", key.to_stored());
        match width.map(clamp_width) {
            Some(w) => {
                t.insert(self.txn, k, w);
            }
            None => {
                t.remove(self.txn, &k);
            }
        }
        Ok(())
    }

    pub fn move_column(&mut self, table: &str, column: &str, placement: Placement) -> Result<()> {
        let t = self.table_map(table)?;
        let c = self.column_map(&t, column)?;
        let keys = self.column_order_keys(&t, Some(column), &placement, 1)?;
        c.insert(self.txn, ORDER, keys[0].clone());
        Ok(())
    }

    /// Delete a column and its cell in every row.
    pub fn delete_column(&mut self, table: &str, column: &str) -> Result<()> {
        let t = self.table_map(table)?;
        self.column_map(&t, column)?;
        if let Some(columns) = child_map(self.txn, &t, COLUMNS) {
            columns.remove(self.txn, column);
        }
        if let Some(rows) = child_map(self.txn, &t, ROWS) {
            let row_maps: Vec<MapRef> = rows
                .iter(self.txn)
                .filter_map(|(_, v)| match v {
                    Out::YMap(m) => Some(m),
                    _ => None,
                })
                .collect();
            for row in row_maps {
                if let Some(cells) = child_map(self.txn, &row, CELLS) {
                    cells.remove(self.txn, column);
                }
            }
        }
        // Its summary cells and its grouping go with it.
        for (_, id) in self.summary_row_siblings(&t) {
            if let Ok(m) = self.summary_row_map(&t, &id) {
                if let Some(cells) = child_map(self.txn, &m, CELLS) {
                    cells.remove(self.txn, column);
                }
            }
        }
        if get_string(self.txn, &t, GROUP_BY).as_deref() == Some(column) {
            t.remove(self.txn, GROUP_BY);
        }
        Ok(())
    }
}

/// Write a column's `type` and the fields that type uses; remove the others.
pub(super) fn write_type(txn: &mut TransactionMut, column: &MapRef, ty: &ColumnType) {
    column.insert(txn, TYPE, ty.kind().to_string());
    for key in [TARGET, UNDER, FORMULA, FORMAT] {
        column.remove(txn, key);
    }
    match ty {
        ColumnType::RowLink { table } => {
            column.insert(txn, TARGET, table.clone());
        }
        ColumnType::NodeLink { under } => {
            if let Some(n) = under {
                column.insert(txn, UNDER, node_to_any(n));
            }
        }
        ColumnType::Formula { formula, format } => {
            column.insert(txn, FORMULA, formula.clone());
            column.insert(txn, FORMAT, format.as_str().to_string());
        }
        _ => {}
    }
}
