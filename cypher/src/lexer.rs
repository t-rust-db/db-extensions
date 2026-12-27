// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Cypher text to tokens. Arrows are left as single characters; the parser
//! puts `<-`, `->` and `--` together.

use crate::Error;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// A name or keyword; `quoted` when written between backticks.
    Word {
        text: String,
        quoted: bool,
    },
    Int(i64),
    Real(f64),
    Text(String),
    /// Punctuation, `<>`, `<=` and `>=` included.
    Punct(&'static str),
}

const SINGLE: [&str; 14] = [
    "(", ")", "[", "]", "{", "}", ":", ",", ".", "-", "=", "*", "+", ";",
];

pub fn tokenize(source: &str) -> Result<Vec<Token>, Error> {
    let mut chars = source.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '/' if chars.next_if_eq(&'/').is_some() => {
                while chars.next_if(|&c| c != '\n').is_some() {}
            }
            '/' if chars.next_if_eq(&'*').is_some() => {
                let mut star = false;
                loop {
                    match chars.next() {
                        Some('/') if star => break,
                        Some(c) => star = c == '*',
                        None => return Err(Error::Parse("unterminated comment".into())),
                    }
                }
            }
            '\'' | '"' => {
                let mut text = String::new();
                loop {
                    match chars.next() {
                        Some(q) if q == c => break,
                        Some('\\') => match chars.next() {
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some(other) => text.push(other),
                            None => return Err(Error::Parse("unterminated string".into())),
                        },
                        Some(other) => text.push(other),
                        None => return Err(Error::Parse("unterminated string".into())),
                    }
                }
                tokens.push(Token::Text(text));
            }
            '`' => {
                let mut text = String::new();
                loop {
                    match chars.next() {
                        Some('`') => break,
                        Some(other) => text.push(other),
                        None => return Err(Error::Parse("unterminated name".into())),
                    }
                }
                tokens.push(Token::Word { text, quoted: true });
            }
            c if c.is_ascii_digit() => {
                let mut text = String::from(c);
                while let Some(d) = chars.next_if(char::is_ascii_digit) {
                    text.push(d);
                }
                let mut ahead = chars.clone();
                let real =
                    ahead.next() == Some('.') && ahead.next().is_some_and(|d| d.is_ascii_digit());
                if real {
                    text.extend(chars.next());
                    while let Some(d) = chars.next_if(char::is_ascii_digit) {
                        text.push(d);
                    }
                }
                let bad = || Error::Parse(format!("number out of range: {text}"));
                tokens.push(if real {
                    Token::Real(text.parse().map_err(|_| bad())?)
                } else {
                    Token::Int(text.parse().map_err(|_| bad())?)
                });
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut text = String::from(c);
                while let Some(d) = chars.next_if(|d| d.is_alphanumeric() || *d == '_') {
                    text.push(d);
                }
                tokens.push(Token::Word {
                    text,
                    quoted: false,
                });
            }
            '<' => tokens.push(Token::Punct(if chars.next_if_eq(&'>').is_some() {
                "<>"
            } else if chars.next_if_eq(&'=').is_some() {
                "<="
            } else {
                "<"
            })),
            '>' => tokens.push(Token::Punct(if chars.next_if_eq(&'=').is_some() {
                ">="
            } else {
                ">"
            })),
            other => {
                let punct = SINGLE
                    .iter()
                    .find(|p| p.chars().eq([other]))
                    .ok_or_else(|| Error::Parse(format!("unexpected character {other:?}")))?;
                tokens.push(Token::Punct(punct));
            }
        }
    }
    Ok(tokens)
}
