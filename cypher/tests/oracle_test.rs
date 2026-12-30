// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Each Cypher query returns what sqlite3 returns for its SQL twin on the
//! same file, on both edge layouts: the crate's own and one with plain
//! single-column indexing. Needs `sqlite3` on `PATH`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "test code fails fast"
)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use cypher::{compile, run, Error, SCHEMA};
use db_core::engine::row::RowEngine;
use db_core::engine::{Cell, Engine};
use db_core::vm::row::Opcode;

const OTHER_LAYOUT: &str = "\
CREATE TABLE node(id INTEGER PRIMARY KEY, label TEXT NOT NULL, name TEXT NOT NULL UNIQUE);
CREATE TABLE edge(src INTEGER NOT NULL, dst INTEGER NOT NULL, kind TEXT NOT NULL,
    weight INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(src, dst, kind));
CREATE INDEX edge_dst ON edge(dst);
";

const SEED: &str = include_str!("fixtures/seed.sql");

fn sqlite3(db: &Path, sql: &str) -> String {
    let mut child = Command::new("sqlite3")
        .args(["-batch", "-bail"])
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("sqlite3 on PATH");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(sql.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A database file made by sqlite3, removed on drop.
struct Db(PathBuf);

impl Db {
    fn new(schema: &str, data: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cypher-{}-{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::remove_file(&path).ok();
        sqlite3(&path, &format!("{schema}\n{data}"));
        Db(path)
    }

    fn open(&self) -> RowEngine {
        RowEngine::open(&self.0).unwrap()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// Rows as sqlite3's list mode prints them.
fn listed(rows: &[Vec<Cell>]) -> String {
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .map(|cell| match cell {
                    Cell::Int(i) => i.to_string(),
                    Cell::Real(r) => format!("{r:?}"),
                    Cell::Text(t) => t.to_string(),
                    Cell::Null => String::new(),
                    other => format!("{other:?}"),
                })
                .collect();
            format!("{}\n", cells.join("|"))
        })
        .collect()
}

fn assert_twins(db: &Db, cypher: &str, sql: &str) {
    let engine = db.open();
    let got = run(&engine, cypher).unwrap_or_else(|e| panic!("{cypher}: {e}"));
    let want = sqlite3(&db.0, sql);
    // Two empty results agree about nothing; an empty one must be meant.
    assert_eq!(want.is_empty(), sql.ends_with("WHERE 0;"), "vacuous: {sql}");
    assert_eq!(listed(&got.rows), want, "{cypher}");
}

fn on_both_layouts(queries: &[(&str, &str)]) {
    for schema in [SCHEMA, OTHER_LAYOUT] {
        let db = Db::new(schema, SEED);
        for (cypher, sql) in queries {
            assert_twins(&db, cypher, sql);
        }
    }
}

#[test]
fn q1_outgoing_neighbours() {
    on_both_layouts(&[(
        "MATCH (a {id: 30})-[e]->(n) RETURN type(e), n.name ORDER BY type(e), n.name",
        "SELECT e.kind, n.name FROM edge e JOIN node n ON n.id = e.dst
         WHERE e.src = 30 ORDER BY 1, 2;",
    )]);
}

#[test]
fn q2_incoming_neighbours() {
    on_both_layouts(&[(
        "MATCH (n)-[e]->(a {id: 30}) RETURN type(e), n.name ORDER BY type(e), n.name",
        "SELECT e.kind, n.name FROM edge e JOIN node n ON n.id = e.src
         WHERE e.dst = 30 ORDER BY 1, 2;",
    )]);
}

#[test]
fn q3_either_direction() {
    on_both_layouts(&[(
        "MATCH ({id: 33})--(n) RETURN DISTINCT n.id ORDER BY n.id",
        "SELECT dst FROM edge WHERE src = 33 UNION SELECT src FROM edge WHERE dst = 33
         ORDER BY 1;",
    )]);
}

#[test]
fn q4_hubs() {
    on_both_layouts(&[(
        "MATCH (n)-[e]-() RETURN n.id, count(e) AS degree ORDER BY degree DESC, n.id LIMIT 10",
        "SELECT id, COUNT(*) AS degree FROM
         (SELECT src AS id FROM edge UNION ALL SELECT dst FROM edge)
         GROUP BY id ORDER BY degree DESC, id LIMIT 10;",
    )]);
}

#[test]
fn q5_two_hops() {
    on_both_layouts(&[(
        "MATCH (a {id: 10})-->()-->(n) WHERE NOT (a)-->(n) RETURN DISTINCT n.id ORDER BY n.id",
        "SELECT DISTINCT b.dst FROM edge a JOIN edge b ON b.src = a.dst
         WHERE a.src = 10 AND b.dst NOT IN (SELECT dst FROM edge WHERE src = 10) ORDER BY 1;",
    )]);
}

#[test]
fn q6_three_hop_paths() {
    on_both_layouts(&[(
        "MATCH (a {id: 5})-[x]->(b)-[y]->(c)-[z]->(d)
         RETURN a.id, b.id, c.id, d.id, x.weight + y.weight + z.weight AS total
         ORDER BY a.id, b.id, c.id, d.id, total",
        "SELECT a.src, a.dst, b.dst, c.dst, a.weight + b.weight + c.weight FROM edge a
         JOIN edge b ON b.src = a.dst JOIN edge c ON c.src = b.dst
         WHERE a.src = 5 ORDER BY 1, 2, 3, 4, 5;",
    )]);
}

#[test]
fn q7_triangles() {
    on_both_layouts(&[(
        "MATCH (a)-->(b)-->(c)-->(a) WHERE a.id < b.id AND a.id < c.id
         RETURN a.id, b.id, c.id ORDER BY a.id, b.id, c.id",
        "SELECT a.src, a.dst, b.dst FROM edge a JOIN edge b ON b.src = a.dst
         JOIN edge c ON c.src = b.dst AND c.dst = a.src
         WHERE a.src < a.dst AND a.src < b.dst ORDER BY 1, 2, 3;",
    )]);
}

#[test]
fn an_edge_to_a_missing_node_matches_nothing() {
    let db = Db::new(
        SCHEMA,
        "INSERT INTO node VALUES (2, 'a', 'x');
         INSERT INTO edge(src, dst, kind) VALUES (2, 99, 'k'), (1, 2, 'k');",
    );
    for cypher in [
        "MATCH (a)-->(b) RETURN a.id, b.id",
        "MATCH (a)-->(b) WHERE a.id < b.id RETURN a.id, b.id",
        "MATCH (a)<--(b) WHERE a.id > b.id RETURN a.id, b.id",
    ] {
        assert_twins(&db, cypher, "SELECT 1 WHERE 0;");
    }
}

/// A node of which only the id is read is looked up late, or read from `edge`
/// alone: it must still have to exist, wherever it sits in the path.
#[test]
fn a_missing_node_matches_nowhere_in_a_path() {
    let db = Db::new(
        SCHEMA,
        "INSERT INTO node VALUES (1, 'u', 'a'), (2, 'u', 'b'), (3, 'u', 'c'), (4, 'u', 'd');
         INSERT INTO edge(src, dst, kind) VALUES (1, 2, 'k'), (2, 3, 'k'), (3, 1, 'k'),
             (4, 3, 'k'), (1, 99, 'k'), (99, 2, 'k'), (99, 1, 'k'), (2, 99, 'k'), (98, 2, 'k');",
    );
    let real = "FROM edge a JOIN node x ON x.id = a.src JOIN node y ON y.id = a.dst";
    assert_twins(
        &db,
        "MATCH (a)-->(b) RETURN a.id, b.id ORDER BY a.id, b.id",
        &format!("SELECT a.src, a.dst {real} ORDER BY 1, 2;"),
    );
    assert_twins(
        &db,
        "MATCH (a)<-[:k]-(b) RETURN count(*)",
        &format!("SELECT count(*) {real};"),
    );
    assert_twins(
        &db,
        "MATCH (a)-->(b)-->(c)-->(a) RETURN a.id, b.id, c.id ORDER BY a.id, b.id, c.id",
        "SELECT a.src, b.src, c.src FROM edge a JOIN edge b ON b.src = a.dst
         JOIN edge c ON c.src = b.dst AND c.dst = a.src
         WHERE a.src < 90 AND b.src < 90 AND c.src < 90 ORDER BY 1, 2, 3;",
    );
}

/// An aggregate counts every relationship of a node with many.
#[test]
fn a_count_over_many_relationships() {
    let db = Db::new(
        SCHEMA,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
         INSERT INTO node SELECT i, 'u', 'n' || i FROM n;
         INSERT INTO edge(src, dst, kind) SELECT 1, id, 'k' FROM node;
         INSERT INTO edge(src, dst, kind) VALUES (1, 999, 'k');",
    );
    assert_twins(
        &db,
        "MATCH (a)-->(b) RETURN a.id, count(*)",
        "SELECT 1, 500;",
    );
}

/// Where `edge` does not declare its ends as integers, a value that only looks
/// like a node id is not one, and every node is looked up as it is reached.
#[test]
fn untyped_ends_are_looked_up() {
    let db = Db::new(
        "CREATE TABLE node(id INTEGER PRIMARY KEY, label TEXT NOT NULL);
         CREATE TABLE edge(src, dst, kind TEXT NOT NULL);
         CREATE INDEX edge_out ON edge(src, dst);
         CREATE INDEX edge_in ON edge(dst, src);",
        "INSERT INTO node VALUES (1, 'u'), (2, 'u');
         INSERT INTO edge VALUES (1, 2, 'k'), ('1', 2, 'k'), (NULL, 2, 'k');",
    );
    assert_twins(&db, "MATCH (a)-->(b) RETURN a.id, b.id", "SELECT 1, 2;");
}

/// One walk of the edge index finds the anchors, and a node of which only the
/// id is read is looked up once, after the comparisons.
#[test]
fn an_id_only_node_costs_no_early_lookup() {
    let db = Db::new(SCHEMA, "");
    let program = compile(
        &db.open(),
        "MATCH (a)-->(t)<--(b) WHERE a.id < b.id RETURN a.id, b.id, t.id",
    )
    .unwrap()
    .program;
    let at = |opcode| {
        program
            .instructions
            .iter()
            .enumerate()
            .filter(|(_, i)| i.opcode == opcode)
            .map(|(at, _)| at)
            .collect::<Vec<_>>()
    };
    let lookups = at(Opcode::SeekRowid);
    assert_eq!(at(Opcode::Rewind).len(), 1);
    assert_eq!(lookups.len(), 3);
    assert!(at(Opcode::Lt)
        .iter()
        .all(|lt| lookups.first().is_some_and(|first| lt < first)));
}

#[test]
fn q8_common_neighbours() {
    on_both_layouts(&[(
        "MATCH (a)-->(t)<--(b) WHERE a.id < b.id
         RETURN a.id, b.id, t.id ORDER BY a.id, b.id, t.id",
        "SELECT a.src, b.src, a.dst FROM edge a JOIN edge b ON b.dst = a.dst AND a.src < b.src
         ORDER BY 1, 2, 3;",
    )]);
}

#[test]
fn q9_label_pattern() {
    on_both_layouts(&[(
        "MATCH (u:user)-[e]->(s:service) RETURN u.name, s.name, type(e)
         ORDER BY u.id, s.id, type(e)",
        "SELECT u.name, s.name, e.kind FROM edge e
         JOIN node u ON u.id = e.src JOIN node s ON s.id = e.dst
         WHERE u.label = 'user' AND s.label = 'service' ORDER BY u.id, s.id, e.kind;",
    )]);
}

#[test]
fn q10_leaves_and_unnamed_ends() {
    on_both_layouts(&[
        (
            "MATCH (n) WHERE NOT (n)-->() RETURN n.id, n.name ORDER BY n.id",
            "SELECT id, name FROM node n
             WHERE NOT EXISTS (SELECT 1 FROM edge e WHERE e.src = n.id) ORDER BY id;",
        ),
        (
            "MATCH (n) WHERE NOT ()-[:skip]->(n) RETURN n.id ORDER BY n.id",
            "SELECT id FROM node WHERE id NOT IN (SELECT dst FROM edge WHERE kind = 'skip')
             ORDER BY id;",
        ),
        (
            "MATCH (n) WHERE (n)-[:loop]-() RETURN n.id ORDER BY n.id",
            "SELECT src FROM edge WHERE kind = 'loop' UNION
             SELECT dst FROM edge WHERE kind = 'loop' ORDER BY 1;",
        ),
    ]);
}

#[test]
fn sums_and_property_comparisons_with_nulls() {
    let db = Db::new(
        SCHEMA,
        "ALTER TABLE node ADD COLUMN cores INTEGER;
         INSERT INTO node VALUES (1, 'host', 'a', 8), (2, 'host', 'b', NULL), (3, 'host', 'c', 4);
         INSERT INTO edge VALUES (1, 2, 'link', 1), (1, 3, 'link', 2);",
    );
    for (cypher, sql) in [
        (
            "MATCH (x)-[l]->(y) RETURN y.id, x.cores + y.cores + l.weight ORDER BY y.id",
            "SELECT e.dst, x.cores + y.cores + e.weight FROM edge e
             JOIN node x ON x.id = e.src JOIN node y ON y.id = e.dst ORDER BY 1;",
        ),
        (
            "MATCH (x)-->(y) WHERE x.cores <> y.cores RETURN y.id",
            "SELECT 3;",
        ),
        (
            "MATCH (x)-[l]->(y) RETURN x.id + l.weight AS k, count(*) ORDER BY k",
            "SELECT src + weight, COUNT(*) FROM edge GROUP BY 1 ORDER BY 1;",
        ),
    ] {
        assert_twins(&db, cypher, sql);
    }
}

#[test]
fn types_labels_and_comparisons() {
    on_both_layouts(&[
        (
            "MATCH (a {name: 'n10'})-[:skip]->(n) RETURN n.id",
            "SELECT e.dst FROM edge e JOIN node a ON a.id = e.src
             WHERE a.name = 'n10' AND e.kind = 'skip';",
        ),
        (
            "MATCH (n)<-[:skip]-(a {id: 10}) RETURN n.id",
            "SELECT dst FROM edge WHERE src = 10 AND kind = 'skip';",
        ),
        (
            "MATCH (h:host)-[e]->(u:service) WHERE h.id < 40 AND e.weight >= 2 AND e.kind <> 'skip'
             RETURN h.name, u.name, e.weight ORDER BY h.id DESC, u.id",
            "SELECT h.name, u.name, e.weight FROM edge e
             JOIN node h ON h.id = e.src JOIN node u ON u.id = e.dst
             WHERE h.label = 'host' AND u.label = 'service' AND h.id < 40 AND e.weight >= 2
             AND e.kind <> 'skip' ORDER BY h.id DESC, u.id;",
        ),
        (
            "MATCH (a)-[:ring]->(b)-[:chord]->(c) WHERE a.id > 110
             RETURN a.id, b.id, c.id ORDER BY a.id, c.id",
            "SELECT x.src, x.dst, y.dst FROM edge x JOIN edge y ON y.src = x.dst
             WHERE x.kind = 'ring' AND y.kind = 'chord' AND x.src > 110 ORDER BY 1, 3;",
        ),
    ]);
}

#[test]
fn counting_and_limits() {
    on_both_layouts(&[
        (
            "MATCH (a)-[e]->(b) RETURN count(*)",
            "SELECT COUNT(*) FROM edge;",
        ),
        ("MATCH (a {id: 999})-->(b) RETURN count(b)", "SELECT 0;"),
        (
            "MATCH (a {id: 999})-->(b) RETURN b.id, count(*)",
            "SELECT 1 WHERE 0;",
        ),
        (
            "MATCH (a)-[e]->(b) RETURN type(e) AS kind, count(*) AS n ORDER BY n DESC, kind",
            "SELECT kind, COUNT(*) FROM edge GROUP BY kind ORDER BY 2 DESC, 1;",
        ),
        (
            "MATCH (a)-->(b) WHERE a.id <= 5 RETURN a.id, b.id ORDER BY a.id, b.id LIMIT 3",
            "SELECT src, dst FROM edge WHERE src <= 5 ORDER BY 1, 2 LIMIT 3;",
        ),
        ("MATCH (a) RETURN a.id LIMIT 0", "SELECT 1 WHERE 0;"),
    ]);
}

#[test]
fn cycles_and_relationship_uniqueness() {
    on_both_layouts(&[
        // The three `loop` edges close triangles.
        (
            "MATCH (a)-[:loop]->(b)-->(c)-->(a) RETURN a.id, b.id, c.id ORDER BY a.id",
            "SELECT x.src, x.dst, y.dst FROM edge x JOIN edge y ON y.src = x.dst
             JOIN edge z ON z.src = y.dst AND z.dst = x.src
             WHERE x.kind = 'loop' ORDER BY 1;",
        ),
        // Going back over the edge just used is not a second relationship.
        (
            "MATCH (a {id: 62})--(b)--(c) RETURN c.id ORDER BY c.id",
            "WITH u(rel, x, y) AS (SELECT rowid, src, dst FROM edge
                 UNION ALL SELECT rowid, dst, src FROM edge WHERE src <> dst)
             SELECT s.y FROM u f JOIN u s ON s.x = f.y AND s.rel <> f.rel
             WHERE f.x = 62 ORDER BY 1;",
        ),
    ]);
}

#[test]
fn a_self_loop_matches_once_undirected() {
    let db = Db::new(
        SCHEMA,
        "INSERT INTO node VALUES (1, 'host', 'a'); INSERT INTO edge VALUES (1, 1, 'self', 1);",
    );
    assert_twins(&db, "MATCH (a)--(b) RETURN a.id, b.id", "SELECT 1, 1;");
}

/// An undirected count walks both edge indexes instead of scanning `node`: a
/// self-loop still counts once, and an edge to a missing node not at all.
#[test]
fn an_undirected_count_from_the_edge_indexes() {
    let db = Db::new(
        SCHEMA,
        "INSERT INTO node VALUES (1, 'u', 'a'), (2, 'u', 'b'), (3, 'u', 'c'), (4, 'u', 'd');
         INSERT INTO edge(src, dst, kind) VALUES (1, 1, 'k'), (1, 2, 'k'), (2, 3, 'k'),
             (3, 1, 'j'), (1, 99, 'k'), (99, 2, 'k'), (99, 99, 'k');",
    );
    // Each edge between real nodes from both of its ends, a self-loop once.
    let ends = "WITH e AS (SELECT src, dst, kind FROM edge
                    JOIN node x ON x.id = src JOIN node y ON y.id = dst),
                both(a, b, src, dst, kind) AS (SELECT src, dst, src, dst, kind FROM e
                    UNION ALL SELECT dst, src, src, dst, kind FROM e WHERE src <> dst)";
    for (cypher, sql) in [
        (
            "MATCH (n)-[e]-() RETURN n.id, count(e)",
            "SELECT a, count(*) FROM both GROUP BY a ORDER BY a;",
        ),
        (
            "MATCH (n)-[e]-() RETURN n.id, count(e) AS degree ORDER BY degree DESC, n.id LIMIT 2",
            "SELECT a, count(*) AS d FROM both GROUP BY a ORDER BY d DESC, a LIMIT 2;",
        ),
        (
            "MATCH (n)-[e]-() RETURN count(e)",
            "SELECT count(*) FROM both;",
        ),
        (
            "MATCH (n)-[:j]-() RETURN n.id, count(*)",
            "SELECT a, count(*) FROM both WHERE kind = 'j' GROUP BY a ORDER BY a;",
        ),
        (
            "MATCH (n)-[]-()-[]-() RETURN n.id, count(*)",
            "SELECT p.a, count(*) FROM both p JOIN both q ON q.a = p.b
             WHERE NOT (p.src = q.src AND p.dst = q.dst AND p.kind = q.kind)
             GROUP BY p.a ORDER BY p.a;",
        ),
    ] {
        assert_twins(&db, cypher, &format!("{ends} {sql}"));
    }
    let rewinds = |query: &str| {
        let program = compile(&db.open(), query).unwrap().program;
        let count = program
            .instructions
            .iter()
            .filter(|i| i.opcode == Opcode::Rewind)
            .count();
        count
    };
    // One per index. A query that returns the rows themselves still scans
    // `node`, so their order does not change.
    assert_eq!(rewinds("MATCH (n)-[e]-() RETURN count(e)"), 2);
    assert_eq!(rewinds("MATCH (n)-[e]-() RETURN n.id"), 1);
}

#[test]
fn extra_columns_are_properties() {
    let db = Db::new(
        SCHEMA,
        "ALTER TABLE node ADD COLUMN cores INTEGER; ALTER TABLE edge ADD COLUMN ms REAL;
         INSERT INTO node VALUES (1, 'host', 'a', 8); INSERT INTO node VALUES (2, 'host', 'b', NULL);
         INSERT INTO edge VALUES (1, 2, 'link', 1, 2);",
    );
    assert_twins(
        &db,
        "MATCH (x)-[l]->(y) RETURN x.cores, y.cores, l.ms",
        "SELECT 8, NULL, 2.0;",
    );
}

#[test]
fn scalar_functions_in_return() {
    on_both_layouts(&[
        (
            "MATCH (a {id: 30})-[e]->(n) RETURN upper(type(e)), length(n.name), \
             substr(n.name, 2, 2), coalesce(null, n.name) ORDER BY n.id, type(e)",
            "SELECT upper(e.kind), length(n.name), substr(n.name, 2, 2), n.name \
             FROM edge e JOIN node n ON n.id = e.dst WHERE e.src = 30 ORDER BY n.id, e.kind;",
        ),
        // Nested calls, and a literal on its own.
        (
            "MATCH (a {id: 30}) RETURN upper(substr(a.name, 1, abs(-1))), 7",
            "SELECT upper(substr(name, 1, 1)), 7 FROM node WHERE id = 30;",
        ),
    ]);
}

#[test]
fn scalar_functions_in_where_order_by_and_groups() {
    on_both_layouts(&[
        (
            "MATCH (a)-[e]->(b) WHERE abs(b.id) = 31 AND e.weight >= length('') RETURN a.id ORDER BY a.id",
            "SELECT src FROM edge WHERE abs(dst) = 31 AND weight >= 0 ORDER BY 1;",
        ),
        (
            "MATCH (a {id: 30})-->(b) WHERE b.name = lower(b.name) RETURN b.id ORDER BY abs(b.id), b.id",
            "SELECT n.id FROM edge e JOIN node n ON n.id = e.dst \
             WHERE e.src = 30 AND n.name = lower(n.name) ORDER BY abs(n.id);",
        ),
        (
            "MATCH (a)-[e]->(b) RETURN upper(type(e)) AS k, count(*) AS n ORDER BY k",
            "SELECT upper(kind) AS k, count(*) FROM edge GROUP BY 1 ORDER BY 1;",
        ),
        (
            "MATCH (a {id: 30})-->(b) RETURN DISTINCT length(b.name) AS n ORDER BY n",
            "SELECT DISTINCT length(n.name) FROM edge e JOIN node n ON n.id = e.dst \
             WHERE e.src = 30 ORDER BY 1;",
        ),
    ]);
}

/// An extension's function, and one whose second call would differ.
#[test]
fn registered_functions() {
    uuid::register().unwrap();
    let db = Db::new(
        SCHEMA,
        "ALTER TABLE node ADD COLUMN uid TEXT;
         INSERT INTO node VALUES (1, 'host', 'a', '01890a5d-ac96-774b-bcce-b302099a8057');",
    );
    let engine = db.open();
    let got = run(&engine, "MATCH (n) RETURN uuid7_time(n.uid)").unwrap();
    assert_eq!(got.rows, [[Cell::Int(0x0189_0a5d_ac96)]]);

    let query = "MATCH (n) RETURN uuid7() AS u ORDER BY u";
    let program = compile(&engine, query).unwrap().program;
    let calls = program
        .instructions
        .iter()
        .filter(|i| i.opcode == Opcode::Function)
        .count();
    assert_eq!(calls, 1, "the sort key is the returned value");
    assert_eq!(run(&engine, query).unwrap().rows.len(), 1);
}

/// A column read only inside a call still counts against an index.
#[test]
fn a_call_argument_is_read_from_the_row() {
    on_both_layouts(&[(
        "MATCH (a {name: 'n30'})-[e]->(b) WHERE abs(e.weight) > 0 RETURN abs(e.weight) ORDER BY b.id, type(e)",
        "SELECT abs(e.weight) FROM edge e WHERE e.src = 30 AND abs(e.weight) > 0 ORDER BY e.dst, e.kind;",
    )]);
}

#[test]
fn what_a_query_cannot_say_is_an_error() {
    let db = Db::new(SCHEMA, "");
    let engine = db.open();
    for query in [
        "MATCH (a) RETURN a.colour",
        "MATCH (a) RETURN a",
        "MATCH (a) RETURN b.id",
        "MATCH (a) RETURN DISTINCT a.id ORDER BY a.name",
        "MATCH (a)-[a]->(b) RETURN b.id",
        "MATCH (a) RETURN a.name + a.id",
        "MATCH (a) WHERE a.id < b.id RETURN a.id",
        "MATCH (a) RETURN nothing(a.id)",
        "MATCH (a) RETURN upper(a.id, a.id)",
        "MATCH (a) RETURN upper(a.colour)",
        "MATCH (a) RETURN sum(a.id)",
        "MATCH (a) RETURN max(a.id)",
        "MATCH (a) RETURN abs(count(*))",
        "MATCH (a) RETURN __select(1, 2, 3)",
    ] {
        assert!(
            matches!(compile(&engine, query), Err(Error::Compile(_))),
            "{query}"
        );
    }
    for query in [
        "CREATE (a)",
        "MATCH (a)<-->(b) RETURN a.id",
        "MATCH (a)-[*1..3]->(b) RETURN a.id",
        "MATCH (a) RETURN a.id LIMIT -1",
        "MATCH (a) WHERE NOT ()-->() RETURN a.id",
        "MATCH (a) WHERE NOT (a)-->(:host) RETURN a.id",
        "MATCH (a) RETURN `upper`(a.name)",
    ] {
        assert!(
            matches!(compile(&engine, query), Err(Error::Parse(_))),
            "{query}"
        );
    }
}

/// The queries seek: an anchored one does not scan the edge table.
#[test]
fn an_anchored_query_does_not_scan() {
    let db = Db::new(SCHEMA, "");
    let program = compile(&db.open(), "MATCH (a {id: 1})-->(b) RETURN b.id")
        .unwrap()
        .program;
    assert!(program
        .instructions
        .iter()
        .all(|i| i.opcode != Opcode::Rewind));
}

#[test]
fn a_match_by_name() {
    on_both_layouts(&[
        (
            "MATCH (a {name: 'n30'})-[e]->(n) RETURN type(e), n.name ORDER BY type(e), n.name",
            "SELECT e.kind, n.name FROM edge e JOIN node n ON n.id = e.dst
             WHERE e.src = (SELECT id FROM node WHERE name = 'n30') ORDER BY 1, 2;",
        ),
        // The name anchors the far end of the pattern too.
        (
            "MATCH (n)-->(a:host {name: 'n30'}) RETURN n.id ORDER BY n.id",
            "SELECT src FROM edge WHERE dst = 30 AND 30 % 3 = 0 ORDER BY 1;",
        ),
        (
            "MATCH (a {name: 'nobody'})-->(n) RETURN n.id",
            "SELECT 1 WHERE 0;",
        ),
        (
            "MATCH (a {name: 30})-->(n) RETURN n.id",
            "SELECT 1 WHERE 0;",
        ),
    ]);
}

/// A unique name is looked up, and a relationship whose index entry holds all
/// that is read of it is not fetched from `edge`.
#[test]
fn an_index_is_enough() {
    let db = Db::new(SCHEMA, "");
    let count = |query: &str, opcode| {
        compile(&db.open(), query)
            .unwrap()
            .program
            .instructions
            .iter()
            .filter(|i| i.opcode == opcode)
            .count()
    };
    let by_name = "MATCH (a {name: 'n1'})-[e]->(b) RETURN type(e), b.name";
    assert_eq!(count(by_name, Opcode::Rewind), 0);
    // One node by its index, one by the far end; no edge row.
    assert_eq!(count(by_name, Opcode::SeekRowid), 2);
    // `weight` is in no index.
    let weighed = "MATCH (a {name: 'n1'})-[e]->(b) RETURN e.weight";
    assert_eq!(count(weighed, Opcode::SeekRowid), 3);
}
