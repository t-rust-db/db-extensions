// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! SQL functions for UUIDs: those of sqlite3's `ext/misc/uuid.c`, plus
//! UUIDv7 (RFC 9562). [`register`] adds them to db-core.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufReader, Read};
use std::time::{SystemTime, UNIX_EPOCH};

use db_core::functions::{self, FunctionError};
use db_core::value::Value;

/// Registers `uuid`, `uuid_str`, `uuid_blob`, `uuid7` and `uuid7_time` in
/// every db-core engine of this process.
///
/// # Errors
///
/// If db-core has a built-in of one of these names.
pub fn register() -> Result<(), FunctionError> {
    functions::register("uuid", 0, false, uuid4)?;
    functions::register("uuid_str", 1, true, uuid_str)?;
    functions::register("uuid_blob", 1, true, uuid_blob)?;
    functions::register("uuid7", 0, false, uuid7)?;
    functions::register("uuid7_time", 1, true, uuid7_time)
}

fn uuid4(_: &[Value]) -> Result<Value, FunctionError> {
    let mut bytes: [u8; 16] = random()?;
    stamp(&mut bytes, 4);
    Ok(text(&bytes))
}

fn uuid7(_: &[Value]) -> Result<Value, FunctionError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| FunctionError::Sql("uuid7: clock is before 1970".to_string()))?;
    let millis = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
    let [_, _, t0, t1, t2, t3, t4, t5] = millis.to_be_bytes();
    let [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9] = random()?;
    let mut bytes = [
        t0, t1, t2, t3, t4, t5, r0, r1, r2, r3, r4, r5, r6, r7, r8, r9,
    ];
    stamp(&mut bytes, 7);
    Ok(text(&bytes))
}

fn uuid_str(args: &[Value]) -> Result<Value, FunctionError> {
    Ok(input(args).map_or(Value::Null, |b| text(&b)))
}

fn uuid_blob(args: &[Value]) -> Result<Value, FunctionError> {
    Ok(input(args).map_or(Value::Null, |b| Value::Blob(b.to_vec().into())))
}

fn uuid7_time(args: &[Value]) -> Result<Value, FunctionError> {
    let Some([t0, t1, t2, t3, t4, t5, version, _, variant, ..]) = input(args) else {
        return Ok(Value::Null);
    };
    if version >> 4 != 7 || variant >> 6 != 0b10 {
        return Ok(Value::Null);
    }
    let millis = i64::from_be_bytes([0, 0, t0, t1, t2, t3, t4, t5]);
    Ok(Value::Integer(millis))
}

/// Sets the version nibble and the RFC variant bits.
fn stamp(bytes: &mut [u8; 16], version: u8) {
    let [.., high, _, low, _, _, _, _, _, _, _] = bytes;
    *high = (*high & 0x0f) | (version << 4);
    *low = (*low & 0x3f) | 0x80;
}

fn random<const N: usize>() -> Result<[u8; N], FunctionError> {
    thread_local! {
        static SOURCE: RefCell<Option<BufReader<File>>> = const { RefCell::new(None) };
    }
    let mut bytes = [0; N];
    SOURCE
        .with_borrow_mut(|source| {
            let reader = match source {
                Some(reader) => reader,
                None => source.insert(BufReader::new(File::open("/dev/urandom")?)),
            };
            reader.read_exact(&mut bytes)
        })
        .map_err(|e| FunctionError::Sql(format!("no random bytes: {e}")))?;
    Ok(bytes)
}

/// Lower case, hyphenated 8-4-4-4-12.
fn text(bytes: &[u8; 16]) -> Value {
    let mut out = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        // Writing to a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    Value::Text(out.into())
}

/// The UUID an argument holds: a 16-byte blob, or text that parses.
fn input(args: &[Value]) -> Option<[u8; 16]> {
    match args.first()? {
        Value::Text(s) => parse(s),
        Value::Blob(b) => <[u8; 16]>::try_from(&b[..]).ok(),
        _ => None,
    }
}

/// uuid.c's grammar: an optional `{`, 16 hex pairs, each optionally led by
/// `-`, an optional `}`, and nothing more.
fn parse(s: &str) -> Option<[u8; 16]> {
    let mut chars = s.strip_prefix('{').unwrap_or(s).chars().peekable();
    let mut bytes = [0; 16];
    for byte in &mut bytes {
        chars.next_if_eq(&'-');
        let high = chars.next()?.to_digit(16)?;
        let low = chars.next()?.to_digit(16)?;
        *byte = u8::try_from((high << 4) | low).ok()?;
    }
    chars.next_if_eq(&'}');
    chars.next().is_none().then_some(bytes)
}
