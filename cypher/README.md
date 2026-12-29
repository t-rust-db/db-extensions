# cypher (spike)

A subset of Cypher compiled straight to db-core row VM opcodes. No SQL is
generated on the way.

```text
text -> lexer -> parser -> AST -> bind to the graph tables -> codegen
     -> db_core::vm::row::Program -> RowEngine::run_program
```

```rust
use db_core::engine::{row::RowEngine, Engine};

let engine = RowEngine::open(path)?;
let result = cypher::run(&engine, "MATCH (a {id: 30})-[e]->(n) RETURN type(e), n.name")?;
```

`make check` runs lint and tests; the tests need `sqlite3` on `PATH`.

## The graph is two SQLite tables

`cypher::SCHEMA` holds the definition: `node(id, label, name)` and
`edge(src, dst, kind, weight)`, the primary key serving outgoing edges and
the index `edge_in` incoming ones. A property is a column, so add columns to
add properties; an unknown property is a compile error. After
`ADD COLUMN ... DEFAULT`, older rows read the default, as in sqlite3. sqlite3
reads and writes the same file.

Binding needs only an index on `edge` that starts with `src` and one that
starts with `dst`; a second column `kind` narrows the seek by type.

## Supported

```text
MATCH (var:label {key: literal, ...}) -[var:kind]-> (...) ...
[WHERE var.key <op> literal|var.key AND [NOT] (a)-[:kind]->(b|) ...]
RETURN [DISTINCT] var.key [+ var.key ...] | type(var) | count(var) | count(*) | call [AS alias], ...
[ORDER BY expr|alias [ASC|DESC], ...]
[LIMIT n]
```

A `call` is `name(arg, ...)`, an argument being `var.key`, `type(var)`, a
literal or another call. It may also be either side of a `WHERE` comparison.
The functions are db-core's scalar ones, so they have SQLite's names and
behaviour (`upper`, not `toUpper`; `substr` counts from 1), plus any an
extension registers, such as `uuid7()`. A JSON result passed to another JSON
function is taken as text. Aggregates other than `count` are
[#17](https://github.com/t-rust-db/db-extensions/issues/17).

Arrows point either way or neither. A pattern matches a relationship at most
once, as in Cypher. `ORDER BY` puts null last ascending, as Cypher does
(sqlite3 puts it first).

## Not supported

- Writes (`CREATE`, `SET`, `DELETE`): `run_program` is read-only. Write with
  SQL.
- Variable-length paths, `shortestPath`, `OPTIONAL MATCH`, `WITH`, several
  patterns in one `MATCH`, `OR`, parameters, aggregates beyond `count`,
  calls inside `+`, returning a whole node.
- More than one label per node, or an attached database.

## What the spike shows, and what it does not

graph-sim queries 1 to 10, and a few more, return what their SQL twins
return in sqlite3, on two edge layouts.

It does not plan: the search starts at a node with a literal `id`, else at a
filtered node (found by scanning `node`), and follows the path from there.
There is no cost model and no use of a `name` index. Speed against the SQL
twins has not been measured.

db-core is pinned to release `v0.249.1`: `run_program` arrived in `v0.246.0`,
`v0.246.1` reads added defaults in older rows,
`v0.246.2` seeks indexes in joins,
`v0.246.3` compares index keys without copying them,
`v0.247.0` lets an extension register SQL functions,
and `v0.249.1` makes index seeks cheaper.
