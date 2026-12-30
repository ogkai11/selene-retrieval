//! Sessions of the bundled model are loaded on demand, once, and dropped when idle.
#![cfg(feature = "local")]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test code (clippy.toml allows both in tests)

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use sr_common::error::ErrorCode;
use sr_common::tier::{EpActive, EpPlan, MINIMUM};
use sr_providers::local::{IdleUnload, LocalEmbedder, LocalOptions, min_cosine};
use sr_providers::{EmbedKind, EmbeddingProvider, EpReason, MemorySink, ProviderEvent};

const QUERY: &str = "how do I rebuild the vector index?";

fn opts_idle(documents: u64, queries: u64) -> Option<LocalOptions> {
    let mut o = common::opts(&common::model_dir()?, EpPlan::Cpu);
    o.idle = IdleUnload {
        documents: Duration::from_millis(documents),
        queries: Duration::from_millis(queries),
    };
    Some(o)
}

fn wait_unloaded(e: &LocalEmbedder) {
    let t = Instant::now();
    while e.loaded_sessions() > 0 {
        assert!(t.elapsed() < Duration::from_secs(20), "never unloaded");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn first_queries_load_one_session_and_idling_drops_it() {
    let Some(o) = opts_idle(200, 600) else {
        return;
    };
    let sink = MemorySink::new();
    let e = Arc::new(LocalEmbedder::open(o, sink.clone()).await.unwrap());
    // Everything the engine asks at start is known without a session.
    assert_eq!((e.loaded_sessions(), e.session_loads()), (0, 0));
    assert_eq!(e.dims(), 384);
    assert_eq!(e.variant_sha256(), MINIMUM.gpu_file.sha256);
    assert_eq!(e.max_batch(), MINIMUM.batch_cpu as usize);
    assert_eq!(e.active_ep(), EpActive::Cpu);
    assert_eq!(e.load_report().reason, EpReason::CpuPlan);
    assert!(sink.take().is_empty());

    // Eight callers at once wait for the same load.
    let start = Arc::new(Barrier::new(8));
    let callers: Vec<_> = (0..8)
        .map(|_| {
            let (e, start) = (e.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                e.embed_blocking(EmbedKind::Query, &[QUERY]).unwrap()
            })
        })
        .collect();
    let before: Vec<_> = callers.into_iter().map(|c| c.join().unwrap()).collect();
    assert_eq!(e.session_loads(), 1);
    assert!(matches!(
        sink.take().as_slice(),
        [ProviderEvent::EpChanged {
            from: None,
            to: EpActive::Cpu,
            reason_code: EpReason::CpuPlan,
            ..
        }]
    ));

    wait_unloaded(&e);
    let after = e.embed_blocking(EmbedKind::Query, &[QUERY]).unwrap();
    assert_eq!(e.session_loads(), 2, "loaded again after the unload");
    for b in &before {
        assert!(min_cosine(b, &after) >= 1.0 - 1e-6);
    }
    assert!(sink.take().is_empty(), "a reload is not a change of device");
}

#[test]
fn documents_go_idle_sooner_than_queries() {
    let Some(o) = opts_idle(200, 60_000) else {
        return;
    };
    let e = LocalEmbedder::load_blocking(o, MemorySink::new()).unwrap();
    assert_eq!(e.session_loads(), 1, "`load` loads at once");
    e.embed_blocking(EmbedKind::Doc, &["a document"]).unwrap();
    assert_eq!(e.session_loads(), 1);
    wait_unloaded(&e);
    e.embed_blocking(EmbedKind::Query, &[QUERY]).unwrap();
    e.embed_blocking(EmbedKind::Doc, &["a document"]).unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        (e.loaded_sessions(), e.session_loads()),
        (1, 2),
        "a recent query keeps the shared session"
    );
}

/// Unloads race with batches: nobody gets an error or a wrong vector.
#[test]
fn batches_survive_constant_unloading() {
    let Some(o) = opts_idle(1, 1) else {
        return;
    };
    let e = Arc::new(LocalEmbedder::load_blocking(o, MemorySink::new()).unwrap());
    let want = e.embed_blocking(EmbedKind::Query, &[QUERY]).unwrap();
    let callers: Vec<_> = (0..4)
        .map(|i| {
            let (e, want) = (e.clone(), want.clone());
            std::thread::spawn(move || {
                for _ in 0..4 {
                    let got = e.embed_blocking(EmbedKind::Query, &[QUERY]).unwrap();
                    assert!(min_cosine(&got, &want) >= 1.0 - 1e-6);
                    std::thread::sleep(Duration::from_millis(7 * i));
                }
            })
        })
        .collect();
    for c in callers {
        c.join().unwrap();
    }
    wait_unloaded(&e);
}

/// The start-up check finds missing and resized files; other damage is refused at the first load,
/// before ONNX Runtime sees a byte, and reported to the hook.
#[tokio::test(flavor = "multi_thread")]
async fn damaged_models_are_refused_at_open_or_at_the_first_load() {
    let Some(dir) = common::model_dir() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        std::fs::copy(f.path(), tmp.path().join(f.file_name())).unwrap();
    }
    let onnx = tmp.path().join("model_optimized.onnx");
    let mut bytes = std::fs::read(&onnx).unwrap();
    let reported = Arc::new(AtomicUsize::new(0));
    let open = || {
        let mut o = common::opts(tmp.path(), EpPlan::Cpu);
        let r = reported.clone();
        o.on_load_error = Some(Arc::new(move |_| {
            r.fetch_add(1, Ordering::SeqCst);
        }));
        LocalEmbedder::open(o, MemorySink::new())
    };

    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(&onnx, &bytes).unwrap();
    let e = open()
        .await
        .expect("right size: only the full check sees it");
    let err = e.embed_blocking(EmbedKind::Query, &[QUERY]).unwrap_err();
    assert_eq!(err.code, ErrorCode::ModelIntegrity);
    assert_eq!(err.ctx.model.as_deref(), Some(MINIMUM.model_id));
    assert_eq!((e.loaded_sessions(), e.session_loads()), (0, 0));
    assert_eq!(reported.load(Ordering::SeqCst), 1);

    std::fs::write(&onnx, &bytes[1..]).unwrap();
    assert_eq!(open().await.unwrap_err().code, ErrorCode::ModelIntegrity);
    std::fs::remove_file(&onnx).unwrap();
    assert_eq!(open().await.unwrap_err().code, ErrorCode::NotFound);
}
