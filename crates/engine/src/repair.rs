//! Self-heal for a damaged vector table (`ErrorCode::Corrupt`: "Repairing search index").
//!
//! A Lance table whose latest version references a file that is no longer on disk (see
//! [`sr_core::guard::is_missing_table_file`]), or that lost its watermark row, fails every read
//! and every commit the same way, so retrying never helps: indexing stops at "0 of N", removed
//! folders stay "Removing…", and the engine would not even start again (it reads every
//! watermark at start). The vector table is derived data (chunk texts are in the catalog), so
//! the repair replaces it instead:
//!
//! ```text
//! Corrupt error naming the table ─► between writer batches:
//!   ONE catalog transaction: retire the active index, a new empty index of the SAME model is
//!   active (watermark 0, so nothing still in the outbox is pruned before it is applied), and an
//!   upsert op for every indexed file ─► open (create) the new table ─► register it
//!   ─► notice "Repairing search index" ─► the writer embeds the files again; the notice goes
//!   once the outbox is empty ─► the damaged table is dropped once nothing holds it
//! ```
//!
//! Keyword search keeps working throughout (tantivy is untouched); results that need vectors
//! fill in as files are embedded again. The same repair runs at start ([`repair_at_start`]), in
//! the writer loop and in the maintenance pass ([`EngineHandle::repair_damaged_vectors`]).

use std::sync::Arc;

use sr_catalog::Catalog;
use sr_catalog::repo::profiles;
use sr_common::error::{Error, ErrorCode};
use sr_common::events::{EngineEvent, Notice};
use sr_core::index::{AnnConfig, CollectionStores, StoreRegistry, VectorStore, VectorTable};

use crate::EngineHandle;

/// Registered stores whose vector table the `Corrupt` error `e` is about (it names the table:
/// `…/vec_<id>.lance/data/…` or "vector table vec_<id> lost its watermark row").
fn named_in(registry: &StoreRegistry, e: &Error) -> Vec<CollectionStores> {
    if e.code != ErrorCode::Corrupt {
        return Vec::new();
    }
    let text = e.to_string(); // `[code] title (detail)`
    registry
        .all()
        .into_iter()
        .filter(|s| {
            let name = s.vectors.name();
            text.contains(&format!("{name}.lance/")) || text.contains(&format!("table {name} "))
        })
        .collect()
}

/// Replace the damaged vector table of `old.collection_id` with a new, empty one of the same
/// model and register it. The catalog switch and the re-queue of every indexed file are one
/// transaction, so a crash in between can never leave an empty table that nothing refills.
/// Returns `(retired table, files queued again)`.
async fn replace_table(
    cat: &Arc<Catalog>,
    vectors: &VectorStore,
    registry: &StoreRegistry,
    ann: &AnnConfig,
    old: &CollectionStores,
) -> Result<(Arc<VectorTable>, usize), Error> {
    let coll = old.collection_id;
    let now = i64::try_from(sr_common::events::now_ms()).unwrap_or(i64::MAX);
    let (new, files) = cat
        .write(move |c| {
            sr_catalog::atomic(c, |c| {
                let (new, _) = profiles::replace_active_index(c, coll, now)?;
                let files = crate::requeue_indexed_files(c, coll, now)?;
                Ok((new, files))
            })
        })
        .await?;
    let table = vectors
        .open_table(&new.lance_table, new.dims as usize, ann.clone())
        .await?;
    registry.register(CollectionStores {
        collection_id: coll,
        vectors: Arc::new(table),
        lexical: old.lexical.clone(),
        embedder: old.embedder.clone(),
    });
    tracing::warn!(
        target: "sr_engine::repair",
        collection = %coll,
        damaged = old.vectors.name(),
        new = %new.lance_table,
        files,
        "search index damaged; replaced it and reading the files again"
    );
    Ok((old.vectors.clone(), files))
}

/// The notice shown while the repair runs (title, body and action come from `Corrupt`).
fn repair_notice() -> Notice {
    Notice {
        code: ErrorCode::Corrupt,
        message: Error::new(ErrorCode::Corrupt).user_message(),
        fields: Vec::new(),
    }
}

/// At start, before the watermarks are copied into the catalog: replace every table the
/// `Corrupt` error `e` names. Returns the notice to show, or `None` if `e` named no registered
/// table (the caller then fails start with `e` as before). Nothing reads the retired tables in
/// a process that is still starting, so they are dropped at once.
pub(crate) async fn repair_at_start(
    cat: &Arc<Catalog>,
    vectors: &VectorStore,
    registry: &StoreRegistry,
    ann: &AnnConfig,
    e: &Error,
) -> Result<Option<Notice>, Error> {
    let damaged = named_in(registry, e);
    if damaged.is_empty() {
        return Ok(None);
    }
    for s in &damaged {
        let (retired, _) = replace_table(cat, vectors, registry, ann, s).await?;
        let name = retired.name().to_string();
        drop(retired);
        if let Err(e) = vectors.drop_table(&name).await {
            tracing::warn!(target: "sr_engine::repair", err = %e, "damaged table not dropped yet (startup GC retries)");
        }
    }
    Ok(Some(repair_notice()))
}

impl EngineHandle {
    /// Replace the vector tables a `Corrupt` store error names, between writer batches. Returns
    /// how many were replaced: 0 when `e` is another error or names no registered table (e.g. a
    /// concurrent caller repaired it first), so callers can simply try it on every failure.
    pub(crate) async fn repair_damaged_vectors(&self, e: &Error) -> Result<usize, Error> {
        if e.code != ErrorCode::Corrupt {
            return Ok(0);
        }
        let i = self.inner();
        let retired = i
            .writer
            .between_batches(async {
                let mut retired = Vec::new();
                for s in named_in(&i.registry, e) {
                    let (t, _) =
                        replace_table(&i.cat, &i.vectors, &i.registry, &i.cfg.ann, &s).await?;
                    retired.push(t);
                }
                Ok::<_, Error>(retired)
            })
            .await?;
        if retired.is_empty() {
            return Ok(0);
        }
        let n = retired.len();
        // The writer's upkeep must not keep the damaged tables alive (or maintain them).
        i.writer.release_unregistered().await;
        for t in retired {
            self.track_task(crate::reembed::drop_when_unused(
                i.vectors.clone(),
                t,
                crate::reembed::RETIRED_GC_AFTER,
            ));
        }
        self.show_repair_notice();
        i.writer_nudge.notify_one();
        Ok(n)
    }

    fn show_repair_notice(&self) {
        let notice = repair_notice();
        {
            let mut v = self
                .inner()
                .notices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if v.iter().any(|n| n.code == ErrorCode::Corrupt) {
                return;
            }
            v.push(notice.clone());
        }
        self.inner().bus.publish(EngineEvent::Notice { notice });
    }

    /// The writer applied everything: a repair (if one ran) is complete.
    pub(crate) fn repair_finished(&self) {
        let mut v = self
            .inner()
            .notices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = v.len();
        v.retain(|n| n.code != ErrorCode::Corrupt);
        if v.len() != before {
            tracing::info!(target: "sr_engine::repair", "search index repaired");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_corrupt_errors_name_tables() {
        let reg = StoreRegistry::new();
        let e = Error::new(ErrorCode::Internal).with_detail("vec_x.lance/data/y.lance not found");
        assert!(named_in(&reg, &e).is_empty());
    }
}
