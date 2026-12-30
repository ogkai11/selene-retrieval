//! What a file is about, without a model: the names it defines (code), its headings (Markdown),
//! else its opening words. A long file is cut into parts, each with its own names, so a model can
//! pick the part that matters instead of the whole file. These are the lines of the map every
//! survey starts from ([`super`]).
//!
//! They are facts read from the text, never a judgement: what matters is the model's call.

use tree_sitter::{Node, Parser};

use super::{FileText, Part};
use crate::ingest::chunk::{CodeLang, ContentKind};

/// Longest single name or heading kept.
const MAX_NAME_CHARS: usize = 80;
/// Code past this is not parsed for its outline (the first part names the file well enough).
const MAX_PARSE_BYTES: usize = 1 << 20;
/// Syntax nodes looked at per file: bounds the work on generated code.
const MAX_NODES: usize = 60_000;

/// Inclusive, original file line numbers of a callable and any immediately
/// preceding documentation. A declaration can span multiple map sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Declaration {
    pub first_line: u32,
    pub last_line: u32,
    pub docs: Option<(u32, u32)>,
}

/// A file with extension `ext` as parts of at most `max_chars` characters (with line numbers),
/// cut between lines, each described in at most `max_outline` characters.
pub fn parts(ext: &str, file: &FileText, max_chars: usize, max_outline: usize) -> Vec<Part> {
    sections(ext, file, max_chars, max_outline, false).0
}

fn sections(
    ext: &str,
    file: &FileText,
    max_chars: usize,
    max_outline: usize,
    numbered: bool,
) -> (Vec<Part>, Vec<Declaration>) {
    let mut out: Vec<Part> = Vec::new();
    for (n, line) in &file.lines {
        let len = line.chars().count() + 7;
        match out.last_mut() {
            Some(p) if p.chars + len <= max_chars => {
                p.last_line = *n;
                p.chars += len;
            }
            _ => out.push(Part {
                first_line: *n,
                last_line: *n,
                chars: len,
                outline: String::new(),
                continuation: false,
            }),
        }
    }
    let text = file
        .lines
        .iter()
        .map(|l| l.1.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // Names carry the row in `text`; blank stretches are missing there, so map rows to numbers.
    let mut declarations = Vec::new();
    let names: Vec<(u32, String)> = match ContentKind::from_extension(ext) {
        ContentKind::Code(lang) => code_names(lang, &text, file, &mut declarations),
        ContentKind::Markdown => headings(&text),
        ContentKind::PlainText => Vec::new(),
    }
    .into_iter()
    .filter_map(|(row, name)| {
        let line = file.lines.get(row)?.0;
        Some((
            line,
            if numbered {
                format!("{line}:{name}")
            } else {
                name
            },
        ))
    })
    .collect();
    for p in &mut out {
        let here = |n: u32| p.first_line <= n && n <= p.last_line;
        p.outline = join_within(
            names.iter().filter(|x| here(x.0)).map(|x| x.1.as_str()),
            max_outline,
        );
        if p.outline.is_empty() {
            let start = file
                .lines
                .iter()
                .filter(|l| here(l.0))
                .map(|l| l.1.as_str());
            p.outline = opening_words(start, max_outline);
        }
    }
    (out, declarations)
}

/// Split each map entry into small, disjoint reading units without adding more
/// lines to the map. A grade can request a particular line range or the best
/// local match within the entry. Both use the same ids for deduplication and follow-ups.
pub fn passages(ext: &str, file: &FileText, section: usize, summary: usize) -> Vec<Part> {
    aligned_passages(ext, file, section, summary, std::iter::empty())
}

/// Partition on indexed chunk edges as well as section boundaries. A hit then
/// opens exactly the lines the embedder saw, without also opening the tail of
/// the preceding chunk and the start of the next one. Overlap stays shared.
pub fn aligned_passages(
    ext: &str,
    file: &FileText,
    section: usize,
    summary: usize,
    chunks: impl Iterator<Item = (u32, u32)>,
) -> Vec<Part> {
    aligned_with_declarations(ext, file, section, summary, chunks).0
}

/// Return the same passage map and, from the same parse, the callable ranges
/// in source order. Locating a passage never depends on a successful parse.
pub fn aligned_with_declarations(
    ext: &str,
    file: &FileText,
    section: usize,
    summary: usize,
    chunks: impl Iterator<Item = (u32, u32)>,
) -> (Vec<Part>, Vec<Declaration>) {
    const PASSAGE: usize = 720;
    let cuts: std::collections::HashSet<_> =
        chunks.flat_map(|(a, b)| [a, b.saturating_add(1)]).collect();
    let mut lines = file.lines.iter().peekable();
    let mut out: Vec<Part> = Vec::new();
    let (groups, declarations) = sections(ext, file, section, summary, true);
    for group in groups {
        let mut first = true;
        while let Some((n, line)) = lines.next_if(|(n, _)| *n <= group.last_line) {
            let chars = line.chars().count() + 7;
            if !first
                && !cuts.contains(n)
                && let Some(last) = out.last_mut()
                && last.chars + chars <= PASSAGE
            {
                last.last_line = *n;
                last.chars += chars;
            } else {
                out.push(Part {
                    first_line: *n,
                    last_line: *n,
                    chars,
                    outline: if first {
                        group.outline.clone()
                    } else {
                        String::new()
                    },
                    continuation: !first,
                });
                first = false;
            }
        }
    }
    (out, declarations)
}

fn clip(s: &str, max: usize) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        one_line
            .chars()
            .take(max.saturating_sub(1))
            .collect::<String>()
            + "…"
    }
}

fn join_within<'a>(names: impl Iterator<Item = &'a str>, max_chars: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for n in names {
        let len = n.chars().count() + if out.is_empty() { 0 } else { 2 };
        if used + len > max_chars {
            continue;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(n);
        used += len;
    }
    out
}

fn opening_words<'a>(lines: impl Iterator<Item = &'a str>, max_chars: usize) -> String {
    let mut words = String::new();
    for l in lines {
        words.push_str(l);
        words.push(' ');
        // Enough to fill the line; the rest of the part is never joined for it.
        if words.len() > max_chars * 4 {
            break;
        }
    }
    clip(&words, max_chars)
}

/// ATX headings outside fenced code, in order, with their row.
fn headings(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for (row, line) in text.split('\n').enumerate() {
        let t = line.trim_start();
        let mark = ["```", "~~~"].into_iter().find(|m| t.starts_with(m));
        match (fence, mark) {
            (Some(open), Some(m)) if open == m => fence = None,
            (None, Some(m)) => fence = Some(m),
            (None, None) if t.starts_with('#') => {
                let title = t.trim_start_matches('#');
                if title.starts_with(char::is_whitespace) && !title.trim().is_empty() {
                    let title = clip(title.trim().trim_end_matches('#'), MAX_NAME_CHARS);
                    out.push((row, title));
                }
            }
            _ => {}
        }
    }
    out
}

/// Defined names with their row, outermost first (breadth first), each once. Function bodies are
/// not entered, so locals never show; methods and fields follow the types that hold them.
fn code_names(
    lang: CodeLang,
    text: &str,
    file: &FileText,
    declarations: &mut Vec<Declaration>,
) -> Vec<(usize, String)> {
    let mut end = text.len().min(MAX_PARSE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let src = &text[..end];
    let mut parser = Parser::new();
    if parser.set_language(&lang.language()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(src, None) else {
        return Vec::new();
    };
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut level = vec![tree.root_node()];
    let mut visited = 0usize;
    while !level.is_empty() && visited < MAX_NODES {
        let mut next = Vec::new();
        for node in level {
            visited += 1;
            if visited >= MAX_NODES {
                break;
            }
            if defines(node.kind())
                && let Some(name) = name_of(node, src)
                && seen.insert(name.clone())
            {
                out.push((node.start_position().row, name));
            }
            if is_callable(node.kind()) {
                if let Some(d) = declaration(node, src, file) {
                    declarations.push(d);
                }
                continue;
            }
            let mut cur = node.walk();
            next.extend(node.named_children(&mut cur));
        }
        level = next;
    }
    declarations.sort_unstable_by_key(|d| (d.first_line, d.last_line));
    declarations.dedup();
    out
}

/// End positions are exclusive. Some grammars include the trailing newline
/// in a line comment, so its end can point to the following declaration.
fn last_row(node: Node<'_>) -> usize {
    let end = node.end_position();
    end.row.saturating_sub(usize::from(end.column == 0))
}

fn declaration(mut node: Node<'_>, src: &str, file: &FileText) -> Option<Declaration> {
    // A type signature or an incomplete body at the parse limit has no reliable end.
    if node.child_by_field_name("body")?.is_missing() || node.has_error() {
        return None;
    }
    // In e.g. `export const run = () => ...`, the documentation belongs to
    // the export. Don't absorb sibling variables from a shared declaration.
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "variable_declarator" | "export_statement" | "decorated_definition" => {}
            "lexical_declaration" | "variable_declaration" if parent.named_child_count() == 1 => {}
            _ => break,
        }
        node = parent;
    }
    let line = |row: usize| file.lines.get(row).map(|l| l.0);
    let first_line = line(node.start_position().row)?;
    let last_line = line(last_row(node))?;
    let mut start = first_line;
    while let Some(comment) = node.prev_named_sibling() {
        if !comment.kind().ends_with("comment")
            || line(last_row(comment)).and_then(|n| n.checked_add(1)) != Some(start)
        {
            break;
        }
        // A trailing comment belongs to the code on its own line.
        let prefix = &src[..comment.start_byte()];
        if !prefix.rsplit('\n').next()?.trim().is_empty() {
            break;
        }
        start = line(comment.start_position().row)?;
        node = comment;
    }
    Some(Declaration {
        first_line,
        last_line,
        docs: (start < first_line).then(|| (start, first_line - 1)),
    })
}

/// Grammar node kinds that introduce a name. Every grammar in use names them by these endings.
fn defines(kind: &str) -> bool {
    [
        "_item",
        "_declaration",
        "_definition",
        "_specifier",
        "_spec",
        "_declarator",
        "_signature",
    ]
    .iter()
    .any(|s| kind.ends_with(s))
        && !kind.starts_with("import")
        && !kind.starts_with("use_")
        && !kind.starts_with("extern_crate")
}

/// Nodes whose inside is a body, not a list of definitions.
fn is_callable(kind: &str) -> bool {
    ["function", "method", "constructor", "closure", "lambda"]
        .iter()
        .any(|k| kind.contains(k))
        && !kind.ends_with("_declarator")
}

/// The node's `name` field, or for C and C++ the identifier inside its nested declarators.
fn name_of(node: Node<'_>, src: &str) -> Option<String> {
    let mut n = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("declarator"))?;
    for _ in 0..6 {
        let Some(inner) = n
            .child_by_field_name("declarator")
            .or_else(|| n.child_by_field_name("name"))
        else {
            break;
        };
        n = inner;
    }
    let t = n.utf8_text(src.as_bytes()).ok()?.trim();
    // A pattern (`{ a, b } = …`, `(x, y)`) is not a name.
    (!t.is_empty() && !t.contains(['{', '[', '(', '\n', ' '])).then(|| clip(t, MAX_NAME_CHARS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> FileText {
        FileText {
            lines: (1..).zip(text.split('\n').map(str::to_string)).collect(),
        }
    }

    fn outline(ext: &str, text: &str, max: usize) -> String {
        let p = parts(ext, &file(text), usize::MAX, max);
        assert_eq!(p.len(), 1);
        p.into_iter().next().unwrap().outline
    }

    /// A long file is several lines on the map, each naming what is in that stretch.
    #[test]
    fn a_long_file_is_cut_and_every_part_names_its_own() {
        let src: String = (0..40)
            .map(|i| format!("fn step_{i}() {{\n    work({i});\n}}\n"))
            .collect();
        let p = parts("rs", &file(&src), 600, 400);
        assert!(p.len() > 2, "{}", p.len());
        assert!(p.iter().all(|x| x.chars <= 600));
        assert_eq!(p[0].first_line, 1);
        for w in p.windows(2) {
            assert_eq!(w[0].last_line + 1, w[1].first_line);
        }
        assert!(
            p[0].outline.starts_with("step_0, step_1"),
            "{}",
            p[0].outline
        );
        assert!(!p[1].outline.contains("step_0,"), "{}", p[1].outline);
        assert!(p.last().unwrap().outline.contains("step_39"));
        // Missing (blank) lines don't shift names into another part.
        let gaps = FileText {
            lines: vec![(1, "# One".into()), (500, "# Two".into())],
        };
        let p = parts("md", &gaps, 13, 100);
        assert_eq!(
            p.iter()
                .map(|x| (x.first_line, x.outline.as_str()))
                .collect::<Vec<_>>(),
            [(1, "One"), (500, "Two")]
        );
        assert!(parts("rs", &FileText::default(), 100, 100).is_empty());
    }

    #[test]
    fn code_shows_definitions_outermost_first_and_no_locals() {
        let rust = "use std::fmt;\npub struct Pool { idle_after: u64 }\nimpl Pool {\n  pub fn drain(&self) { let hidden = 1; fn inner() {} }\n}\nconst LIMIT: usize = 3;\nfn main() {}\n";
        let o = outline("rs", rust, 400);
        assert!(o.starts_with("Pool, LIMIT, main"), "{o}");
        assert!(o.contains("drain") && o.contains("idle_after"), "{o}");
        assert!(!o.contains("hidden") && !o.contains("inner"), "{o}");
    }

    #[test]
    fn exported_declaration_spans_disjoint_passages_and_preserves_index_lines() {
        let src = FileText {
            lines: vec![
                (15, "// Detached".into()),
                (20, "/** Save only with permission".into()),
                (21, " * or an explicit request. */".into()),
                (22, "export async function save(ok, asked) {".into()),
                (25, "  if (!ok && !asked) return false;".into()),
                (29, "  return true;".into()),
                (30, "}".into()),
            ],
        };
        let chunks = [(15, 21), (22, 22), (22, 25), (29, 30)];
        let (units, declarations) =
            aligned_with_declarations("js", &src, 70, 40, chunks.into_iter());
        assert_eq!(
            declarations,
            [Declaration {
                first_line: 22,
                last_line: 30,
                docs: Some((20, 21)),
            }]
        );
        assert!(
            units
                .iter()
                .any(|p| (p.first_line, p.last_line) == (22, 22))
        );
        assert_eq!(units.last().unwrap().last_line, 30);
    }

    #[test]
    fn inline_and_detached_comments_stay_with_their_own_code() {
        let src = file(
            "const old = 1; // old\n// first\n// second\nexport const run = () => {\n  return old;\n};\n// detached\n\nfunction stop() {}",
        );
        let (_, declarations) =
            aligned_with_declarations("ts", &src, 2000, 200, std::iter::empty());
        assert_eq!(
            declarations,
            [
                Declaration {
                    first_line: 4,
                    last_line: 6,
                    docs: Some((2, 3)),
                },
                Declaration {
                    first_line: 9,
                    last_line: 9,
                    docs: None,
                }
            ]
        );
    }

    #[test]
    fn duplicate_names_keep_both_bodies_and_text_has_no_declarations() {
        let src =
            file("impl A {\n    /// A's rule.\n    fn save() {}\n}\nimpl B {\n    fn save() {}\n}");
        let (_, declarations) =
            aligned_with_declarations("rs", &src, 2000, 200, std::iter::empty());
        assert_eq!(
            declarations,
            [
                Declaration {
                    first_line: 3,
                    last_line: 3,
                    docs: Some((2, 2)),
                },
                Declaration {
                    first_line: 6,
                    last_line: 6,
                    docs: None,
                }
            ]
        );
        let (_, docs) = aligned_with_declarations("txt", &src, 2000, 200, std::iter::empty());
        assert!(docs.is_empty());
    }

    #[test]
    fn every_grammar_names_its_definitions() {
        for (ext, src, want) in [
            (
                "ts",
                "export interface Hit { path: string }\nexport const run = () => { const local = 1 };\nclass A { go() {} }",
                ["Hit", "run", "A"],
            ),
            (
                "tsx",
                "export function Page() { return <div/> }\nconst X = 1;\ntype T = string;",
                ["Page", "X", "T"],
            ),
            (
                "js",
                "function a() {}\nconst b = 2;\nclass C {}",
                ["a", "b", "C"],
            ),
            (
                "py",
                "class Job:\n    def run(self):\n        x = 1\n\ndef main():\n    pass\n",
                ["Job", "run", "main"],
            ),
            (
                "go",
                "package p\nfunc Serve() {}\ntype Conn struct { id int }\nconst Max = 3\n",
                ["Serve", "Conn", "Max"],
            ),
            (
                "java",
                "class Box { int size; void open() {} }\ninterface Lid {}\nenum E { A }",
                ["Box", "Lid", "E"],
            ),
            (
                "cs",
                "class Box { public int Size { get; set; } void Open() {} }\ninterface ILid {}\nenum E { A }",
                ["Box", "ILid", "E"],
            ),
            (
                "cpp",
                "struct Vec { int x; };\nint add(int a, int b) { int local = 0; return a; }\nclass Q {};",
                ["Vec", "add", "Q"],
            ),
        ] {
            let o = outline(ext, src, 400);
            let (_, declarations) =
                aligned_with_declarations(ext, &file(src), 2000, 400, std::iter::empty());
            assert!(!declarations.is_empty(), "{ext}: missing callable");
            for w in want {
                assert!(o.split(", ").any(|n| n == w), "{ext}: {w} missing in {o:?}");
            }
            assert!(!o.contains("local"), "{ext}: {o}");
        }
    }

    #[test]
    fn markdown_shows_headings_and_other_text_its_opening_words() {
        let md = "# Title #\ntext\n```\n# not a heading\n```\n## Second part\n#no-space\n";
        assert_eq!(outline("md", md, 200), "Title, Second part");
        assert_eq!(
            outline("txt", "  Lease agreement\n\n between A and B ", 40),
            "Lease agreement between A and B"
        );
        // Markdown without headings, code without definitions: the opening words.
        assert_eq!(outline("md", "just a note", 40), "just a note");
        assert_eq!(outline("rs", "// only a comment", 40), "// only a comment");
        assert_eq!(outline("txt", "   ", 40), "");
    }

    #[test]
    fn the_line_stays_within_its_budget() {
        let src: String = (0..500)
            .map(|i| format!("fn function_number_{i}() {{}}\n"))
            .collect();
        let o = outline("rs", &src, 120);
        assert!(
            o.chars().count() <= 120 && o.starts_with("function_number_0, "),
            "{o}"
        );
        let long = "word ".repeat(400);
        assert!(outline("txt", &long, 60).chars().count() <= 60);
    }
}
