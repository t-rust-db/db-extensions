// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! The functions as SQL on the row engine. Expected values follow sqlite3's
//! `ext/misc/uuid.c`, which the sqlite3 shell does not ship.
#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use db_core::engine::row::{CreateOptions, RowEngine};
use db_core::engine::{Cell, Engine};

/// A database file with three rows, removed on drop.
struct Db(PathBuf, RowEngine);

impl Db {
    fn new(name: &str) -> Self {
        uuid::register().unwrap();
        let path = std::env::temp_dir().join(format!("ext-uuid-{name}-{}.db", std::process::id()));
        std::fs::remove_file(&path).ok();
        let mut engine =
            RowEngine::create(&path, CreateOptions::default(), "CREATE TABLE t(x);").unwrap();
        engine
            .run_query("INSERT INTO t VALUES (1), (2), (3)")
            .unwrap();
        Db(path, engine)
    }

    fn column(&mut self, sql: &str) -> Vec<Cell> {
        self.1
            .run_query(sql)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .rows
            .into_iter()
            .map(|mut row| row.remove(0))
            .collect()
    }

    fn one(&mut self, expr: &str) -> String {
        self.column(&format!("SELECT {expr}")).remove(0).to_string()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

const CANONICAL: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

#[test]
fn accepts_the_formats_uuid_c_accepts() {
    let mut db = Db::new("formats");
    for input in [
        CANONICAL,
        "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
        "{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}",
        "a0eebc999c0b4ef8bb6d6bb9bd380a11",
        "a0ee-bc99-9c0b-4ef8-bb6d-6bb9-bd38-0a11",
        "{a0eebc999c0b4ef8bb6d6bb9bd380a11",
    ] {
        assert_eq!(
            db.one(&format!("uuid_str('{input}')")),
            CANONICAL,
            "{input}"
        );
    }
    assert_eq!(
        db.one(&format!("uuid_str(uuid_blob('{CANONICAL}'))")),
        CANONICAL
    );
    assert_eq!(db.one(&format!("length(uuid_blob('{CANONICAL}'))")), "16");
}

#[test]
fn anything_else_is_null() {
    let mut db = Db::new("null");
    for input in [
        "'nope'",
        "''",
        "5",
        "NULL",
        "x'00'",
        "'a0eebc99--9c0b-4ef8-bb6d-6bb9bd380a11'",
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11 '",
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a1'",
    ] {
        for function in ["uuid_str", "uuid_blob", "uuid7_time"] {
            let sql = format!("{function}({input}) IS NULL");
            assert_eq!(db.one(&sql), "1", "{sql}");
        }
    }
}

#[test]
fn generators_give_a_well_formed_id_per_row() {
    let mut db = Db::new("generate");
    for (function, version) in [("uuid", '4'), ("uuid7", '7')] {
        let ids: BTreeSet<String> = db
            .column(&format!("SELECT {function}() FROM t"))
            .iter()
            .map(Cell::to_string)
            .collect();
        assert_eq!(ids.len(), 3, "{function}");
        for id in ids {
            let chars: Vec<char> = id.chars().collect();
            assert_eq!(chars.len(), 36, "{id}");
            assert_eq!(chars[14], version, "{id}");
            assert!("89ab".contains(chars[19]), "{id}");
            assert_eq!(db.one(&format!("uuid_str('{id}')")), id);
        }
    }
}

#[test]
fn uuid7_time_is_the_creation_time() {
    let mut db = Db::new("time");
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    let before = now();
    let made: u128 = db.one("uuid7_time(uuid7())").parse().unwrap();
    assert!(before <= made && made <= now());
    // RFC 9562 appendix A.6.
    assert_eq!(
        db.one("uuid7_time('017F22E2-79B0-7CC3-98C4-DC0C0C07398F')"),
        "1645557742000"
    );
    assert_eq!(db.one(&format!("uuid7_time('{CANONICAL}') IS NULL")), "1");
}
