// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Instructions with symbolic jump targets, and register and cursor
//! numbering.

use db_core::value::Collation;
use db_core::vm::row::{Instruction, Opcode, Program, P4};

use crate::Error;

/// A jump target, placed once.
#[derive(Debug, Clone, Copy)]
pub struct Label(usize);

#[derive(Debug, Clone, Copy)]
enum Operand {
    P1,
    P2,
    P3,
}

#[derive(Debug, Default)]
pub struct Builder {
    /// Runs once, before `body`: cursor opens and initial values.
    prologue: Vec<Instruction>,
    body: Vec<Instruction>,
    labels: Vec<Option<usize>>,
    jumps: Vec<(usize, Operand, Label)>,
    registers: i32,
    cursors: i32,
}

/// Binary collations for a key of `n` values.
pub fn key(n: usize) -> P4 {
    P4::SeekKey(vec![Collation::Binary; n])
}

impl Builder {
    /// `n` consecutive registers, returning the first.
    pub fn registers(&mut self, n: usize) -> i32 {
        let first = self.registers.saturating_add(1);
        self.registers = self
            .registers
            .saturating_add(i32::try_from(n).unwrap_or(i32::MAX));
        first
    }

    pub fn register(&mut self) -> i32 {
        self.registers(1)
    }

    pub fn cursor(&mut self) -> i32 {
        let cursor = self.cursors;
        self.cursors = self.cursors.saturating_add(1);
        cursor
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len().saturating_sub(1))
    }

    /// Puts `label` before the next instruction.
    pub fn place(&mut self, label: Label) {
        if let Some(slot) = self.labels.get_mut(label.0) {
            *slot = Some(self.body.len());
        }
    }

    pub fn once(&mut self, instruction: Instruction) {
        self.prologue.push(instruction);
    }

    pub fn emit(&mut self, opcode: Opcode, p1: i32, p2: i32, p3: i32) {
        self.body.push(Instruction::new(opcode, p1, p2, p3));
    }

    pub fn emit_p4(&mut self, opcode: Opcode, p1: i32, p2: i32, p3: i32, p4: P4) {
        self.body.push(Instruction::with_p4(opcode, p1, p2, p3, p4));
    }

    /// An instruction whose `p2` is `to`.
    pub fn jump(&mut self, opcode: Opcode, p1: i32, to: Label, p3: i32) {
        self.jump_p4(opcode, p1, to, p3, P4::None);
    }

    pub fn jump_p4(&mut self, opcode: Opcode, p1: i32, to: Label, p3: i32, p4: P4) {
        self.jumps.push((self.body.len(), Operand::P2, to));
        self.emit_p4(opcode, p1, 0, p3, p4);
    }

    /// `Jump`: three targets, for the last `Compare` less, equal or greater.
    pub fn branch(&mut self, less: Label, equal: Label, greater: Label) {
        let at = self.body.len();
        self.jumps.push((at, Operand::P1, less));
        self.jumps.push((at, Operand::P2, equal));
        self.jumps.push((at, Operand::P3, greater));
        self.emit(Opcode::Jump, 0, 0, 0);
    }

    pub fn finish(mut self) -> Result<Program, Error> {
        let bad = || Error::Compile("internal: unresolved jump".into());
        let offset = self.prologue.len();
        for (at, operand, label) in self.jumps {
            let target = self
                .labels
                .get(label.0)
                .copied()
                .flatten()
                .ok_or_else(bad)?;
            let target = i32::try_from(target.saturating_add(offset)).map_err(|_| bad())?;
            let instruction = self.body.get_mut(at).ok_or_else(bad)?;
            match operand {
                Operand::P1 => instruction.p1 = target,
                Operand::P2 => instruction.p2 = target,
                Operand::P3 => instruction.p3 = target,
            }
        }
        self.prologue.append(&mut self.body);
        Ok(Program::new(self.prologue))
    }
}
