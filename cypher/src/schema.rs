// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! The graph model on SQLite tables, and finding it in a database.

use db_core::engine::row::RowEngine;
use db_core::engine::{EngineError, ErrorKind};
use db_core::storage::row::btree::TableCursor;
use db_core::storage::row::schema::{read_schema_and_views, TableSchema};
use db_core::value::Collation;

use crate::Error;

/// The tables a new graph database gets. A node's properties are the
/// columns of `node`, a relationship's those of `edge`; add columns for more.
/// Binding needs only an index of `edge` starting with `src` and one
/// starting with `dst`, so other layouts work too.
pub const SCHEMA: &str = "\
CREATE TABLE node(id INTEGER PRIMARY KEY, label TEXT NOT NULL, name TEXT UNIQUE);
CREATE TABLE edge(
    src INTEGER NOT NULL REFERENCES node ON DELETE CASCADE,
    dst INTEGER NOT NULL REFERENCES node ON DELETE CASCADE,
    kind TEXT NOT NULL,
    weight INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY(src, kind, dst));
CREATE INDEX edge_in ON edge(dst, kind, src);
";

/// An index of `edge` that starts with one end of the relationship.
#[derive(Debug, Clone)]
pub struct EdgeIndex {
    pub root: u32,
    /// Whether the second key column is `kind`, so a type narrows the seek.
    pub by_kind: bool,
    /// The `edge` column at each key position; `None` for one that is not a
    /// column. An entry holds these values, so reading them needs no seek
    /// into `edge`.
    pub columns: Vec<Option<usize>>,
}

/// A unique index of `node` on one column: a literal property starts a match
/// there instead of scanning `node`.
#[derive(Debug, Clone, Copy)]
pub struct NodeIndex {
    pub column: usize,
    pub root: u32,
}

/// The two graph tables of one database.
#[derive(Debug)]
pub struct Graph {
    pub node: TableSchema,
    pub edge: TableSchema,
    /// Edges by `src`: following arrows forward.
    pub outgoing: EdgeIndex,
    /// Edges by `dst`: following arrows backward.
    pub incoming: EdgeIndex,
    /// Unique single-column indexes of `node`.
    pub lookups: Vec<NodeIndex>,
}

/// The position of `name` among `table`'s columns.
pub fn column(table: &TableSchema, name: &str) -> Option<usize> {
    table
        .columns
        .iter()
        .position(|c| c.eq_ignore_ascii_case(name))
}

impl Graph {
    pub fn load(engine: &RowEngine) -> Result<Self, Error> {
        let header = engine.header();
        let mut cursor = TableCursor::new(engine.page_source(), header, 1);
        let (tables, _) = read_schema_and_views(&mut cursor, header.text_encoding)
            .map_err(|e| Error::Engine(EngineError::new(ErrorKind::Open, e)))?;
        let table = |name: &str, required: &[&str]| {
            let found = tables
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| Error::Compile(format!("the database has no table {name}")))?;
            if found.without_rowid {
                return Err(Error::Compile(format!("table {name} must have a rowid")));
            }
            match required.iter().find(|c| column(found, c).is_none()) {
                Some(missing) => Err(Error::Compile(format!(
                    "table {name} has no column {missing}"
                ))),
                None => Ok(found.clone()),
            }
        };
        let node = table("node", &["id", "label"])?;
        let edge = table("edge", &["src", "dst", "kind"])?;
        let index = |first: &str| {
            let usable = |columns: &[db_core::storage::row::schema::IndexedColumn],
                          at: usize,
                          name| {
                columns.get(at).is_some_and(|c| {
                    c.name.eq_ignore_ascii_case(name) && !c.desc && c.collation == Collation::Binary
                })
            };
            let found = edge
                .indexes
                .iter()
                .filter(|i| usable(&i.columns, 0, first))
                .max_by_key(|i| usable(&i.columns, 1, "kind"))
                .ok_or_else(|| {
                    Error::Compile(format!("table edge needs an index starting with {first}"))
                })?;
            Ok::<_, Error>(EdgeIndex {
                root: found.root_page,
                by_kind: usable(&found.columns, 1, "kind"),
                columns: found
                    .columns
                    .iter()
                    .map(|c| column(&edge, &c.name))
                    .collect(),
            })
        };
        let (outgoing, incoming) = (index("src")?, index("dst")?);
        let lookups = node
            .indexes
            .iter()
            .filter(|i| i.unique)
            .filter_map(|i| match i.columns.as_slice() {
                [only] if !only.desc && only.collation == Collation::Binary => Some(NodeIndex {
                    column: column(&node, &only.name)?,
                    root: i.root_page,
                }),
                _ => None,
            })
            .collect();
        Ok(Graph {
            lookups,
            node,
            edge,
            outgoing,
            incoming,
        })
    }
}
