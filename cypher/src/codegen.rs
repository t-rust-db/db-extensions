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
use crate::schema::{column, EdgeIndex, Graph};
use crate::{Compiled, Error};

use bind::{Bound, Filter, PathTest, Source, Step, Term, Value};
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
    /// The relationships read from an index entry: its cursor and the `edge`
    /// column at each key position.
    covering: Vec<Option<(i32, Vec<Option<usize>>)>>,
    output: Output,
    /// Whether the anchor is read from the first hop's index entries, not
    /// found in `node`.
    anchor_from_edges: bool,
    /// Whether that walk has been opened, for the direction being expanded.
    walked: bool,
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
        covering: vec![None; bound.rels],
        output,
        b,
        anchor_from_edges: false,
        walked: false,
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
        let mut cursor = slot.cursor;
        let mut at_i32 = i32::try_from(at).map_err(|_| internal())?;
        if let Source::Rel(rel, _) = source {
            if let Some(Some((index, columns))) = self.covering.get(rel) {
                let position = columns.iter().position(|c| *c == Some(at));
                cursor = *index;
                at_i32 = i32::try_from(position.ok_or_else(internal)?).map_err(|_| internal())?;
            }
        }
        // The INTEGER PRIMARY KEY column is the rowid; the record holds NULL.
        if matches!(source, Source::Node(..)) && column(table, "id") == Some(at) {
            self.b.emit(Opcode::Copy, slot.rowid, into, 0);
        } else {
            let real = table
                .column_types
                .get(at)
                .is_some_and(|t| matches!(affinity_of(t), Affinity::Real));
            self.b.emit(Opcode::Column, cursor, at_i32, into);
            if real {
                self.b.emit(Opcode::RealAffinity, into, 0, 0);
            }
        }
        Ok(())
    }

    fn literal(&mut self, value: &Literal) -> i32 {
        let r = self.b.register();
        self.literal_into(value, r);
        r
    }

    fn literal_into(&mut self, value: &Literal, r: i32) {
        match value {
            Literal::Int(i) => self.b.emit_p4(Opcode::Int64, 0, r, 0, P4::Int(*i)),
            Literal::Real(x) => self.b.emit_p4(Opcode::Real, 0, r, 0, P4::Real(*x)),
            Literal::Text(t) => self.b.emit_p4(Opcode::String8, 0, r, 0, P4::Str(t.clone())),
            Literal::Null => self.b.emit(Opcode::Null, 0, r, 0),
        }
    }

    /// Puts a call, or an argument of one, into `into`.
    fn term(&mut self, term: &Term, into: i32) -> Result<(), Error> {
        match term {
            Term::Column(source) => self.read(*source, into)?,
            Term::Literal(value) => self.literal_into(value, into),
            Term::Call(name, args) => {
                // The arguments sit in consecutive registers.
                let first = self.b.registers(args.len().max(1));
                let mut r = first;
                for arg in args {
                    self.term(arg, r)?;
                    r = r.saturating_add(1);
                }
                let call = P4::Str(format!("{name}({})", args.len()));
                self.b.emit_p4(Opcode::Function, 0, first, into, call);
            }
        }
        Ok(())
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
            Value::Call(call) => self.term(query.calls.get(call).ok_or_else(internal)?, into)?,
            Value::Count => {}
        }
        Ok(())
    }

    /// The first node: a seek by id or a unique property, or a scan.
    fn anchor(&mut self) -> Result<(), Error> {
        let query = self.query;
        let at = query.anchor;
        let slot = self.node(at)?;
        let next = self.b.label();
        let top = self.b.label();
        if self.anchor_from_edges() {
            self.anchor_from_edges = true;
            self.set_bound(at, true);
            self.steps(0)?;
            self.set_bound(at, false);
            self.b.place(next);
            return Ok(());
        }
        if let Some(id) = query.anchor_id {
            let r = self.literal(&Literal::Int(id));
            self.b.jump(Opcode::SeekRowid, slot.cursor, next, r);
        } else if let Some((root, value)) = &query.anchor_key {
            // At most one entry matches; the node filters test it again.
            let index = self.b.cursor();
            let mut open = Instruction::new(Opcode::OpenRead, index, page(*root)?, 0);
            open.p5 = 1;
            self.b.once(open);
            let wanted = self.literal(value);
            self.b
                .jump_p4(Opcode::SeekIndexGE, index, next, wanted, key(1));
            self.b
                .jump_p4(Opcode::IdxCompareGT, index, next, wanted, key(1));
            let rowid = self.b.register();
            self.b.emit(Opcode::IdxRowid, index, rowid, 0);
            self.b.jump(Opcode::SeekRowid, slot.cursor, next, rowid);
        } else {
            self.b.jump(Opcode::Rewind, slot.cursor, next, 0);
            self.b.place(top);
        }
        self.b.emit(Opcode::Rowid, slot.cursor, slot.rowid, 0);
        let skip = self.b.label();
        self.node_filters(at, skip)?;
        self.set_bound(at, true);
        self.comparisons(0, skip)?;
        self.steps(0)?;
        self.set_bound(at, false);
        self.b.place(skip);
        if query.anchor_id.is_none() && query.anchor_key.is_none() {
            self.b.jump(Opcode::Next, slot.cursor, top, 0);
        }
        self.b.place(next);
        Ok(())
    }

    /// How many steps must have run before `source` can be read.
    fn depth(&self, source: Source) -> usize {
        let steps = &self.query.steps;
        let found = match source {
            Source::Node(slot, _) if slot == self.query.anchor => return 0,
            Source::Node(slot, _) => steps.iter().position(|s| s.to == slot),
            Source::Rel(rel, _) => steps.iter().position(|s| s.rel == rel),
        };
        found.map_or(steps.len(), |k| k.saturating_add(1))
    }

    /// How many steps must have run before `term` can be computed.
    fn term_depth(&self, term: &Term) -> usize {
        match term {
            Term::Column(source) => self.depth(*source),
            Term::Literal(_) => 0,
            Term::Call(_, args) => args.iter().map(|a| self.term_depth(a)).max().unwrap_or(0),
        }
    }

    /// Jumps to `fail` unless the comparisons that become testable after
    /// `depth` steps hold.
    fn comparisons(&mut self, depth: usize, fail: Label) -> Result<(), Error> {
        let query = self.query;
        for comparison in &query.comparisons {
            if self
                .depth(comparison.left)
                .max(self.depth(comparison.right))
                != depth
            {
                continue;
            }
            let (left, right) = (self.b.register(), self.b.register());
            self.read(comparison.left, left)?;
            self.read(comparison.right, right)?;
            self.compare(left, comparison.op, right, fail);
        }
        for test in &query.tests {
            if self
                .term_depth(&test.left)
                .max(self.term_depth(&test.right))
                != depth
            {
                continue;
            }
            let (left, right) = (self.b.register(), self.b.register());
            self.term(&test.left, left)?;
            self.term(&test.right, right)?;
            self.compare(left, test.op, right, fail);
        }
        Ok(())
    }

    /// Whether every place the query reads satisfies `ok`, filters aside.
    fn all_reads(&self, ok: impl Fn(&Source) -> bool) -> bool {
        let query = self.query;
        let value = |value: &Value| match value {
            Value::Column(source) => ok(source),
            Value::Sum(sum) => query.sums.get(*sum).is_some_and(|t| t.iter().all(&ok)),
            Value::Call(call) => query
                .calls
                .get(*call)
                .is_some_and(|t| t.all(&|source| ok(&source))),
            Value::Count => true,
        };
        let term = |term: &Term| term.all(&|source| ok(&source));
        query
            .comparisons
            .iter()
            .all(|c| ok(&c.left) && ok(&c.right))
            && query.tests.iter().all(|t| term(&t.left) && term(&t.right))
            && query.outputs.iter().all(value)
            && query.sort.iter().all(|s| value(&s.value))
    }

    /// Whether `index` holds every `edge` column the query reads of `rel`.
    fn covers(&self, index: &EdgeIndex, rel: usize) -> bool {
        let has = |at: usize| index.columns.contains(&Some(at));
        self.query
            .rel_filters
            .get(rel)
            .is_some_and(|f| f.iter().all(|f| has(f.column)))
            && self.all_reads(|source| match *source {
                Source::Rel(r, at) if r == rel => has(at),
                _ => true,
            })
    }

    /// Whether all the query needs of the node in `slot` is its id, which the
    /// relationship leading there already holds. Whether the node exists is
    /// then tested once, on a whole match. Only where `edge` declares both
    /// ends as integers: another type need not compare as a node id does.
    fn id_only(&self, slot: usize) -> bool {
        let edge = &self.graph.edge;
        let integer = |name| {
            column(edge, name)
                .and_then(|at| edge.column_types.get(at))
                .is_some_and(|t| matches!(affinity_of(t), Affinity::Integer))
        };
        let id = column(&self.graph.node, "id");
        integer("src")
            && integer("dst")
            && self.query.nodes.get(slot).is_some_and(Vec::is_empty)
            && self.all_reads(|source| match *source {
                Source::Node(s, at) if s == slot => Some(at) == id,
                _ => true,
            })
    }

    /// Whether one walk of the first hop's index finds every anchor, saving a
    /// scan of `node` and a seek per node. An undirected hop walks both
    /// indexes, which meets the anchors in another order, so only a counting
    /// query, whose rows are grouped, may do it.
    fn anchor_from_edges(&self) -> bool {
        let query = self.query;
        query.anchor_id.is_none()
            && query.anchor_key.is_none()
            && self.id_only(query.anchor)
            && query
                .steps
                .first()
                .is_some_and(|s| {
                    s.from == query.anchor
                        && (s.direction != Direction::Either
                            || query.outputs.contains(&Value::Count))
                })
            // Nothing is tested on the anchor alone.
            && query
                .comparisons
                .iter()
                .all(|c| self.depth(c.left).max(self.depth(c.right)) != 0)
            && query
                .tests
                .iter()
                .all(|t| self.term_depth(&t.left).max(self.term_depth(&t.right)) != 0)
    }

    /// Jumps to `fail` unless the nodes taken from `edge` alone exist.
    fn exist(&mut self, fail: Label) -> Result<(), Error> {
        let query = self.query;
        for slot in 0..query.nodes.len() {
            let taken = if slot == query.anchor {
                self.anchor_from_edges
            } else {
                query.steps.iter().any(|s| s.to == slot) && self.id_only(slot)
            };
            if taken {
                let node = self.node(slot)?;
                self.b
                    .jump(Opcode::SeekRowid, node.cursor, fail, node.rowid);
            }
        }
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
                // The first hop's second loop walks its whole index too.
                if k == 0 {
                    self.walked = false;
                }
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
        let index = self.index(direction);
        let covered = self.covers(&index, step.rel);
        let kind = step.kind.as_deref();
        // The edge loop reads `kind` itself when the seek does not fix it.
        let kind_known = kind.is_none()
            || index.by_kind
            || column(&self.graph.edge, "kind").is_some_and(|k| index.columns.contains(&Some(k)));
        let far_name = if direction == Direction::In {
            "src"
        } else {
            "dst"
        };
        let covered = covered
            && kind_known
            && column(&self.graph.edge, far_name).is_some_and(|c| index.columns.contains(&Some(c)));
        let edges = self.edges(
            from.rowid,
            direction,
            kind,
            (!covered).then_some(rel),
            next,
            far,
        )?;
        if let Some(slot) = self.covering.get_mut(step.rel) {
            *slot = covered.then(|| (edges.cursor, index.columns.clone()));
        }
        if skip_loops {
            self.b.jump(Opcode::Eq, far, next, from.rowid);
        }
        self.b.emit(Opcode::Copy, edges.rowid, rel.rowid, 0);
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
            self.comparisons(k.saturating_add(1), next)?;
            self.steps(k.saturating_add(1))?;
        } else {
            if self.id_only(step.to) {
                // Whether the node exists is tested once, on a whole match.
                self.b.emit(Opcode::Copy, far, to.rowid, 0);
            } else {
                self.b.jump(Opcode::SeekRowid, to.cursor, next, far);
                self.b.emit(Opcode::Rowid, to.cursor, to.rowid, 0);
            }
            self.node_filters(step.to, next)?;
            self.set_bound(step.to, true);
            self.comparisons(k.saturating_add(1), next)?;
            self.steps(k.saturating_add(1))?;
            self.set_bound(step.to, false);
        }
        self.close(edges, next);
        Ok(())
    }

    /// The index a relationship loop in `direction` walks.
    fn index(&self, direction: Direction) -> EdgeIndex {
        match direction {
            Direction::In => self.graph.incoming.clone(),
            _ => self.graph.outgoing.clone(),
        }
    }

    /// Opens a loop over the relationships at node `from`, leaving the other
    /// end's id in `far`. With `rel`, its cursor is positioned on each row of
    /// `edge`; without, everything comes from the index entry. The caller
    /// emits the body and then [`Self::close`].
    fn edges(
        &mut self,
        from: i32,
        direction: Direction,
        kind: Option<&str>,
        rel: Option<Slot>,
        next: Label,
        far: i32,
    ) -> Result<Edges, Error> {
        let index = self.index(direction);
        let far_name = match direction {
            Direction::In => "src",
            _ => "dst",
        };
        let cursor = self.b.cursor();
        let mut open = Instruction::new(Opcode::OpenRead, cursor, page(index.root)?, 0);
        open.p5 = 1;
        self.b.once(open);
        let kind_column = column(&self.graph.edge, "kind").ok_or_else(internal)?;
        let far_column = column(&self.graph.edge, far_name).ok_or_else(internal)?;
        // The first hop from an unfound anchor walks the whole index, its
        // leading column naming the anchor.
        let walk = (self.anchor_from_edges && !self.walked).then_some(from);
        self.walked |= walk.is_some();
        let seek_kind = kind.filter(|_| index.by_kind && walk.is_none());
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
        if let Some(anchor) = walk {
            self.b.jump(Opcode::Rewind, cursor, end, 0);
            self.b.place(top);
            self.b.emit(Opcode::Column, cursor, 0, anchor);
        } else {
            self.b
                .jump_p4(Opcode::SeekIndexGE, cursor, end, first, key(len));
            self.b.place(top);
            self.b
                .jump_p4(Opcode::IdxCompareGT, cursor, end, first, key(len));
        }
        let rowid = self.b.register();
        self.b.emit(Opcode::IdxRowid, cursor, rowid, 0);
        // Reads an `edge` column from the row, or else from the index entry.
        let at = |wanted: usize| -> Result<(i32, i32), Error> {
            let (source, position) = match rel {
                Some(rel) => (rel.cursor, Some(wanted)),
                None => (
                    cursor,
                    index.columns.iter().position(|c| *c == Some(wanted)),
                ),
            };
            let position = position.and_then(|p| i32::try_from(p).ok());
            Ok((source, position.ok_or_else(internal)?))
        };
        if let Some(rel) = rel {
            self.b.jump(Opcode::SeekRowid, rel.cursor, next, rowid);
        }
        if let (Some(kind), None) = (kind, seek_kind) {
            let filter = Filter {
                column: kind_column,
                op: CompareOp::Eq,
                value: Literal::Text(kind.to_string()),
            };
            let value = self.b.register();
            let (source, position) = at(filter.column)?;
            self.b.emit(Opcode::Column, source, position, value);
            let wanted = self.literal(&filter.value);
            let pass = self.b.label();
            self.b.jump(Opcode::Eq, value, pass, wanted);
            self.b.jump(Opcode::Goto, 0, next, 0);
            self.b.place(pass);
        }
        let (source, position) = at(far_column)?;
        self.b.emit(Opcode::Column, source, position, far);
        Ok(Edges {
            cursor,
            rowid,
            top,
            end,
        })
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
        self.exist(skip)?;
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
            let index = self.index(direction);
            let needs = |name| {
                column(&self.graph.edge, name).is_some_and(|c| index.columns.contains(&Some(c)))
            };
            let covered = (path.kind.is_none() || index.by_kind || needs("kind"))
                && needs(if direction == Direction::In {
                    "src"
                } else {
                    "dst"
                });
            let rel = if covered {
                None
            } else {
                let rel = Slot {
                    cursor: self.b.cursor(),
                    rowid: 0,
                };
                let root = page(self.graph.edge.root_page)?;
                self.b
                    .once(Instruction::new(Opcode::OpenRead, rel.cursor, root, 0));
                Some(rel)
            };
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
    /// Holds the `edge` rowid of the current entry.
    rowid: i32,
    top: Label,
    end: Label,
}
