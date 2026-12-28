// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! What happens to a matched path: counting by group, `DISTINCT`,
//! `ORDER BY` and `LIMIT`.

use db_core::value::Collation;
use db_core::vm::row::{Instruction, Opcode, SortKeyColumn, P4};

use super::bind::{Bound, Value};
use super::builder::{key, Builder, Label};
use super::Codegen;
use crate::Error;

#[derive(Debug, Clone, Copy)]
pub struct Output {
    /// The result row: one register per returned item.
    row: i32,
    width: usize,
    /// The `ORDER BY` sorter, when there is one.
    sorter: Option<i32>,
    distinct: Option<i32>,
    limit: Option<i32>,
    count: i32,
    one: i32,
    /// The grouping sorter, when items are counted per group.
    groups: Option<i32>,
    end: Label,
}

/// Ascending, NULLs last; descending, NULLs first: Cypher sorts null as the
/// largest value.
fn sort_key(descending: impl Iterator<Item = bool>) -> P4 {
    P4::SortKey(
        descending
            .enumerate()
            .map(|(index, descending)| SortKeyColumn {
                index,
                descending,
                collation: Collation::Binary,
                nulls_first: descending,
            })
            .collect(),
    )
}

fn int(n: usize) -> Result<i32, Error> {
    i32::try_from(n).map_err(|_| Error::Compile("too many columns".into()))
}

impl Output {
    pub fn new(
        b: &mut Builder,
        query: &Bound,
        distinct: bool,
        limit: Option<u32>,
        end: Label,
    ) -> Self {
        let width = query.outputs.len();
        let row = b.registers(width);
        let count = b.register();
        let one = b.register();
        b.once(Instruction::new(Opcode::Integer, 0, count, 0));
        b.once(Instruction::new(Opcode::Integer, 1, one, 0));
        let sorter = (!query.sort.is_empty()).then(|| {
            let cursor = b.cursor();
            let keys = sort_key(query.sort.iter().map(|s| s.descending));
            b.once(Instruction::with_p4(Opcode::SorterOpen, cursor, 0, 0, keys));
            cursor
        });
        let distinct = distinct.then(|| {
            let cursor = b.cursor();
            b.once(Instruction::new(Opcode::OpenEphemeral, cursor, 0, 0));
            cursor
        });
        let limit = limit.map(|n| {
            let r = b.register();
            let n = i32::try_from(n).unwrap_or(i32::MAX);
            b.once(Instruction::new(Opcode::Integer, n, r, 0));
            r
        });
        let keys = query.outputs.iter().filter(|v| **v != Value::Count).count();
        let counted = keys < width;
        let groups = (counted && keys > 0).then(|| {
            let cursor = b.cursor();
            let keys = sort_key(std::iter::repeat_n(false, keys));
            b.once(Instruction::with_p4(Opcode::SorterOpen, cursor, 0, 0, keys));
            cursor
        });
        Output {
            row,
            width,
            sorter,
            distinct,
            limit,
            count,
            one,
            groups,
            end,
        }
    }
}

impl Codegen<'_> {
    fn counted(&self) -> bool {
        self.query.outputs.contains(&Value::Count)
    }

    fn columns_of(&mut self, values: &[Value], first: i32) -> Result<(), Error> {
        let mut r = first;
        for value in values {
            if *value != Value::Count {
                self.compute(*value, r)?;
                r = r.saturating_add(1);
            }
        }
        Ok(())
    }

    /// The code for one matched path.
    pub(super) fn row(&mut self) -> Result<(), Error> {
        let out = self.output;
        let query = self.query;
        if let Some(groups) = out.groups {
            let keys = query.outputs.iter().filter(|v| **v != Value::Count).count();
            let first = self.b.registers(keys);
            self.columns_of(&query.outputs, first)?;
            let record = self.b.register();
            self.b.emit(Opcode::MakeRecord, first, int(keys)?, record);
            self.b.emit(Opcode::SorterInsert, groups, record, 0);
        } else if self.counted() {
            self.b.emit(Opcode::Add, out.count, out.one, out.count);
        } else {
            self.columns_of(&query.outputs, out.row)?;
            // A returned sort key is copied, so that `random()` or `uuid7()`
            // sorts by what is returned; the others are read from the path.
            let sort = self.b.registers(query.sort.len());
            let mut r = sort;
            for key in &query.sort {
                match query.outputs.iter().position(|v| *v == key.value) {
                    Some(item) => {
                        let item = out.row.saturating_add(int(item)?);
                        self.b.emit(Opcode::Copy, item, r, 0);
                    }
                    None => self.compute(key.value, r)?,
                }
                r = r.saturating_add(1);
            }
            self.deliver(sort)?;
        }
        Ok(())
    }

    /// `row` is filled and `sort` holds its sort keys: apply `DISTINCT`,
    /// then queue it for sorting or return it.
    fn deliver(&mut self, sort: i32) -> Result<(), Error> {
        let out = self.output;
        let skip = self.b.label();
        if let Some(seen) = out.distinct {
            self.b
                .jump_p4(Opcode::Found, seen, skip, out.row, key(out.width));
            self.b
                .emit_p4(Opcode::IdxInsert, seen, out.row, 0, key(out.width));
        }
        match out.sorter {
            Some(sorter) => {
                let keys = self.query.sort.len();
                let total = keys.saturating_add(out.width);
                let first = self.b.registers(total);
                let mut r = first;
                for k in 0..keys {
                    self.b
                        .emit(Opcode::Copy, sort.saturating_add(int(k)?), r, 0);
                    r = r.saturating_add(1);
                }
                for i in 0..out.width {
                    self.b
                        .emit(Opcode::Copy, out.row.saturating_add(int(i)?), r, 0);
                    r = r.saturating_add(1);
                }
                let record = self.b.register();
                self.b.emit(Opcode::MakeRecord, first, int(total)?, record);
                self.b.emit(Opcode::SorterInsert, sorter, record, 0);
            }
            None => self.result_row()?,
        }
        self.b.place(skip);
        Ok(())
    }

    fn result_row(&mut self) -> Result<(), Error> {
        let out = self.output;
        self.b.emit(Opcode::ResultRow, out.row, int(out.width)?, 0);
        if let Some(limit) = out.limit {
            self.b.jump(Opcode::DecrJumpZero, limit, out.end, 0);
        }
        Ok(())
    }

    /// One group, or the single total: the keys at `keys` and the count.
    fn group_row(&mut self, keys: i32) -> Result<(), Error> {
        let out = self.output;
        let query = self.query;
        let (mut from, mut into) = (keys, out.row);
        for value in &query.outputs {
            if *value == Value::Count {
                self.b.emit(Opcode::Copy, out.count, into, 0);
            } else {
                self.b.emit(Opcode::Copy, from, into, 0);
                from = from.saturating_add(1);
            }
            into = into.saturating_add(1);
        }
        // Every sort key of a counting query is one of the returned items.
        let sort = self.b.registers(query.sort.len());
        let mut r = sort;
        for key in &query.sort {
            let item = query.outputs.iter().position(|v| *v == key.value);
            if let Some(item) = item {
                self.b
                    .emit(Opcode::Copy, out.row.saturating_add(int(item)?), r, 0);
            }
            r = r.saturating_add(1);
        }
        self.deliver(sort)
    }

    /// Walks the grouping sorter, counting runs of equal keys.
    fn group(&mut self, groups: i32) -> Result<(), Error> {
        let out = self.output;
        let n = self
            .query
            .outputs
            .iter()
            .filter(|v| **v != Value::Count)
            .count();
        let current = self.b.registers(n);
        let previous = self.b.registers(n);
        let (record, pseudo) = (self.b.register(), self.b.cursor());
        let have = self.b.register();
        let zero = self.b.register();
        self.b.emit(Opcode::Integer, 0, have, 0);
        self.b.emit(Opcode::Integer, 0, zero, 0);
        let done = self.b.label();
        let top = self.b.label();
        let fresh = self.b.label();
        let same = self.b.label();
        let changed = self.b.label();
        self.b.jump(Opcode::SorterSort, groups, done, 0);
        self.b.place(top);
        self.b.emit(Opcode::SorterData, groups, record, 0);
        self.b.emit(Opcode::OpenPseudo, pseudo, record, 0);
        for i in 0..n {
            let r = current.saturating_add(int(i)?);
            self.b.emit(Opcode::Column, pseudo, int(i)?, r);
        }
        self.b.jump(Opcode::Eq, have, fresh, zero);
        self.b
            .emit_p4(Opcode::Compare, current, previous, int(n)?, key(n));
        self.b.branch(changed, same, changed);
        self.b.place(changed);
        self.group_row(previous)?;
        self.b.place(fresh);
        for i in 0..n {
            let i = int(i)?;
            let (from, to) = (current.saturating_add(i), previous.saturating_add(i));
            self.b.emit(Opcode::Copy, from, to, 0);
        }
        self.b.emit(Opcode::Integer, 0, out.count, 0);
        self.b.emit(Opcode::Integer, 1, have, 0);
        self.b.place(same);
        self.b.emit(Opcode::Add, out.count, out.one, out.count);
        self.b.jump(Opcode::SorterNext, groups, top, 0);
        self.group_row(previous)?;
        self.b.place(done);
        Ok(())
    }

    /// Everything after the search: groups or the total, then the sorted rows.
    pub(super) fn finish_output(&mut self) -> Result<(), Error> {
        let out = self.output;
        if let Some(groups) = out.groups {
            self.group(groups)?;
        } else if self.counted() {
            let none = self.b.register();
            self.group_row(none)?;
        }
        let Some(sorter) = out.sorter else {
            return Ok(());
        };
        let keys = self.query.sort.len();
        let (record, pseudo) = (self.b.register(), self.b.cursor());
        let top = self.b.label();
        self.b.jump(Opcode::SorterSort, sorter, out.end, 0);
        self.b.place(top);
        self.b.emit(Opcode::SorterData, sorter, record, 0);
        self.b.emit(Opcode::OpenPseudo, pseudo, record, 0);
        for i in 0..out.width {
            let r = out.row.saturating_add(int(i)?);
            self.b
                .emit(Opcode::Column, pseudo, int(keys.saturating_add(i))?, r);
        }
        self.result_row()?;
        self.b.jump(Opcode::SorterNext, sorter, top, 0);
        Ok(())
    }
}
