//! Lists of places in a result. The lead names facts by number, `[[3, 8-12]]`, and the engine
//! writes them out: hundreds of exact lines cost the model nothing and can't be mistyped.
//! `[[rest]]` stands for every fact the lead did not name, by file and lines only: nothing the
//! readers found is lost, for a few tokens each.

use std::collections::{BTreeMap, BTreeSet};

use super::Fact;

/// Replaces every `[[numbers]]` of the lead. On a line of its own it becomes a list, each fact at
/// most once in an answer. Prompts only expand places inside a sentence. `answer`: facts are shown as
/// `[n]`, whose place is in the sources. Other double brackets (wiki links) stay as they are.
pub(super) fn expand(
    text: &str,
    facts: &[Fact],
    name: impl Fn(&Fact) -> String,
    answer: bool,
) -> String {
    let by_n: BTreeMap<usize, &Fact> = facts.iter().map(|f| (f.n, f)).collect();
    let named = named(text, answer);
    let mut listed: BTreeSet<usize> = BTreeSet::new();
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let alone = line
            .trim()
            .trim_start_matches(['-', '*'])
            .trim()
            .trim_matches('`');
        if !answer {
            let marker = alone.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"));
            if whole(alone).is_none()
                && !marker.is_some_and(|s| s.trim().eq_ignore_ascii_case("rest"))
            {
                out.push(inline(line, &by_n, &name, false));
            }
        } else if alone.eq_ignore_ascii_case(REST) {
            out.extend(rest(facts, &named, &name));
        } else if let Some(numbers) = whole(alone) {
            let new: Vec<&Fact> = numbers
                .into_iter()
                .filter(|n| listed.insert(*n))
                .filter_map(|n| by_n.get(&n).copied())
                .collect();
            out.extend(new.into_iter().map(|f| format!("- {} [{}]", f.text, f.n)));
        } else {
            out.push(inline(line, &by_n, &name, answer));
        }
    }
    out.join("\n")
}

/// Every fact the lead did not name.
const REST: &str = "[[rest]]";
/// Places this close are one place in the rest list.
const REST_GAP: u32 = 3;

/// The facts the text names: in `[[...]]`, and in an answer also as `[n]`.
fn named(text: &str, answer: bool) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for piece in text.split("[[").skip(1) {
        if let Some((inside, _)) = piece.split_once("]]") {
            out.extend(numbers(inside).unwrap_or_default());
        }
    }
    if answer {
        for piece in text.split('[').skip(1) {
            if let Some((n, _)) = piece.split_once(']') {
                out.extend(n.trim().parse::<usize>().ok());
            }
        }
    }
    out
}

/// One line per file with the lines of its facts that nobody named. Facts that serve no need are
/// left out, and so is what a named fact already covers.
fn rest(facts: &[Fact], named: &BTreeSet<usize>, name: &impl Fn(&Fact) -> String) -> Vec<String> {
    let covered = |f: &Fact| {
        facts.iter().any(|x| {
            named.contains(&x.n)
                && x.file == f.file
                && x.line_start <= f.line_start
                && f.line_end <= x.line_end
        })
    };
    let mut files: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    for f in facts {
        if !named.contains(&f.n) && (f.essential || !f.needs.is_empty()) && !covered(f) {
            let at = (f.line_start, f.line_end);
            files.entry(name(f)).or_default().push(at);
        }
    }
    files
        .into_iter()
        .map(|(file, mut places)| {
            places.sort_unstable();
            let mut merged: Vec<(u32, u32)> = Vec::new();
            for (a, b) in places {
                match merged.last_mut() {
                    Some(last) if a <= last.1.saturating_add(REST_GAP) => last.1 = last.1.max(b),
                    _ => merged.push((a, b)),
                }
            }
            let at: Vec<String> = merged.into_iter().map(|(a, b)| range(a, b)).collect();
            format!("- `{file}`: {}", at.join(", "))
        })
        .collect()
}

/// The numbers of a text that is one `[[...]]` and nothing else.
fn whole(s: &str) -> Option<BTreeSet<usize>> {
    numbers(s.strip_prefix("[[")?.strip_suffix("]]")?)
}

fn numbers(s: &str) -> Option<BTreeSet<usize>> {
    let mut out = BTreeSet::new();
    for part in s.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once(['-', '\u{2013}']).unwrap_or((part, part));
        let (a, b) = (
            a.trim().parse::<usize>().ok()?,
            b.trim().parse::<usize>().ok()?,
        );
        // A typo like 3-99999 must not fill the memory.
        out.extend((a..=b).take(1_000));
    }
    (!out.is_empty()).then_some(out)
}

fn lines(f: &Fact) -> String {
    range(f.line_start, f.line_end)
}

fn range(a: u32, b: u32) -> String {
    if b > a {
        format!("{a}-{b}")
    } else {
        a.to_string()
    }
}

fn inline(
    line: &str,
    by_n: &BTreeMap<usize, &Fact>,
    name: &impl Fn(&Fact) -> String,
    answer: bool,
) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some((before, after)) = rest.split_once("[[") {
        out.push_str(before);
        let found = after.split_once("]]").and_then(|(inside, tail)| {
            if !answer && inside.trim().eq_ignore_ascii_case("rest") {
                Some((BTreeSet::new(), tail))
            } else {
                Some((numbers(inside)?, tail))
            }
        });
        let Some((numbers, mut tail)) = found else {
            out.push_str("[[");
            rest = after;
            continue;
        };
        if !answer
            && before.ends_with('`')
            && let Some(after_tick) = tail.strip_prefix('`')
        {
            out.pop();
            tail = after_tick;
        }
        let places: Vec<String> = numbers
            .iter()
            .filter_map(|n| by_n.get(n))
            .map(|f| {
                if answer {
                    format!("[{}]", f.n)
                } else {
                    format!("`{}:{}`", name(f), lines(f))
                }
            })
            .collect();
        out.push_str(&places.join(if answer { "" } else { ", " }));
        rest = tail;
    }
    out.push_str(rest);
    if answer {
        return out;
    }
    // A stray single citation after a word has no source table in a prompt.
    // Leave code, array subscripts and Markdown links alone.
    let mut prompt = String::new();
    let mut tail = out.as_str();
    while let Some((left, right)) = tail.split_once('[') {
        prompt.push_str(left);
        if left.ends_with(char::is_whitespace)
            && prompt.matches('`').count().is_multiple_of(2)
            && let Some((n, after)) = right.split_once(']')
            && (after.is_empty() || after.starts_with([' ', '.', ',', '!', '?', ')']))
            && let Some(f) = n.parse::<usize>().ok().and_then(|n| by_n.get(&n))
        {
            prompt.push_str(&format!("(`{}:{}`)", name(f), lines(f)));
            tail = after;
        } else {
            prompt.push('[');
            tail = right;
        }
    }
    prompt.push_str(tail);
    prompt
}

#[cfg(test)]
mod tests {
    use sr_common::ids::{FileId, FolderId};

    use super::*;

    fn fact(n: usize, path: &str, lines: (u32, u32), text: &str) -> Fact {
        Fact {
            n,
            file: FileId::new(),
            folder_id: FolderId::new(),
            folder: "Notes".into(),
            path: format!("/n/{path}"),
            rel_path: path.into(),
            line_start: lines.0,
            line_end: lines.1,
            quote: "q".into(),
            text: text.into(),
            needs: Vec::new(),
            essential: false,
        }
    }

    fn facts() -> Vec<Fact> {
        vec![
            fact(1, "a.rs", (3, 9), "opens the file"),
            fact(2, "a.rs", (20, 20), "closes it"),
            fact(3, "a.rs", (20, 20), "never fails"),
            fact(4, "b.md", (1, 2), "the rule"),
        ]
    }

    #[test]
    fn numbers_become_exact_places_each_once() {
        let f = facts();
        let name = |f: &Fact| f.rel_path.clone();
        let text = "Change:\n[[1-3, 4]]\nAlso see [[4]] and [[Daily note]].\n- [[4, 2, 77]]\nEnd";
        assert_eq!(
            expand(text, &f, name, false),
            "Change:\nAlso see `b.md:1-2` and [[Daily note]].\nEnd"
        );
        assert_eq!(
            expand("So [[1,2]].\n[[4]]", &f, name, true),
            "So [1][2].\n- the rule [4]"
        );
    }

    /// What the lead leaves out is passed on by file and lines; what serves nothing isn't.
    #[test]
    fn the_rest_is_compact_and_complete() {
        let file = FileId::new();
        let mut f = facts();
        for (n, path, at, need) in [
            (5, "c.rs", (40, 44), true),
            (6, "c.rs", (10, 12), true),
            (7, "c.rs", (14, 20), true),
            (8, "c.rs", (90, 91), false),
        ] {
            f.push(Fact {
                file,
                needs: if need { vec![1] } else { Vec::new() },
                ..fact(n, path, at, "x")
            });
        }
        let name = |f: &Fact| f.rel_path.clone();
        for x in &mut f[..4] {
            x.essential = true;
        }
        // Named in a sentence, in a list, or as [n] of an answer: not repeated.
        assert_eq!(
            expand("See [[4]].\n[[1-2]]\nAlso:\n[[rest]]", &f, name, false),
            "See `b.md:1-2`.\nAlso:"
        );
        assert_eq!(
            expand(
                "It opens [1], closes [2][3], rule [4].\n[[rest]]",
                &f,
                name,
                true
            ),
            "It opens [1], closes [2][3], rule [4].\n- `c.rs`: 10-20, 40-44"
        );
    }

    #[test]
    fn prompts_never_render_a_coverage_list() {
        let f = facts();
        let text = "Start in `[[1]]`.\n- [[2,3]]\n[[ rest ]]\nKeep `a [2]` and [1](url) [4].";
        assert_eq!(
            expand(text, &f, |f| f.rel_path.clone(), false),
            "Start in `a.rs:3-9`.\nKeep `a [2]` and [1](url) (`b.md:1-2`)."
        );
    }

    #[test]
    fn odd_numbers_do_no_harm() {
        let f = facts();
        let name = |f: &Fact| f.rel_path.clone();
        for (text, want) in [
            ("[[]]", "[[]]"),
            ("[[9-3]]", "[[9-3]]"),
            ("[[2-999999999999]]", ""),
            ("a [[1", "a [[1"),
            ("", ""),
        ] {
            assert_eq!(expand(text, &f, name, false), want, "{text}");
        }
    }
}
