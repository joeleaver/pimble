//! [`SheetsTxn`], the write transaction on a node's tables: the tables
//! themselves, and the lookups, name checks and order keys every write uses.

use super::*;

/// A write transaction on a node's tables. Every write checks what it needs
/// before it writes, so a refused write changes nothing.
pub struct SheetsTxn<'a, 'doc> {
    pub(super) txn: &'a mut TransactionMut<'doc>,
    pub(super) location: &'a Sheets,
}

impl<'a, 'doc> SheetsTxn<'a, 'doc> {
    // ── Tables ───────────────────────────────────────────────────────────

    /// A new table with no columns and no rows. The name is trimmed, then must
    /// be a table name ([`is_table_name`]) and unique in the node,
    /// case-insensitively.
    pub fn create_table(&mut self, name: &str, placement: Placement) -> Result<String> {
        let name = self.check_table_name(name, None)?;
        let keys = self.table_order_keys(None, &placement, 1)?;
        let id = new_id();
        let table: MapRef = self.location.root.insert(self.txn, table_key(&id), MapPrelim::default());
        table.insert(self.txn, V, Any::from(VERSION));
        table.insert(self.txn, NAME, name);
        table.insert(self.txn, ORDER, keys[0].clone());
        table.insert(self.txn, COLUMNS, MapPrelim::default());
        table.insert(self.txn, ROWS, MapPrelim::default());
        Ok(id)
    }

    /// A copy of `table` (read from another node's tables), placed last. It
    /// keeps its ids, so its formulas, which name its own columns by id, still
    /// read, and so does a formula elsewhere that named it with its note.
    /// Refused when this node has a table of that id or name already.
    pub fn copy_table(&mut self, table: &TableSnap) -> Result<()> {
        if self.location.root.get(self.txn, &table_key(&table.id)).is_some() {
            return Err(SheetError::DuplicateTable(table.name.clone()));
        }
        let name = self.check_table_name(&table.name, None)?;
        let keys = self.table_order_keys(None, &Placement::Last, 1)?;
        let t: MapRef = self.location.root.insert(self.txn, table_key(&table.id), MapPrelim::default());
        t.insert(self.txn, V, Any::from(VERSION));
        t.insert(self.txn, NAME, name);
        t.insert(self.txn, ORDER, keys[0].clone());
        if let Some(source) = &table.source {
            t.insert(self.txn, SOURCE, source.clone());
        }
        if !table.headers.is_empty() {
            let headers: MapRef = t.insert(self.txn, HEADERS, MapPrelim::default());
            for (key, header) in &table.headers {
                headers.insert(self.txn, key.to_stored(), header.clone());
            }
        }
        let columns: MapRef = t.insert(self.txn, COLUMNS, MapPrelim::default());
        for column in &table.columns {
            let c: MapRef = columns.insert(self.txn, column.id.clone(), MapPrelim::default());
            c.insert(self.txn, NAME, column.name.clone());
            c.insert(self.txn, ORDER, column.order.clone());
            write_type(self.txn, &c, &column.ty);
            if let Some(w) = column.width {
                c.insert(self.txn, WIDTH, w);
            }
        }
        for (key, w) in &table.result_widths {
            t.insert(self.txn, format!("{WIDTH_PREFIX}{}", key.to_stored()), *w);
        }
        for s in &table.summary_rows {
            let m: MapRef = t.insert(self.txn, format!("{SUMMARY_ROW_PREFIX}{}", s.id), MapPrelim::default());
            m.insert(self.txn, NAME, s.name.clone());
            m.insert(self.txn, ORDER, s.order.clone());
            let cells: MapRef = m.insert(self.txn, CELLS, MapPrelim::default());
            for (column, cell) in &s.cells {
                cells.insert(self.txn, column.clone(), cell.to_stored());
            }
        }
        if let Some(g) = &table.group_by {
            t.insert(self.txn, GROUP_BY, g.clone());
        }
        if table.rotated {
            t.insert(self.txn, ROTATED, true);
        }
        let rows: MapRef = t.insert(self.txn, ROWS, MapPrelim::default());
        for row in &table.rows {
            let r: MapRef = rows.insert(self.txn, row.id.clone(), MapPrelim::default());
            r.insert(self.txn, ORDER, row.order.clone());
            let cells: MapRef = r.insert(self.txn, CELLS, MapPrelim::default());
            for (column, value) in &row.cells {
                cells.insert(self.txn, column.clone(), stored_to_any(value));
            }
        }
        Ok(())
    }

    /// Rename a table (same rules as [`SheetsTxn::create_table`]; renaming a
    /// table to its own name in another case is allowed).
    pub fn rename_table(&mut self, table: &str, name: &str) -> Result<()> {
        let t = self.table_map(table)?;
        let name = self.check_table_name(name, Some(table))?;
        t.insert(self.txn, NAME, name);
        Ok(())
    }

    /// Set a table's order key directly (see [`SheetsTxn::move_table`] for
    /// placing it among the others).
    pub fn set_table_order(&mut self, table: &str, order_key: &str) -> Result<()> {
        let t = self.table_map(table)?;
        t.insert(self.txn, ORDER, order_key.to_string());
        Ok(())
    }

    pub fn move_table(&mut self, table: &str, placement: Placement) -> Result<()> {
        let t = self.table_map(table)?;
        let keys = self.table_order_keys(Some(table), &placement, 1)?;
        t.insert(self.txn, ORDER, keys[0].clone());
        Ok(())
    }

    /// Delete a table with its columns and rows.
    pub fn delete_table(&mut self, table: &str) -> Result<()> {
        self.table_map(table)?;
        self.location.root.remove(self.txn, &table_key(table));
        Ok(())
    }

    /// A summary's formula (stored form), or `None` for a plain table.
    pub fn set_source(&mut self, table: &str, source: Option<&str>) -> Result<()> {
        let t = self.table_map(table)?;
        match source {
            Some(s) => {
                t.insert(self.txn, SOURCE, s.to_string());
            }
            None => {
                t.remove(self.txn, SOURCE);
            }
        }
        Ok(())
    }

    /// Rename (or with `None`, un-rename) a summary's result column by its
    /// key (see [`ResultKey`]); a rename by position is only ever taken back.
    pub fn set_header(&mut self, table: &str, key: &ResultKey, header: Option<&str>) -> Result<()> {
        let t = self.table_map(table)?;
        let headers = self.sub_map(&t, HEADERS);
        match header {
            Some(h) => {
                headers.insert(self.txn, key.to_stored(), h.to_string());
            }
            None => {
                headers.remove(self.txn, &key.to_stored());
            }
        }
        Ok(())
    }

    // ── Lookups ──────────────────────────────────────────────────────────

    pub(super) fn table_map(&self, id: &str) -> Result<MapRef> {
        self.location.table_map(self.txn, id).ok_or_else(|| SheetError::NoTable(id.to_string()))
    }

    pub(super) fn column_map(&self, table: &MapRef, id: &str) -> Result<MapRef> {
        match child_map(self.txn, table, COLUMNS).and_then(|c| c.get(self.txn, id)) {
            Some(Out::YMap(m)) => Ok(m),
            _ => Err(SheetError::NoColumn(id.to_string())),
        }
    }

    pub(super) fn row_map(&self, table: &MapRef, id: &str) -> Result<MapRef> {
        match child_map(self.txn, table, ROWS).and_then(|c| c.get(self.txn, id)) {
            Some(Out::YMap(m)) => Ok(m),
            _ => Err(SheetError::NoRow(id.to_string())),
        }
    }

    /// The child map `key` of `parent`, made when a malformed or merged
    /// document lacks it.
    pub(super) fn sub_map(&mut self, parent: &MapRef, key: &str) -> MapRef {
        match child_map(self.txn, parent, key) {
            Some(m) => m,
            None => parent.insert(self.txn, key.to_string(), MapPrelim::default()),
        }
    }

    // ── Names ────────────────────────────────────────────────────────────

    fn check_table_name(&self, name: &str, except: Option<&str>) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(SheetError::EmptyTableName);
        }
        if !is_table_name(name) {
            return Err(SheetError::InvalidTableName(name.to_string()));
        }
        for (id, t) in tables_of(self.txn, &self.location.root) {
            if Some(id.as_str()) == except {
                continue;
            }
            if get_string(self.txn, &t, NAME).is_some_and(|n| same_name(&n, name)) {
                return Err(SheetError::DuplicateTable(name.to_string()));
            }
        }
        Ok(name.to_string())
    }

    pub(super) fn check_column_name(&self, table: &MapRef, name: &str, except: Option<&str>) -> Result<String> {
        let name = column_name_from(name);
        if name.is_empty() {
            return Err(SheetError::EmptyColumnName);
        }
        if let Some(columns) = child_map(self.txn, table, COLUMNS) {
            for (id, v) in columns.iter(self.txn) {
                if Some(id) == except {
                    continue;
                }
                if let Out::YMap(c) = v {
                    if get_string(self.txn, &c, NAME).is_some_and(|n| same_name(&n, &name)) {
                        let table_name = get_string(self.txn, table, NAME).unwrap_or_default();
                        return Err(SheetError::DuplicateColumn { table: table_name, name });
                    }
                }
            }
        }
        Ok(name)
    }

    // ── Order keys ───────────────────────────────────────────────────────

    fn table_order_keys(&self, except: Option<&str>, placement: &Placement, n: usize) -> Result<Vec<String>> {
        let mut siblings: Vec<(String, String)> = tables_of(self.txn, &self.location.root)
            .into_iter()
            .map(|(id, t)| (get_string(self.txn, &t, ORDER).unwrap_or_default(), id))
            .collect();
        siblings.sort();
        place(siblings, except, placement, n, |id| SheetError::NoTable(id.to_string()))
    }

    pub(super) fn column_order_keys(&self, table: &MapRef, except: Option<&str>, placement: &Placement, n: usize) -> Result<Vec<String>> {
        let siblings = child_map(self.txn, table, COLUMNS).map(|m| siblings_of(self.txn, &m)).unwrap_or_default();
        place(siblings, except, placement, n, |id| SheetError::NoColumn(id.to_string()))
    }

    pub(super) fn row_order_keys(&self, table: &MapRef, except: Option<&str>, placement: &Placement, n: usize) -> Result<Vec<String>> {
        let siblings = child_map(self.txn, table, ROWS).map(|m| siblings_of(self.txn, &m)).unwrap_or_default();
        place(siblings, except, placement, n, |id| SheetError::NoRow(id.to_string()))
    }
}

/// `(order, id)` of every map entry of `map`, sorted.
fn siblings_of<T: ReadTxn>(txn: &T, map: &MapRef) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = map
        .iter(txn)
        .filter_map(|(id, v)| match v {
            Out::YMap(m) => Some((get_string(txn, &m, ORDER).unwrap_or_default(), id.to_string())),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// `n` order keys for `placement` among `siblings` (sorted), leaving out the
/// sibling `except` (the one being moved).
pub(super) fn place(
    siblings: Vec<(String, String)>,
    except: Option<&str>,
    placement: &Placement,
    n: usize,
    missing: impl Fn(&str) -> SheetError,
) -> Result<Vec<String>> {
    let others: Vec<&(String, String)> = siblings.iter().filter(|(_, id)| Some(id.as_str()) != except).collect();
    let (a, b): (Option<&str>, Option<&str>) = match placement {
        Placement::First => (None, others.first().map(|(o, _)| o.as_str())),
        Placement::Last => (others.last().map(|(o, _)| o.as_str()), None),
        Placement::After(id) => {
            let i = others.iter().position(|(_, s)| s == id).ok_or_else(|| missing(id))?;
            (Some(others[i].0.as_str()), others.get(i + 1).map(|(o, _)| o.as_str()))
        }
        Placement::Before(id) => {
            let i = others.iter().position(|(_, s)| s == id).ok_or_else(|| missing(id))?;
            (i.checked_sub(1).map(|j| others[j].0.as_str()), Some(others[i].0.as_str()))
        }
    };
    Ok(order::n_between(a, b, n))
}
