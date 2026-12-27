// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Spike: a subset of Cypher compiled straight to db-core row VM opcodes.
//!
//! ```text
//! text -> lexer -> parser -> AST -> bind to the graph tables -> codegen
//!      -> db_core::vm::row::Program -> RowEngine::run_program
//! ```
//!
//! No SQL is generated on the way. The graph is two ordinary SQLite tables
//! ([`SCHEMA`]), so sqlite3 reads and writes the same file.

mod ast;
mod codegen;
mod lexer;
mod parser;
mod schema;

use std::fmt;

use db_core::engine::row::RowEngine;
use db_core::engine::{EngineError, QueryResult};
use db_core::vm::row::Program;

pub use ast::{
    CompareOp, Direction, Expr, Item, Literal, NodePattern, OrderKey, Pattern, Predicate, Query,
    RelPattern,
};
pub use parser::parse;
pub use schema::SCHEMA;

/// Why a query did not run.
#[derive(Debug)]
pub enum Error {
    /// The text is not in the supported Cypher subset.
    Parse(String),
    /// The query does not fit itself or the graph tables.
    Compile(String),
    /// db-core failed to read the schema or run the program.
    Engine(EngineError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(m) => write!(f, "parse error: {m}"),
            Error::Compile(m) => write!(f, "compile error: {m}"),
            Error::Engine(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A compiled query.
#[derive(Debug)]
pub struct Compiled {
    /// The opcodes. Only read-only ones are emitted.
    pub program: Program,
    /// One name per result column.
    pub columns: Vec<String>,
}

/// Compiles `cypher` against the graph tables of `engine`'s current schema.
///
/// # Errors
///
/// See [`Error`].
pub fn compile(engine: &RowEngine, cypher: &str) -> Result<Compiled, Error> {
    let query = parse(cypher)?;
    let graph = schema::Graph::load(engine)?;
    codegen::compile(&graph, &query)
}

/// Compiles and runs `cypher`.
///
/// # Errors
///
/// See [`Error`].
pub fn run(engine: &RowEngine, cypher: &str) -> Result<QueryResult, Error> {
    let compiled = compile(engine, cypher)?;
    engine
        .run_program(&compiled.program, compiled.columns)
        .map_err(Error::Engine)
}
