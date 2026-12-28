// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Turns a parsed query into slots (one per node and relationship), the
//! order to visit them, and the columns every expression reads.

use std::collections::HashMap;

use db_core::vm::row::{affinity_of, Affinity};

use crate::ast::{
    CompareOp, Direction, Expr, Literal, NodePattern, Operand, Predicate, Query, RelPattern,
};
use crate::schema::{column, Graph};
use crate::Error;

/// The longest path: an undirected step doubles the code after it.
const MAX_STEPS: usize = 8;

/// A test of one column of a node or relationship.
#[derive(Debug, Clone)]
pub struct Filter {
    pub column: usize,
    pub op: CompareOp,
    pub value: Literal,
}

/// One expansion from a bound node to the next.
#[derive(Debug, Clone)]
pub struct Step {
    pub rel: usize,
    pub from: usize,
    pub to: usize,
    pub direction: Direction,
    pub kind: Option<String>,
}

/// A `WHERE` term between two properties.
#[derive(Debug)]
pub struct Comparison {
    pub left: Source,
    pub op: CompareOp,
    pub right: Source,
}

#[derive(Debug)]
pub struct PathTest {
    pub negated: bool,
    pub from: usize,
    /// `None` is any node.
    pub to: Option<usize>,
    pub direction: Direction,
    pub kind: Option<String>,
}

/// A column of a bound node or relationship.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Node(usize, usize),
    Rel(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Column(Source),
    /// An index into [`Bound::sums`].
    Sum(usize),
    /// An index into [`Bound::calls`].
    Call(usize),
    Count,
}

/// A function call, or one of its arguments.
#[derive(Debug)]
pub enum Term {
    Column(Source),
    Literal(Literal),
    Call(String, Vec<Term>),
}

impl Term {
    /// Whether `ok` holds for every column the term reads.
    pub fn all(&self, ok: &dyn Fn(Source) -> bool) -> bool {
        match self {
            Term::Column(source) => ok(*source),
            Term::Literal(_) => true,
            Term::Call(_, args) => args.iter().all(|a| a.all(ok)),
        }
    }
}

/// A `WHERE` comparison with a function call on a side.
#[derive(Debug)]
pub struct Test {
    pub left: Term,
    pub op: CompareOp,
    pub right: Term,
}

#[derive(Debug)]
pub struct Sort {
    pub value: Value,
    pub descending: bool,
}

#[derive(Debug)]
pub struct Bound {
    pub nodes: Vec<Vec<Filter>>,
    pub rels: usize,
    /// The node slot the search starts at.
    pub anchor: usize,
    /// The anchor's id, when the query gives it: a seek, not a scan.
    pub anchor_id: Option<i64>,
    /// The anchor's literal property that has a unique index, and the index's
    /// root: a seek, not a scan.
    pub anchor_key: Option<(u32, Literal)>,
    pub steps: Vec<Step>,
    pub rel_filters: Vec<Vec<Filter>>,
    pub comparisons: Vec<Comparison>,
    pub tests: Vec<Test>,
    pub paths: Vec<PathTest>,
    /// The terms of each `+` expression.
    pub sums: Vec<Vec<Source>>,
    /// The returned or sorted calls and literals.
    pub calls: Vec<Term>,
    pub outputs: Vec<Value>,
    pub columns: Vec<String>,
    pub sort: Vec<Sort>,
}

#[derive(Default)]
struct Names {
    nodes: HashMap<String, usize>,
    rels: HashMap<String, usize>,
}

impl Names {
    fn node(&self, var: &str) -> Result<usize, Error> {
        self.nodes
            .get(var)
            .copied()
            .ok_or_else(|| Error::Compile(format!("{var} is not a node of the MATCH pattern")))
    }
}

fn node_column(graph: &Graph, name: &str) -> Result<usize, Error> {
    column(&graph.node, name)
        .ok_or_else(|| Error::Compile(format!("nodes have no property {name}")))
}

fn edge_column(graph: &Graph, name: &str) -> Result<usize, Error> {
    column(&graph.edge, name)
        .ok_or_else(|| Error::Compile(format!("relationships have no property {name}")))
}

fn source(graph: &Graph, names: &Names, var: &str, property: &str) -> Result<Source, Error> {
    if let Some(&slot) = names.nodes.get(var) {
        return Ok(Source::Node(slot, node_column(graph, property)?));
    }
    match names.rels.get(var) {
        Some(&rel) => Ok(Source::Rel(rel, edge_column(graph, property)?)),
        None => Err(Error::Compile(format!("unknown variable {var}"))),
    }
}

/// A term of `+`. Text is refused: Cypher would concatenate it, where the
/// VM's `Add` would read it as a number.
fn number(graph: &Graph, names: &Names, expr: &Expr) -> Result<Source, Error> {
    let numeric = || Error::Compile(format!("+ takes numeric properties, not {}", title(expr)));
    let Expr::Property(var, property) = expr else {
        return Err(numeric());
    };
    let source = source(graph, names, var, property)?;
    let (table, at) = match source {
        Source::Node(_, at) => (&graph.node, at),
        Source::Rel(_, at) => (&graph.edge, at),
    };
    match table.column_types.get(at).map(|t| affinity_of(t)) {
        Some(Affinity::Integer | Affinity::Real | Affinity::Numeric) => Ok(source),
        _ => Err(numeric()),
    }
}

fn type_of(graph: &Graph, names: &Names, var: &str) -> Result<Source, Error> {
    match names.rels.get(var) {
        Some(&rel) => Ok(Source::Rel(rel, edge_column(graph, "kind")?)),
        None => Err(Error::Compile(format!("type({var}) needs a relationship"))),
    }
}

/// Refuses a call db-core would not run, as sqlite3 does at prepare time.
fn check_call(name: &str, arity: usize) -> Result<(), Error> {
    let lower = name.to_ascii_lowercase();
    // One-argument `min` and `max` are aggregates, not the scalar ones.
    if matches!(lower.as_str(), "sum" | "avg")
        || (matches!(lower.as_str(), "min" | "max") && arity == 1)
    {
        return Err(Error::Compile(format!(
            "the aggregate {lower}() is not supported"
        )));
    }
    // `__` names are db-core's own.
    if lower.starts_with("__") {
        return Err(Error::Compile(format!("no such function: {name}")));
    }
    db_core::functions::prepare_error(name, arity).map_or(Ok(()), |m| Err(Error::Compile(m)))
}

/// A call or one of its arguments.
fn term(graph: &Graph, names: &Names, expr: &Expr) -> Result<Term, Error> {
    Ok(match expr {
        Expr::Property(var, property) => Term::Column(source(graph, names, var, property)?),
        Expr::Type(var) => Term::Column(type_of(graph, names, var)?),
        Expr::Literal(value) => Term::Literal(value.clone()),
        Expr::Call(name, args) => {
            check_call(name, args.len())?;
            let args = args
                .iter()
                .map(|a| term(graph, names, a))
                .collect::<Result<_, _>>()?;
            Term::Call(name.to_ascii_lowercase(), args)
        }
        Expr::Count(_) | Expr::Sum(_) | Expr::Name(_) => {
            return Err(Error::Compile(format!(
                "a function does not take {}",
                title(expr)
            )))
        }
    })
}

/// The terms of the `+` expressions, and the calls.
#[derive(Default)]
struct Computed {
    sums: Vec<Vec<Source>>,
    calls: Vec<Term>,
}

fn value(
    graph: &Graph,
    names: &Names,
    computed: &mut Computed,
    expr: &Expr,
) -> Result<Value, Error> {
    Ok(match expr {
        Expr::Sum(terms) => {
            let terms = terms
                .iter()
                .map(|t| number(graph, names, t))
                .collect::<Result<_, _>>()?;
            computed.sums.push(terms);
            Value::Sum(computed.sums.len().saturating_sub(1))
        }
        Expr::Property(var, property) => Value::Column(source(graph, names, var, property)?),
        Expr::Type(var) => Value::Column(type_of(graph, names, var)?),
        Expr::Call(..) | Expr::Literal(_) => {
            computed.calls.push(term(graph, names, expr)?);
            Value::Call(computed.calls.len().saturating_sub(1))
        }
        Expr::Count(var) => {
            if let Some(var) = var {
                if !names.nodes.contains_key(var) && !names.rels.contains_key(var) {
                    return Err(Error::Compile(format!("unknown variable {var}")));
                }
            }
            Value::Count
        }
        Expr::Name(name) => {
            return Err(Error::Compile(format!(
                "returning {name} whole is not supported; return its properties"
            )))
        }
    })
}

fn title(expr: &Expr) -> String {
    match expr {
        Expr::Property(var, property) => format!("{var}.{property}"),
        Expr::Type(var) => format!("type({var})"),
        Expr::Count(var) => format!("count({})", var.as_deref().unwrap_or("*")),
        Expr::Name(name) => name.clone(),
        Expr::Sum(terms) => terms.iter().map(title).collect::<Vec<_>>().join(" + "),
        Expr::Call(name, args) => {
            let args = args.iter().map(title).collect::<Vec<_>>().join(", ");
            format!("{name}({args})")
        }
        Expr::Literal(Literal::Int(i)) => i.to_string(),
        Expr::Literal(Literal::Real(x)) => x.to_string(),
        Expr::Literal(Literal::Text(t)) => format!("'{t}'"),
        Expr::Literal(Literal::Null) => "null".to_string(),
    }
}

fn add_node(
    graph: &Graph,
    names: &mut Names,
    nodes: &mut Vec<Vec<Filter>>,
    pattern: &NodePattern,
) -> Result<usize, Error> {
    let slot = match pattern.var.as_ref().and_then(|v| names.nodes.get(v)) {
        Some(&slot) => slot,
        None => {
            nodes.push(Vec::new());
            let slot = nodes.len().saturating_sub(1);
            if let Some(var) = &pattern.var {
                names.nodes.insert(var.clone(), slot);
            }
            slot
        }
    };
    let mut filters = Vec::new();
    if let Some(label) = &pattern.label {
        filters.push(Filter {
            column: node_column(graph, "label")?,
            op: CompareOp::Eq,
            value: Literal::Text(label.clone()),
        });
    }
    for (key, value) in &pattern.properties {
        filters.push(Filter {
            column: node_column(graph, key)?,
            op: CompareOp::Eq,
            value: value.clone(),
        });
    }
    if let Some(slot_filters) = nodes.get_mut(slot) {
        slot_filters.append(&mut filters);
    }
    Ok(slot)
}

fn reversed(direction: Direction) -> Direction {
    match direction {
        Direction::Out => Direction::In,
        Direction::In => Direction::Out,
        Direction::Either => Direction::Either,
    }
}

pub fn bind(graph: &Graph, query: &Query) -> Result<Bound, Error> {
    if query.pattern.steps.len() > MAX_STEPS {
        return Err(Error::Compile(format!(
            "a path has at most {MAX_STEPS} relationships"
        )));
    }
    let mut names = Names::default();
    let mut nodes = Vec::new();
    let mut slots = vec![add_node(
        graph,
        &mut names,
        &mut nodes,
        &query.pattern.start,
    )?];
    let mut rels: Vec<&RelPattern> = Vec::new();
    for (rel, node) in &query.pattern.steps {
        if let Some(var) = &rel.var {
            if names.rels.insert(var.clone(), rels.len()).is_some() {
                return Err(Error::Compile(format!("relationship {var} is used twice")));
            }
        }
        rels.push(rel);
        slots.push(add_node(graph, &mut names, &mut nodes, node)?);
    }
    if let Some(var) = names.rels.keys().find(|v| names.nodes.contains_key(*v)) {
        return Err(Error::Compile(format!(
            "{var} names both a node and a relationship"
        )));
    }

    let mut rel_filters = vec![Vec::new(); rels.len()];
    let mut comparisons = Vec::new();
    let mut paths = Vec::new();
    let mut tests = Vec::new();
    for predicate in &query.predicates {
        match predicate {
            Predicate::Compare {
                var,
                property,
                op,
                value: Operand::Property(other, other_property),
            } => comparisons.push(Comparison {
                left: source(graph, &names, var, property)?,
                op: *op,
                right: source(graph, &names, other, other_property)?,
            }),
            Predicate::Compare {
                var,
                property,
                op,
                value: Operand::Literal(value),
            } => {
                let (filters, column) = match source(graph, &names, var, property)? {
                    Source::Node(slot, column) => (nodes.get_mut(slot), column),
                    Source::Rel(rel, column) => (rel_filters.get_mut(rel), column),
                };
                if let Some(filters) = filters {
                    filters.push(Filter {
                        column,
                        op: *op,
                        value: value.clone(),
                    });
                }
            }
            Predicate::Test { left, op, right } => tests.push(Test {
                left: term(graph, &names, left)?,
                op: *op,
                right: term(graph, &names, right)?,
            }),
            Predicate::Path {
                negated,
                from,
                rel,
                to,
            } => {
                let end = |v: &Option<String>| v.as_ref().map(|v| names.node(v)).transpose();
                // Search from the named end.
                let (from, to, direction) = match (end(from)?, end(to)?) {
                    (Some(from), to) => (from, to, rel.direction),
                    (None, Some(to)) => (to, None, reversed(rel.direction)),
                    (None, None) => {
                        return Err(Error::Compile(
                            "a pattern in WHERE names at least one end".into(),
                        ))
                    }
                };
                paths.push(PathTest {
                    negated: *negated,
                    from,
                    to,
                    direction,
                    kind: rel.kind.clone(),
                });
            }
        }
    }

    // Start at a node with a known id, else at a filtered one, and walk the
    // path forward from it, then backward.
    let id = node_column(graph, "id")?;
    let known = |slot: usize| {
        nodes.get(slot).and_then(|filters: &Vec<Filter>| {
            filters.iter().find_map(|f| match (f.op, &f.value) {
                (CompareOp::Eq, Literal::Int(i)) if f.column == id => Some(*i),
                _ => None,
            })
        })
    };
    let keyed = |slot: usize| {
        nodes.get(slot).and_then(|filters: &Vec<Filter>| {
            filters.iter().find_map(|f| {
                let index = graph.lookups.iter().find(|i| i.column == f.column)?;
                (f.op == CompareOp::Eq).then(|| (index.root, f.value.clone()))
            })
        })
    };
    let position = slots
        .iter()
        .position(|&s| known(s).is_some())
        .or_else(|| slots.iter().position(|&s| keyed(s).is_some()))
        .or_else(|| {
            slots
                .iter()
                .position(|&s| nodes.get(s).is_some_and(|f| !f.is_empty()))
        })
        .unwrap_or(0);
    let anchor = slots.get(position).copied().unwrap_or(0);
    let step = |i: usize, forward: bool| {
        let (rel, left, right) = (rels.get(i)?, *slots.get(i)?, *slots.get(i.checked_add(1)?)?);
        let (from, to, direction) = if forward {
            (left, right, rel.direction)
        } else {
            (right, left, reversed(rel.direction))
        };
        Some(Step {
            rel: i,
            from,
            to,
            direction,
            kind: rel.kind.clone(),
        })
    };
    let steps = (position..rels.len())
        .filter_map(|i| step(i, true))
        .chain((0..position).rev().filter_map(|i| step(i, false)))
        .collect();

    let mut computed = Computed::default();
    let mut outputs = Vec::new();
    let mut columns = Vec::new();
    for item in &query.items {
        outputs.push(value(graph, &names, &mut computed, &item.expr)?);
        columns.push(item.alias.clone().unwrap_or_else(|| title(&item.expr)));
    }
    let restricted = query.distinct || outputs.contains(&Value::Count);
    let mut sort = Vec::new();
    for key in &query.order_by {
        // An alias, or a returned expression written again.
        let returned = query.items.iter().position(|item| {
            item.expr == key.expr
                || matches!(&key.expr, Expr::Name(n) if item.alias.as_ref() == Some(n))
        });
        let value = match returned.and_then(|i| outputs.get(i)) {
            Some(&value) => value,
            None if restricted => {
                return Err(Error::Compile(format!(
                    "ORDER BY {} must be returned when DISTINCT or count is used",
                    title(&key.expr)
                )))
            }
            None => value(graph, &names, &mut computed, &key.expr)?,
        };
        sort.push(Sort {
            value,
            descending: key.descending,
        });
    }

    let anchor_id = known(anchor);
    let anchor_key = keyed(anchor).filter(|_| anchor_id.is_none());
    Ok(Bound {
        rels: rels.len(),
        nodes,
        anchor,
        anchor_id,
        anchor_key,
        steps,
        rel_filters,
        comparisons,
        tests,
        paths,
        sums: computed.sums,
        calls: computed.calls,
        outputs,
        columns,
        sort,
    })
}
