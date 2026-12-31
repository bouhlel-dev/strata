//! Basic query executor (milestone 3: single-table queries).

use catalog::{Catalog, Column, TableSchema};
use faultfs::FaultFs;
use serde::{Deserialize, Serialize};
use sql::ast::*;
use sql::parser::parse_sql;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use storage::{BufferPoolConfig, HeapFile};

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

pub struct Database {
    dir: PathBuf,
    fs: FaultFs,
    catalog: Catalog,
    heaps: HashMap<String, Arc<HeapFile>>,
}

impl Database {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, String> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let fs = FaultFs::new(Default::default());
        let mut db = Self {
            dir,
            fs,
            catalog: Catalog::new(),
            heaps: HashMap::new(),
        };
        db.load_catalog()?;
        Ok(db)
    }

    fn catalog_path(&self) -> PathBuf {
        self.dir.join("catalog.json")
    }
    fn table_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{}.heap", name.to_ascii_lowercase()))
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
            Statement::CreateTable(c) => self.exec_create(c),
            Statement::DropTable(d) => self.exec_drop(d),
            Statement::Insert(i) => self.exec_insert(i),
            Statement::Select(s) => self.exec_select(s),
        }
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
        self.heaps.remove(&name);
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
        let mut count = 0usize;
        for row_exprs in ins.values {
            if row_exprs.len() != col_indexes.len() {
                return Err("INSERT values count mismatch".into());
            }
            let mut values = vec![Value::Null; schema.columns.len()];
            for (i, expr) in row_exprs.iter().enumerate() {
                values[col_indexes[i]] = eval_literal(expr)?;
            }
            // basic nullability check
            for (col, val) in schema.columns.iter().zip(values.iter()) {
                if !col.nullable && matches!(val, Value::Null) {
                    return Err(format!("column '{}' is NOT NULL", col.name));
                }
            }
            let bytes = serde_json::to_vec(&values).map_err(|e| e.to_string())?;
            heap.insert(&bytes).map_err(|e| e.to_string())?;
            count += 1;
        }
        heap.flush().map_err(|e| e.to_string())?;
        Ok(QueryResult {
            columns: vec![],
            rows: vec![],
            rows_affected: count,
            message: format!("INSERT 0 {count}"),
        })
    }

    fn exec_select(&self, sel: Select) -> Result<QueryResult, String> {
        // no FROM: evaluate constant projection
        let Some(from) = &sel.from else {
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
        };

        let schema = self
            .catalog
            .get_table(&from.name)
            .cloned()
            .ok_or_else(|| format!("table '{}' not found", from.name))?;
        let heap = self
            .heaps
            .get(&from.name.to_ascii_lowercase())
            .ok_or_else(|| "heap not found".to_string())?;
        let tuples = heap.scan().map_err(|e| e.to_string())?;

        let col_names: Vec<String> = schema.columns.iter().map(|c| c.name.clone()).collect();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        for t in tuples {
            let values: Vec<Value> = serde_json::from_slice(&t.data).map_err(|e| e.to_string())?;
            if let Some(where_expr) = &sel.where_clause {
                let v = eval_expr(where_expr, &col_names, &values)?;
                if !is_true(&v) {
                    continue;
                }
            }
            rows.push(values);
        }

        // ORDER BY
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

        // projection
        let mut out_cols = Vec::new();
        let mut out_rows = Vec::new();
        let expand_star = sel.items.iter().any(|i| matches!(i, SelectItem::Wildcard));
        let projected_names: Vec<(String, ExprOrStar)> = if expand_star {
            col_names
                .iter()
                .map(|c| (c.clone(), ExprOrStar::Expr(Expr::Identifier(c.clone()))))
                .collect()
        } else {
            sel.items
                .iter()
                .enumerate()
                .map(|(i, item)| match item {
                    SelectItem::Wildcard => unreachable!(),
                    SelectItem::Expr { expr, alias } => (
                        alias.clone().unwrap_or_else(|| expr_name(expr, i)),
                        ExprOrStar::Expr(expr.clone()),
                    ),
                })
                .collect()
        };
        out_cols = projected_names.iter().map(|(n, _)| n.clone()).collect();
        for row in &rows {
            let mut out = Vec::new();
            for (_, e) in &projected_names {
                match e {
                    ExprOrStar::Expr(expr) => out.push(eval_expr(expr, &col_names, row)?),
                }
            }
            out_rows.push(out);
        }
        let msg = format!("SELECT {}", out_rows.len());
        Ok(QueryResult {
            columns: out_cols,
            rows: out_rows,
            rows_affected: 0,
            message: msg,
        })
    }
}

#[derive(Clone)]
enum ExprOrStar {
    Expr(Expr),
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
                .position(|c| c.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("unknown column '{name}'"))?;
            Ok(row[idx].clone())
        }
        Expr::Qualified { table: _, column } => {
            let idx = cols
                .iter()
                .position(|c| c.eq_ignore_ascii_case(column))
                .ok_or_else(|| format!("unknown column '{column}'"))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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
}
