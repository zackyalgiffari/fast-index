use crate::parse::CommentSpan;

pub const MAX_LINE_CHARS: usize = 120;
pub const TRUNCATION_MARKER: &str = "[...truncated...]";

/// Strip non-preserved comments, trim trailing whitespace per line, and
/// collapse runs of consecutive blank lines into one. Pure function.
///
/// `body_start` is `body`'s byte offset within the original source file,
/// used to filter `comment_spans` to those overlapping `body`.
///
/// If compression somehow grows the text (pathological inputs), returns the
/// original body unchanged.
pub fn compress_body(body: &str, body_start: usize, comment_spans: &[CommentSpan]) -> String {
    let without_comments = strip_comment_spans(body, body_start, comment_spans);

    let mut result = String::with_capacity(without_comments.len());
    let mut prev_blank = false;
    for (idx, line) in without_comments.split('\n').enumerate() {
        let trimmed = truncate_line(line.trim_end());
        let is_blank = trimmed.is_empty();
        if is_blank && prev_blank {
            continue;
        }
        if idx > 0 {
            result.push('\n');
        }
        result.push_str(&trimmed);
        prev_blank = is_blank;
    }

    if result.len() > body.len() {
        body.to_owned()
    } else {
        result
    }
}

/// Compress source into searchable line records while preserving original line
/// numbers. Empty compressed lines are omitted from the index.
pub fn compress_lines(source: &str, comment_spans: &[CommentSpan]) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut byte_start = 0usize;

    for (idx, raw_line) in source.split_inclusive('\n').enumerate() {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let stripped = strip_comment_spans(line, byte_start, comment_spans);
        let compressed = truncate_line(stripped.trim());
        if !compressed.is_empty() {
            out.push((idx as u32 + 1, compressed));
        }
        byte_start += raw_line.len();
    }

    if source.is_empty() || source.ends_with('\n') {
        return out;
    }

    out
}

pub fn truncate_line(line: &str) -> String {
    if line.chars().count() <= MAX_LINE_CHARS {
        return line.to_owned();
    }

    let marker_len = TRUNCATION_MARKER.chars().count();
    let keep = MAX_LINE_CHARS.saturating_sub(marker_len);
    let mut truncated: String = line.chars().take(keep).collect();
    truncated.push_str(TRUNCATION_MARKER);
    truncated
}

fn strip_comment_spans(text: &str, text_start: usize, comment_spans: &[CommentSpan]) -> String {
    let text_end = text_start + text.len();
    let mut strip: Vec<(usize, usize)> = comment_spans
        .iter()
        .filter(|(s, e, preserve)| !preserve && *s < text_end && *e > text_start)
        .map(|(s, e, _)| {
            let local_s = s.saturating_sub(text_start);
            let local_e = e.saturating_sub(text_start).min(text.len());
            (local_s, local_e)
        })
        .filter(|(s, e)| s < e && text.is_char_boundary(*s) && text.is_char_boundary(*e))
        .collect();
    strip.sort();

    let mut without_comments = String::with_capacity(text.len());
    let mut i = 0;
    for (s, e) in &strip {
        if *s > i {
            if let Some(slice) = text.get(i..*s) {
                without_comments.push_str(slice);
            }
        }
        i = (*e).max(i);
    }
    if i < text.len() {
        if let Some(slice) = text.get(i..) {
            without_comments.push_str(slice);
        }
    }
    without_comments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::LangParsers;
    use crate::util::lang::Language;

    fn body_of<'a>(parsed: &'a crate::parse::ParsedFile, name: &str) -> &'a str {
        &parsed
            .symbols
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("symbol {name} not found in {:?}", names(parsed)))
            .body_compressed
    }

    fn names(parsed: &crate::parse::ParsedFile) -> Vec<&str> {
        parsed.symbols.iter().map(|s| s.name.as_str()).collect()
    }

    fn comments_of(parsed: &crate::parse::ParsedFile) -> &[crate::parse::CommentSpan] {
        &parsed.comment_spans
    }

    #[test]
    fn rust_line_comment_stripped() {
        let src = "fn f() {\n    // strip me\n    let x = 1;\n}\n";
        let parsed = LangParsers::new().parse_file(Language::Rust, src);
        let body = body_of(&parsed, "f");
        assert!(
            !body.contains("strip me"),
            "expected comment gone, got:\n{body}"
        );
        assert!(body.contains("let x = 1;"));
    }

    #[test]
    fn rust_doc_comment_preserved() {
        // /// inside an outer fn body so it falls inside the captured body range.
        let src =
            "fn outer() {\n    /// keep me\n    let x = 1;\n    // drop me\n    let y = 2;\n}\n";
        let parsed = LangParsers::new().parse_file(Language::Rust, src);
        let body = body_of(&parsed, "outer");
        assert!(body.contains("keep me"), "doc comment lost:\n{body}");
        assert!(
            !body.contains("drop me"),
            "regular comment survived:\n{body}"
        );
    }

    #[test]
    fn rust_string_with_slashes_survives() {
        let src = "fn f() {\n    let s = \"// not a comment\";\n}\n";
        let parsed = LangParsers::new().parse_file(Language::Rust, src);
        let body = body_of(&parsed, "f");
        assert!(
            body.contains("// not a comment"),
            "string bytes mutated:\n{body}"
        );
    }

    #[test]
    fn ts_line_comment_stripped_jsdoc_preserved() {
        let src =
            "function outer() {\n    /** keep */\n    let x = 1;\n    // drop\n    let y = 2;\n}\n";
        let parsed = LangParsers::new().parse_file(Language::TypeScript, src);
        let body = body_of(&parsed, "outer");
        assert!(body.contains("keep"), "jsdoc lost:\n{body}");
        assert!(!body.contains("drop"), "line comment survived:\n{body}");
    }

    #[test]
    fn python_hash_stripped_docstring_preserved() {
        let src = "def f():\n    \"\"\"keep me\"\"\"\n    x = 1  # drop me\n";
        let parsed = LangParsers::new().parse_file(Language::Python, src);
        let body = body_of(&parsed, "f");
        assert!(body.contains("keep me"), "docstring lost:\n{body}");
        assert!(!body.contains("drop me"), "# comment survived:\n{body}");
    }

    #[test]
    fn trailing_whitespace_trimmed() {
        let src = "fn f() {\n    let x = 1;   \n    let y = 2;\t\n}\n";
        let parsed = LangParsers::new().parse_file(Language::Rust, src);
        let body = body_of(&parsed, "f");
        for line in body.lines() {
            assert_eq!(
                line,
                line.trim_end(),
                "found trailing whitespace in:\n{body}"
            );
        }
    }

    #[test]
    fn blank_line_runs_collapsed() {
        let src = "fn f() {\n    let a = 1;\n\n\n\n    let b = 2;\n}\n";
        let parsed = LangParsers::new().parse_file(Language::Rust, src);
        let body = body_of(&parsed, "f");
        assert!(
            !body.contains("\n\n\n"),
            "blank runs not collapsed:\n{body}"
        );
        assert!(body.contains("\n\n"), "expected one blank line:\n{body}");
    }

    #[test]
    fn idempotent_recompression() {
        let fixtures: &[(Language, &str)] = &[
            (Language::Rust, "fn f() {\n    // c\n    let x = 1;\n}\n"),
            (
                Language::Python,
                "def f():\n    \"\"\"keep\"\"\"\n    x = 1  # drop\n",
            ),
            (Language::TypeScript, "function f() { /* drop */ }"),
        ];
        for (lang, src) in fixtures {
            let parsed = LangParsers::new().parse_file(*lang, src);
            let sym = &parsed.symbols.first().expect("at least one symbol");
            let once = sym.body_compressed.clone();
            let twice = compress_body(&once, 0, &[]);
            assert_eq!(
                once, twice,
                "not idempotent for {:?}:\nonce:\n{once}\ntwice:\n{twice}",
                lang
            );
        }
    }

    #[test]
    fn truncates_long_lines_with_marker() {
        let line = "x".repeat(MAX_LINE_CHARS + 20);
        let truncated = truncate_line(&line);
        assert_eq!(truncated.chars().count(), MAX_LINE_CHARS);
        assert!(truncated.ends_with(TRUNCATION_MARKER));
    }

    #[test]
    fn truncation_is_utf8_safe() {
        let line = "λ".repeat(MAX_LINE_CHARS + 20);
        let truncated = truncate_line(&line);
        assert_eq!(truncated.chars().count(), MAX_LINE_CHARS);
        assert!(truncated.ends_with(TRUNCATION_MARKER));
    }

    #[test]
    fn compressed_lines_strip_comments_and_keep_line_numbers() {
        let src = "fn f() {\n    let s = \"// not a comment\";\n    // drop\n    let x = 1;\n}\n";
        let parsed = LangParsers::new().parse_file(Language::Rust, src);
        let lines = compress_lines(src, comments_of(&parsed));
        assert!(lines
            .iter()
            .any(|(line, text)| *line == 2 && text.contains("\"// not a comment\"")));
        assert!(!lines.iter().any(|(_, text)| text.contains("drop")));
        assert!(lines
            .iter()
            .any(|(line, text)| *line == 4 && text == "let x = 1;"));
    }
}
