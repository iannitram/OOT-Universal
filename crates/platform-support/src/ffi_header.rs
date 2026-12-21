// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Adapted from `iannitram/universal-libs` `crates/universal-core/src/ffi_header.rs`
//! @ `c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b`
//! + `cd94661cd5e274bf7afdfa5dbc17c45119c9acc7`
//! + `5b47dd61e27f255d181e83ae1bf67313c82a7e4a`
//!
//! (written for `iannitram/universal-libs`, a build lesson from a Windows port, 2026-12).
//!
//! Checks a generated C header for function declarations that are not the port's own.
//!
//! What it reads: function declarations (and definitions) at the top level of the header, with
//! `extern`, `static`/`inline`, pointer and multi-word return types (`unsigned long long`,
//! `const char *`), `__attribute__((...))`, and `__declspec(...)`. It skips comments,
//! preprocessor lines (with `\` continuations), `extern "C" {` guards, struct, union and enum
//! bodies (function-pointer fields are not functions), typedefs, and function-pointer variables.
//! It is a line-of-defence check for generated headers, not a C parser: a header full of macros
//! that expand into declarations is beyond it.
//!
//! ```
//! use oot_platform_support::ffi_header::foreign_symbols;
//!
//! let header = "int32_t oot_ok(void);\nextern int32_t fflush(void *stream);\n";
//! assert_eq!(foreign_symbols(header, "oot_"), vec!["fflush"]);
//! ```

/// The names of the functions `header` declares whose names do not start with `prefix`, in the
/// order they first appear, each once. Empty for a clean header.
pub fn foreign_symbols(header: &str, prefix: &str) -> Vec<String> {
    declared_functions(header)
        .into_iter()
        .filter(|name| !name.starts_with(prefix))
        .collect()
}

/// Every function `header` declares or defines at the top level, in the order they first
/// appear, each once.
pub fn declared_functions(header: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for statement in top_level_statements(&strip_comments_and_preprocessor(header)) {
        if let Some(name) = function_name(&statement) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// The header with comments replaced by a space and preprocessor lines (and their `\`
/// continuations) removed. String and character literals are kept as they are.
fn strip_comments_and_preprocessor(src: &str) -> String {
    let mut text = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for d in chars.by_ref() {
                    if d == '\n' {
                        text.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                for d in chars.by_ref() {
                    if d == '\n' {
                        text.push('\n');
                    }
                    if prev == '*' && d == '/' {
                        break;
                    }
                    prev = d;
                }
                text.push(' ');
            }
            '"' | '\'' => {
                text.push(c);
                let mut escaped = false;
                for d in chars.by_ref() {
                    text.push(d);
                    if escaped {
                        escaped = false;
                    } else if d == '\\' {
                        escaped = true;
                    } else if d == c || d == '\n' {
                        break;
                    }
                }
            }
            _ => text.push(c),
        }
    }

    let mut out = String::with_capacity(text.len());
    let mut continuing = false;
    for line in text.lines() {
        let directive = continuing || line.trim_start().starts_with('#');
        continuing = directive && line.trim_end().ends_with('\\');
        if !directive {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Splits the text into statements at the top level: text up to a `;`, or a function head
/// followed by a body. Brace blocks (struct bodies, function bodies) are left out of the
/// statement, `extern "C" {` guards are not blocks, and a `}` with no opening brace (a guard's
/// close) is ignored.
fn top_level_statements(src: &str) -> Vec<String> {
    let src = remove_extern_c_guards(src);
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                let target = if depth == 0 { Some(&mut current) } else { None };
                let mut lit = String::from(c);
                let mut escaped = false;
                for d in chars.by_ref() {
                    lit.push(d);
                    if escaped {
                        escaped = false;
                    } else if d == '\\' {
                        escaped = true;
                    } else if d == c || d == '\n' {
                        break;
                    }
                }
                if let Some(t) = target {
                    t.push_str(&lit);
                }
            }
            '{' => {
                if depth == 0 {
                    current.push(' ');
                }
                depth += 1;
            }
            '}' => {
                if depth == 0 {
                    continue;
                }
                depth -= 1;
                if depth == 0 && current.trim_end().ends_with(')') {
                    statements.push(std::mem::take(&mut current));
                }
            }
            ';' if depth == 0 => statements.push(std::mem::take(&mut current)),
            _ if depth == 0 => current.push(c),
            _ => {}
        }
    }
    statements.push(current);
    statements
}

/// The text with every `extern "C" {` opening replaced by a space. Their closing braces are left
/// to `top_level_statements`, which ignores a `}` at the top level.
fn remove_extern_c_guards(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find("extern") {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let starts_word = !before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = &from["extern".len()..];
        let after_c = after.trim_start().strip_prefix("\"C\"");
        if let (true, Some(tail)) = (starts_word, after_c) {
            if let Some(body) = tail.trim_start().strip_prefix('{') {
                out.push(' ');
                rest = body;
                continue;
            }
        }
        out.push_str("extern");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The identifier that ends just before byte `end`, skipping whitespace.
fn ident_before(s: &str, end: usize) -> &str {
    let head = s[..end].trim_end();
    let start = head
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident_char(c))
        .last()
        .map_or(head.len(), |(i, _)| i);
    &head[start..]
}

/// The byte index just past the `)` that closes the `(` at `open`, or the end of the text.
fn skip_parens(s: &str, open: usize) -> usize {
    let mut depth = 0usize;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ') =>_never_ignore' => {}
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return open + i + 1;
                }
            }
            _ => {}
        }
    }
    s.len()
}
