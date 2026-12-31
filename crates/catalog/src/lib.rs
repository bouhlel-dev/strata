//! Catalog: schemas and table metadata.

use serde::{Deserialize, Serialize};
use sql::ast::DataType;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<Column>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Column {
    pub name: String,
    pub data_type: DataTypeSerde,
    pub nullable: bool,
    pub primary_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum DataTypeSerde {
    Int,
    BigInt,
    Float,
    Bool,
    Text,
    Timestamp,
}

impl From<&DataType> for DataTypeSerde {
    fn from(dt: &DataType) -> Self {
        match dt {
            DataType::Int => Self::Int,
            DataType::BigInt => Self::BigInt,
            DataType::Float => Self::Float,
            DataType::Bool => Self::Bool,
            DataType::Text => Self::Text,
            DataType::Timestamp => Self::Timestamp,
        }
    }
}

#[derive(Debug, Default)]
pub struct Catalog {
    tables: HashMap<String, TableSchema>,
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_table(&mut self, schema: TableSchema) -> Result<(), String> {
        let key = schema.name.to_ascii_lowercase();
        if self.tables.contains_key(&key) {
            return Err(format!("table '{}' already exists", schema.name));
        }
        self.tables.insert(key, schema);
        Ok(())
    }

    pub fn drop_table(&mut self, name: &str) -> Result<(), String> {
        let key = name.to_ascii_lowercase();
        if self.tables.remove(&key).is_none() {
            return Err(format!("table '{}' does not exist", name));
        }
        Ok(())
    }

    pub fn get_table(&self, name: &str) -> Option<&TableSchema> {
        self.tables.get(&name.to_ascii_lowercase())
    }

    pub fn list_tables(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tables.values().map(|t| t.name.clone()).collect();
        v.sort();
        v
    }
}
