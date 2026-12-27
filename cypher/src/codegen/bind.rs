// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Turns a parsed query into slots (one per node and relationship), the
//! order to visit them, and the columns every expression reads.

use std::collections::HashMap;

use crate::ast::{CompareOp, Direction, Expr, Literal, NodePattern, Predicate, Query, RelPattern};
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

#[derive(Debug)]
pub struct PathTest {
    pub negated: bool,
    pub from: usize,
    pub to: usize,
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
    Count,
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
    pub steps: Vec<Step>,
    pub rel_filters: Vec<Vec<Filter>>,
    pub paths: Vec<PathTest>,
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

fn value(graph: &Graph, names: &Names, expr: &Expr) -> Result<Value, Error> {
    Ok(match expr {
        Expr::Property(var, property) => Value::Column(source(graph, names, var, property)?),
        Expr::Type(var) => match names.rels.get(var) {
            Some(&rel) => Value::Column(Source::Rel(rel, edge_column(graph, "kind")?)),
            None => return Err(Error::Compile(format!("type({var}) needs a relationship"))),
        },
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
    let mut paths = Vec::new();
    for predicate in &query.predicates {
        match predicate {
            Predicate::Compare {
                var,
                property,
                op,
                value,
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
            Predicate::Path {
                negated,
                from,
                rel,
                to,
            } => paths.push(PathTest {
                negated: *negated,
                from: names.node(from)?,
                to: names.node(to)?,
                direction: rel.direction,
                kind: rel.kind.clone(),
            }),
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
    let position = slots
        .iter()
        .position(|&s| known(s).is_some())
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

    let mut outputs = Vec::new();
    let mut columns = Vec::new();
    for item in &query.items {
        outputs.push(value(graph, &names, &item.expr)?);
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
            None => value(graph, &names, &key.expr)?,
        };
        sort.push(Sort {
            value,
            descending: key.descending,
        });
    }

    let anchor_id = known(anchor);
    Ok(Bound {
        rels: rels.len(),
        nodes,
        anchor,
        anchor_id,
        steps,
        rel_filters,
        paths,
        outputs,
        columns,
        sort,
    })
}
