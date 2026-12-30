//! The indexed files of a set of folders, as the survey reads them (`sr_core::scout`, Amendment 19):
//! the map (one card per file), whole texts, search, literal look-ups, and what the index can't
//! see right now.
//!
//! Everything comes from the catalog and the search stores, never from disk: the text of a PDF or
//! a Word file is there too, line numbers are the ones every other result shows, and what is not
//! indexed (secrets, ignored files, other folders) can't be reached.
//!
//! The map needs a line about every file, so the first survey of a folder reads all its text once;
//! the lines are then kept by content hash ([`Outlines`]) and only changed files are read again.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use futures::future::BoxFuture;
use sr_catalog::repo::chunks::{self, IndexedFile, TextPiece};
use sr_catalog::repo::{files, folders, status};
use sr_common::Result;
use sr_common::error::Error;
use sr_common::ids::{ContentHash, FileId, FolderId};
use sr_core::scout::outline::{Declaration, aligned_with_declarations};
use sr_core::scout::{Card, FileText, Focus, Found, Library, Part};

use crate::EngineHandle;
use crate::files::{join_rel, normalize_newlines};
use crate::handle::SearchArgs;

/// A map entry groups several independently searchable passages.
/// Keep them small enough that several related definitions fit in a single read.
const PART_CHARS: usize = 20_000;
/// Longest outline kept per part; a crowded map shows less of it.
const OUTLINE_CHARS: usize = 420;
/// Files read by one blocking task, and tasks at the same time.
const BATCH: usize = 256;
const TASKS: usize = 4;
/// Files remembered (a few MB at most); past it the memory starts over.
const MAX_OUTLINES: usize = 40_000;

/// Content and extension: the extension picks the grammar.
type OutlineKey = (ContentHash, String);
type Outline = (Vec<Part>, Vec<Declaration>);

/// Each file's lines on the map by content: a renamed or copied file keeps them.
#[derive(Debug, Default)]
pub(crate) struct Outlines(Mutex<HashMap<OutlineKey, Outline>>);

impl Outlines {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<OutlineKey, Outline>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// See the module docs. One per request; it remembers its cards.
pub(crate) struct ScopeLibrary {
    engine: EngineHandle,
    scope: Vec<FolderId>,
    /// `(folder, path)` → file, filled by [`Library::cards`].
    index: Mutex<HashMap<(FolderId, String), FileId>>,
    files: Mutex<Vec<FileId>>,
}

impl ScopeLibrary {
    pub(crate) fn new(engine: EngineHandle, scope: Vec<FolderId>) -> Self {
        Self {
            engine,
            scope,
            index: Mutex::new(HashMap::new()),
            files: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f` over the pieces of every file in `ids`, a few batches at a time, in order.
    async fn over_texts<T: Send + 'static>(
        &self,
        ids: Vec<FileId>,
        f: impl Fn(FileId, Vec<TextPiece>) -> T + Clone + Send + Sync + 'static,
    ) -> Result<Vec<T>> {
        use futures::{StreamExt, TryStreamExt, stream};
        let batches: Vec<Vec<FileId>> = ids.chunks(BATCH).map(<[FileId]>::to_vec).collect();
        let cat = self.engine.inner().cat.clone();
        let done: Vec<Vec<T>> = stream::iter(batches)
            .map(|batch| {
                let (cat, f) = (cat.clone(), f.clone());
                async move {
                    cat.read_async(move |c| {
                        batch
                            .into_iter()
                            .map(|id| Ok(f(id, chunks::file_pieces(c, id)?)))
                            .collect::<Result<Vec<T>>>()
                    })
                    .await
                }
            })
            .buffered(TASKS)
            .try_collect()
            .await?;
        Ok(done.into_iter().flatten().collect())
    }

    async fn outlines(&self, files: &[(FileId, ContentHash, String)]) -> Result<()> {
        let missing: Vec<(FileId, ContentHash, String)> = {
            let known = self.engine.inner().outlines.lock();
            let mut seen = HashSet::new();
            files
                .iter()
                .filter(|(_, h, e)| {
                    !known.contains_key(&(*h, e.clone())) && seen.insert((*h, e.clone()))
                })
                .cloned()
                .collect()
        };
        if missing.is_empty() {
            return Ok(());
        }
        let by_id: HashMap<FileId, (ContentHash, String)> = missing
            .iter()
            .map(|(id, h, e)| (*id, (*h, e.clone())))
            .collect();
        let ids = missing.iter().map(|m| m.0).collect();
        let exts = by_id.clone();
        let lines = self
            .over_texts(ids, move |id, pieces| {
                let ext = exts.get(&id).map(|x| x.1.as_str()).unwrap_or_default();
                (
                    id,
                    aligned_with_declarations(
                        ext,
                        &rebuild(&pieces),
                        PART_CHARS,
                        OUTLINE_CHARS,
                        pieces.iter().map(piece_lines),
                    ),
                )
            })
            .await?;
        let mut known = self.engine.inner().outlines.lock();
        if known.len() + lines.len() > MAX_OUTLINES {
            known.clear();
        }
        for (id, line) in lines {
            if let Some(key) = by_id.get(&id) {
                known.insert(key.clone(), line);
            }
        }
        Ok(())
    }
}

impl Library for ScopeLibrary {
    fn cards(&self) -> BoxFuture<'_, Result<Vec<Card>>> {
        Box::pin(async move {
            let scope = self.scope.clone();
            type Listed = Vec<(FolderId, String, std::path::PathBuf, Vec<IndexedFile>)>;
            let listed: Listed = self
                .engine
                .inner()
                .cat
                .read_async(move |c| {
                    let mut out = Vec::new();
                    for f in folders::folders(c)? {
                        if scope.contains(&f.id) {
                            let files = chunks::indexed_files(c, f.id)?;
                            out.push((f.id, f.settings.display_name, f.root_path, files));
                        }
                    }
                    Ok(out)
                })
                .await?;
            let keys: Vec<(FileId, ContentHash, String)> = listed
                .iter()
                .flat_map(|(_, _, _, files)| files)
                .map(|f| (f.file_id, f.content_hash, f.ext.clone()))
                .collect();
            self.outlines(&keys).await?;
            let known = self.engine.inner().outlines.lock();
            let mut cards = Vec::with_capacity(keys.len());
            for (folder_id, name, root, files) in listed {
                for f in files {
                    let (parts, declarations) = known
                        .get(&(f.content_hash, f.ext))
                        .cloned()
                        .unwrap_or_default();
                    cards.push(Card {
                        file: f.file_id,
                        folder_id,
                        folder: name.clone(),
                        path: join_rel(&root, &f.rel_path).to_string_lossy().into_owned(),
                        parts,
                        declarations,
                        rel_path: f.rel_path,
                    });
                }
            }
            drop(known);
            *self
                .index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = cards
                .iter()
                .map(|c| ((c.folder_id, c.rel_path.clone()), c.file))
                .collect();
            *self
                .files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                cards.iter().map(|c| c.file).collect();
            Ok(cards)
        })
    }

    fn texts(&self, files: Vec<FileId>) -> BoxFuture<'_, Result<HashMap<FileId, FileText>>> {
        Box::pin(async move {
            // Only files of this scope: ids come from the cards, this pins it.
            let mine: HashSet<FileId> = self
                .files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .copied()
                .collect();
            let mut seen = HashSet::new();
            let ids = files
                .into_iter()
                .filter(|f| mine.contains(f) && seen.insert(*f))
                .collect();
            Ok(self
                .over_texts(ids, |id, p| (id, rebuild(&p)))
                .await?
                .into_iter()
                .collect())
        })
    }

    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<Found>>> {
        Box::pin(async move {
            // The same limit MCP callers have; a long pasted request is searched by its start.
            let query: String = query.chars().take(4_000).collect();
            let out = self
                .engine
                .search(SearchArgs {
                    query,
                    max_results: u32::try_from(limit).ok(),
                    min_score: None,
                    folder_ids: Some(self.scope.clone()),
                    mode: None,
                    collapse_duplicates: None,
                })
                .await?;
            let index = self
                .index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut found = Vec::new();
            for h in out.hits {
                let mut add = |folder, path, line_start, line_end| {
                    if let Some(&file) = index.get(&(folder, path)) {
                        found.push(Found {
                            file,
                            line_start,
                            line_end,
                            text: h.snippet.clone(),
                        });
                    }
                };
                add(h.folder_id, h.rel_path, h.line_start, h.line_end);
                for copy in h.also_at {
                    add(
                        copy.folder_id,
                        copy.rel_path,
                        copy.line_start,
                        copy.line_end,
                    );
                }
            }
            Ok(found)
        })
    }

    fn focus<'a>(&'a self, needs: &'a [String]) -> BoxFuture<'a, Result<Vec<Focus>>> {
        Box::pin(async move {
            let scope = self.scope.clone();
            let files = self
                .files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let collections: HashSet<_> = self
                .engine
                .inner()
                .cat
                .read_async({
                    let scope = scope.clone();
                    move |c| {
                        Ok(folders::folders(c)?
                            .into_iter()
                            .filter(|f| scope.contains(&f.id))
                            .map(|f| f.collection_id)
                            .collect())
                    }
                })
                .await?;
            let stores = self.engine.inner().registry.all();
            let mut scores = HashMap::new();
            for store in stores
                .into_iter()
                .filter(|s| collections.contains(&s.collection_id))
            {
                let mut queries = Vec::new();
                // The ordinary need searches just populated this embedder's query cache.
                for need in needs {
                    queries.push(store.embedder.embed_query(need).await?);
                }
                let filter = sr_core::index::filter::Scope {
                    collections: vec![store.collection_id],
                    folders: Some(scope.clone()),
                };
                scores.extend(
                    crate::run_blocking(async move {
                        store.vectors.survey_scores(&filter, &queries).await
                    })
                    .await?,
                );
            }
            self.engine
                .inner()
                .cat
                .read_async(move |c| {
                    let mut focus = Vec::new();
                    for file in files {
                        for piece in chunks::file_chunks(c, file)? {
                            if let Some(&score) = scores.get(&piece.chunk_id) {
                                focus.push(Focus {
                                    file,
                                    lines: (piece.line_start, piece.line_end),
                                    score,
                                });
                            }
                        }
                    }
                    Ok(focus)
                })
                .await
        })
    }

    fn exact<'a>(
        &'a self,
        phrases: &'a [String],
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Vec<Found>>>> {
        Box::pin(async move {
            let wanted: Vec<String> = phrases.iter().map(|p| p.trim().to_lowercase()).collect();
            let ids = self
                .files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let n = wanted.len();
            let per_file = self
                .over_texts(ids, move |id, pieces| lines_with(id, &pieces, &wanted))
                .await?;
            let mut out: Vec<Vec<Found>> = vec![Vec::new(); n];
            for (k, f) in per_file.into_iter().flatten() {
                if out[k].len() < limit {
                    out[k].push(f);
                }
            }
            Ok(out)
        })
    }

    fn notes(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(self.engine.index_notes(Some(&self.scope), true))
    }
}

/// The lines of a file from its overlapping pieces: every byte once, numbers as indexed.
fn rebuild(pieces: &[TextPiece]) -> FileText {
    let mut lines: Vec<(u32, String)> = Vec::new();
    let mut covered = 0u64;
    for p in pieces {
        let mut skip = usize::try_from(covered.saturating_sub(p.byte_start)).unwrap_or(usize::MAX);
        if skip >= p.text.len() {
            continue;
        }
        while !p.text.is_char_boundary(skip) {
            skip += 1;
        }
        let (before, rest) = p.text.split_at(skip);
        let first = p.line_start + count_lines(before);
        // A piece that starts inside a line (a very long one was cut) continues it.
        let joins = p.byte_start <= covered && covered > 0;
        for (n, line) in (first..).zip(normalize_newlines(rest).split('\n')) {
            match lines.last_mut() {
                Some((last, text)) if *last == n => {
                    if !joins {
                        text.push(' ');
                    }
                    text.push_str(line);
                }
                _ => lines.push((n, line.to_string())),
            }
        }
        covered = covered.max(p.byte_end);
    }
    FileText { lines }
}

/// Chunk offsets are exclusive at the end. A trailing newline belongs
/// to the line it closes, even when the next chunk overlaps that line.
fn piece_lines(piece: &TextPiece) -> (u32, u32) {
    let text = piece.text.strip_suffix('\n').unwrap_or(&piece.text);
    (
        piece.line_start,
        piece.line_start.saturating_add(count_lines(text)),
    )
}

fn count_lines(s: &str) -> u32 {
    u32::try_from(s.bytes().filter(|b| *b == b'\n').count()).unwrap_or(u32::MAX)
}

/// `(phrase, line)` for every line that contains one of the lower-case `wanted`; each line once
/// per phrase although neighbouring pieces overlap.
fn lines_with(file: FileId, pieces: &[TextPiece], wanted: &[String]) -> Vec<(usize, Found)> {
    let mut out = Vec::new();
    let mut seen: HashSet<(usize, u32)> = HashSet::new();
    for p in pieces {
        let lower = p.text.to_lowercase();
        let hits: Vec<usize> = (0..wanted.len())
            .filter(|k| !wanted[*k].is_empty() && lower.contains(&wanted[*k]))
            .collect();
        if hits.is_empty() {
            continue;
        }
        for (n, line) in (p.line_start..).zip(p.text.split('\n')) {
            let low = line.to_lowercase();
            for &k in &hits {
                if low.contains(&wanted[k]) && seen.insert((k, n)) {
                    out.push((
                        k,
                        Found {
                            file,
                            line_start: n,
                            line_end: n,
                            text: line.trim().chars().take(400).collect(),
                        },
                    ));
                }
            }
        }
    }
    out
}

/// At most this many file names in one note.
const NOTE_NAMES: usize = 5;

impl EngineHandle {
    /// What the index can't see right now, one plain sentence each: a paused or unreachable
    /// folder, files still waiting, files left out and why. Empty when it sees everything. A
    /// result built on the index says nothing about these; without a note the gap is silent.
    /// `left_out` adds the files that are never searchable; without it only what makes results
    /// out of date is named (every search says that, so it stays short).
    pub async fn index_notes(
        &self,
        scope: Option<&[FolderId]>,
        left_out: bool,
    ) -> Result<Vec<String>> {
        let scope = scope.map(<[FolderId]>::to_vec);
        let notes = self
            .inner()
            .cat
            .read_async(move |c| {
                let mut out = Vec::new();
                for f in folders::folders(c)? {
                    if scope.as_ref().is_some_and(|s| !s.contains(&f.id)) {
                        continue;
                    }
                    let n = status::counts(c, f.id)?;
                    let name = &f.settings.display_name;
                    // Most urgent first: a paused folder may also have files waiting.
                    if f.paused {
                        out.push(format!(
                            "{name} is paused: files changed since it was paused are searched in their old form, and new ones are missing."
                        ));
                    } else if !f.available {
                        out.push(format!(
                            "{name} can't be reached right now, so its indexed text may be out of date."
                        ));
                    } else if n.pending_files > 0 {
                        out.push(format!(
                            "{name} is still being indexed: {} of {} files are searchable so far.",
                            n.indexed_files,
                            n.total_files()
                        ));
                    }
                    let lost = n.dead_files + n.skipped_files;
                    if left_out && lost > 0 {
                        let (_, rows) = files::skipped_page(
                            c,
                            f.id,
                            0,
                            u32::try_from(NOTE_NAMES).unwrap_or(5),
                        )?;
                        let names: Vec<String> = rows.into_iter().map(|r| r.rel_path).collect();
                        let more = lost.saturating_sub(names.len() as u64);
                        out.push(format!(
                            "{lost} file{} in {name} {} not searchable (unreadable, too large or a data file): {}{}.",
                            if lost == 1 { "" } else { "s" },
                            if lost == 1 { "is" } else { "are" },
                            names.join(", "),
                            if more > 0 { format!(" and {more} more") } else { String::new() }
                        ));
                    }
                    if left_out {
                        out.extend(other_types(name, &f.stats));
                    }
                }
                Ok(out)
            })
            .await?;
        Ok::<_, Error>(notes)
    }
}

/// Kinds named in the note about file types that are left out.
const NOTE_TYPES: usize = 8;

/// "9 files of other types in Notes are not searchable: .nsh (2), Makefile (1), …": what the last
/// scan of the folder left out only because of its type, most frequent first.
fn other_types(folder: &str, stats: &serde_json::Value) -> Option<String> {
    let mut kinds: Vec<(&String, u64)> = stats
        .get(sr_sync::reconcile::STAT_OTHER_TYPES)?
        .as_object()?
        .iter()
        .filter_map(|(k, n)| Some((k, n.as_u64()?)))
        .collect();
    let total: u64 = kinds.iter().map(|k| k.1).sum();
    if total == 0 {
        return None;
    }
    kinds.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let names: Vec<String> = kinds
        .iter()
        .take(NOTE_TYPES)
        .map(|(k, n)| format!("{k} ({n})"))
        .collect();
    Some(format!(
        "{total} file{} of other types in {folder} {} not searchable: {}{}.",
        if total == 1 { "" } else { "s" },
        if total == 1 { "is" } else { "are" },
        names.join(", "),
        if kinds.len() > NOTE_TYPES {
            ", …"
        } else {
            ""
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(byte_start: u64, line_start: u32, text: &str) -> TextPiece {
        TextPiece {
            byte_start,
            byte_end: byte_start + text.len() as u64,
            line_start,
            text: text.into(),
        }
    }

    #[test]
    fn passage_edges_match_inclusive_chunk_lines() {
        assert_eq!(piece_lines(&piece(0, 9, "a\r\nb\r\n")), (9, 10));
        assert_eq!(piece_lines(&piece(0, 9, "a\n\n")), (9, 10));
        assert_eq!(piece_lines(&piece(0, 9, "a\nb")), (9, 10));
    }

    #[test]
    fn overlapping_pieces_give_every_line_once() {
        // "one\ntwo\nthree\nfour\n\nsix" cut with an overlap and a trimmed blank line.
        let t = rebuild(&[
            piece(0, 1, "one\ntwo\nthree"),
            piece(4, 2, "two\nthree\nfour"),
            piece(20, 6, "six"),
        ]);
        let want = [
            (1, "one"),
            (2, "two"),
            (3, "three"),
            (4, "four"),
            (6, "six"),
        ];
        assert_eq!(t.lines, want.map(|(n, s)| (n, s.to_string())).to_vec());
        // A piece fully inside the last one adds nothing; Windows line ends are dropped.
        let t = rebuild(&[piece(0, 1, "a\r\nb\r\nc"), piece(3, 2, "b")]);
        assert_eq!(
            t.lines.iter().map(|l| l.1.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn a_line_cut_into_pieces_is_one_line_again() {
        let t = rebuild(&[
            piece(0, 1, "ab cd"),
            piece(3, 1, "cd ef"),
            piece(8, 1, "g\nnext"),
        ]);
        assert_eq!(
            t.lines,
            [(1, "ab cd efg".to_string()), (2, "next".to_string())]
        );
        let long = "é".repeat(4_000);
        let t = rebuild(&[piece(0, 1, &long)]);
        assert_eq!(t.lines[0].1, long);
        // An overlap that ends inside a character never panics.
        let t = rebuild(&[
            TextPiece {
                byte_end: 3,
                ..piece(0, 1, "éé")
            },
            piece(2, 1, "éx"),
        ]);
        assert_eq!(t.lines.len(), 1);
    }

    #[test]
    fn file_types_that_are_left_out_are_named() {
        let note = |v| other_types("Notes", &v);
        assert_eq!(
            note(serde_json::json!({"other_types": {".nsh": 2, "Makefile": 1, ".abc": 2}}))
                .unwrap(),
            "5 files of other types in Notes are not searchable: .abc (2), .nsh (2), Makefile (1)."
        );
        assert_eq!(
            note(serde_json::json!({"other_types": {".x": 1}})).unwrap(),
            "1 file of other types in Notes is not searchable: .x (1)."
        );
        for none in [
            serde_json::json!({}),
            serde_json::json!({"other_types": {}}),
        ] {
            assert_eq!(note(none), None);
        }
    }

    #[test]
    fn literal_look_ups_ignore_case_and_count_an_overlap_once() {
        let f = FileId::new();
        let p = [
            piece(0, 1, "Paused_At = 1\nx"),
            piece(0, 1, "Paused_At = 1\nx\npaused_at"),
        ];
        let hits = lines_with(
            f,
            &p,
            &["paused_at".into(), "nowhere".into(), String::new()],
        );
        assert_eq!(
            hits.iter()
                .map(|(k, f)| (*k, f.line_start))
                .collect::<Vec<_>>(),
            [(0, 1), (0, 3)]
        );
        assert_eq!(hits[0].1.text, "Paused_At = 1");
    }
}
