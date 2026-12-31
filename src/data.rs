use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use serde_json::Value;

use crate::manifest::{canonical_source, clean_text, within_limit};

const KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local",
    "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

enum Data {
    Nil,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Data>),
    Table(BTreeMap<String, Data>),
}

impl From<Value> for Data {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Data::Nil,
            Value::Bool(value) => Data::Bool(value),
            Value::Number(value) => Data::Number(value.as_f64().unwrap_or(f64::NAN)),
            Value::String(value) => Data::Text(value),
            Value::Array(items) => Data::List(items.into_iter().map(Data::from).collect()),
            Value::Object(map) => {
                Data::Table(map.into_iter().map(|(k, v)| (k, Data::from(v))).collect())
            }
        }
    }
}

impl From<toml::Value> for Data {
    fn from(value: toml::Value) -> Self {
        match value {
            toml::Value::Boolean(value) => Data::Bool(value),
            toml::Value::Integer(value) => Data::Number(value as f64),
            toml::Value::Float(value) => Data::Number(value),
            toml::Value::String(value) => Data::Text(value),
            toml::Value::Datetime(value) => Data::Text(value.to_string()),
            toml::Value::Array(items) => Data::List(items.into_iter().map(Data::from).collect()),
            toml::Value::Table(map) => {
                Data::Table(map.into_iter().map(|(k, v)| (k, Data::from(v))).collect())
            }
        }
    }
}

pub fn module_source(path: &Path, bytes: Vec<u8>) -> Option<Result<String, String>> {
    let parsed = match path.extension()?.to_str()? {
        "luau" | "lua" => return Some(canonical_source(bytes)),
        "json" | "jsonc" => clean_text(bytes).and_then(|text| {
            let value = serde_json::from_str::<Value>(&plain_json(&text));
            value.map(Data::from).map_err(|error| error.to_string())
        }),
        "toml" => clean_text(bytes).and_then(|text| {
            let table = text.parse::<toml::Table>();
            table
                .map(|table| Data::from(toml::Value::Table(table)))
                .map_err(|error| error.to_string())
        }),
        _ => return None,
    };
    Some(parsed.and_then(|data| {
        let mut source = String::from("return ");
        write_data(&mut source, &data, 0);
        within_limit(source)
    }))
}

pub fn plain_json(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut previous = ' ';
    let mut trailing = None;
    let mut rest = text.chars().peekable();
    while let Some(character) = rest.next() {
        match (character, rest.peek()) {
            ('/', Some('/')) => {
                while rest.next_if(|next| *next != '\n').is_some() {}
                continue;
            }
            ('/', Some('*')) => {
                let mut before = ' ';
                let mut is_closed = false;
                rest.next();
                plain.push_str("  ");
                for inner in rest.by_ref() {
                    plain.push(if inner == '\n' { '\n' } else { ' ' });
                    is_closed = before == '*' && inner == '/';
                    if is_closed {
                        break;
                    }
                    before = inner;
                }
                if !is_closed {
                    plain.push('/');
                }
                continue;
            }
            (' ' | '\t' | '\n' | '\r', _) => {
                plain.push(character);
                continue;
            }
            (',', _) => trailing = (!"[{:,".contains(previous)).then_some(plain.len()),
            (']' | '}', _) => {
                if let Some(at) = trailing.take() {
                    plain.replace_range(at..=at, " ");
                }
            }
            _ => trailing = None,
        }
        plain.push(character);
        previous = character;
        if character == '"' {
            let mut escaped = false;
            for inner in rest.by_ref() {
                plain.push(inner);
                if inner == '"' && !escaped {
                    break;
                }
                escaped = inner == '\\' && !escaped;
            }
        }
    }
    plain
}

fn is_name(key: &str) -> bool {
    !key.starts_with(|c: char| c.is_ascii_digit())
        && !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&key)
}

fn write_text(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..' ' => {
                let _ = write!(out, "\\{:03}", character as u32);
            }
            _ => out.push(character),
        }
    }
    out.push('"');
}

fn write_data(out: &mut String, data: &Data, depth: usize) {
    match data {
        Data::Nil => out.push_str("nil"),
        Data::Number(value) if value.is_nan() => out.push_str("0/0"),
        Data::Number(f64::INFINITY) => out.push_str("math.huge"),
        Data::Number(f64::NEG_INFINITY) => out.push_str("-math.huge"),
        Data::Number(value) => {
            let _ = write!(out, "{value}");
        }
        Data::Bool(value) => {
            let _ = write!(out, "{value}");
        }
        Data::Text(text) => write_text(out, text),
        Data::List(items) => {
            out.push('{');
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    out.push_str(", ");
                }
                write_data(out, item, depth);
            }
            out.push('}');
        }
        Data::Table(entries) => {
            out.push_str("{\n");
            for (key, value) in entries {
                out.push_str(&"\t".repeat(depth + 1));
                if is_name(key) {
                    out.push_str(key);
                } else {
                    out.push('[');
                    write_text(out, key);
                    out.push(']');
                }
                out.push_str(" = ");
                write_data(out, value, depth + 1);
                out.push_str(",\n");
            }
            out.push_str(&"\t".repeat(depth));
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::MAX_SOURCE_CHARS;

    fn module(name: &str, text: &str) -> Result<String, String> {
        module_source(Path::new(name), text.into()).expect("a data file")
    }

    #[test]
    fn data_becomes_a_module_that_returns_it() {
        let text = r#"{"b": [1, 2.5, "x", [], {}, null], "a b": {"end": true}, "a": -0.0}"#;
        let expected = "return {\n\ta = -0,\n\t[\"a b\"] = {\n\t\t[\"end\"] = true,\n\t},\n\tb = {1, 2.5, \"x\", {}, {\n\t}, nil},\n}";
        assert_eq!(module("A.json", text).unwrap(), expected);
        let toml = "b = [1]\na = 07:32:00\n[t]\nx = -inf\n";
        let expected =
            "return {\n\ta = \"07:32:00\",\n\tb = {1},\n\tt = {\n\t\tx = -math.huge,\n\t},\n}";
        assert_eq!(module("A.toml", toml).unwrap(), expected);
        assert!(module_source(Path::new("A.txt"), Vec::new()).is_none());
    }

    #[test]
    fn comments_and_trailing_commas_are_the_only_extras() {
        let text =
            "\u{feff}{ // one\r\n \"a\": \"//no, \\\" /*\", /* two\n */ \"b\": [1, 2, ], }\n";
        let expected = "return {\n\ta = \"//no, \\\" /*\",\n\tb = {1, 2},\n}";
        assert_eq!(module("A.jsonc", text).unwrap(), expected);
        for wrong in [
            "",
            "{a: 1}",
            "[,]",
            "[1,,]",
            "{\"a\":,}",
            "[1 2]",
            "1/**/2",
            "'a'",
            "1e999",
            "{} /*x",
        ] {
            let accepted = module("A.json", wrong);
            assert!(accepted.is_err(), "{wrong}: {accepted:?}");
        }
        let misplaced = module("A.json", "{\n/* é */ \"a\": x}").unwrap_err();
        assert!(misplaced.ends_with("at line 2 column 14"), "{misplaced}");
    }

    #[test]
    fn numbers_and_text_survive_exactly() {
        assert_eq!(
            module("A.json", "122.416294033786585").unwrap(),
            "return 122.41629403378658"
        );
        assert_eq!(
            module("A.json", r#""\u0001\u0000""#).unwrap(),
            r#"return "\001\000""#
        );
        let long = format!("\"{}\"", "x".repeat(MAX_SOURCE_CHARS));
        assert!(module("A.json", &long).is_err());
    }
}
