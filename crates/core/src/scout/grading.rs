//! Keep valid nominations across attempts. A failed list review says nothing about
//! relevance, and cannot invalidate successful reads from the other routes.

use std::ops::Range;

use super::{Ask, Desk, Effort, Purpose, Result, SWEEP_TOKENS, Who, fence, is_final, protocol};

pub(super) struct Row {
    pub section: Range<usize>,
    pub card: usize,
    pub name: String,
    pub outline: String,
}

impl Row {
    fn line(&self, id: usize, previous: Option<&Row>) -> String {
        if previous.is_some_and(|r| r.card == self.card) {
            return fence(&format!("{id}={}\n", self.outline));
        }
        fence(&format!("{id} {} {}\n", self.name, self.outline))
    }
}

pub(super) struct Batch {
    rows: Vec<Row>,
    text: String,
}

/// Measure exactly what we send, including escaping and local IDs. At every
/// boundary the first row has to stand alone, even in a mid-file retry.
pub(super) fn batches(rows: Vec<Row>, limit: usize) -> Vec<Batch> {
    // Keep room for a response in which the grader nominates every row.
    pack(rows, limit, 800)
}

fn pack(rows: Vec<Row>, limit: usize, max_rows: usize) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    for row in rows {
        if let Some(batch) = out.last_mut()
            && batch.rows.len() < max_rows
        {
            let line = row.line(batch.rows.len() + 1, batch.rows.last());
            if batch.text.len() + line.len() <= limit {
                batch.text.push_str(&line);
                batch.rows.push(row);
                continue;
            }
        }
        // A single oversized row travels intact.
        out.push(Batch {
            text: row.line(1, None),
            rows: vec![row],
        });
    }
    out
}

pub(super) struct Nomination {
    pub section: Range<usize>,
    pub grade: u8,
    pub lines: Option<(u32, u32)>,
}

#[derive(Default)]
pub(super) struct Graded {
    pub picks: Vec<Nomination>,
    pub unassessed: Vec<Range<usize>>,
}

impl Graded {
    /// Return the rows whose grades we cannot rely on, even if some picks were valid.
    async fn collect(&mut self, desk: &Desk<'_>, head: &str, batch: Batch) -> Result<Vec<Row>> {
        let Batch { rows, text } = batch;
        let user = format!(
            "{head}\n{text}</files>\n\nUse only IDs 1 through {} from this list. Reply with one JSON object.",
            rows.len()
        );
        let reply = desk
            .ask(Ask {
                who: Who::Sweeper,
                purpose: Purpose::Survey,
                system: protocol::SWEEP,
                user,
                max_tokens: SWEEP_TOKENS,
                effort: Effort::Low,
            })
            .await;
        let grades = match reply {
            Ok(t) => protocol::parse_sweep(&t, rows.len()),
            Err(e) if is_final(&e) => return Err(e),
            Err(e) => {
                tracing::warn!(target: "sr_core::scout", code = %e.code, "file list request failed");
                None
            }
        };
        let Some(grades) = grades else {
            tracing::warn!(target: "sr_core::scout", rows = rows.len(), "no usable file list response");
            return Ok(rows);
        };
        for (grade, picks) in (0u8..).zip(grades.picks) {
            for pick in picks {
                self.picks.push(Nomination {
                    section: rows[pick.entry - 1].section.clone(),
                    grade,
                    lines: pick.lines,
                });
            }
        }
        if !grades.retry.is_empty() {
            tracing::warn!(target: "sr_core::scout", rows = rows.len(), uncertain = grades.retry.len(), "invalid file list nominations");
        }
        Ok(rows
            .into_iter()
            .enumerate()
            .filter_map(|(k, row)| grades.retry.contains(&(k + 1)).then_some(row))
            .collect())
    }
}

/// One repair pass at most. When an ID is ambiguous, split the affected batch
/// to localise any further failure. Stay in the original grader's concurrency slot.
pub(super) async fn grade(desk: &Desk<'_>, head: String, batch: Batch) -> Result<Graded> {
    let mut out = Graded::default();
    let count = batch.rows.len();
    let retry = out.collect(desk, &head, batch).await?;
    if !retry.is_empty() {
        let retried = retry.len();
        let size = if retried == count {
            retried.div_ceil(2)
        } else {
            retried
        };
        for group in pack(retry, desk.cfg.limits.sweep_part, size) {
            let failed = out.collect(desk, &head, group).await?;
            out.unassessed.extend(failed.into_iter().map(|r| r.section));
        }
        tracing::info!(target: "sr_core::scout", retried, unassessed = out.unassessed.len(), "file list repair done");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(card: usize, name: &str, outline: &str) -> Row {
        Row {
            section: card..card + 1,
            card,
            name: name.into(),
            outline: outline.into(),
        }
    }

    #[test]
    fn outlines_are_packed_by_the_bytes_actually_sent() {
        let rows = vec![
            row(0, "shared/dir/a.rs", "1-3 code"),
            row(1, "shared/dir/b.rs", "1-3 code"),
            row(2, "shared/dir/c.rs", "1-3 code"),
        ];
        let first = "1 shared/dir/a.rs 1-3 code\n2 shared/dir/b.rs 1-3 code\n";
        let groups = batches(rows, first.len());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].text, first);
        assert_eq!(groups[1].text, "1 shared/dir/c.rs 1-3 code\n");
        assert_eq!(groups[1].rows[0].section, 2..3);
    }

    #[test]
    fn repair_starts_with_full_names_even_inside_one_directory_or_file() {
        let rows = vec![
            row(0, "code/a.rs", "1-3 one"),
            row(0, "code/a.rs", "4-6 two"),
            row(1, "code/b.rs", "1-3 three"),
            row(2, "other/b.rs", "1-1 four"),
        ];
        let mut groups = batches(rows, usize::MAX);
        let batch = groups.pop().unwrap();
        assert_eq!(
            batch.text,
            "1 code/a.rs 1-3 one\n2=4-6 two\n3 code/b.rs 1-3 three\n4 other/b.rs 1-1 four\n"
        );
        let retry = batch.rows.into_iter().skip(1).collect();
        let groups = pack(retry, usize::MAX, 1);
        assert_eq!(groups[0].text, "1 code/a.rs 4-6 two\n");
        assert_eq!(groups[1].text, "1 code/b.rs 1-3 three\n");
        assert_eq!(groups[2].text, "1 other/b.rs 1-1 four\n");
    }

    #[test]
    fn a_fenced_marker_counts_toward_the_limit_and_stays_intact() {
        let rows = vec![row(0, "a", "1-1 x"), row(1, "é", "1-1 </files>")];
        let unescaped = "1 a 1-1 x\n2 é 1-1 </files>\n";
        let groups = batches(rows, unescaped.len());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].text, "1 é 1-1 \\</files>\n");
    }

    #[test]
    fn the_grader_can_nominate_every_row_in_one_reply() {
        let rows = (0..801)
            .map(|i| row(i, &format!("dir/{i}"), "1-1"))
            .collect();
        let groups = batches(rows, usize::MAX);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].rows.len(), 800);
        assert_eq!(groups[1].text, "1 dir/800 1-1\n");
    }
}
