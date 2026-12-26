//! Reads JSON, in which the game controller talks to its web page.

use std::iter::Peekable;
use std::str::CharIndices;

use crate::net::Error;

/// So deep can lists and objects be inside each other. What we read is about five deep.
const MAX_DEPTH: u32 = 32;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Value>),
    /// In the order of the text. Of two entries with one name the first counts.
    Object(Vec<(String, Value)>),
}

impl Value {
    pub(crate) fn parse(text: &str) -> Result<Self, Error> {
        let mut parser = Parser { text, rest: text.char_indices().peekable() };
        let value = parser.value(0)?;
        parser.space();
        match parser.rest.next() {
            None => Ok(value),
            Some(_) => Err(WRONG),
        }
    }

    /// The entry `name` of an object. [`Value::Null`] if it is absent or this is no object: whoever
    /// reads a message handles both alike.
    pub(crate) fn get(&self, name: &str) -> &Self {
        let Self::Object(entries) = self else { return &Self::Null };
        entries.iter().find(|(key, _)| key == name).map_or(&Self::Null, |(_, value)| value)
    }

    pub(crate) fn is_null(&self) -> bool {
        *self == Self::Null
    }

    pub(crate) fn bool(&self) -> Option<bool> {
        if let Self::Bool(value) = self { Some(*value) } else { None }
    }

    pub(crate) fn number(&self) -> Option<f64> {
        if let Self::Number(value) = self { Some(*value) } else { None }
    }

    pub(crate) fn text(&self) -> Option<&str> {
        if let Self::Text(value) = self { Some(value) } else { None }
    }

    /// The entries of a list, and none of anything else.
    pub(crate) fn list(&self) -> &[Self] {
        if let Self::List(values) = self { values } else { &[] }
    }

    /// The entries of an object, and none of anything else.
    pub(crate) fn entries(&self) -> &[(String, Self)] {
        if let Self::Object(entries) = self { entries } else { &[] }
    }
}

const WRONG: Error = Error::Protocol("this is not JSON");

struct Parser<'a> {
    text: &'a str,
    rest: Peekable<CharIndices<'a>>,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.rest.next_if(|(_, c)| matches!(c, ' ' | '\t' | '\n' | '\r')).is_some() {}
    }

    /// Takes `wanted` if it is next.
    fn take(&mut self, wanted: char) -> bool {
        self.rest.next_if(|(_, c)| *c == wanted).is_some()
    }

    fn expect(&mut self, wanted: char) -> Result<(), Error> {
        if self.take(wanted) { Ok(()) } else { Err(WRONG) }
    }

    fn value(&mut self, depth: u32) -> Result<Value, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::Protocol("the JSON is too deep"));
        }
        self.space();
        let &(at, first) = self.rest.peek().ok_or(WRONG)?;
        match first {
            '{' => {
                let mut entries = Vec::new();
                self.series('{', '}', |parser| {
                    parser.space();
                    let name = parser.string()?;
                    parser.space();
                    parser.expect(':')?;
                    entries.push((name, parser.value(depth + 1)?));
                    Ok(())
                })?;
                Ok(Value::Object(entries))
            }
            '[' => {
                let mut values = Vec::new();
                self.series('[', ']', |parser| {
                    values.push(parser.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::List(values))
            }
            '"' => Ok(Value::Text(self.string()?)),
            _ => {
                // A word or a number: it goes on up to what can stand after a value.
                let mut end = at;
                let is_part = |(_, c): &(usize, char)| c.is_ascii_alphanumeric() || "+-.".contains(*c);
                while let Some((at, _)) = self.rest.next_if(is_part) {
                    end = at + 1;
                }
                match &self.text[at..end] {
                    "null" => Ok(Value::Null),
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    // Rust reads some numbers that JSON does not have, like `inf`.
                    number if number.starts_with(|c: char| c == '-' || c.is_ascii_digit()) => {
                        let number: f64 = number.parse().map_err(|_| WRONG)?;
                        if number.is_finite() { Ok(Value::Number(number)) } else { Err(WRONG) }
                    }
                    _ => Err(WRONG),
                }
            }
        }
    }

    /// What is between `open` and `close`, with commas between the entries.
    fn series(
        &mut self,
        open: char,
        close: char,
        mut entry: impl FnMut(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.expect(open)?;
        self.space();
        if self.take(close) {
            return Ok(());
        }
        loop {
            entry(self)?;
            self.space();
            if self.take(close) {
                return Ok(());
            }
            self.expect(',')?;
        }
    }

    fn string(&mut self) -> Result<String, Error> {
        self.expect('"')?;
        let mut text = String::new();
        loop {
            match self.rest.next().ok_or(WRONG)?.1 {
                '"' => return Ok(text),
                '\\' => text.push(match self.rest.next().ok_or(WRONG)?.1 {
                    c @ ('"' | '\\' | '/') => c,
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => self.escaped()?,
                    _ => return Err(WRONG),
                }),
                c if c < ' ' => return Err(WRONG),
                c => text.push(c),
            }
        }
    }

    /// What follows `\u`. A character beyond the first 65536 is written as two halves.
    fn escaped(&mut self) -> Result<char, Error> {
        let first = self.hex()?;
        if !(0xd800..0xdc00).contains(&first) {
            return char::from_u32(first).ok_or(WRONG);
        }
        self.expect('\\')?;
        self.expect('u')?;
        let second = self.hex()?.checked_sub(0xdc00).filter(|half| *half < 0x400).ok_or(WRONG)?;
        char::from_u32(0x10000 + ((first - 0xd800) << 10) + second).ok_or(WRONG)
    }

    fn hex(&mut self) -> Result<u32, Error> {
        (0..4).try_fold(0, |number, _| {
            let digit = self.rest.next().and_then(|(_, c)| c.to_digit(16)).ok_or(WRONG)?;
            Ok(number * 16 + digit)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_value_is_read() {
        let text = r#" {"a": [1, -2.5e1, 0.25], "b":{"c" : null,"d":true}, "e":false, "f":[], "g":{}} "#;
        let value = Value::parse(text).unwrap();
        let numbers: Vec<_> = value.get("a").list().iter().filter_map(Value::number).collect();
        assert_eq!(numbers, [1.0, -25.0, 0.25]);
        assert!(value.get("b").get("c").is_null());
        assert_eq!(value.get("b").get("d").bool(), Some(true));
        assert_eq!(value.get("e").bool(), Some(false));
        assert_eq!((value.get("f").list().len(), value.get("g").entries().len()), (0, 0));
        assert!(value.get("h").is_null() && value.get("e").get("x").is_null());
    }

    #[test]
    fn escaped_text_is_what_was_meant() {
        let value = Value::parse(r#""a\"\\\/\n\u00e9\ud83d\ude00 é""#).unwrap();
        assert_eq!(value.text(), Some("a\"\\/\né😀 é"));
        for half in [r#""\ud83d""#, r#""\ud83dx""#, r#""\ud83d\u0041""#, r#""\ude00""#, r#""\u00g0""#] {
            assert!(Value::parse(half).is_err(), "{half}");
        }
    }

    #[test]
    fn what_is_not_json_is_an_error_and_no_panic() {
        for text in [
            "", " ", "{", "[1", "[1,]", "{\"a\"}", "{\"a\":}", "{a:1}", "\"a", "\"\\", "\"\\u1", "nul",
            "inf", "NaN", "+1", "1e999", "-", "1 2", "[1}", "\"\n\"", "é", ",",
        ] {
            assert!(Value::parse(text).is_err(), "{text:?}");
        }
    }

    /// Prevents: a message with a million brackets ends the program, which has no room for so many
    /// calls inside each other.
    #[test]
    fn too_deep_is_an_error() {
        assert!(Value::parse(&"[".repeat(1_000_000)).is_err());
        let deep = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
        assert!(Value::parse(&deep(MAX_DEPTH as usize)).is_ok());
        assert!(Value::parse(&deep(MAX_DEPTH as usize + 2)).is_err());
    }
}
