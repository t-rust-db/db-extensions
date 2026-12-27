# cypher (spike)

A subset of Cypher compiled straight to db-core row VM opcodes. No SQL is
generated on the way.

```text
text -> lexer -> parser -> AST -> bind to the graph tables -> codegen
     -> db_core::vm::row::Program -> RowEngine::run_program
```

```rust
let engine = db_core::engine::row::RowEngine::open(path)?;
let result = cypher::run(&engine, "MATCH (a {id: 30})-[e]->(n) RETURN type(e), n.name")?;
```

`make check` runs lint and tests; the tests need `sqlite3` on `PATH`.

## The graph is two SQLite tables

`cypher::SCHEMA` holds the definition: `node(id, label, name)` and
`edge(src, dst, kind, weight)`, the primary key serving outgoing edges and
the index `edge_in` incoming ones. A property is a column, so add columns to
add properties; an unknown property is a compile error. sqlite3 reads and
writes the same file.

Binding needs only an index on `edge` that starts with `src` and one that
starts with `dst`; a second column `kind` narrows the seek by type.

## Supported

```text
MATCH (var:label {key: literal, ...}) -[var:kind]-> (...) ...
[WHERE var.key <op> literal AND [NOT] (a)-[:kind]->(b) ...]
RETURN [DISTINCT] var.key | type(var) | count(var) | count(*) [AS alias], ...
[ORDER BY expr|alias [ASC|DESC], ...]
[LIMIT n]
```

Arrows point either way or neither. A pattern matches a relationship at most
once, as in Cypher. `ORDER BY` puts null last ascending, as Cypher does
(sqlite3 puts it first).

## Not supported

- Writes (`CREATE`, `SET`, `DELETE`): `run_program` is read-only. Write with
  SQL.
- Variable-length paths, `shortestPath`, `OPTIONAL MATCH`, `WITH`, several
  patterns in one `MATCH`, `OR`, parameters, functions beyond `type` and
  `count`, returning a whole node.
- More than one label per node, or an attached database.

## What the spike shows, and what it does not

The five first graph-sim queries, and a few more, return what their SQL twins
return in sqlite3, on two edge layouts.

It does not plan: the search starts at a node with a literal `id`, else at a
filtered node (found by scanning `node`), and follows the path from there.
There is no cost model and no use of a `name` index. Speed against the SQL
twins has not been measured.

db-core is pinned to a commit of the `run_program` pull request
(t-rust-db/db-core#1085); repin to a release tag once that is merged.
