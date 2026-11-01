//! Python library modules (DEF-006): upload checks, function signatures and
//! template references, without a Python interpreter.
//!
//! The authoritative inspection runs in the transform worker (Python `ast`
//! and RestrictedPython, via `InspectPythonModuleWorkflow`). This module is
//! the API's own check, used when the worker cannot be reached (isolated
//! development, tests) and as a fast first pass. It works on logical lines
//! with strings and comments masked, which is enough for the rules a module
//! must follow: only allowlisted imports, no classes or decorators, no names
//! starting with `_`, only imports/constants/functions at the top level, and
//! at least one step function `def f(value, row, **settings)`.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Modules library code may import (the sandbox provides curated versions).
pub const ALLOWED_IMPORTS: &[&str] = &["datetime", "decimal", "json", "math", "re", "string"];
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;

static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]{0,63}$").unwrap());
static VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+(\.[0-9]+){0,2}$").unwrap());
static UNDERSCORE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^A-Za-z0-9_])(_[A-Za-z0-9_]*)").unwrap());
static FORBIDDEN_CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[^A-Za-z0-9_.])(exec|eval|compile|open|globals|locals|vars|getattr|setattr|delattr|input|breakpoint|print)\s*\(").unwrap()
});
static KEYWORD_STMT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[;:]\s*)(global|nonlocal)\s").unwrap());
static IMPORT_STMT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|;)\s*import\s+([^;]+)").unwrap());
static FROM_IMPORT_STMT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|;)\s*from\s+(\S+)\s+import\b").unwrap());
static DEF_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap());
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(\s*,\s*[A-Za-z][A-Za-z0-9_]*)*\s*(:[^=]+)?=[^=]").unwrap()
});

pub fn valid_name(name: &str) -> bool {
    NAME_RE.is_match(name)
}

pub fn valid_version(version: &str) -> bool {
    VERSION_RE.is_match(version)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Param {
    pub name: String,
    #[serde(default)]
    pub default: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Function {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub doc: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Inspection {
    pub ok: bool,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub functions: Vec<Function>,
    #[serde(default)]
    pub imports: Vec<String>,
}

/// One logical line: physical lines joined across brackets, triple-quoted
/// strings and backslash continuations, comments removed. `masked` has the
/// same length as `raw` with string contents blanked.
#[derive(Debug)]
struct Logical {
    line: usize,
    indent: usize,
    raw: Vec<char>,
    masked: Vec<char>,
}

impl Logical {
    fn masked_str(&self) -> String {
        self.masked.iter().collect::<String>().trim().to_string()
    }
}

fn logical_lines(source: &str) -> Result<Vec<Logical>, String> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut cur = Logical {
        line: 1,
        indent: 0,
        raw: vec![],
        masked: vec![],
    };
    let mut at_line_start = true;
    let mut line = 1usize;
    let mut depth: i32 = 0;
    let mut i = 0;
    let push = |cur: &mut Logical, out: &mut Vec<Logical>| {
        if cur.raw.iter().any(|c| !c.is_whitespace()) {
            out.push(std::mem::replace(
                cur,
                Logical {
                    line: 0,
                    indent: 0,
                    raw: vec![],
                    masked: vec![],
                },
            ));
        } else {
            cur.raw.clear();
            cur.masked.clear();
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if at_line_start {
            if c == ' ' || c == '\t' {
                cur.indent += 1;
                i += 1;
                continue;
            }
            at_line_start = false;
            cur.line = line;
        }
        match c {
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '"' | '\'' => {
                let triple = i + 2 < chars.len() && chars[i + 1] == c && chars[i + 2] == c;
                let width = if triple { 3 } else { 1 };
                let start_line = line;
                for _ in 0..width {
                    cur.raw.push(c);
                    cur.masked.push(c);
                }
                i += width;
                loop {
                    if i >= chars.len() {
                        return Err(format!(
                            "SyntaxError: line {start_line}: unterminated string"
                        ));
                    }
                    let d = chars[i];
                    if d == '\\' && i + 1 < chars.len() {
                        for k in 0..2 {
                            let ch = chars[i + k];
                            if ch == '\n' {
                                line += 1;
                            }
                            cur.raw.push(ch);
                            cur.masked.push(' ');
                        }
                        i += 2;
                        continue;
                    }
                    if d == c
                        && (!triple
                            || (i + 2 < chars.len() && chars[i + 1] == c && chars[i + 2] == c))
                    {
                        for _ in 0..width {
                            cur.raw.push(c);
                            cur.masked.push(c);
                        }
                        i += width;
                        break;
                    }
                    if d == '\n' {
                        if !triple {
                            return Err(format!(
                                "SyntaxError: line {start_line}: unterminated string"
                            ));
                        }
                        line += 1;
                    }
                    cur.raw.push(d);
                    cur.masked.push(' ');
                    i += 1;
                }
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return Err(format!("SyntaxError: line {line}: unmatched '{c}'"));
                }
            }
            '\\' if i + 1 < chars.len() && chars[i + 1] == '\n' => {
                cur.raw.push(' ');
                cur.masked.push(' ');
                line += 1;
                i += 2;
                continue;
            }
            '\n' => {
                line += 1;
                if depth == 0 {
                    push(&mut cur, &mut out);
                    cur.indent = 0;
                    at_line_start = true;
                } else {
                    cur.raw.push(' ');
                    cur.masked.push(' ');
                }
                i += 1;
                continue;
            }
            _ => {}
        }
        cur.raw.push(c);
        cur.masked.push(c);
        i += 1;
    }
    if depth != 0 {
        return Err("SyntaxError: unexpected end of file (unclosed bracket)".to_string());
    }
    push(&mut cur, &mut out);
    Ok(out)
}

/// Split `raw[start..end]` at top-level commas (per the masked text).
fn split_params(l: &Logical, start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut from = start;
    for i in start..end {
        match l.masked[i] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push((from, i));
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push((from, end));
    parts
}

fn python_literal(text: &str) -> Value {
    let t = text.trim();
    match t {
        "True" => return Value::Bool(true),
        "False" => return Value::Bool(false),
        "None" => return Value::Null,
        _ => {}
    }
    if let Ok(i) = t.parse::<i64>() {
        return json!(i);
    }
    if let Ok(f) = t.parse::<f64>() {
        if f.is_finite() {
            return json!(f);
        }
    }
    for q in ["\"\"\"", "'''", "\"", "'"] {
        if t.len() >= 2 * q.len() && t.starts_with(q) && t.ends_with(q) {
            let inner = &t[q.len()..t.len() - q.len()];
            if !inner.contains(q) {
                return Value::String(unescape(inner));
            }
        }
    }
    Value::String(t.to_string())
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// `inspect.cleandoc` for a docstring literal's text.
fn clean_doc(literal: &str) -> String {
    let t = literal.trim();
    let t = t.trim_start_matches(['r', 'u', 'R', 'U']);
    let inner = ["\"\"\"", "'''", "\"", "'"]
        .iter()
        .find(|q| t.len() >= 2 * q.len() && t.starts_with(**q) && t.ends_with(**q))
        .map(|q| &t[q.len()..t.len() - q.len()])
        .unwrap_or(t);
    let lines: Vec<&str> = inner.lines().collect();
    let Some((first, rest)) = lines.split_first() else {
        return String::new();
    };
    let margin = rest
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out: Vec<String> = vec![first.trim().to_string()];
    out.extend(
        rest.iter()
            .map(|l| l.get(margin..).unwrap_or("").trim_end().to_string()),
    );
    while out.first().is_some_and(|l| l.is_empty()) {
        out.remove(0);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    unescape(&out.join("\n"))
}

fn describe_function(l: &Logical, next: Option<&Logical>) -> Option<Function> {
    let masked: String = l.masked.iter().collect();
    let lead = masked.len() - masked.trim_start().len();
    let caps = DEF_HEADER.captures(masked.trim_start())?;
    let name = caps[1].to_string();
    let open = lead + caps.get(0)?.end() - 1;
    let mut depth = 0;
    let mut close = None;
    for i in open..l.masked.len() {
        match l.masked[i] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let mut positional = 0;
    let mut params = Vec::new();
    let mut keyword_only = false;
    for (a, b) in split_params(l, open + 1, close) {
        let raw: String = l.raw[a..b].iter().collect();
        let raw = raw.trim();
        if raw.is_empty() || raw == "/" {
            continue;
        }
        if raw == "*" {
            keyword_only = true;
            continue;
        }
        if raw.starts_with('*') {
            if !raw.starts_with("**") {
                keyword_only = true;
            }
            continue;
        }
        let eq = l.masked[a..b].iter().position(|c| *c == '=');
        let (head, default) = match eq {
            Some(k) => {
                let head: String = l.raw[a..a + k].iter().collect();
                let value: String = l.raw[a + k + 1..b].iter().collect();
                (head, Some(python_literal(&value)))
            }
            None => (raw.to_string(), None),
        };
        let pname = head.split(':').next().unwrap_or("").trim().to_string();
        if !keyword_only {
            positional += 1;
            if positional <= 2 {
                continue;
            }
        }
        params.push(Param {
            name: pname,
            default: default.unwrap_or(Value::Null),
        });
    }
    if positional < 2 {
        return None;
    }
    // A body on the same line has no docstring; otherwise the first
    // statement of the body, if it is a string literal.
    let after: String = l.masked[close..].iter().collect();
    let same_line_body = after
        .split_once(':')
        .map(|(_, rest)| !rest.trim().is_empty())
        .unwrap_or(false);
    let doc = match next {
        Some(n) if !same_line_body && n.indent > l.indent => {
            let m = n.masked_str();
            let m = m.trim_start_matches(['r', 'u', 'R', 'U']);
            if m.starts_with('"') || m.starts_with('\'') {
                clean_doc(&n.raw.iter().collect::<String>())
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };
    Some(Function { name, params, doc })
}

/// The API-side inspection (see module docs). Problems are reported in
/// `errors`; it never fails.
pub fn inspect(source: &str) -> Inspection {
    let mut errors: Vec<String> = Vec::new();
    if source.len() > MAX_SOURCE_BYTES {
        errors.push(format!(
            "module is larger than {} KiB",
            MAX_SOURCE_BYTES / 1024
        ));
        return finish(errors, vec![], vec![]);
    }
    let lines = match logical_lines(source) {
        Ok(l) => l,
        Err(e) => return finish(vec![e], vec![], vec![]),
    };
    let mut imports: Vec<String> = Vec::new();
    let mut functions = Vec::new();
    let allowed = ALLOWED_IMPORTS.join(", ");
    for (idx, l) in lines.iter().enumerate() {
        let m = l.masked_str();
        let n = l.line;
        for caps in IMPORT_STMT.captures_iter(&m) {
            for part in caps[1].split(',') {
                let module = part.split_whitespace().next().unwrap_or("").to_string();
                if module.is_empty() {
                    continue;
                }
                if !ALLOWED_IMPORTS.contains(&module.as_str()) {
                    errors.push(format!(
                        "line {n}: import of '{module}' is not allowed (allowed: {allowed})"
                    ));
                }
                imports.push(module);
            }
        }
        for caps in FROM_IMPORT_STMT.captures_iter(&m) {
            let module = caps[1].to_string();
            if !ALLOWED_IMPORTS.contains(&module.as_str()) {
                errors.push(format!(
                    "line {n}: import of '{module}' is not allowed (allowed: {allowed})"
                ));
            }
            imports.push(module);
        }
        if let Some(c) = UNDERSCORE_NAME.captures(&m) {
            errors.push(format!(
                "line {n}: \"{}\" is an invalid name because it starts with \"_\"",
                &c[2]
            ));
        }
        if let Some(c) = FORBIDDEN_CALL.captures(&m) {
            errors.push(format!(
                "line {n}: {}() is not available in the transformation sandbox",
                &c[2]
            ));
        }
        if KEYWORD_STMT.is_match(&m) {
            errors.push(format!("line {n}: global and nonlocal are not supported"));
        }
        let first_word = m
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        if first_word == "class" {
            errors.push(format!(
                "line {n}: classes are not supported; use functions"
            ));
        }
        if first_word == "async" || first_word == "await" {
            errors.push(format!("line {n}: async code is not supported"));
        }
        if l.indent > 0 {
            continue;
        }
        if m.starts_with('@') {
            errors.push(format!("line {n}: decorators are not supported"));
            continue;
        }
        if first_word == "def" {
            match describe_function(l, lines.get(idx + 1)) {
                Some(f) if !f.name.starts_with('_') => functions.push(f),
                _ => {}
            }
            continue;
        }
        let is_docstring = {
            let t = m.trim_start_matches(['r', 'u', 'R', 'U', 'b', 'B', 'f', 'F']);
            t.starts_with('"') || t.starts_with('\'')
        };
        let ok_top = matches!(first_word, "import" | "from" | "pass" | "class" | "async")
            || is_docstring
            || ASSIGNMENT.is_match(&m);
        if !ok_top {
            errors.push(format!(
                "line {n}: only imports, constants and functions are allowed at the top level of a module"
            ));
        }
    }
    if functions.is_empty() && errors.is_empty() {
        errors.push(
            "no step functions found: define at least one function like def normalize(value, row, **settings)"
                .to_string(),
        );
    }
    imports.sort();
    imports.dedup();
    finish(errors, functions, imports)
}

fn finish(errors: Vec<String>, functions: Vec<Function>, imports: Vec<String>) -> Inspection {
    let mut seen: Vec<String> = Vec::new();
    for e in errors {
        if !seen.contains(&e) {
            seen.push(e);
        }
    }
    Inspection {
        ok: seen.is_empty(),
        errors: seen,
        functions,
        imports,
    }
}

/// Version for an upload that names none: one more than the latest
/// (integer `n` -> `n+1`, `a.b` -> `a.(b+1)`, `a.b.c` -> `a.(b+1).0`).
pub fn next_version(latest: Option<&str>) -> String {
    let Some(latest) = latest else {
        return "1".to_string();
    };
    let parts: Vec<u64> = latest.split('.').filter_map(|p| p.parse().ok()).collect();
    match parts.as_slice() {
        [n] => (n + 1).to_string(),
        [a, b] => format!("{a}.{}", b + 1),
        [a, b, _] => format!("{a}.{}.0", b + 1),
        _ => "1".to_string(),
    }
}

/// Compare two versions numerically, part by part.
pub fn cmp_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |v: &str| -> Vec<u64> { v.split('.').filter_map(|p| p.parse().ok()).collect() };
    parse(a).cmp(&parse(b))
}

/// A library step referenced by a template definition.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct LibraryUse {
    pub module: String,
    pub version: String,
    pub function: String,
}

/// Every `{"lib": {...}}` step inside `$steps` pipelines of a definition.
pub fn library_uses(def: &Value) -> Vec<LibraryUse> {
    fn walk(v: &Value, out: &mut Vec<LibraryUse>) {
        match v {
            Value::Object(map) => {
                if let Some(Value::Array(steps)) = map.get("$steps") {
                    for s in steps {
                        if let Some(lib) = s.get("lib") {
                            let get = |k: &str| {
                                lib.get(k).and_then(Value::as_str).unwrap_or("").to_string()
                            };
                            out.push(LibraryUse {
                                module: get("module"),
                                version: get("version"),
                                function: get("function"),
                            });
                        }
                    }
                    return;
                }
                if map.contains_key("$literal") {
                    return;
                }
                for child in map.values() {
                    walk(child, out);
                }
            }
            Value::Array(items) => {
                for child in items {
                    walk(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(def, &mut out);
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELPERS: &str = r#""""Hotel data helpers."""
import re
from datetime import date

DIAL_CODES = {
    "PT": "+351",  # Portugal
    "JP": "+81",
}


def normalize_phone(value, row, default_country="PT"):
    """Phone number in E.164, e.g. +351912345678.

    Uses the row's country when the number has none.
    """
    digits = re.sub(r"[^0-9+]", "", value or "")
    return digits


def full_name(value, row, order='first last', *, upper=False, sep: str = " "):
    return order


def helper(x):
    return x


def year(value, row): return date.fromisoformat(value).year
"#;

    #[test]
    fn extracts_step_functions_settings_and_docs() {
        let out = inspect(HELPERS);
        assert!(out.ok, "{:?}", out.errors);
        let names: Vec<&str> = out.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["normalize_phone", "full_name", "year"]);
        let phone = &out.functions[0];
        assert_eq!(
            phone.params,
            vec![Param {
                name: "default_country".into(),
                default: json!("PT")
            }]
        );
        assert_eq!(
            phone.doc,
            "Phone number in E.164, e.g. +351912345678.\n\nUses the row's country when the number has none."
        );
        let full = &out.functions[1];
        assert_eq!(
            full.params,
            vec![
                Param {
                    name: "order".into(),
                    default: json!("first last")
                },
                Param {
                    name: "upper".into(),
                    default: json!(false)
                },
                Param {
                    name: "sep".into(),
                    default: json!(" ")
                },
            ]
        );
        assert_eq!(out.functions[2].doc, "");
        assert_eq!(out.imports, vec!["datetime", "re"]);
    }

    #[test]
    fn rejects_unsafe_and_invalid_modules() {
        let cases = [
            (
                "import os\ndef f(value, row):\n    return 1\n",
                "import of 'os'",
            ),
            (
                "import re, socket\ndef f(value, row):\n    return 1\n",
                "import of 'socket'",
            ),
            (
                "from subprocess import run\ndef f(value, row):\n    return 1\n",
                "'subprocess'",
            ),
            (
                "def f(value, row):\n    import os.path\n    return 1\n",
                "'os.path'",
            ),
            ("from . import x\ndef f(value, row):\n    return 1\n", "'.'"),
            ("class A:\n    pass\n", "classes are not supported"),
            ("@cache\ndef f(value, row):\n    return 1\n", "decorators"),
            (
                "def f(value, row):\n    return value.__class__\n",
                "\"__class__\"",
            ),
            ("_x = 1\ndef f(value, row):\n    return 1\n", "\"_x\""),
            ("def f(value, row):\n    return eval(value)\n", "eval()"),
            (
                "def f(value, row):\n    return open('/etc/passwd').read()\n",
                "open()",
            ),
            ("print('x')\ndef f(value, row):\n    return 1\n", "print()"),
            (
                "for i in range(3):\n    pass\ndef f(value, row):\n    return 1\n",
                "top level",
            ),
            ("x = foo(\n", "unclosed bracket"),
            (
                "s = 'abc\ndef f(value, row):\n    return 1\n",
                "unterminated string",
            ),
            ("def helper(x):\n    return x\n", "no step functions"),
        ];
        for (src, want) in cases {
            let out = inspect(src);
            assert!(!out.ok, "{src:?} should be rejected");
            assert!(
                out.errors.iter().any(|e| e.contains(want)),
                "{src:?}: {:?} should mention {want:?}",
                out.errors
            );
        }
    }

    #[test]
    fn strings_and_comments_do_not_trigger_rules() {
        let src = "NOTE = 'import os; _secret; eval(x)'  # import socket\n\ndef f(value, row):\n    \"\"\"Uses _private and open( in prose.\"\"\"\n    return value\n";
        let out = inspect(src);
        assert!(out.ok, "{:?}", out.errors);
        assert_eq!(out.functions[0].doc, "Uses _private and open( in prose.");
    }

    #[test]
    fn versions_increment_and_compare() {
        assert_eq!(next_version(None), "1");
        assert_eq!(next_version(Some("3")), "4");
        assert_eq!(next_version(Some("1.2")), "1.3");
        assert_eq!(next_version(Some("1.2.7")), "1.3.0");
        assert!(valid_version("1.2.0") && valid_version("12") && !valid_version("latest"));
        assert!(valid_name("hotel_helpers") && !valid_name("_x") && !valid_name("a-b"));
        assert_eq!(cmp_versions("1.10.0", "1.9.3"), std::cmp::Ordering::Greater);
    }

    #[test]
    fn finds_library_uses_in_definitions() {
        let def = json!({"steps": [{"mapping": {"payload": {
            "p": {"$from": "phone", "$steps": [
                {"fn": "builtin.trim"},
                {"lib": {"module": "hotel_helpers", "version": "1.2.0", "function": "normalize_phone"}}
            ]},
            "lit": {"$literal": {"$steps": [{"lib": {"module": "x", "version": "1", "function": "f"}}]}}
        }}}]});
        assert_eq!(
            library_uses(&def),
            vec![LibraryUse {
                module: "hotel_helpers".into(),
                version: "1.2.0".into(),
                function: "normalize_phone".into()
            }]
        );
    }
}
