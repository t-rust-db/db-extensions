// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! The syntax tree of the supported subset: one `MATCH` path, `WHERE`,
//! `RETURN`, `ORDER BY` and `LIMIT`.

/// A whole query.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub pattern: Pattern,
    /// The `WHERE` terms, joined by `AND`.
    pub predicates: Vec<Predicate>,
    pub distinct: bool,
    pub items: Vec<Item>,
    pub order_by: Vec<OrderKey>,
    pub limit: Option<u32>,
}

/// A path: a node, then any number of relationship and node pairs.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub start: NodePattern,
    pub steps: Vec<(RelPattern, NodePattern)>,
}

/// `(var:label {key: literal})`, every part optional.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodePattern {
    pub var: Option<String>,
    pub label: Option<String>,
    pub properties: Vec<(String, Literal)>,
}

/// `-[var:kind]->`, `<-[var:kind]-` or `-[var:kind]-`.
#[derive(Debug, Clone, PartialEq)]
pub struct RelPattern {
    pub var: Option<String>,
    pub kind: Option<String>,
    pub direction: Direction,
}

/// Which way a relationship points, read left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Out,
    In,
    Either,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Int(i64),
    Real(f64),
    Text(String),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Predicate {
    /// `var.property <op> literal`.
    Compare {
        var: String,
        property: String,
        op: CompareOp,
        value: Literal,
    },
    /// `[NOT] (from)-[:kind]->(to)` between two bound variables.
    Path {
        negated: bool,
        from: String,
        rel: RelPattern,
        to: String,
    },
}

/// Something a query returns or sorts by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// `var.property`.
    Property(String, String),
    /// `type(var)`.
    Type(String),
    /// `count(var)`, or `count(*)` when there is no variable.
    Count(Option<String>),
    /// A bare name: in `ORDER BY`, a `RETURN` alias.
    Name(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub expr: Expr,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderKey {
    pub expr: Expr,
    pub descending: bool,
}
