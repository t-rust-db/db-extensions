// Copyright 2026 Schuberg Philis
// SPDX-License-Identifier: Apache-2.0
//! Recursive descent over the tokens. Keywords are case-insensitive.

use crate::ast::{
    CompareOp, Direction, Expr, Item, Literal, NodePattern, Operand, OrderKey, Pattern, Predicate,
    Query, RelPattern,
};
use crate::lexer::{tokenize, Token};
use crate::Error;

/// Parses one query.
///
/// # Errors
///
/// [`Error::Parse`] when the text is outside the supported subset.
pub fn parse(source: &str) -> Result<Query, Error> {
    let mut p = Parser {
        tokens: tokenize(source)?,
        at: 0,
    };
    let query = p.query()?;
    p.eat(";");
    if p.peek().is_some() {
        return Err(p.expected("the end of the query"));
    }
    Ok(query)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn advance(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at = self.at.saturating_add(1);
        token
    }

    fn expected(&self, what: &str) -> Error {
        let found = match self.peek() {
            Some(Token::Word { text, .. }) => format!("`{text}`"),
            Some(Token::Int(i)) => i.to_string(),
            Some(Token::Real(r)) => r.to_string(),
            Some(Token::Text(t)) => format!("'{t}'"),
            Some(Token::Punct(p)) => format!("`{p}`"),
            None => "the end of the query".to_string(),
        };
        Error::Parse(format!("expected {what}, found {found}"))
    }

    fn is(&self, punct: &str) -> bool {
        matches!(self.peek(), Some(Token::Punct(p)) if *p == punct)
    }

    fn eat(&mut self, punct: &str) -> bool {
        let found = self.is(punct);
        if found {
            self.advance();
        }
        found
    }

    fn require(&mut self, punct: &str) -> Result<(), Error> {
        if self.eat(punct) {
            Ok(())
        } else {
            Err(self.expected(&format!("`{punct}`")))
        }
    }

    fn keyword(&mut self, keyword: &str) -> bool {
        let found = matches!(
            self.peek(),
            Some(Token::Word { text, quoted: false }) if text.eq_ignore_ascii_case(keyword)
        );
        if found {
            self.advance();
        }
        found
    }

    fn require_keyword(&mut self, keyword: &str) -> Result<(), Error> {
        if self.keyword(keyword) {
            Ok(())
        } else {
            Err(self.expected(keyword))
        }
    }

    fn name(&mut self) -> Result<String, Error> {
        match self.peek() {
            Some(Token::Word { text, .. }) => {
                let text = text.clone();
                self.advance();
                Ok(text)
            }
            _ => Err(self.expected("a name")),
        }
    }

    fn optional_name(&mut self) -> Option<String> {
        self.name().ok()
    }

    fn literal(&mut self) -> Result<Literal, Error> {
        if self.keyword("null") {
            return Ok(Literal::Null);
        }
        let negative = self.eat("-");
        let literal = match self.peek() {
            Some(Token::Int(i)) => Literal::Int(if negative { i.saturating_neg() } else { *i }),
            Some(Token::Real(r)) => Literal::Real(if negative { -r } else { *r }),
            Some(Token::Text(t)) if !negative => Literal::Text(t.clone()),
            _ => return Err(self.expected("a literal")),
        };
        self.advance();
        Ok(literal)
    }

    fn query(&mut self) -> Result<Query, Error> {
        self.require_keyword("match")?;
        let pattern = self.pattern()?;
        let mut predicates = Vec::new();
        if self.keyword("where") {
            loop {
                predicates.push(self.predicate()?);
                if !self.keyword("and") {
                    break;
                }
            }
        }
        self.require_keyword("return")?;
        let distinct = self.keyword("distinct");
        let mut items = Vec::new();
        loop {
            let expr = self.expr()?;
            let alias = if self.keyword("as") {
                Some(self.name()?)
            } else {
                None
            };
            items.push(Item { expr, alias });
            if !self.eat(",") {
                break;
            }
        }
        let mut order_by = Vec::new();
        if self.keyword("order") {
            self.require_keyword("by")?;
            loop {
                let expr = self.expr()?;
                let descending = self.keyword("desc") || self.keyword("descending");
                if !descending && !self.keyword("asc") {
                    self.keyword("ascending");
                }
                order_by.push(OrderKey { expr, descending });
                if !self.eat(",") {
                    break;
                }
            }
        }
        let limit = if self.keyword("limit") {
            match self.literal()? {
                Literal::Int(n) => Some(
                    u32::try_from(n)
                        .ok()
                        .filter(|n| i32::try_from(*n).is_ok())
                        .ok_or_else(|| Error::Parse(format!("LIMIT {n} is out of range")))?,
                ),
                _ => return Err(Error::Parse("LIMIT takes a whole number".into())),
            }
        } else {
            None
        };
        Ok(Query {
            pattern,
            predicates,
            distinct,
            items,
            order_by,
            limit,
        })
    }

    fn pattern(&mut self) -> Result<Pattern, Error> {
        let start = self.node()?;
        let mut steps = Vec::new();
        while self.is("-") || self.is("<") {
            let rel = self.relationship()?;
            steps.push((rel, self.node()?));
        }
        Ok(Pattern { start, steps })
    }

    fn node(&mut self) -> Result<NodePattern, Error> {
        self.require("(")?;
        let mut node = NodePattern {
            var: self.optional_name(),
            ..NodePattern::default()
        };
        if self.eat(":") {
            node.label = Some(self.name()?);
        }
        if self.eat("{") {
            loop {
                let key = self.name()?;
                self.require(":")?;
                node.properties.push((key, self.literal()?));
                if !self.eat(",") {
                    break;
                }
            }
            self.require("}")?;
        }
        self.require(")")?;
        Ok(node)
    }

    fn relationship(&mut self) -> Result<RelPattern, Error> {
        let left = self.eat("<");
        self.require("-")?;
        let (mut var, mut kind) = (None, None);
        if self.eat("[") {
            var = self.optional_name();
            if self.eat(":") {
                kind = Some(self.name()?);
            }
            self.require("]")?;
        }
        self.require("-")?;
        let right = self.eat(">");
        let direction = match (left, right) {
            (false, true) => Direction::Out,
            (true, false) => Direction::In,
            (false, false) => Direction::Either,
            (true, true) => return Err(Error::Parse("an arrow points one way".into())),
        };
        Ok(RelPattern {
            var,
            kind,
            direction,
        })
    }

    fn predicate(&mut self) -> Result<Predicate, Error> {
        let negated = self.keyword("not");
        if self.is("(") {
            let from = self.node()?;
            let rel = self.relationship()?;
            let to = self.node()?;
            let bare = |n: NodePattern| match n {
                NodePattern {
                    var,
                    label: None,
                    properties,
                } if properties.is_empty() => Ok(var),
                _ => Err(Error::Parse(
                    "a pattern in WHERE takes no labels or properties".into(),
                )),
            };
            if rel.var.is_some() {
                return Err(Error::Parse(
                    "a pattern in WHERE cannot name its relationship".into(),
                ));
            }
            let (from, to) = (bare(from)?, bare(to)?);
            if from.is_none() && to.is_none() {
                return Err(Error::Parse(
                    "a pattern in WHERE names at least one end".into(),
                ));
            }
            return Ok(Predicate::Path {
                negated,
                from,
                rel,
                to,
            });
        }
        if negated {
            return Err(Error::Parse("NOT applies to a pattern only".into()));
        }
        if self.at_call() {
            let left = self.term()?;
            let op = self.compare_op()?;
            let right = self.term()?;
            return Ok(Predicate::Test { left, op, right });
        }
        let var = self.name()?;
        self.require(".")?;
        let property = self.name()?;
        let op = self.compare_op()?;
        if self.at_call() {
            return Ok(Predicate::Test {
                left: Expr::Property(var, property),
                op,
                right: self.term()?,
            });
        }
        Ok(Predicate::Compare {
            var,
            property,
            op,
            value: self.operand()?,
        })
    }

    /// Whether a function call starts here.
    fn at_call(&self) -> bool {
        matches!(self.peek(), Some(Token::Word { .. }))
            && matches!(
                self.tokens.get(self.at.saturating_add(1)),
                Some(Token::Punct("("))
            )
    }

    fn compare_op(&mut self) -> Result<CompareOp, Error> {
        Ok(match self.advance() {
            Some(Token::Punct("=")) => CompareOp::Eq,
            Some(Token::Punct("<>")) => CompareOp::Ne,
            Some(Token::Punct("<")) => CompareOp::Lt,
            Some(Token::Punct("<=")) => CompareOp::Le,
            Some(Token::Punct(">")) => CompareOp::Gt,
            Some(Token::Punct(">=")) => CompareOp::Ge,
            _ => return Err(Error::Parse("expected a comparison".into())),
        })
    }

    fn operand(&mut self) -> Result<Operand, Error> {
        let dotted = matches!(
            self.tokens.get(self.at.saturating_add(1)),
            Some(Token::Punct("."))
        );
        if dotted && matches!(self.peek(), Some(Token::Word { .. })) {
            let var = self.name()?;
            self.require(".")?;
            return Ok(Operand::Property(var, self.name()?));
        }
        Ok(Operand::Literal(self.literal()?))
    }

    fn expr(&mut self) -> Result<Expr, Error> {
        let first = self.term()?;
        if !self.is("+") {
            return Ok(first);
        }
        let mut terms = vec![first];
        while self.eat("+") {
            terms.push(self.term()?);
        }
        Ok(Expr::Sum(terms))
    }

    fn term(&mut self) -> Result<Expr, Error> {
        let literal = match self.peek() {
            Some(Token::Int(_) | Token::Real(_) | Token::Text(_) | Token::Punct("-")) => true,
            Some(Token::Word {
                text,
                quoted: false,
            }) => text.eq_ignore_ascii_case("null"),
            _ => false,
        };
        if literal {
            return Ok(Expr::Literal(self.literal()?));
        }
        let quoted = matches!(self.peek(), Some(Token::Word { quoted: true, .. }));
        let name = self.name()?;
        if self.eat(".") {
            return Ok(Expr::Property(name, self.name()?));
        }
        if !self.eat("(") {
            return Ok(Expr::Name(name));
        }
        let expr = if name.eq_ignore_ascii_case("type") {
            Expr::Type(self.name()?)
        } else if name.eq_ignore_ascii_case("count") {
            if self.eat("*") {
                Expr::Count(None)
            } else {
                Expr::Count(Some(self.name()?))
            }
        } else if quoted {
            return Err(Error::Parse(format!(
                "a function name is not quoted: {name}"
            )));
        } else {
            let mut args = Vec::new();
            if !self.is(")") {
                loop {
                    args.push(self.term()?);
                    if !self.eat(",") {
                        break;
                    }
                }
            }
            Expr::Call(name, args)
        };
        self.require(")")?;
        Ok(expr)
    }
}
