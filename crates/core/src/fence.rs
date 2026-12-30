//! Untrusted text inside our own tags: a file, a question or a chat message can't open or close a
//! block of a request we build.

/// `text` with a `\` before every `<`, `</`, `< /` … that opens one of `tags` (any case, followed
/// by anything that can't continue a tag name).
pub fn escape_with(text: &str, tags: &[&str]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 8);
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' && opens_tag(&text[i..], tags) {
            out.push_str(&text[last..i]);
            out.push('\\');
            last = i;
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// `<\s*\/?\s*(tags)` at the start of `s` (which starts with `<`), case-insensitive, followed by
/// the end of the text or any character that can't continue a tag name (S-09: also
/// `…</source` at the very end, `</source/`, `</source:`; Selene only checked whitespace / `>`).
fn opens_tag(s: &str, tags: &[&str]) -> bool {
    let rest = s[1..].trim_start();
    let rest = rest.strip_prefix('/').map_or(rest, str::trim_start);
    for tag in tags {
        if rest.len() >= tag.len()
            && rest.is_char_boundary(tag.len())
            && rest[..tag.len()].eq_ignore_ascii_case(tag)
        {
            match rest[tag.len()..].chars().next() {
                None => return true,
                Some(c) if !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')) => return true,
                _ => {}
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_of_a_tag_is_escaped_and_nothing_else() {
        let s = |t: &str| escape_with(t, &["source", "file_tree"]);
        assert_eq!(s("x </source"), "x \\</source");
        assert_eq!(s("</source/>"), "\\</source/>");
        assert_eq!(s("</source:x>"), "\\</source:x>");
        assert_eq!(s("<SOURCE\n"), "\\<SOURCE\n");
        assert_eq!(s("< /File_Tree attr=1>"), "\\< /File_Tree attr=1>");
        assert_eq!(
            s("<sources> <source-x> <source_y> <b> a < b"),
            "<sources> <source-x> <source_y> <b> a < b"
        );
        assert_eq!(s(""), "");
    }
}
