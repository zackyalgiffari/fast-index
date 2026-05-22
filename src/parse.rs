use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Parser, Query, QueryCursor};

use crate::{compress, util::lang::Language};

/// (start_byte, end_byte, preserve) — absolute offsets into the source file.
/// `preserve == true` means the compressor should keep this comment as-is
/// (Rust `///` / `//!`, TS/JS `/** */`); otherwise it gets stripped.
pub type CommentSpan = (usize, usize, bool);

pub struct ParsedFile {
    pub symbols: Vec<Symbol>,
    pub comment_spans: Vec<CommentSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Trait,
    Interface,
    TypeAlias,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Interface => "interface",
            SymbolKind::TypeAlias => "type",
        }
    }

    fn from_capture(name: &str) -> Option<Self> {
        Some(match name {
            "function" => SymbolKind::Function,
            "method" => SymbolKind::Method,
            "class" => SymbolKind::Class,
            "struct" => SymbolKind::Struct,
            "enum" => SymbolKind::Enum,
            "trait" => SymbolKind::Trait,
            "interface" => SymbolKind::Interface,
            "type" => SymbolKind::TypeAlias,
            _ => return None,
        })
    }
}

#[derive(Debug)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub start_line: u32,
    pub end_line: u32,
    pub signature: String,
    pub body_compressed: String,
}

const RUST_QUERY: &str = r#"
(function_item name: (identifier) @name) @function
(struct_item   name: (type_identifier) @name) @struct
(enum_item     name: (type_identifier) @name) @enum
(trait_item    name: (type_identifier) @name) @trait
(type_item     name: (type_identifier) @name) @type
"#;

const TS_QUERY: &str = r#"
(function_declaration   name: (identifier) @name) @function
(method_definition      name: (property_identifier) @name) @method
(class_declaration      name: (type_identifier) @name) @class
(interface_declaration  name: (type_identifier) @name) @interface
(type_alias_declaration name: (type_identifier) @name) @type
"#;

const JS_QUERY: &str = r#"
(function_declaration name: (identifier) @name) @function
(method_definition    name: (property_identifier) @name) @method
(class_declaration    name: (identifier) @name) @class
"#;

const PY_QUERY: &str = r#"
(function_definition name: (identifier) @name) @function
(class_definition    name: (identifier) @name) @class
"#;

const GO_QUERY: &str = r#"
(function_declaration name: (identifier) @name) @function
(method_declaration   name: (field_identifier) @name) @method
(type_declaration (type_spec name: (type_identifier) @name)) @type
"#;

struct LangSlot {
    parser: Parser,
    query: Query,
}

impl LangSlot {
    fn new(lang: Language) -> Option<Self> {
        let (ts_lang, query_src) = match lang {
            Language::Rust => (tree_sitter_rust::LANGUAGE.into(), RUST_QUERY),
            Language::TypeScript => (tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), TS_QUERY),
            Language::JavaScript => (tree_sitter_javascript::LANGUAGE.into(), JS_QUERY),
            Language::Python => (tree_sitter_python::LANGUAGE.into(), PY_QUERY),
            Language::Go => (tree_sitter_go::LANGUAGE.into(), GO_QUERY),
            Language::Text => return None,
        };
        let mut parser = Parser::new();
        if parser.set_language(&ts_lang).is_err() {
            return None;
        }
        let query = Query::new(&ts_lang, query_src).ok()?;
        Some(Self { parser, query })
    }
}

pub struct LangParsers {
    rust: Option<LangSlot>,
    typescript: Option<LangSlot>,
    javascript: Option<LangSlot>,
    python: Option<LangSlot>,
    go: Option<LangSlot>,
}

impl LangParsers {
    pub fn new() -> Self {
        Self {
            rust: None,
            typescript: None,
            javascript: None,
            python: None,
            go: None,
        }
    }

    fn slot(&mut self, lang: Language) -> Option<&mut LangSlot> {
        let cell = match lang {
            Language::Rust => &mut self.rust,
            Language::TypeScript => &mut self.typescript,
            Language::JavaScript => &mut self.javascript,
            Language::Python => &mut self.python,
            Language::Go => &mut self.go,
            Language::Text => return None,
        };
        if cell.is_none() {
            *cell = LangSlot::new(lang);
        }
        cell.as_mut()
    }

    pub fn parse_file(&mut self, lang: Language, source: &str) -> ParsedFile {
        let Some(slot) = self.slot(lang) else {
            return ParsedFile {
                symbols: Vec::new(),
                comment_spans: Vec::new(),
            };
        };
        let Some(tree) = slot.parser.parse(source, None) else {
            return ParsedFile {
                symbols: Vec::new(),
                comment_spans: Vec::new(),
            };
        };
        let root = tree.root_node();
        let src_bytes = source.as_bytes();

        let mut comment_spans: Vec<CommentSpan> = Vec::new();
        collect_comments(root, source, lang, &mut comment_spans);

        let mut out = Vec::new();
        let mut cursor = QueryCursor::new();
        let capture_names = slot.query.capture_names();

        let mut matches = cursor.matches(&slot.query, root, src_bytes);
        while let Some(m) = matches.next() {
            let mut name_node: Option<Node> = None;
            let mut body_node: Option<Node> = None;
            let mut kind: Option<SymbolKind> = None;

            for cap in m.captures {
                let cap_name = capture_names[cap.index as usize];
                if cap_name == "name" {
                    name_node = Some(cap.node);
                } else if let Some(k) = SymbolKind::from_capture(cap_name) {
                    body_node = Some(cap.node);
                    kind = Some(k);
                }
            }

            let (Some(nn), Some(bn), Some(mut k)) = (name_node, body_node, kind) else {
                continue;
            };

            k = reclassify(lang, k, bn);

            let body_range = bn.byte_range();
            let body_start = body_range.start;
            let body = source.get(body_range.clone()).unwrap_or("").to_owned();
            let name = source.get(nn.byte_range()).unwrap_or("").to_owned();
            if name.is_empty() {
                continue;
            }

            let sig_raw = body
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim();
            let signature = if sig_raw.len() > 300 {
                let mut cut = 300;
                while !sig_raw.is_char_boundary(cut) {
                    cut -= 1;
                }
                format!("{}…", &sig_raw[..cut])
            } else {
                sig_raw.to_owned()
            };

            let body_compressed = compress::compress_body(&body, body_start, &comment_spans);

            out.push(Symbol {
                name,
                kind: k,
                start_line: bn.start_position().row as u32 + 1,
                end_line: bn.end_position().row as u32 + 1,
                signature,
                body_compressed,
            });
        }
        ParsedFile {
            symbols: out,
            comment_spans,
        }
    }
}

fn collect_comments(root: Node, source: &str, lang: Language, out: &mut Vec<CommentSpan>) {
    let mut cursor = root.walk();
    let mut visited = false;
    loop {
        if !visited {
            let node = cursor.node();
            let is_comment = node.kind().contains("comment");
            if is_comment {
                let r = node.byte_range();
                let text = source.get(r.clone()).unwrap_or("");
                let preserve = is_doc_comment(lang, text);
                out.push((r.start, r.end, preserve));
                // Skip children of a comment node — tree-sitter-rust splits
                // /// into outer_doc_comment_marker + inner content nodes,
                // and recursing would re-strip the inner text under the
                // (preserved) parent.
            } else if cursor.goto_first_child() {
                continue;
            }
        }
        if cursor.goto_next_sibling() {
            visited = false;
            continue;
        }
        if !cursor.goto_parent() {
            return;
        }
        visited = true;
    }
}

fn is_doc_comment(lang: Language, text: &str) -> bool {
    match lang {
        Language::Rust => text.starts_with("///") || text.starts_with("//!"),
        Language::TypeScript | Language::JavaScript => text.starts_with("/**"),
        _ => false,
    }
}

fn reclassify(lang: Language, kind: SymbolKind, node: Node) -> SymbolKind {
    match (lang, kind) {
        (Language::Rust, SymbolKind::Function) => {
            let mut n = node.parent();
            while let Some(p) = n {
                if p.kind() == "impl_item" {
                    return SymbolKind::Method;
                }
                n = p.parent();
            }
            SymbolKind::Function
        }
        (Language::Python, SymbolKind::Function) => {
            let mut n = node.parent();
            while let Some(p) = n {
                if p.kind() == "class_definition" {
                    return SymbolKind::Method;
                }
                n = p.parent();
            }
            SymbolKind::Function
        }
        _ => kind,
    }
}
