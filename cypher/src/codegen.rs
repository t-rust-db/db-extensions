// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Bound query to opcodes: nested loops over the path, then grouping,
//! `DISTINCT`, `ORDER BY` and `LIMIT`.

mod bind;
mod builder;
mod output;

use db_core::value::Collation;
use db_core::vm::row::{affinity_of, Affinity, Instruction, Opcode, P4};

use crate::ast::{CompareOp, Direction, Literal, Query};
use crate::schema::{column, Graph};
use crate::{Compiled, Error};

use bind::{Bound, Filter, PathTest, Source, Step, Value};
use builder::{key, Builder, Label};
use output::Output;

/// A node or relationship slot at run time.
#[derive(Debug, Clone, Copy)]
struct Slot {
    cursor: i32,
    rowid: i32,
}

struct Codegen<'a> {
    graph: &'a Graph,
    query: &'a Bound,
    b: Builder,
    nodes: Vec<Slot>,
    rels: Vec<Slot>,
    /// Which node slots hold a node at this point of the code.
    bound: Vec<bool>,
    output: Output,
}

pub fn compile(graph: &Graph, query: &Query) -> Result<Compiled, Error> {
    let bound = bind::bind(graph, query)?;
    let mut b = Builder::default();
    let node_root = page(graph.node.root_page)?;
    let edge_root = page(graph.edge.root_page)?;
    let table = |b: &mut Builder, root: i32| {
        let slot = Slot {
            cursor: b.cursor(),
            rowid: b.register(),
        };
        b.once(Instruction::new(Opcode::OpenRead, slot.cursor, root, 0));
        slot
    };
    let nodes: Vec<Slot> = bound
        .nodes
        .iter()
        .map(|_| table(&mut b, node_root))
        .collect();
    let rels: Vec<Slot> = (0..bound.rels).map(|_| table(&mut b, edge_root)).collect();
    let end = b.label();
    let output = Output::new(&mut b, &bound, query.distinct, query.limit, end);
    let mut codegen = Codegen {
        graph,
        query: &bound,
        nodes,
        rels,
        bound: vec![false; bound.nodes.len()],
        output,
        b,
    };
    if query.limit == Some(0) {
        codegen.b.jump(Opcode::Goto, 0, end, 0);
    }
    codegen.anchor()?;
    codegen.finish_output()?;
    let mut b = codegen.b;
    b.place(end);
    b.emit(Opcode::Halt, 0, 0, 0);
    Ok(Compiled {
        program: b.finish()?,
        columns: bound.columns.clone(),
    })
}

fn page(root: u32) -> Result<i32, Error> {
    i32::try_from(root).map_err(|_| Error::Compile("root page out of range".into()))
}

fn internal() -> Error {
    Error::Compile("internal: no such slot".into())
}

impl Codegen<'_> {
    fn node(&self, slot: usize) -> Result<Slot, Error> {
        self.nodes.get(slot).copied().ok_or_else(internal)
    }

    fn rel(&self, slot: usize) -> Result<Slot, Error> {
        self.rels.get(slot).copied().ok_or_else(internal)
    }

    /// Reads a node or relationship column into `into`.
    fn read(&mut self, source: Source, into: i32) -> Result<(), Error> {
        let (slot, table, at) = match source {
            Source::Node(slot, at) => (self.node(slot)?, &self.graph.node, at),
            Source::Rel(rel, at) => (self.rel(rel)?, &self.graph.edge, at),
        };
        let at_i32 = i32::try_from(at).map_err(|_| internal())?;
        // The INTEGER PRIMARY KEY column is the rowid; the record holds NULL.
        if matches!(source, Source::Node(..)) && column(table, "id") == Some(at) {
            self.b.emit(Opcode::Rowid, slot.cursor, into, 0);
        } else {
            let real = table
                .column_types
                .get(at)
                .is_some_and(|t| matches!(affinity_of(t), Affinity::Real));
            self.b.emit(Opcode::Column, slot.cursor, at_i32, into);
            if real {
                self.b.emit(Opcode::RealAffinity, into, 0, 0);
            }
        }
        Ok(())
    }

    fn literal(&mut self, value: &Literal) -> i32 {
        let r = self.b.register();
        match value {
            Literal::Int(i) => self.b.emit_p4(Opcode::Int64, 0, r, 0, P4::Int(*i)),
            Literal::Real(x) => self.b.emit_p4(Opcode::Real, 0, r, 0, P4::Real(*x)),
            Literal::Text(t) => self.b.emit_p4(Opcode::String8, 0, r, 0, P4::Str(t.clone())),
            Literal::Null => self.b.emit(Opcode::Null, 0, r, 0),
        }
        r
    }

    /// Jumps to `fail` unless every filter holds. A NULL holds nothing.
    fn filters(
        &mut self,
        filters: &[Filter],
        source: impl Fn(usize) -> Source,
        fail: Label,
    ) -> Result<(), Error> {
        for filter in filters {
            let left = self.b.register();
            self.read(source(filter.column), left)?;
            let right = self.literal(&filter.value);
            self.compare(left, filter.op, right, fail);
        }
        Ok(())
    }

    /// Jumps to `fail` unless `left <op> right`.
    fn compare(&mut self, left: i32, op: CompareOp, right: i32, fail: Label) {
        let opcode = match op {
            CompareOp::Eq | CompareOp::Ne => Opcode::Eq,
            CompareOp::Lt => Opcode::Lt,
            CompareOp::Le => Opcode::Le,
            CompareOp::Gt => Opcode::Gt,
            CompareOp::Ge => Opcode::Ge,
        };
        let pass = self.b.label();
        if op == CompareOp::Ne {
            self.b.jump(Opcode::IsNull, left, fail, 0);
            self.b.jump(Opcode::IsNull, right, fail, 0);
            self.b.jump(Opcode::Eq, left, fail, right);
        } else {
            let collation = P4::CollSeq {
                collation: Collation::Binary,
                affinity: 0,
            };
            self.b.jump_p4(opcode, left, pass, right, collation);
            self.b.jump(Opcode::Goto, 0, fail, 0);
        }
        self.b.place(pass);
    }

    /// Puts a returned or sorted value into `into`; a count is the output's.
    fn compute(&mut self, value: Value, into: i32) -> Result<(), Error> {
        let query = self.query;
        match value {
            Value::Column(source) => self.read(source, into)?,
            Value::Sum(sum) => {
                let terms = query.sums.get(sum).ok_or_else(internal)?;
                let mut terms = terms.iter();
                self.read(*terms.next().ok_or_else(internal)?, into)?;
                for &term in terms {
                    let r = self.b.register();
                    self.read(term, r)?;
                    self.b.emit(Opcode::Add, into, r, into);
                }
            }
            Value::Count => {}
        }
        Ok(())
    }

    /// The first node: a seek by id, or a scan.
    fn anchor(&mut self) -> Result<(), Error> {
        let at = self.query.anchor;
        let slot = self.node(at)?;
        let next = self.b.label();
        let top = self.b.label();
        match self.query.anchor_id {
            Some(id) => {
                let r = self.literal(&Literal::Int(id));
                self.b.jump(Opcode::SeekRowid, slot.cursor, next, r);
            }
            None => {
                self.b.jump(Opcode::Rewind, slot.cursor, next, 0);
                self.b.place(top);
            }
        }
        self.b.emit(Opcode::Rowid, slot.cursor, slot.rowid, 0);
        let skip = self.b.label();
        self.node_filters(at, skip)?;
        self.set_bound(at, true);
        self.steps(0)?;
        self.set_bound(at, false);
        self.b.place(skip);
        if self.query.anchor_id.is_none() {
            self.b.jump(Opcode::Next, slot.cursor, top, 0);
        }
        self.b.place(next);
        Ok(())
    }

    fn set_bound(&mut self, slot: usize, value: bool) {
        if let Some(b) = self.bound.get_mut(slot) {
            *b = value;
        }
    }

    fn node_filters(&mut self, slot: usize, fail: Label) -> Result<(), Error> {
        let query = self.query;
        let filters = query.nodes.get(slot).ok_or_else(internal)?;
        self.filters(filters, |c| Source::Node(slot, c), fail)
    }

    /// Step `k` and, inside its loop, everything after it.
    fn steps(&mut self, k: usize) -> Result<(), Error> {
        let query = self.query;
        let Some(step) = query.steps.get(k) else {
            return self.matched();
        };
        match step.direction {
            Direction::Either => {
                self.expand(k, step, Direction::Out, false)?;
                // A self-loop was already matched going out.
                self.expand(k, step, Direction::In, true)
            }
            direction => self.expand(k, step, direction, false),
        }
    }

    fn expand(
        &mut self,
        k: usize,
        step: &Step,
        direction: Direction,
        skip_loops: bool,
    ) -> Result<(), Error> {
        let from = self.node(step.from)?;
        let to = self.node(step.to)?;
        let rel = self.rel(step.rel)?;
        let next = self.b.label();
        let far = self.b.register();
        let edges = self.edges(from.rowid, direction, step.kind.as_deref(), rel, next, far)?;
        if skip_loops {
            self.b.jump(Opcode::Eq, far, next, from.rowid);
        }
        self.b.emit(Opcode::Rowid, rel.cursor, rel.rowid, 0);
        // Cypher matches a relationship at most once in a pattern.
        for earlier in self.query.steps.iter().take(k) {
            let other = self.rel(earlier.rel)?;
            self.b.jump(Opcode::Eq, rel.rowid, next, other.rowid);
        }
        let query = self.query;
        let filters = query.rel_filters.get(step.rel).ok_or_else(internal)?;
        self.filters(filters, |c| Source::Rel(step.rel, c), next)?;
        if self.bound.get(step.to).copied().unwrap_or(false) {
            // The path closes on a node it already holds.
            let same = self.b.label();
            self.b.jump(Opcode::Eq, far, same, to.rowid);
            self.b.jump(Opcode::Goto, 0, next, 0);
            self.b.place(same);
            self.steps(k.saturating_add(1))?;
        } else {
            self.b.jump(Opcode::SeekRowid, to.cursor, next, far);
            self.b.emit(Opcode::Rowid, to.cursor, to.rowid, 0);
            self.node_filters(step.to, next)?;
            self.set_bound(step.to, true);
            self.steps(k.saturating_add(1))?;
            self.set_bound(step.to, false);
        }
        self.close(edges, next);
        Ok(())
    }

    /// Opens a loop over the relationships at node `from`: the cursor of
    /// `rel` on each, and the other end's id in `far`. The caller emits the
    /// body and then [`Self::close`].
    fn edges(
        &mut self,
        from: i32,
        direction: Direction,
        kind: Option<&str>,
        rel: Slot,
        next: Label,
        far: i32,
    ) -> Result<Edges, Error> {
        let (index, far_name) = match direction {
            Direction::In => (self.graph.incoming, "src"),
            _ => (self.graph.outgoing, "dst"),
        };
        let cursor = self.b.cursor();
        let mut open = Instruction::new(Opcode::OpenRead, cursor, page(index.root)?, 0);
        open.p5 = 1;
        self.b.once(open);
        let kind_column = column(&self.graph.edge, "kind").ok_or_else(internal)?;
        let far_column = column(&self.graph.edge, far_name).ok_or_else(internal)?;
        let seek_kind = kind.filter(|_| index.by_kind);
        let len = if seek_kind.is_some() { 2 } else { 1 };
        let first = self.b.registers(len);
        self.b.emit(Opcode::Copy, from, first, 0);
        if let Some(kind) = seek_kind {
            let second = first.saturating_add(1);
            self.b
                .emit_p4(Opcode::String8, 0, second, 0, P4::Str(kind.to_string()));
        }
        let end = self.b.label();
        let top = self.b.label();
        self.b
            .jump_p4(Opcode::SeekIndexGE, cursor, end, first, key(len));
        self.b.place(top);
        self.b
            .jump_p4(Opcode::IdxCompareGT, cursor, end, first, key(len));
        let rowid = self.b.register();
        self.b.emit(Opcode::IdxRowid, cursor, rowid, 0);
        self.b.jump(Opcode::SeekRowid, rel.cursor, next, rowid);
        if let (Some(kind), None) = (kind, seek_kind) {
            let filter = Filter {
                column: kind_column,
                op: CompareOp::Eq,
                value: Literal::Text(kind.to_string()),
            };
            let value = self.b.register();
            let column = i32::try_from(filter.column).map_err(|_| internal())?;
            self.b.emit(Opcode::Column, rel.cursor, column, value);
            let wanted = self.literal(&filter.value);
            let pass = self.b.label();
            self.b.jump(Opcode::Eq, value, pass, wanted);
            self.b.jump(Opcode::Goto, 0, next, 0);
            self.b.place(pass);
        }
        let far_column = i32::try_from(far_column).map_err(|_| internal())?;
        self.b.emit(Opcode::Column, rel.cursor, far_column, far);
        Ok(Edges { cursor, top, end })
    }

    fn close(&mut self, edges: Edges, next: Label) {
        self.b.place(next);
        self.b.jump(Opcode::IdxNext, edges.cursor, edges.top, 0);
        self.b.place(edges.end);
    }

    /// The whole path is bound: test the `WHERE` patterns, then emit a row.
    fn matched(&mut self) -> Result<(), Error> {
        let skip = self.b.label();
        let query = self.query;
        for comparison in &query.comparisons {
            let (left, right) = (self.b.register(), self.b.register());
            self.read(comparison.left, left)?;
            self.read(comparison.right, right)?;
            self.compare(left, comparison.op, right, skip);
        }
        for path in &query.paths {
            self.path_test(path, skip)?;
        }
        self.row()?;
        self.b.place(skip);
        Ok(())
    }

    fn path_test(&mut self, path: &PathTest, fail: Label) -> Result<(), Error> {
        let from = self.node(path.from)?;
        let to = path.to.map(|slot| self.node(slot)).transpose()?;
        let found = self.b.label();
        let directions: &[Direction] = match path.direction {
            Direction::Either => &[Direction::Out, Direction::In],
            Direction::Out => &[Direction::Out],
            Direction::In => &[Direction::In],
        };
        for &direction in directions {
            let rel = Slot {
                cursor: self.b.cursor(),
                rowid: 0,
            };
            let root = page(self.graph.edge.root_page)?;
            self.b
                .once(Instruction::new(Opcode::OpenRead, rel.cursor, root, 0));
            let next = self.b.label();
            let far = self.b.register();
            let edges = self.edges(from.rowid, direction, path.kind.as_deref(), rel, next, far)?;
            match to {
                Some(to) => self.b.jump(Opcode::Eq, far, found, to.rowid),
                None => self.b.jump(Opcode::Goto, 0, found, 0),
            }
            self.close(edges, next);
        }
        if path.negated {
            let pass = self.b.label();
            self.b.jump(Opcode::Goto, 0, pass, 0);
            self.b.place(found);
            self.b.jump(Opcode::Goto, 0, fail, 0);
            self.b.place(pass);
        } else {
            self.b.jump(Opcode::Goto, 0, fail, 0);
            self.b.place(found);
        }
        Ok(())
    }
}

/// An open relationship loop.
struct Edges {
    cursor: i32,
    top: Label,
    end: Label,
}
