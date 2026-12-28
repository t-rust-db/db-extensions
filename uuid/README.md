# uuid

SQLite's [`ext/misc/uuid.c`](https://github.com/sqlite/sqlite/blob/master/ext/misc/uuid.c)
functions, plus UUIDv7 ([RFC 9562](https://www.rfc-editor.org/rfc/rfc9562)).
No third-party crate.

```rust
uuid::register()?; // once per process, every db-core engine then has them
```

| Function | Behaviour |
|---|---|
| `uuid()` | random v4 as text |
| `uuid_str(x)` | text or 16-byte blob to canonical text; NULL if malformed |
| `uuid_blob(x)` | to a 16-byte blob; NULL if malformed |
| `uuid7()` | v7 as text (not in uuid.c) |
| `uuid7_time(x)` | creation time of a v7 in Unix milliseconds; NULL otherwise |

- Two `uuid7()` values made in the same millisecond are in random order.
- Random bytes come from `/dev/urandom`; elsewhere the generators fail.

`make check` runs lint and tests.
