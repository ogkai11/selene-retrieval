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
    /// Renumber every request independently. A retry can start mid-file.
    pub fn line(&self, id: usize, previous: Option<usize>) -> String {
        if previous == Some(self.card) {
            format!("{id}={}\n", self.outline)
        } else {
            format!("{id} {} {}\n", self.name, self.outline)
        }
    }
}

pub(super) struct Nomination {
    pub section: Range<usize>,
    pub grade: u8,
    pub lines: Option<(u32, u32)>,
}

#[derive(Default)]
pub(super) struct Graded {
    pub picks: Vec<Nomination>,
    pub inspect: Vec<usize>,
    pub unassessed: Vec<Range<usize>>,
}

impl Graded {
    /// Return the rows whose grades we cannot rely on, even if some picks were valid.
    async fn collect<'a>(
        &mut self,
        desk: &Desk<'_>,
        head: &str,
        rows: &[&'a Row],
        paths: bool,
    ) -> Result<Vec<&'a Row>> {
        let mut text = String::new();
        let mut previous: Option<&Row> = None;
        for (k, row) in rows.iter().enumerate() {
            if paths {
                let name = match (
                    previous.and_then(|r| r.name.rsplit_once('/')),
                    row.name.rsplit_once('/'),
                ) {
                    (Some((a, _)), Some((b, file))) if a == b => format!("./{file}"),
                    _ => row.name.clone(),
                };
                text.push_str(&format!("{} {name}\n", k + 1));
            } else {
                text.push_str(&row.line(k + 1, previous.map(|r| r.card)));
            }
            previous = Some(row);
        }
        let user = format!(
            "{head}\n{}</files>\n\nUse only IDs 1 through {} from this list. Reply with one JSON object.",
            fence(&text),
            rows.len()
        );
        let reply = desk
            .ask(Ask {
                who: Who::Sweeper,
                purpose: Purpose::Survey,
                system: if paths {
                    protocol::PATHS
                } else {
                    protocol::SWEEP
                },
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
        let Some(mut grades) = grades else {
            tracing::warn!(target: "sr_core::scout", rows = rows.len(), "no usable file list response");
            return Ok(rows.to_vec());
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
        if paths {
            self.inspect
                .extend(grades.inspect.iter().map(|n| rows[n - 1].card));
        } else if !grades.inspect.is_empty() {
            grades.retry.extend(grades.inspect);
        }
        if !grades.retry.is_empty() {
            tracing::warn!(target: "sr_core::scout", rows = rows.len(), uncertain = grades.retry.len(), "invalid file list nominations");
        }
        Ok(grades.retry.into_iter().map(|n| rows[n - 1]).collect())
    }
}

/// One repair pass at most. When an ID is ambiguous, split the affected batch
/// to localise any further failure. Stay in the original grader's concurrency slot.
pub(super) async fn grade(
    desk: &Desk<'_>,
    head: String,
    rows: Vec<Row>,
    paths: bool,
) -> Result<Graded> {
    let mut out = Graded::default();
    let all: Vec<_> = rows.iter().collect();
    let retry = out.collect(desk, &head, &all, paths).await?;
    if paths {
        // If a compact list fails, grade the affected rows with the full outlines.
        out.inspect.extend(retry.iter().map(|r| r.card));
        return Ok(out);
    }
    if !retry.is_empty() {
        let size = if retry.len() == all.len() {
            retry.len().div_ceil(2)
        } else {
            retry.len()
        };
        for group in retry.chunks(size) {
            let failed = out.collect(desk, &head, group, false).await?;
            out.unassessed
                .extend(failed.iter().map(|r| r.section.clone()));
        }
        tracing::info!(target: "sr_core::scout", retried = retry.len(), unassessed = out.unassessed.len(), "file list repair done");
    }
    Ok(out)
}
