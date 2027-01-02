//! Basic query executor (milestone 4: WAL + recovery integration).

use catalog::{Catalog, Column, TableSchema};
use faultfs::FaultFs;
use serde::{Deserialize, Serialize};
use sql::ast::*;
use sql::parser::parse_sql;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use storage::{BufferPoolConfig, HeapFile};
use txn::{INVALID_TXN, IsolationLevel, Snapshot, TxnHandle, TxnManager, TxnState};
use wal::{INVALID_LSN, RecordType, WalManager, WalRecord, analyze, read_all_records_from_path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    Timestamp(String),
}

impl Value {
    fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            Value::Bool(b) => Some(if *b { 1 } else { 0 }),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Float(v) => Some(*v),
            Value::Int(v) => Some(*v as f64),
            _ => None,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => write!(f, "NULL"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v}"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Text(v) => write!(f, "{v}"),
            Value::Timestamp(v) => write!(f, "{v}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub rows_affected: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RowVersion {
    xmin: u64,
    xmax: u64,
    values: Vec<Value>,
}

pub struct Database {
    dir: PathBuf,
    fs: FaultFs,
    catalog: Catalog,
    heaps: HashMap<String, Arc<HeapFile>>,
    wal: WalManager,
    txn_mgr: TxnManager,
    active_txn: Option<TxnHandle>,
    wal_txn_id: u64,
    wal_prev_lsn: u64,
    wal_active: bool,
    savepoints: Vec<(String, u64)>,
}

impl Database {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, String> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let fs = FaultFs::new(Default::default());
        let wal_path = dir.join("wal.log");
        let wal = if wal_path.exists() {
            WalManager::open(&fs, &wal_path)?
        } else {
            WalManager::create(&fs, &wal_path)?
        };
        let records = wal.read_all().unwrap_or_default();
        let next_txn = records.iter().map(|r| r.txn_id).max().unwrap_or(0) + 1;
        let mut db = Self {
            dir,
            fs,
            catalog: Catalog::new(),
            heaps: HashMap::new(),
            wal,
            txn_mgr: TxnManager::with_next_txn(next_txn),
            active_txn: None,
            wal_txn_id: 0,
            wal_prev_lsn: INVALID_LSN,
            wal_active: false,
            savepoints: Vec::new(),
        };
        db.restore_txn_status(&records);
        db.load_catalog()?;
        db.recover()?;
        Ok(db)
    }

    fn catalog_path(&self) -> PathBuf {
        self.dir.join("catalog.json")
    }
    fn table_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{}.heap", name.to_ascii_lowercase()))
    }
    fn wal_path(&self) -> PathBuf {
        self.dir.join("wal.log")
    }

    fn load_catalog(&mut self) -> Result<(), String> {
        let path = self.catalog_path();
        if !path.exists() {
            return Ok(());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let schemas: Vec<TableSchema> =
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        for s in schemas {
            let name = s.name.to_ascii_lowercase();
            let heap = HeapFile::open(
                &self.fs,
                self.table_path(&name),
                BufferPoolConfig { capacity: 64 },
            )
            .map_err(|e| e.to_string())?;
            self.catalog.create_table(s).map_err(|e| e.to_string())?;
            self.heaps.insert(name, Arc::new(heap));
        }
        Ok(())
    }

    fn persist_catalog(&self) -> Result<(), String> {
        let mut schemas = Vec::new();
        for name in self.catalog.list_tables() {
            if let Some(s) = self.catalog.get_table(&name) {
                schemas.push(s.clone());
            }
        }
        let bytes = serde_json::to_vec_pretty(&schemas).map_err(|e| e.to_string())?;
        std::fs::write(self.catalog_path(), bytes).map_err(|e| e.to_string())
    }

    /// Reapply transaction outcomes from the WAL so MVCC visibility after
    /// restart agrees with durable commit/abort records.
    fn restore_txn_status(&self, records: &[WalRecord]) {
        let (winners, losers) = analyze(records);
        for id in winners {
            self.txn_mgr.record_status(id, TxnState::Committed);
        }
        for id in losers {
            self.txn_mgr.record_status(id, TxnState::Aborted);
        }
        for r in records {
            if r.rtype == RecordType::Abort {
                self.txn_mgr.record_status(r.txn_id, TxnState::Aborted);
            }
        }
    }

    /// ARIES-lite recovery: redo page images in LSN order, undo losers.
    fn recover(&mut self) -> Result<(), String> {
        let records = read_all_records_from_path(&self.wal_path())?;
        if records.is_empty() {
            return Ok(());
        }
        let (_winners, losers) = analyze(&records);
        // REDO all page images in LSN order to reconstruct the durable page state.
        // Uncommitted changes are subsequently undone in reverse LSN order below.
        for r in &records {
            if matches!(
                r.rtype,
                RecordType::HeapInsert
                    | RecordType::HeapUpdate
                    | RecordType::HeapDelete
                    | RecordType::Clr
            ) {
                self.apply_after_image(r)?;
            }
        }
        // UNDO: apply before-images for loser txns in reverse LSN order
        for r in records.iter().rev() {
            if losers.contains(&r.txn_id)
                && matches!(
                    r.rtype,
                    RecordType::HeapInsert
                        | RecordType::HeapUpdate
                        | RecordType::HeapDelete
                        | RecordType::Clr
                )
            {
                self.apply_before_image(r)?;
            }
        }
        // flush recovered heaps
        for heap in self.heaps.values() {
            heap.flush().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn apply_after_image(&self, r: &WalRecord) -> Result<(), String> {
        let (table, after) = decode_page_payload(&r.payload)?;
        let Some(heap) = self.heaps.get(&table.to_ascii_lowercase()) else {
            return Ok(());
        };
        write_page_image(heap, r.page_id, &after)?;
        Ok(())
    }
    fn apply_before_image(&self, r: &WalRecord) -> Result<(), String> {
        let (table, before, _after) = decode_page_payload_before_after(&r.payload)?;
        let Some(heap) = self.heaps.get(&table.to_ascii_lowercase()) else {
            return Ok(());
        };
        write_page_image(heap, r.page_id, &before)?;
        Ok(())
    }

    fn row_visible(&self, snap: &txn::Snapshot, my_txn: u64, xmin: u64, xmax: u64) -> bool {
        let creator_visible = if xmin == 0 {
            true
        } else if xmin == my_txn {
            true
        } else if self.txn_mgr.is_aborted(xmin) {
            false
        } else if self.txn_mgr.is_active(xmin) {
            false
        } else if self.txn_mgr.is_committed(xmin) {
            xmin < snap.xmax && !snap.active.contains(&xmin) || true
        } else {
            true /* recovered/unknown => treat as committed */
        };
        if !creator_visible {
            return false;
        }
        if xmax == 0 {
            return true;
        }
        if xmax == my_txn {
            return false;
        }
        if self.txn_mgr.is_aborted(xmax) {
            return true;
        }
        if self.txn_mgr.is_active(xmax) {
            return true;
        }
        if self.txn_mgr.is_committed(xmax) {
            return !(xmax < snap.xmax && !snap.active.contains(&xmax));
        }
        // unknown deleter from recovered state: assume committed
        false
    }

    /// First-updater-wins check: reject writes to rows modified after our snapshot
    /// or currently being modified by another active transaction.
    fn check_write_conflict(&self, snap: &Snapshot, my_txn: u64, xmax: u64) -> Result<(), String> {
        if xmax == INVALID_TXN || xmax == my_txn {
            return Ok(());
        }
        let after_snapshot = xmax >= snap.xmax || snap.active.contains(&xmax);
        if !after_snapshot {
            return Ok(());
        }
        if self.txn_mgr.is_committed(xmax) {
            return Err("serialization failure: row modified after snapshot".into());
        }
        if self.txn_mgr.is_active(xmax) {
            return Err("write conflict: row locked by another transaction".into());
        }
        Ok(())
    }

    fn row_visible_no_txn(&self, xmin: u64, xmax: u64) -> bool {
        if xmin != 0 && (self.txn_mgr.is_aborted(xmin) || self.txn_mgr.is_active(xmin)) {
            return false;
        }
        if xmax == 0 {
            return true;
        }
        if self.txn_mgr.is_aborted(xmax) || self.txn_mgr.is_active(xmax) {
            return true;
        }
        // unknown deleter treated as committed
        false
    }

    fn wal_begin(&mut self, txn_id: u64) -> Result<(), String> {
        if self.wal_active {
            return Ok(());
        }
        self.wal_txn_id = txn_id;
        self.wal_prev_lsn = INVALID_LSN;
        self.wal_prev_lsn = self.wal.append(WalRecord {
            lsn: 0,
            prev_lsn: INVALID_LSN,
            txn_id,
            rtype: RecordType::Begin,
            page_id: 0,
            payload: vec![],
            undo_next_lsn: 0,
        })?;
        self.wal_active = true;
        Ok(())
    }

    fn wal_log_page(
        &mut self,
        table: &str,
        page_id: u32,
        rtype: RecordType,
        before: &[u8; storage::PAGE_SIZE],
        after: &[u8; storage::PAGE_SIZE],
    ) -> Result<u64, String> {
        let payload = encode_page_payload_before_after(table, before, after);
        self.wal_prev_lsn = self.wal.append(WalRecord {
            lsn: 0,
            prev_lsn: self.wal_prev_lsn,
            txn_id: self.wal_txn_id,
            rtype,
            page_id,
            payload,
            undo_next_lsn: 0,
        })?;
        Ok(self.wal_prev_lsn)
    }

    fn wal_end(&mut self, commit: bool) -> Result<(), String> {
        if !self.wal_active {
            return Ok(());
        }
        if !commit {
            // Physically undo all page changes of this txn and log CLRs so that
            // REDO reconstructs the rolled-back state even after a crash.
            self.undo_page_records_after(INVALID_LSN)?;
        }
        self.wal_prev_lsn = self.wal.append(WalRecord {
            lsn: 0,
            prev_lsn: self.wal_prev_lsn,
            txn_id: self.wal_txn_id,
            rtype: if commit {
                RecordType::Commit
            } else {
                RecordType::Abort
            },
            page_id: 0,
            payload: vec![],
            undo_next_lsn: 0,
        })?;
        self.wal.flush()?; // WAL before data flush
        for heap in self.heaps.values() {
            heap.flush().map_err(|e| e.to_string())?;
        }
        self.wal_active = false;
        Ok(())
    }

    /// Restore page images of the active transaction back to `target_lsn`,
    /// logging compensation records (CLRs) for every undone page mutation.
    fn undo_page_records_after(&mut self, target_lsn: u64) -> Result<(), String> {
        self.wal.flush()?;
        let records = read_all_records_from_path(&self.wal_path())?;
        let undone: Vec<WalRecord> = records
            .into_iter()
            .filter(|r| {
                r.txn_id == self.wal_txn_id
                    && r.lsn > target_lsn
                    && matches!(
                        r.rtype,
                        RecordType::HeapInsert | RecordType::HeapUpdate | RecordType::HeapDelete
                    )
            })
            .collect();
        for r in undone.iter().rev() {
            let (table, before, after) = decode_page_payload_before_after(&r.payload)?;
            let Some(heap) = self.heaps.get(&table.to_ascii_lowercase()) else {
                continue;
            };
            write_page_image(heap, r.page_id, &before)?;
            // CLR: before = current image, after = restored image.
            let payload = encode_page_payload_before_after(&table, &after, &before);
            self.wal_prev_lsn = self.wal.append(WalRecord {
                lsn: 0,
                prev_lsn: self.wal_prev_lsn,
                txn_id: self.wal_txn_id,
                rtype: RecordType::Clr,
                page_id: r.page_id,
                payload,
                undo_next_lsn: r.lsn,
            })?;
        }
        Ok(())
    }

    /// Restore page images to the state at `name`, logging compensation
    /// page-image records so recovery replays the rolled-back state.
    fn rollback_to_savepoint(&mut self, name: &str) -> Result<QueryResult, String> {
        let Some(pos) = self
            .savepoints
            .iter()
            .rposition(|(n, _)| n.eq_ignore_ascii_case(name))
        else {
            return Err(format!("savepoint '{}' does not exist", name));
        };
        let target_lsn = self.savepoints[pos].1;
        self.undo_page_records_after(target_lsn)?;
        self.savepoints.truncate(pos + 1);
        self.wal.flush()?;
        for heap in self.heaps.values() {
            heap.flush().map_err(|e| e.to_string())?;
        }
        Ok(ok_msg("ROLLBACK TO SAVEPOINT"))
    }

    pub fn execute(&mut self, sql_text: &str) -> Result<Vec<QueryResult>, String> {
        let stmts = parse_sql(sql_text)?;
        let mut out = Vec::new();
        for stmt in stmts {
            out.push(self.execute_stmt(stmt)?);
        }
        Ok(out)
    }

    fn execute_stmt(&mut self, stmt: Statement) -> Result<QueryResult, String> {
        match stmt {
            Statement::Begin(_) => {
                if self.active_txn.is_some() {
                    return Err("transaction already active".into());
                }
                let txn = self.txn_mgr.begin(IsolationLevel::Snapshot);
                self.wal_begin(txn.id)?;
                self.savepoints.clear();
                self.active_txn = Some(txn);
                Ok(ok_msg("BEGIN"))
            }
            Statement::Commit => {
                let Some(txn) = self.active_txn.take() else {
                    return Err("no active transaction".into());
                };
                self.wal_end(true)?;
                self.savepoints.clear();
                self.txn_mgr.commit(&txn).map_err(|e| e.to_string())?;
                Ok(ok_msg("COMMIT"))
            }
            Statement::Rollback(None) => {
                let Some(txn) = self.active_txn.take() else {
                    return Err("no active transaction".into());
                };
                self.wal_end(false)?;
                self.savepoints.clear();
                self.txn_mgr.abort(&txn);
                Ok(ok_msg("ROLLBACK"))
            }
            Statement::Rollback(Some(name)) => {
                if self.active_txn.is_none() {
                    return Err("no active transaction".into());
                }
                self.rollback_to_savepoint(&name)
            }
            Statement::Savepoint(name) => {
                if self.active_txn.is_none() {
                    return Err("no active transaction".into());
                }
                self.savepoints.push((name, self.wal_prev_lsn));
                Ok(ok_msg("SAVEPOINT"))
            }
            Statement::ReleaseSavepoint(name) => {
                if self.active_txn.is_none() {
                    return Err("no active transaction".into());
                }
                let Some(pos) = self
                    .savepoints
                    .iter()
                    .rposition(|(n, _)| n.eq_ignore_ascii_case(&name))
                else {
                    return Err(format!("savepoint '{}' does not exist", name));
                };
                self.savepoints.truncate(pos);
                Ok(ok_msg("RELEASE SAVEPOINT"))
            }
            stmt => {
                let implicit = if self.active_txn.is_none() {
                    let t = self.txn_mgr.begin(IsolationLevel::Snapshot);
                    self.wal_begin(t.id)?;
                    self.active_txn = Some(t);
                    true
                } else {
                    false
                };
                let res = match stmt {
                    Statement::CreateTable(c) => self.exec_create(c),
                    Statement::DropTable(d) => self.exec_drop(d),
                    Statement::Insert(i) => self.exec_insert(i),
                    Statement::Select(s) => self.exec_select(s),
                    Statement::Delete(d) => self.exec_delete(d),
                    Statement::Update(u) => self.exec_update(u),
                    _ => unreachable!(),
                };
                if implicit {
                    let txn = self.active_txn.take().unwrap();
                    match &res {
                        Ok(_) => {
                            let _ = self.wal_end(true);
                            let _ = self.txn_mgr.commit(&txn);
                        }
                        Err(_) => {
                            let _ = self.wal_end(false);
                            self.txn_mgr.abort(&txn);
                        }
                    }
                    self.savepoints.clear();
                }
                res
            }
        }
    }

    fn exec_delete(&mut self, d: Delete) -> Result<QueryResult, String> {
        let schema = self
            .catalog
            .get_table(&d.table)
            .cloned()
            .ok_or_else(|| format!("table '{}' not found", d.table))?;
        let heap = self
            .heaps
            .get(&d.table.to_ascii_lowercase())
            .ok_or_else(|| "heap not found".to_string())?
            .clone();
        let txn_id = self.wal_txn_id;
        let snap = self.active_txn.as_ref().map(|t| t.snapshot.clone());
        let col_names: Vec<String> = schema.columns.iter().map(|c| c.name.clone()).collect();
        let tuples = heap.scan().map_err(|e| e.to_string())?;
        let mut count = 0usize;
        for tup in tuples {
            let rv = decode_row(&tup.data)?;
            if let Some(snap) = &snap {
                if !self.row_visible(snap, txn_id, rv.xmin, rv.xmax) {
                    continue;
                }
            } else if !self.row_visible_no_txn(rv.xmin, rv.xmax) {
                continue;
            }
            if let Some(where_expr) = &d.where_clause {
                let v = eval_expr(where_expr, &col_names, &rv.values)?;
                if !is_true(&v) {
                    continue;
                }
            }
            if let Some(snap) = &snap {
                self.check_write_conflict(snap, txn_id, rv.xmax)?;
            }
            if tup.data.len() >= 18 && &tup.data[0..2] == b"MV" {
                let mut new_bytes = tup.data.clone();
                new_bytes[10..18].copy_from_slice(&txn_id.to_le_bytes());
                let (before, after) = heap
                    .update_in_place_with_images(tup.rid, &new_bytes)
                    .map_err(|e| e.to_string())?;
                let lsn = self.wal_log_page(
                    &schema.name,
                    tup.rid.page_id,
                    RecordType::HeapUpdate,
                    &before,
                    &after,
                )?;
                self.set_page_lsn(&heap, tup.rid.page_id, lsn)?;
            } else {
                // legacy row: physical delete as fallback
                let (before, after) = heap
                    .delete_with_images(tup.rid)
                    .map_err(|e| e.to_string())?;
                let lsn = self.wal_log_page(
                    &schema.name,
                    tup.rid.page_id,
                    RecordType::HeapDelete,
                    &before,
                    &after,
                )?;
                self.set_page_lsn(&heap, tup.rid.page_id, lsn)?;
            }
            count += 1;
        }
        Ok(QueryResult {
            columns: vec![],
            rows: vec![],
            rows_affected: count,
            message: format!("DELETE {count}"),
        })
    }

    fn exec_update(&mut self, u: Update) -> Result<QueryResult, String> {
        let schema = self
            .catalog
            .get_table(&u.table)
            .cloned()
            .ok_or_else(|| format!("table '{}' not found", u.table))?;
        let heap = self
            .heaps
            .get(&u.table.to_ascii_lowercase())
            .ok_or_else(|| "heap not found".to_string())?
            .clone();
        let txn_id = self.wal_txn_id;
        let snap = self.active_txn.as_ref().map(|t| t.snapshot.clone());
        let col_names: Vec<String> = schema.columns.iter().map(|c| c.name.clone()).collect();
        let tuples = heap.scan().map_err(|e| e.to_string())?;
        let mut count = 0usize;
        for tup in tuples {
            let rv = decode_row(&tup.data)?;
            if let Some(snap) = &snap {
                if !self.row_visible(snap, txn_id, rv.xmin, rv.xmax) {
                    continue;
                }
            } else if !self.row_visible_no_txn(rv.xmin, rv.xmax) {
                continue;
            }
            if let Some(where_expr) = &u.where_clause {
                let v = eval_expr(where_expr, &col_names, &rv.values)?;
                if !is_true(&v) {
                    continue;
                }
            }
            if let Some(snap) = &snap {
                self.check_write_conflict(snap, txn_id, rv.xmax)?;
            }
            let mut new_values = rv.values.clone();
            for (col, expr) in &u.assignments {
                let idx = schema
                    .columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(col))
                    .ok_or_else(|| format!("column '{}' not found", col))?;
                new_values[idx] = eval_expr(expr, &col_names, &rv.values)?;
            }
            // mark old as deleted by this txn
            if tup.data.len() >= 18 && &tup.data[0..2] == b"MV" {
                let mut old_bytes = tup.data.clone();
                old_bytes[10..18].copy_from_slice(&txn_id.to_le_bytes());
                let (before, after) = heap
                    .update_in_place_with_images(tup.rid, &old_bytes)
                    .map_err(|e| e.to_string())?;
                let lsn = self.wal_log_page(
                    &schema.name,
                    tup.rid.page_id,
                    RecordType::HeapUpdate,
                    &before,
                    &after,
                )?;
                self.set_page_lsn(&heap, tup.rid.page_id, lsn)?;
            } else {
                let (before, after) = heap
                    .delete_with_images(tup.rid)
                    .map_err(|e| e.to_string())?;
                let lsn = self.wal_log_page(
                    &schema.name,
                    tup.rid.page_id,
                    RecordType::HeapDelete,
                    &before,
                    &after,
                )?;
                self.set_page_lsn(&heap, tup.rid.page_id, lsn)?;
            }
            // insert new version
            let bytes = encode_row(txn_id, INVALID_TXN, &new_values)?;
            let (rid, before, after) =
                heap.insert_with_images(&bytes).map_err(|e| e.to_string())?;
            let lsn = self.wal_log_page(
                &schema.name,
                rid.page_id,
                RecordType::HeapInsert,
                &before,
                &after,
            )?;
            self.set_page_lsn(&heap, rid.page_id, lsn)?;
            count += 1;
        }
        Ok(QueryResult {
            columns: vec![],
            rows: vec![],
            rows_affected: count,
            message: format!("UPDATE {count}"),
        })
    }

    fn set_page_lsn(&self, heap: &HeapFile, page_id: u32, lsn: u64) -> Result<(), String> {
        let mut guard = heap.pool().fetch_page(page_id).map_err(|e| e.to_string())?;
        guard.write(|p| p.set_lsn(lsn));
        Ok(())
    }

    fn exec_create(&mut self, c: CreateTable) -> Result<QueryResult, String> {
        if c.if_not_exists && self.catalog.get_table(&c.name).is_some() {
            return Ok(ok_msg("CREATE TABLE (skipped)"));
        }
        let schema = TableSchema {
            name: c.name.clone(),
            columns: c
                .columns
                .iter()
                .map(|col| Column {
                    name: col.name.clone(),
                    data_type: (&col.data_type).into(),
                    nullable: col.nullable,
                    primary_key: col.primary_key,
                })
                .collect(),
        };
        let name = c.name.to_ascii_lowercase();
        let heap = HeapFile::create(
            &self.fs,
            self.table_path(&name),
            BufferPoolConfig { capacity: 64 },
        )
        .map_err(|e| e.to_string())?;
        self.catalog.create_table(schema)?;
        self.heaps.insert(name, Arc::new(heap));
        self.persist_catalog()?;
        Ok(ok_msg("CREATE TABLE"))
    }

    fn exec_drop(&mut self, d: DropTable) -> Result<QueryResult, String> {
        let name = d.name.to_ascii_lowercase();
        if self.catalog.get_table(&name).is_none() {
            if d.if_exists {
                return Ok(ok_msg("DROP TABLE (skipped)"));
            }
            return Err(format!("table '{}' does not exist", d.name));
        }
        self.catalog.drop_table(&name)?;
        if let Some(heap) = self.heaps.remove(&name) {
            heap.flush().map_err(|e| e.to_string())?;
        }
        let path = self.table_path(&name);
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        self.persist_catalog()?;
        Ok(ok_msg("DROP TABLE"))
    }

    fn exec_insert(&mut self, ins: Insert) -> Result<QueryResult, String> {
        let schema = self
            .catalog
            .get_table(&ins.table)
            .cloned()
            .ok_or_else(|| format!("table '{}' not found", ins.table))?;
        let heap = self
            .heaps
            .get(&ins.table.to_ascii_lowercase())
            .ok_or_else(|| "heap not found".to_string())?
            .clone();
        let col_indexes: Vec<usize> = if let Some(cols) = &ins.columns {
            cols.iter()
                .map(|c| {
                    schema
                        .columns
                        .iter()
                        .position(|sc| sc.name.eq_ignore_ascii_case(c))
                        .ok_or_else(|| format!("column '{}' not found", c))
                })
                .collect::<Result<_, _>>()?
        } else {
            (0..schema.columns.len()).collect()
        };

        let txn_id = self.wal_txn_id;
        let mut count = 0usize;
        for row_exprs in ins.values {
            if row_exprs.len() != col_indexes.len() {
                return Err("INSERT values count mismatch".into());
            }
            let mut values = vec![Value::Null; schema.columns.len()];
            for (i, expr) in row_exprs.iter().enumerate() {
                values[col_indexes[i]] = eval_literal(expr)?;
            }
            for (col, val) in schema.columns.iter().zip(values.iter()) {
                if !col.nullable && matches!(val, Value::Null) {
                    return Err(format!("column '{}' is NOT NULL", col.name));
                }
            }
            let bytes = encode_row(txn_id, INVALID_TXN, &values)?;
            let (rid, before, after) =
                heap.insert_with_images(&bytes).map_err(|e| e.to_string())?;
            let lsn = self.wal_log_page(
                &schema.name,
                rid.page_id,
                RecordType::HeapInsert,
                &before,
                &after,
            )?;
            // set page lsn (best-effort; stored in page header)
            let mut guard = heap
                .pool()
                .fetch_page(rid.page_id)
                .map_err(|e| e.to_string())?;
            guard.write(|p| p.set_lsn(lsn));
            drop(guard);
            count += 1;
        }
        Ok(QueryResult {
            columns: vec![],
            rows: vec![],
            rows_affected: count,
            message: format!("INSERT 0 {count}"),
        })
    }

    fn exec_select(&self, sel: Select) -> Result<QueryResult, String> {
        self.exec_select_with_ctes(sel, &HashMap::new())
    }

    fn exec_select_with_ctes(
        &self,
        sel: Select,
        base_ctes: &HashMap<String, (Vec<String>, Vec<Vec<Value>>)>,
    ) -> Result<QueryResult, String> {
        if sel.set_ops.is_empty() {
            return self.exec_select_core_with_ctes(sel, base_ctes);
        }
        let ops = sel.set_ops.clone();
        let order = sel.order_by.clone();
        let limit = sel.limit;
        let mut acc = self.exec_select_core_with_ctes(sel, base_ctes)?;
        for operand in ops {
            let rhs = self.exec_select_with_ctes(*operand.query, base_ctes)?;
            if acc.columns.len() != rhs.columns.len() {
                return Err("set operation column count mismatch".into());
            }
            acc.rows = apply_set_op(operand.op, operand.all, acc.rows, rhs.rows);
        }
        if !order.is_empty() {
            let cols = acc.columns.clone();
            acc.rows.sort_by(|a, b| {
                for ob in &order {
                    let va = eval_expr(&ob.expr, &cols, a).unwrap_or(Value::Null);
                    let vb = eval_expr(&ob.expr, &cols, b).unwrap_or(Value::Null);
                    let cmp = compare_values(&va, &vb);
                    if cmp != std::cmp::Ordering::Equal {
                        return if ob.asc { cmp } else { cmp.reverse() };
                    }
                }
                std::cmp::Ordering::Equal
            });
        }
        if let Some(limit) = limit {
            acc.rows.truncate(limit);
        }
        acc.message = format!("SELECT {}", acc.rows.len());
        Ok(acc)
    }

    fn exec_select_core_with_ctes(
        &self,
        sel: Select,
        base_ctes: &HashMap<String, (Vec<String>, Vec<Vec<Value>>)>,
    ) -> Result<QueryResult, String> {
        if sel.from.is_none() {
            let mut cols = Vec::new();
            let mut vals = Vec::new();
            for (i, item) in sel.items.iter().enumerate() {
                match item {
                    SelectItem::Wildcard => return Err("SELECT * requires FROM".into()),
                    SelectItem::Expr { expr, alias } => {
                        cols.push(alias.clone().unwrap_or_else(|| format!("col{}", i + 1)));
                        vals.push(eval_expr(expr, &[], &[])?);
                    }
                }
            }
            return Ok(QueryResult {
                columns: cols,
                rows: vec![vals],
                rows_affected: 0,
                message: "SELECT 1".into(),
            });
        }
        let from = sel.from.as_ref().unwrap();
        let mut ctes: HashMap<String, (Vec<String>, Vec<Vec<Value>>)> = base_ctes.clone();
        for cte in &sel.with {
            let res = self.exec_select_with_ctes(*cte.query.clone(), &ctes)?;
            ctes.insert(cte.name.to_ascii_lowercase(), (res.columns, res.rows));
        }
        let (col_names, mut rows) = self.eval_from(from, &ctes)?;

        if let Some(where_expr) = &sel.where_clause {
            rows.retain(|row| {
                eval_expr(where_expr, &col_names, row)
                    .map(|v| is_true(&v))
                    .unwrap_or(false)
            });
        }

        let has_agg = sel
            .items
            .iter()
            .any(|it| matches!(it, SelectItem::Expr{expr, ..} if contains_agg(expr)))
            || !sel.group_by.is_empty();
        if has_agg {
            let groups: Vec<(Vec<Value>, Vec<Vec<Value>>)> = if sel.group_by.is_empty() {
                vec![(vec![], rows.clone())]
            } else {
                let mut map: Vec<(Vec<Value>, Vec<Vec<Value>>)> = Vec::new();
                for row in rows.iter() {
                    let key: Vec<Value> = sel
                        .group_by
                        .iter()
                        .map(|e| eval_expr(e, &col_names, row).unwrap_or(Value::Null))
                        .collect();
                    if let Some(g) = map.iter_mut().find(|(k, _)| k == &key) {
                        g.1.push(row.clone());
                    } else {
                        map.push((key, vec![row.clone()]));
                    }
                }
                map
            };
            let mut out_cols = Vec::new();
            for (i, item) in sel.items.iter().enumerate() {
                match item {
                    SelectItem::Wildcard => out_cols.push("*".into()),
                    SelectItem::Expr { expr, alias } => {
                        out_cols.push(alias.clone().unwrap_or_else(|| expr_name(expr, i)))
                    }
                }
            }
            let mut out_rows = Vec::new();
            for (_key, grows) in groups.iter() {
                if let Some(having) = &sel.having {
                    let hv = eval_agg_expr(having, &col_names, grows)?;
                    if !is_true(&hv) {
                        continue;
                    }
                }
                let mut out = Vec::new();
                for item in &sel.items {
                    match item {
                        SelectItem::Wildcard => {
                            if let Some(r) = grows.first() {
                                out.extend(r.clone());
                            }
                        }
                        SelectItem::Expr { expr, .. } => {
                            out.push(eval_agg_expr(expr, &col_names, grows)?)
                        }
                    }
                }
                out_rows.push(out);
            }
            if !sel.order_by.is_empty() {
                let order = sel.order_by.clone();
                let cols2 = out_cols.clone();
                out_rows.sort_by(|a, b| {
                    for ob in &order {
                        let va = eval_expr(&ob.expr, &cols2, a).unwrap_or(Value::Null);
                        let vb = eval_expr(&ob.expr, &cols2, b).unwrap_or(Value::Null);
                        let ord = compare_values(&va, &vb);
                        if ord != std::cmp::Ordering::Equal {
                            return if ob.asc { ord } else { ord.reverse() };
                        }
                    }
                    std::cmp::Ordering::Equal
                });
            }
            if let Some(limit) = sel.limit {
                out_rows.truncate(limit);
            }
            let n = out_rows.len();
            return Ok(QueryResult {
                columns: out_cols,
                rows: out_rows,
                rows_affected: 0,
                message: format!("SELECT {}", n),
            });
        }

        if !sel.order_by.is_empty() {
            let order = sel.order_by.clone();
            let col_names2 = col_names.clone();
            rows.sort_by(|a, b| {
                for ob in &order {
                    let va = eval_expr(&ob.expr, &col_names2, a).unwrap_or(Value::Null);
                    let vb = eval_expr(&ob.expr, &col_names2, b).unwrap_or(Value::Null);
                    let ord = compare_values(&va, &vb);
                    if ord != std::cmp::Ordering::Equal {
                        return if ob.asc { ord } else { ord.reverse() };
                    }
                }
                std::cmp::Ordering::Equal
            });
        }
        if let Some(limit) = sel.limit {
            rows.truncate(limit);
        }
        let expand_star = sel.items.iter().any(|i| matches!(i, SelectItem::Wildcard));
        let projected_names: Vec<(String, Expr)> = if expand_star {
            col_names
                .iter()
                .map(|c| (unqualified_name(c), Expr::Identifier(c.clone())))
                .collect()
        } else {
            sel.items
                .iter()
                .enumerate()
                .map(|(i, item)| match item {
                    SelectItem::Wildcard => unreachable!(),
                    SelectItem::Expr { expr, alias } => (
                        alias.clone().unwrap_or_else(|| expr_name(expr, i)),
                        expr.clone(),
                    ),
                })
                .collect()
        };
        let out_cols = projected_names.iter().map(|(n, _)| n.clone()).collect();
        let mut out_rows = Vec::new();
        for row in &rows {
            let mut out = Vec::new();
            for (_, e) in &projected_names {
                out.push(eval_expr(e, &col_names, row)?);
            }
            out_rows.push(out);
        }
        let n = out_rows.len();
        Ok(QueryResult {
            columns: out_cols,
            rows: out_rows,
            rows_affected: 0,
            message: format!("SELECT {}", n),
        })
    }

    fn eval_from(
        &self,
        from: &FromItem,
        ctes: &HashMap<String, (Vec<String>, Vec<Vec<Value>>)>,
    ) -> Result<(Vec<String>, Vec<Vec<Value>>), String> {
        match from {
            FromItem::Table(t) => {
                let qualifier = t.alias.as_ref().unwrap_or(&t.name);
                if let Some((cols, rows)) = ctes.get(&t.name.to_ascii_lowercase()) {
                    let qualified = cols
                        .iter()
                        .map(|c| format!("{}.{}", qualifier, unqualified_name(c)))
                        .collect();
                    return Ok((qualified, rows.clone()));
                }
                let schema = self
                    .catalog
                    .get_table(&t.name)
                    .cloned()
                    .ok_or_else(|| format!("table '{}' not found", t.name))?;
                let heap = self
                    .heaps
                    .get(&t.name.to_ascii_lowercase())
                    .ok_or_else(|| "heap not found".to_string())?;
                let tuples = heap.scan().map_err(|e| e.to_string())?;
                let col_names: Vec<String> = schema
                    .columns
                    .iter()
                    .map(|c| format!("{}.{}", qualifier, c.name))
                    .collect();
                let mut rows = Vec::new();
                let snap = self.active_txn.as_ref().map(|t| t.snapshot.clone());
                let my_txn = self
                    .active_txn
                    .as_ref()
                    .map(|t| t.id)
                    .unwrap_or(INVALID_TXN);
                for tup in tuples {
                    let rv = decode_row(&tup.data)?;
                    if let Some(snap) = &snap {
                        if !self.row_visible(snap, my_txn, rv.xmin, rv.xmax) {
                            continue;
                        }
                    } else {
                        // no txn context: show only rows not aborted and not active
                        if !self.row_visible_no_txn(rv.xmin, rv.xmax) {
                            continue;
                        }
                    }
                    rows.push(rv.values);
                }
                Ok((col_names, rows))
            }
            FromItem::Join {
                left,
                right,
                join_type,
                on,
            } => {
                let (lcols, lrows) = self.eval_from(left, ctes)?;
                let (rcols, rrows) = self.eval_from(right, ctes)?;
                let mut cols = lcols.clone();
                cols.extend(rcols.clone());
                let mut out = Vec::new();
                match join_type {
                    JoinType::Inner => {
                        for lr in &lrows {
                            for rr in &rrows {
                                let mut row = lr.clone();
                                row.extend(rr.clone());
                                if let Some(onexpr) = on {
                                    if is_true(&eval_expr(onexpr, &cols, &row)?) {
                                        out.push(row);
                                    }
                                } else {
                                    out.push(row);
                                }
                            }
                        }
                    }
                    JoinType::Left => {
                        for lr in &lrows {
                            let mut matched = false;
                            for rr in &rrows {
                                let mut row = lr.clone();
                                row.extend(rr.clone());
                                if let Some(onexpr) = on {
                                    if is_true(&eval_expr(onexpr, &cols, &row)?) {
                                        out.push(row);
                                        matched = true;
                                    }
                                } else {
                                    out.push(row);
                                    matched = true;
                                }
                            }
                            if !matched {
                                let mut row = lr.clone();
                                row.extend(vec![Value::Null; rcols.len()]);
                                out.push(row);
                            }
                        }
                    }
                    JoinType::Cross => {
                        for lr in &lrows {
                            for rr in &rrows {
                                let mut row = lr.clone();
                                row.extend(rr.clone());
                                out.push(row);
                            }
                        }
                    }
                    JoinType::Right | JoinType::Full => {
                        let mut matched_left = vec![false; lrows.len()];
                        let mut matched_right = vec![false; rrows.len()];
                        for (li, lr) in lrows.iter().enumerate() {
                            for (ri, rr) in rrows.iter().enumerate() {
                                let mut row = lr.clone();
                                row.extend(rr.clone());
                                let ok = match on {
                                    Some(onexpr) => is_true(&eval_expr(onexpr, &cols, &row)?),
                                    None => true,
                                };
                                if ok {
                                    matched_left[li] = true;
                                    matched_right[ri] = true;
                                    out.push(row);
                                }
                            }
                        }
                        if matches!(join_type, JoinType::Full) {
                            for (li, lr) in lrows.iter().enumerate() {
                                if !matched_left[li] {
                                    let mut row = lr.clone();
                                    row.extend(vec![Value::Null; rcols.len()]);
                                    out.push(row);
                                }
                            }
                        }
                        for (ri, rr) in rrows.iter().enumerate() {
                            if !matched_right[ri] {
                                let mut row = vec![Value::Null; lcols.len()];
                                row.extend(rr.clone());
                                out.push(row);
                            }
                        }
                    }
                }
                Ok((cols, out))
            }
            FromItem::Subquery { query, alias } => {
                let res = self.exec_select_with_ctes(*query.clone(), ctes)?;
                let cols = res
                    .columns
                    .iter()
                    .map(|c| format!("{}.{}", alias, unqualified_name(c)))
                    .collect();
                Ok((cols, res.rows))
            }
        }
    }
}

fn ok_msg(msg: &str) -> QueryResult {
    QueryResult {
        columns: vec![],
        rows: vec![],
        rows_affected: 0,
        message: msg.into(),
    }
}
fn is_true(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
}
fn unqualified_name(col: &str) -> String {
    col.rsplit('.').next().unwrap_or(col).to_string()
}
fn expr_name(expr: &Expr, i: usize) -> String {
    match expr {
        Expr::Identifier(s) => s.clone(),
        Expr::Qualified { column, .. } => column.clone(),
        _ => format!("col{}", i + 1),
    }
}

fn eval_literal(expr: &Expr) -> Result<Value, String> {
    match expr {
        Expr::Integer(v) => Ok(Value::Int(*v)),
        Expr::Float(v) => Ok(Value::Float(*v)),
        Expr::String(v) => Ok(Value::Text(v.clone())),
        Expr::Bool(v) => Ok(Value::Bool(*v)),
        Expr::Null => Ok(Value::Null),
        Expr::Unary {
            op: UnaryOp::Neg,
            expr,
        } => match eval_literal(expr)? {
            Value::Int(v) => Ok(Value::Int(-v)),
            Value::Float(v) => Ok(Value::Float(-v)),
            _ => Err("unsupported unary minus".into()),
        },
        _ => Err("only literal expressions supported in VALUES for now".into()),
    }
}

fn eval_expr(expr: &Expr, cols: &[String], row: &[Value]) -> Result<Value, String> {
    match expr {
        Expr::Integer(v) => Ok(Value::Int(*v)),
        Expr::Float(v) => Ok(Value::Float(*v)),
        Expr::String(v) => Ok(Value::Text(v.clone())),
        Expr::Bool(v) => Ok(Value::Bool(*v)),
        Expr::Null => Ok(Value::Null),
        Expr::Identifier(name) => {
            let idx = cols
                .iter()
                .position(|c| {
                    c.eq_ignore_ascii_case(name) || unqualified_name(c).eq_ignore_ascii_case(name)
                })
                .ok_or_else(|| format!("unknown column '{name}'"))?;
            Ok(row[idx].clone())
        }
        Expr::Qualified { table, column } => {
            let qualified = format!("{}.{}", table, column);
            let idx = cols
                .iter()
                .position(|c| c.eq_ignore_ascii_case(&qualified))
                .or_else(|| {
                    cols.iter()
                        .position(|c| unqualified_name(c).eq_ignore_ascii_case(column))
                })
                .ok_or_else(|| format!("unknown column '{qualified}'"))?;
            Ok(row[idx].clone())
        }
        Expr::Paren(e) => eval_expr(e, cols, row),
        Expr::Unary { op, expr } => {
            let v = eval_expr(expr, cols, row)?;
            match op {
                UnaryOp::Not => Ok(Value::Bool(!is_true(&v))),
                UnaryOp::Neg => match v {
                    Value::Int(i) => Ok(Value::Int(-i)),
                    Value::Float(f) => Ok(Value::Float(-f)),
                    _ => Err("bad unary -".into()),
                },
            }
        }
        Expr::Binary { left, op, right } => {
            let l = eval_expr(left, cols, row)?;
            let r = eval_expr(right, cols, row)?;
            eval_binary(l, op, r)
        }
        Expr::IsNull { expr, negated } => {
            let v = eval_expr(expr, cols, row)?;
            Ok(Value::Bool(matches!(v, Value::Null) != *negated))
        }
        Expr::In {
            expr,
            values,
            negated,
        } => {
            let target = eval_expr(expr, cols, row)?;
            if matches!(target, Value::Null) {
                return Ok(Value::Null);
            }
            let mut has_null = false;
            let mut found = false;
            for e in values {
                let v = eval_expr(e, cols, row)?;
                if matches!(v, Value::Null) {
                    has_null = true;
                } else if compare_values(&target, &v) == std::cmp::Ordering::Equal {
                    found = true;
                }
            }
            if !found && has_null {
                return Ok(Value::Null);
            }
            Ok(Value::Bool(if *negated { !found } else { found }))
        }
        Expr::Between {
            expr,
            low,
            high,
            negated,
        } => {
            let v = eval_expr(expr, cols, row)?;
            let lo = eval_expr(low, cols, row)?;
            let hi = eval_expr(high, cols, row)?;
            if matches!(v, Value::Null) || matches!(lo, Value::Null) || matches!(hi, Value::Null) {
                return Ok(Value::Null);
            }
            let in_range = compare_values(&v, &lo) != std::cmp::Ordering::Less
                && compare_values(&v, &hi) != std::cmp::Ordering::Greater;
            Ok(Value::Bool(if *negated { !in_range } else { in_range }))
        }
        Expr::Like {
            expr,
            pattern,
            negated,
        } => {
            let v = eval_expr(expr, cols, row)?;
            let p = eval_expr(pattern, cols, row)?;
            match (v, p) {
                (Value::Text(text), Value::Text(pat)) => {
                    let matched = like_match(&text, &pat);
                    Ok(Value::Bool(if *negated { !matched } else { matched }))
                }
                _ => Ok(Value::Null),
            }
        }
        Expr::FunctionCall { name, args } => {
            let uname = name.to_ascii_uppercase();
            if uname == "LOWER" {
                if let Some(Value::Text(t)) =
                    args.first().map(|a| eval_expr(a, cols, row)).transpose()?
                {
                    return Ok(Value::Text(t.to_lowercase()));
                }
            }
            if uname == "UPPER" {
                if let Some(Value::Text(t)) =
                    args.first().map(|a| eval_expr(a, cols, row)).transpose()?
                {
                    return Ok(Value::Text(t.to_uppercase()));
                }
            }
            if let Some(first) = Some(row) {
                let _ = first;
            }
            Err(format!("unsupported function {}", name))
        }
    }
}

fn eval_binary(l: Value, op: &BinaryOp, r: Value) -> Result<Value, String> {
    match op {
        BinaryOp::And => Ok(Value::Bool(is_true(&l) && is_true(&r))),
        BinaryOp::Or => Ok(Value::Bool(is_true(&l) || is_true(&r))),
        BinaryOp::Eq => Ok(Value::Bool(
            compare_values(&l, &r) == std::cmp::Ordering::Equal,
        )),
        BinaryOp::Neq => Ok(Value::Bool(
            compare_values(&l, &r) != std::cmp::Ordering::Equal,
        )),
        BinaryOp::Lt => Ok(Value::Bool(
            compare_values(&l, &r) == std::cmp::Ordering::Less,
        )),
        BinaryOp::LtEq => Ok(Value::Bool(matches!(
            compare_values(&l, &r),
            std::cmp::Ordering::Less | std::cmp::Ordering::Equal
        ))),
        BinaryOp::Gt => Ok(Value::Bool(
            compare_values(&l, &r) == std::cmp::Ordering::Greater,
        )),
        BinaryOp::GtEq => Ok(Value::Bool(matches!(
            compare_values(&l, &r),
            std::cmp::Ordering::Greater | std::cmp::Ordering::Equal
        ))),
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div => {
            if let (Some(a), Some(b)) = (l.as_i64(), r.as_i64()) {
                let v = match op {
                    BinaryOp::Add => a + b,
                    BinaryOp::Sub => a - b,
                    BinaryOp::Mul => a * b,
                    BinaryOp::Div => {
                        if b == 0 {
                            return Err("division by zero".into());
                        } else {
                            a / b
                        }
                    }
                    _ => 0,
                };
                return Ok(Value::Int(v));
            }
            let a = l.as_f64().ok_or("numeric op on non-number")?;
            let b = r.as_f64().ok_or("numeric op on non-number")?;
            let v = match op {
                BinaryOp::Add => a + b,
                BinaryOp::Sub => a - b,
                BinaryOp::Mul => a * b,
                BinaryOp::Div => a / b,
                _ => 0.0,
            };
            Ok(Value::Float(v))
        }
    }
}

fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
        (Value::Null, _) => std::cmp::Ordering::Less,
        (_, Value::Null) => std::cmp::Ordering::Greater,
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
        (Value::Int(x), Value::Float(y)) => (*x as f64)
            .partial_cmp(y)
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::Float(x), Value::Int(y)) => x
            .partial_cmp(&(*y as f64))
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Text(x), Value::Text(y)) => x.cmp(y),
        (Value::Timestamp(x), Value::Timestamp(y)) => x.cmp(y),
        _ => std::cmp::Ordering::Equal,
    }
}

fn contains_agg(expr: &Expr) -> bool {
    match expr {
        Expr::FunctionCall { name, .. } => matches!(
            name.to_ascii_uppercase().as_str(),
            "COUNT" | "SUM" | "AVG" | "MIN" | "MAX"
        ),
        Expr::Binary { left, right, .. } => contains_agg(left) || contains_agg(right),
        Expr::Unary { expr, .. } => contains_agg(expr),
        Expr::Paren(e) => contains_agg(e),
        _ => false,
    }
}

fn eval_agg_expr(expr: &Expr, cols: &[String], rows: &[Vec<Value>]) -> Result<Value, String> {
    match expr {
        Expr::FunctionCall { name, args } => {
            let uname = name.to_ascii_uppercase();
            let mut vals = Vec::new();
            for row in rows {
                if args.is_empty() {
                    vals.push(Value::Int(1));
                    continue;
                }
                if matches!(args[0], Expr::Identifier(ref s) if s == "*") {
                    vals.push(Value::Int(1));
                    continue;
                }
                vals.push(eval_expr(&args[0], cols, row)?);
            }
            match uname.as_str() {
                "COUNT" => Ok(Value::Int(
                    vals.iter().filter(|v| !matches!(v, Value::Null)).count() as i64,
                )),
                "SUM" => {
                    let mut sum = 0.0;
                    let mut any = false;
                    for v in vals {
                        if let Some(n) = v.as_f64() {
                            sum += n;
                            any = true;
                        }
                    }
                    Ok(if any { Value::Float(sum) } else { Value::Null })
                }
                "AVG" => {
                    let mut sum = 0.0;
                    let mut n = 0.0;
                    for v in vals {
                        if let Some(x) = v.as_f64() {
                            sum += x;
                            n += 1.0;
                        }
                    }
                    Ok(if n > 0.0 {
                        Value::Float(sum / n)
                    } else {
                        Value::Null
                    })
                }
                "MIN" => Ok(vals
                    .into_iter()
                    .filter(|v| !matches!(v, Value::Null))
                    .min_by(|a, b| compare_values(a, b))
                    .unwrap_or(Value::Null)),
                "MAX" => Ok(vals
                    .into_iter()
                    .filter(|v| !matches!(v, Value::Null))
                    .max_by(|a, b| compare_values(a, b))
                    .unwrap_or(Value::Null)),
                _ => {
                    if let Some(first) = rows.first() {
                        eval_expr(expr, cols, first)
                    } else {
                        Ok(Value::Null)
                    }
                }
            }
        }
        Expr::Binary { left, op, right } => eval_binary(
            eval_agg_expr(left, cols, rows)?,
            op,
            eval_agg_expr(right, cols, rows)?,
        ),
        Expr::Paren(e) => eval_agg_expr(e, cols, rows),
        _ => {
            if let Some(first) = rows.first() {
                eval_expr(expr, cols, first)
            } else {
                Ok(Value::Null)
            }
        }
    }
}
fn like_match(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let mut prev = vec![false; p.len() + 1];
    prev[0] = true;
    for j in 1..=p.len() {
        prev[j] = p[j - 1] == '%' && prev[j - 1];
    }
    for tc in &t {
        let mut cur = vec![false; p.len() + 1];
        for j in 1..=p.len() {
            cur[j] = if p[j - 1] == '%' {
                cur[j - 1] || prev[j]
            } else if p[j - 1] == '_' || p[j - 1] == *tc {
                prev[j - 1]
            } else {
                false
            };
        }
        prev = cur;
    }
    prev[p.len()]
}

fn encode_row(xmin: u64, xmax: u64, values: &[Value]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(18);
    out.extend_from_slice(b"MV");
    out.extend_from_slice(&xmin.to_le_bytes());
    out.extend_from_slice(&xmax.to_le_bytes());
    let v = serde_json::to_vec(values).map_err(|e| e.to_string())?;
    out.extend_from_slice(&v);
    Ok(out)
}

fn decode_row(bytes: &[u8]) -> Result<RowVersion, String> {
    if bytes.len() >= 18 && &bytes[0..2] == b"MV" {
        let xmin = u64::from_le_bytes(
            bytes[2..10]
                .try_into()
                .map_err(|_| "bad xmin".to_string())?,
        );
        let xmax = u64::from_le_bytes(
            bytes[10..18]
                .try_into()
                .map_err(|_| "bad xmax".to_string())?,
        );
        let values: Vec<Value> = serde_json::from_slice(&bytes[18..]).map_err(|e| e.to_string())?;
        return Ok(RowVersion { xmin, xmax, values });
    }
    if let Ok(rv) = serde_json::from_slice::<RowVersion>(bytes) {
        return Ok(rv);
    }
    let values: Vec<Value> = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    Ok(RowVersion {
        xmin: 0,
        xmax: 0,
        values,
    })
}

fn apply_set_op(
    op: SetOperator,
    all: bool,
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
) -> Vec<Vec<Value>> {
    match op {
        SetOperator::Union => {
            let mut out = Vec::new();
            for row in left.into_iter().chain(right) {
                if all || !out.contains(&row) {
                    out.push(row);
                }
            }
            out
        }
        SetOperator::Intersect => {
            if all {
                let mut remaining = right;
                let mut out = Vec::new();
                for row in left {
                    if let Some(pos) = remaining.iter().position(|r| r == &row) {
                        out.push(row);
                        remaining.remove(pos);
                    }
                }
                out
            } else {
                let mut out = Vec::new();
                for row in left {
                    if right.contains(&row) && !out.contains(&row) {
                        out.push(row);
                    }
                }
                out
            }
        }
        SetOperator::Except => {
            if all {
                let mut remaining = right;
                let mut out = Vec::new();
                for row in left {
                    if let Some(pos) = remaining.iter().position(|r| r == &row) {
                        remaining.remove(pos);
                    } else {
                        out.push(row);
                    }
                }
                out
            } else {
                let mut out = Vec::new();
                for row in left {
                    if !right.contains(&row) && !out.contains(&row) {
                        out.push(row);
                    }
                }
                out
            }
        }
    }
}

// WAL page-image payload helpers
fn encode_page_payload_before_after(
    table: &str,
    before: &[u8; storage::PAGE_SIZE],
    after: &[u8; storage::PAGE_SIZE],
) -> Vec<u8> {
    let mut out = Vec::new();
    let name = table.as_bytes();
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(before);
    out.extend_from_slice(after);
    out
}
fn decode_page_payload_before_after(
    payload: &[u8],
) -> Result<(String, [u8; storage::PAGE_SIZE], [u8; storage::PAGE_SIZE]), String> {
    if payload.len() < 4 {
        return Err("bad payload".into());
    }
    let n = u32::from_le_bytes(payload[0..4].try_into().unwrap()) as usize;
    let mut off = 4;
    if payload.len() < off + n + storage::PAGE_SIZE * 2 {
        return Err("bad payload".into());
    }
    let table = String::from_utf8(payload[off..off + n].to_vec()).map_err(|_| "bad table name")?;
    off += n;
    let mut before = [0u8; storage::PAGE_SIZE];
    before.copy_from_slice(&payload[off..off + storage::PAGE_SIZE]);
    off += storage::PAGE_SIZE;
    let mut after = [0u8; storage::PAGE_SIZE];
    after.copy_from_slice(&payload[off..off + storage::PAGE_SIZE]);
    Ok((table, before, after))
}
fn decode_page_payload(payload: &[u8]) -> Result<(String, [u8; storage::PAGE_SIZE]), String> {
    let (t, b, a) = decode_page_payload_before_after(payload)?;
    let _ = b;
    Ok((t, a))
}

fn write_page_image(
    heap: &HeapFile,
    page_id: u32,
    image: &[u8; storage::PAGE_SIZE],
) -> Result<(), String> {
    // Ensure file is large enough by touching pages through pool.
    let count = heap.page_count();
    if page_id >= count {
        // extend by creating pages until page_id exists
        while heap.page_count() <= page_id {
            let g = heap
                .pool()
                .new_page(storage::PageType::Heap)
                .map_err(|e| e.to_string())?;
            // leave as empty page; will be overwritten below
            let _ = g.page_id();
        }
    }
    let mut guard = heap.pool().fetch_page(page_id).map_err(|e| e.to_string())?;
    guard.write(|p| {
        p.data = *image;
        p.update_checksum();
    });
    drop(guard);
    heap.pool().flush_page(page_id).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn write_conflict_detection() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let snap = Snapshot {
            xmin: 0,
            xmax: 1,
            active: Default::default(),
        };
        let t_other = db.txn_mgr.begin(IsolationLevel::Snapshot);
        // Other txn is active: still visible, but writing conflicts.
        assert!(db.check_write_conflict(&snap, 4, t_other.id).is_err());
        db.txn_mgr.commit(&t_other).unwrap();
        // Committed after snapshot: serialization failure.
        assert!(db.check_write_conflict(&snap, 4, t_other.id).is_err());

        // Same txn or no deleter: no conflict.
        assert!(db.check_write_conflict(&snap, 4, INVALID_TXN).is_ok());
        assert!(db.check_write_conflict(&snap, 4, 4).is_ok());
    }

    #[test]
    fn end_to_end_create_insert_select() {
        let dir = tempdir().unwrap();
        let mut db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, active BOOL);")
            .unwrap();
        db.execute("INSERT INTO users (id, name, active) VALUES (1, 'Alice', true), (2, 'Bob', false), (3, 'Cara', true);").unwrap();
        let res = db
            .execute("SELECT id, name FROM users WHERE active = true ORDER BY id DESC LIMIT 10;")
            .unwrap();
        let r = &res[0];
        assert_eq!(r.columns, vec!["id", "name"]);
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0], vec![Value::Int(3), Value::Text("Cara".into())]);
        assert_eq!(r.rows[1], vec![Value::Int(1), Value::Text("Alice".into())]);
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempdir().unwrap();
        {
            let mut db = Database::open(dir.path()).unwrap();
            db.execute("CREATE TABLE t (id INT, v TEXT);").unwrap();
            db.execute("INSERT INTO t VALUES (1, 'hello');").unwrap();
        }
        {
            let mut db = Database::open(dir.path()).unwrap();
            let res = db.execute("SELECT id, v FROM t;").unwrap();
            assert_eq!(
                res[0].rows,
                vec![vec![Value::Int(1), Value::Text("hello".into())]]
            );
        }
    }

    #[test]
    fn recovery_undoes_uncommitted_insert() {
        let dir = tempdir().unwrap();
        let fs = FaultFs::new(Default::default());
        // create table and committed row
        {
            let mut db = Database::open(dir.path()).unwrap();
            db.execute("CREATE TABLE t (id INT, v TEXT);").unwrap();
            db.execute("INSERT INTO t VALUES (1, 'committed');")
                .unwrap();
        }
        // manually append an uncommitted insert record to WAL and a page image change
        // Simpler: simulate by writing WAL begin+heapinsert but no commit, then recover.
        let wal = wal::WalManager::open(&fs, dir.path().join("wal.log")).unwrap();
        let txn_id = 99u64;
        let lsn1 = wal
            .append(wal::WalRecord {
                lsn: 0,
                prev_lsn: 0,
                txn_id,
                rtype: wal::RecordType::Begin,
                page_id: 0,
                payload: vec![],
                undo_next_lsn: 0,
            })
            .unwrap();
        // fake heap insert payload for page 0 (use current page image as before/after but after has extra bytes)
        // Easier to use the Database recovery path by constructing a real uncommitted mutation via low-level heap.
        let heap = HeapFile::open(
            &fs,
            dir.path().join("t.heap"),
            BufferPoolConfig { capacity: 64 },
        )
        .unwrap();
        let (rid, before, after) = heap
            .insert_with_images(
                &serde_json::to_vec(&vec![Value::Int(2), Value::Text("ghost".into())]).unwrap(),
            )
            .unwrap();
        let payload = super::encode_page_payload_before_after("t", &before, &after);
        let _lsn2 = wal
            .append(wal::WalRecord {
                lsn: 0,
                prev_lsn: lsn1,
                txn_id,
                rtype: wal::RecordType::HeapInsert,
                page_id: rid.page_id,
                payload,
                undo_next_lsn: 0,
            })
            .unwrap();
        wal.flush().unwrap();
        heap.flush().unwrap(); // simulate crash where dirty page made it to disk but txn not committed

        // reopen -> recovery should undo
        let mut db = Database::open(dir.path()).unwrap();
        let res = db.execute("SELECT id, v FROM t ORDER BY id;").unwrap();
        assert_eq!(
            res[0].rows,
            vec![vec![Value::Int(1), Value::Text("committed".into())]]
        );
    }
}
