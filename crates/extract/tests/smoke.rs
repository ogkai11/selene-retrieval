//! Basic round trips through the real sandboxed worker, in both sandbox modes (Windows) or the
//! Seatbelt sandbox (macOS).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use sr_common::protocol::extract::DocKind;
use sr_extract_client::{ActiveSandbox, ExtractPool, ExtractSource, SandboxMode};

fn round_trips(mode: SandboxMode, stage_name: &str, profile: &str, want: ActiveSandbox) {
    let (exe, dll) = stage(stage_name);
    let prof = Profile::new(profile);
    let pool = ExtractPool::start(config(&exe, &dll, mode, &prof.0)).unwrap();
    let rt = rt();
    rt.block_on(async {
        let r = pool
            .extract(ExtractSource::Bytes(sample_pdf(3)), DocKind::Pdf)
            .await
            .unwrap();
        assert!(
            r.text.contains("Selene retrieval spike page 1"),
            "{:?}",
            r.text
        );
        assert_eq!(r.pages, Some(3));
        assert_eq!(
            r.sandbox,
            want,
            "fallback: {:?}",
            pool.stats().fallback_reason
        );

        let r = pool
            .extract(ExtractSource::Bytes(sample_docx()), DocKind::Docx)
            .await
            .unwrap();
        assert!(r.text.contains("Hello DOCX world."));
        let r = pool
            .extract(
                ExtractSource::Bytes(b"line 1\r\nline 2".to_vec()),
                DocKind::Code,
            )
            .await
            .unwrap();
        assert_eq!(r.text, "line 1\r\nline 2");
    });
    let pids = pool.spawned_pids();
    assert!(!pids.is_empty());
    pool.shutdown();
    assert!(
        pool.leaked_workers().is_empty(),
        "leaked {:?}",
        pool.leaked_workers()
    );
}

#[cfg(windows)]
#[test]
fn app_container_round_trips() {
    round_trips(
        SandboxMode::AppContainer,
        "smoke-ac",
        "smoke-ac",
        ActiveSandbox::AppContainer,
    );
}

#[cfg(windows)]
#[test]
fn low_integrity_round_trips() {
    round_trips(
        SandboxMode::LowIntegrity,
        "smoke-low",
        "smoke-low",
        ActiveSandbox::LowIntegrity,
    );
}

#[cfg(target_os = "macos")]
#[test]
fn seatbelt_round_trips() {
    round_trips(
        SandboxMode::Auto,
        "smoke-seatbelt",
        "smoke-seatbelt",
        ActiveSandbox::Seatbelt,
    );
}

fn wait_no_workers(pool: &ExtractPool) {
    let t = Instant::now();
    while !pool.live_workers().is_empty() {
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "worker never went away"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(pool.leaked_workers().is_empty(), "its process is gone too");
}

/// No worker process before the first file, one for it, none after the idle time, and one again
/// for the next file.
#[test]
fn workers_run_only_while_there_is_work() {
    let (exe, dll) = stage("smoke-idle");
    let prof = Profile::new("smoke-idle");
    let mut cfg = config(&exe, &dll, SandboxMode::AppContainer, &prof.0);
    cfg.idle_exit = Duration::from_millis(500);
    let pool = ExtractPool::start(cfg).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(pool.stats().spawns, 0);
    assert!(pool.spawned_workers().is_empty());
    for files in 1..=2 {
        let r = rt()
            .block_on(pool.extract(ExtractSource::Bytes(b"text".to_vec()), DocKind::Text))
            .unwrap();
        assert_eq!(r.text, "text");
        assert_eq!(pool.live_workers().len(), 1);
        assert_eq!(pool.stats().spawns, files);
        wait_no_workers(&pool);
    }
}

/// An `Auto` pool learns at start whether the AppContainer works here (`reduced protection` in
/// the status), without keeping a worker for it.
#[cfg(windows)]
#[test]
fn auto_pool_probes_the_sandbox_once_at_start() {
    let (exe, dll) = stage("smoke-probe");
    let prof = Profile::new("smoke-probe");
    let pool = ExtractPool::start(config(&exe, &dll, SandboxMode::Auto, &prof.0)).unwrap();
    let t = Instant::now();
    while pool.stats().spawns == 0 {
        assert!(t.elapsed() < Duration::from_secs(20), "no start-up probe");
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_no_workers(&pool);
    assert_eq!(pool.stats().spawns, 1);
    assert_eq!(pool.stats().sandbox, Some(ActiveSandbox::AppContainer));
}
