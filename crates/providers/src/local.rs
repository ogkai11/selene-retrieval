//! Local embedding provider: fastembed user-defined model (CLS pooling, bge query prefix) on the
//! statically linked ONNX Runtime, CPU always, DirectML when the [`EpPlan`] asks for it.
//!
//! Session ladder (Amendment 2, 3.7; §2.8). Never relies on ORT's implicit fallback:
//! 1. Verify the model bytes against their sha256 pins ([`crate::models::load_verified`]).
//! 2. Build a **CPU** session and run the 2-chunk canary on it (finite, `dims` check). A CPU
//!    failure is the only hard error: `ModelIncompatible` for a downloaded tier model (M2 keeps the
//!    current index), `Internal` for the bundled one.
//! 3. If the plan is DirectML and the GPU is allowed: load the verified `DirectML.dll`
//!    ([`crate::dml`], signature + version ≥ 1.15), build a DirectML session with
//!    `error_on_failure`, run the canary, require finite output and cosine ≥ [`CANARY_MIN_COS`]
//!    vs the CPU canary per vector. For `ProbeDirectMl` (iGPU / small dGPU), also require DirectML
//!    ≥ `probe_min_speedup`× the CPU on a timed batch. Any failure: keep the CPU session, emit
//!    `EpChanged` with the reason. Silent.
//! 4. During a run, a DirectML error (device removed, TDR, driver fault) rebuilds a fresh CPU
//!    session from re-verified files, re-runs the batch and emits `EpChanged{reason:
//!    RuntimeFault}`. The caller never sees the GPU error. (The engine counts these faults: 3 in
//!    24 h keep the adapter on the CPU until its driver changes, `sr_common::tier::GpuFaultLedger`.)
//!
//! When DirectML is active, documents run on the GPU and **queries on the CPU session** (Amendment
//! 4.27: one short query is faster on the CPU, and it never waits behind a GPU
//! batch). GPU batches are sized by `TierProfile` (capped by VRAM) and halved while a batch takes
//! longer than 500 ms ([`GpuBatchGovernor`]); GPU work pauses while [`LocalOptions::gpu_pause`]
//! says a fullscreen app is in front.
//!
//! **Outputs (O3).** fastembed's own extraction is f32-only. We call `TextEmbedding::transform`
//! and pool the raw ORT values ourselves, accepting `f32` and `f16` outputs (an fp16 graph exported
//! without `keep_io_types` emits f16 `last_hidden_state`). The pinned Standard/High fp16 files emit
//! f32 (measured, [`LoadReport::output_dtype`]), so both paths stay covered by tests.
//!
//! **Memory.** A session costs one to two times its model file (High: gigabytes), so sessions exist
//! only while they are used. [`LocalEmbedder::open`] checks the files cheaply and holds no session;
//! the first batch or query builds what it needs with the ladder above, from bytes that are
//! verified again on **every** load. A session that is not used for [`IdleUnload`] is dropped by a
//! small thread that runs only while one is loaded. A decision to stay on the CPU (runtime fault,
//! failed canary) outlives an unload; the GPU ladder's CPU reference vectors are kept, so a reload
//! of the GPU session needs no CPU session. While documents run on the GPU, a query loads only the
//! CPU session. [`LocalEmbedder::load`] runs the ladder at once (a search-model change must know
//! that the model works before it rebuilds the index with it).
//!
//! All model calls are blocking and run on tokio's blocking pool; one session per device behind a
//! mutex (ORT parallelises inside a run: intra-op threads = max(1, physical − 2) on the CPU). The
//! mutex is held while a session loads, runs or is dropped: callers wait for that one load, and a
//! running batch is never interrupted. Lock order: GPU slot, then CPU slot.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use fastembed::{
    ExecutionProviderDispatch, InitOptionsUserDefined, Pooling as FePooling, SingleBatchOutput,
    TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};
use futures::future::BoxFuture;
use sr_common::Result;
use sr_common::error::{Error, ErrorCode};
use sr_common::tier::{
    EpActive, EpPlan, GpuBatchGovernor, ModelFile, Pooling, Precision, Thresholds, TierProfile,
};
use tokio_util::sync::CancellationToken;

use crate::dml::{self, DmlModule};
use crate::embed::{
    EmbedKind, EmbeddingProfile, EmbeddingProvider, check_vectors, model_incompatible,
};
use crate::events::{EpReason, EventSink, NoopSink, ProviderEvent, internal};
use crate::models::{ModelPaths, VerifiedModel, check_present, load_verified};

/// Canary bar: DirectML vs CPU cosine per vector (Amendment 2).
pub const CANARY_MIN_COS: f32 = 0.999;

/// While paused for a fullscreen app, re-check this often.
pub const GPU_PAUSE_POLL: Duration = Duration::from_secs(2);

/// How long an unused session stays loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleUnload {
    /// After the last document batch (both devices).
    pub documents: Duration,
    /// After the last query (CPU session). Longer: a person or an AI app searches in bursts, and
    /// the first search after an unload pays the load.
    pub queries: Duration,
}

impl Default for IdleUnload {
    fn default() -> Self {
        Self {
            documents: Duration::from_secs(60),
            queries: Duration::from_secs(3 * 60),
        }
    }
}

/// Called with the error when a model file or its CPU session turns out to be unusable on load.
pub type LoadErrorHook = Arc<dyn Fn(&Error) + Send + Sync>;

/// The 2-chunk canary: one short query-like text and one long multi-sentence chunk (exercises a
/// longer sequence shape than the short one).
pub const CANARY: [&str; 2] = [
    "How do I rebuild the vector index after changing the embedding model?",
    "Selene Retrieval indexes local folders for search. Each file is split into chunks of about \
     four hundred tokens with a small overlap, every chunk is embedded once, and identical text \
     anywhere in a collection reuses the stored vector. Searches combine dense vectors with BM25 \
     keyword scores using reciprocal rank fusion, then hydrate line ranges and snippets from the \
     catalog. fn main() { let index = open(\"C:\\\\data\\\\index\"); index.search(\"query\", 10); }",
];

/// Test-only fault injection (forced-failure tests). `None` in production.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FaultInjection {
    #[default]
    None,
    /// DirectML canary output replaced by NaN after a real DirectML session ran it.
    DmlCanaryNonFinite,
    /// DirectML canary vectors perturbed so the cosine vs CPU falls below the bar.
    DmlCanaryMismatch,
    /// The first DirectML embed run fails (driver fault / device removed simulation).
    DmlRunFailsOnce,
    /// Every DirectML batch takes 550 ms longer (drives the > 500 ms halving rule on a fast GPU).
    DmlSlowBatches,
}

/// "Pause GPU work now" (fullscreen D3D app / presentation in front). Called before every GPU
/// batch; must be cheap (the engine passes `sr_providers::dxgi::foreground_busy`).
pub type GpuPauseHook = Arc<dyn Fn() -> bool + Send + Sync>;

/// Everything [`LocalEmbedder::load`] needs. Build with [`LocalOptions::new`].
#[derive(Clone)]
pub struct LocalOptions {
    pub tier: &'static TierProfile,
    /// The sticky variant file (the index's `variant_sha256`; for a new index
    /// `tier.file_for_new_index(gpu_resolved)`).
    pub file: ModelFile,
    pub paths: ModelPaths,
    /// From `select_tier` (TierDecision.ep), adjusted by `sr_common::tier::effective_ep`.
    pub ep: EpPlan,
    /// Advanced "Use graphics card": `true` = Auto (default), `false` = Off.
    pub use_gpu: bool,
    /// Dedicated VRAM of the plan's adapter (caps the GPU batch, 3.6). `None` = uncapped tier batch.
    pub dedicated_vram: Option<u64>,
    pub physical_cores: u32,
    /// Where `DirectML.dll` may come from (default: exe dir, then System32).
    pub dml_search_dirs: Vec<PathBuf>,
    pub thresholds: Thresholds,
    /// Pause GPU batches while this returns true (`None` = never pause).
    pub gpu_pause: Option<GpuPauseHook>,
    pub idle: IdleUnload,
    /// Told about an unusable model (`None` = nobody): with [`LocalEmbedder::open`] that shows up
    /// only at the first use, long after start.
    pub on_load_error: Option<LoadErrorHook>,
    #[doc(hidden)]
    pub fault: FaultInjection,
}

impl std::fmt::Debug for LocalOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalOptions")
            .field("model", &self.tier.model_id)
            .field("file", &self.file.path)
            .field("ep", &self.ep)
            .field("use_gpu", &self.use_gpu)
            .field("dedicated_vram", &self.dedicated_vram)
            .field("physical_cores", &self.physical_cores)
            .field("gpu_pause", &self.gpu_pause.is_some())
            .field("idle", &self.idle)
            .field("fault", &self.fault)
            .finish_non_exhaustive()
    }
}

impl LocalOptions {
    pub fn new(tier: &'static TierProfile, file: ModelFile, paths: ModelPaths, ep: EpPlan) -> Self {
        Self {
            tier,
            file,
            paths,
            ep,
            use_gpu: true,
            dedicated_vram: None,
            physical_cores: std::thread::available_parallelism()
                .map(|n| (n.get() / 2).max(1) as u32)
                .unwrap_or(1),
            dml_search_dirs: dml::default_search_dirs(),
            thresholds: Thresholds::default(),
            gpu_pause: None,
            idle: IdleUnload::default(),
            on_load_error: None,
            fault: FaultInjection::None,
        }
    }

    /// The bundled Minimum model from `<app_dir>\models\bge-small-en-v1.5`.
    pub fn bundled(app_dir: &std::path::Path, ep: EpPlan) -> Self {
        let t = &sr_common::tier::MINIMUM;
        Self::new(t, t.gpu_file, ModelPaths::bundled(app_dir), ep)
    }

    fn cpu_threads(&self) -> usize {
        TierProfile::cpu_threads(self.physical_cores) as usize
    }

    /// Batch for `ep`: tier batch; on DirectML capped by VRAM (`gpu_batch_for_vram`).
    pub fn batch_for(&self, ep: EpActive) -> usize {
        let b = match (ep, self.dedicated_vram) {
            (EpActive::DirectMl, Some(v)) => self.tier.gpu_batch_for_vram(v, &self.thresholds),
            _ => self.tier.batch(ep),
        };
        b.max(1) as usize
    }

    /// The GPU this plan may use and whether it must win a speed probe first, or why documents
    /// stay on the CPU without trying.
    fn gpu_plan(&self) -> std::result::Result<(u32, bool), EpReason> {
        let gpu = match self.ep {
            EpPlan::Cpu => return Err(EpReason::CpuPlan),
            EpPlan::DirectMl { dxgi_index } => (dxgi_index, false),
            EpPlan::ProbeDirectMl { dxgi_index } => (dxgi_index, true),
        };
        if !self.use_gpu {
            return Err(EpReason::DisabledByUser);
        }
        if self.file.precision == Precision::Int8 {
            return Err(EpReason::CpuPinnedVariant);
        }
        Ok(gpu)
    }
}

/// How the provider ended up on its EP (diagnostics).
#[derive(Debug, Clone, PartialEq)]
pub struct LoadReport {
    pub ep: EpActive,
    pub reason: EpReason,
    pub detail: Option<String>,
    pub dml: Option<DmlModule>,
    /// Lowest DirectML-vs-CPU canary cosine (when DirectML was tried far enough).
    pub canary_min_cos: Option<f32>,
    /// DirectML / CPU speed ratio from the probe (ProbeDirectMl only).
    pub probe_speedup: Option<f32>,
    /// Element type of the model's embedding output on the CPU canary (`"f32"` / `"f16"`), O3.
    pub output_dtype: Option<String>,
    pub load_ms: u64,
}

impl LoadReport {
    fn new(ep: EpActive, reason: EpReason) -> Self {
        Self {
            ep,
            reason,
            detail: None,
            dml: None,
            canary_min_cos: None,
            probe_speedup: None,
            output_dtype: None,
            load_ms: 0,
        }
    }
}

/// The local provider. Cheap to share (`Arc` inside).
pub struct LocalEmbedder {
    inner: Arc<Inner>,
}

/// When something was last used, in ms since [`Inner::started`] plus one (0 = never).
#[derive(Default)]
struct LastUse(AtomicU64);

impl LastUse {
    fn touch(&self, started: Instant) {
        let now = started.elapsed().as_millis() as u64 + 1;
        self.0.store(now, Ordering::Release);
    }

    /// Time left until `idle` has passed since the last use (zero when it has, or never used).
    fn left(&self, started: Instant, idle: Duration) -> Duration {
        match self.0.load(Ordering::Acquire) {
            0 => Duration::ZERO,
            at => (Duration::from_millis(at - 1) + idle).saturating_sub(started.elapsed()),
        }
    }
}

struct Inner {
    profile: EmbeddingProfile,
    opts: Arc<LocalOptions>,
    /// Documents, while [`Self::docs_on_gpu`].
    gpu: Mutex<Option<TextEmbedding>>,
    /// Queries always (4.27); documents when they are not on the GPU.
    cpu: Mutex<Option<TextEmbedding>>,
    /// Where documents go: the plan until the first ladder run, then its outcome. Never goes back
    /// to `true`, so a GPU that faulted stays off across unloads.
    docs_on_gpu: AtomicBool,
    /// What the plan asks for, reported until the first load.
    planned: LoadReport,
    /// Outcome of the first load.
    decided: OnceLock<LoadReport>,
    /// The canary's CPU vectors and output type (the GPU ladder's reference; the file is pinned,
    /// so they hold for every later session).
    cpu_canary: OnceLock<(Vec<Vec<f32>>, &'static str)>,
    started: Instant,
    gpu_used: LastUse,
    cpu_docs_used: LastUse,
    cpu_queries_used: LastUse,
    /// Whether the unload thread runs.
    unloader: Mutex<bool>,
    session_loads: AtomicUsize,
    max_batch: AtomicUsize,
    governor: Mutex<GpuBatchGovernor>,
    sink: Arc<dyn EventSink>,
    faults_left: AtomicUsize,
}

impl std::fmt::Debug for LocalEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalEmbedder")
            .field("model", &self.inner.profile.model)
            .field("variant", &self.inner.profile.variant_sha256)
            .field("ep", &self.active_ep())
            .finish()
    }
}

fn fe_pooling(p: Pooling) -> FePooling {
    match p {
        Pooling::Cls => FePooling::Cls,
        Pooling::Mean => FePooling::Mean,
    }
}

/// Takes the verified bytes: fastembed wants to own them, and frees them once ONNX Runtime has
/// built the session. A second session verifies the file again instead of keeping a copy.
fn build_session(
    vm: VerifiedModel,
    eps: Vec<ExecutionProviderDispatch>,
    threads: usize,
) -> std::result::Result<TextEmbedding, String> {
    let tok = TokenizerFiles {
        tokenizer_file: vm.tokenizer_json,
        config_file: vm.config_json,
        special_tokens_map_file: vm.special_tokens_map_json,
        tokenizer_config_file: vm.tokenizer_config_json,
    };
    let model =
        UserDefinedEmbeddingModel::new(vm.onnx, tok).with_pooling(fe_pooling(vm.tier.pooling));
    let opts = InitOptionsUserDefined::new()
        .with_max_length(vm.tier.max_seq_tokens as usize)
        .with_intra_threads(threads.max(1))
        .with_execution_providers(eps);
    TextEmbedding::try_new_from_user_defined(model, opts).map_err(|e| e.to_string())
}

fn cpu_session(vm: VerifiedModel, threads: usize) -> std::result::Result<TextEmbedding, String> {
    // The CPU arena stays on: it keeps the peak of the largest batch, but only as long as the
    // session lives, and the idle unload frees both.
    build_session(vm, Vec::new(), threads)
}

#[cfg(windows)]
fn dml_session(vm: VerifiedModel, device_id: u32) -> std::result::Result<TextEmbedding, String> {
    let ep = ort::ep::DirectML::default()
        .with_device_id(device_id as i32)
        .build()
        .error_on_failure();
    // DML EP requirements (memory pattern off, sequential) are applied by fastembed when it sees
    // a DirectML dispatch. Intra-op threads only matter for the few CPU-assigned nodes.
    build_session(vm, vec![ep], 2)
}

/// DirectML is Windows-only. Never reached: `dml::load_directml` already reports `Unsupported`
/// here, so the plan runs on the CPU. macOS: no CoreML EP either (port phase 2 decision): the
/// CPU is fast on Apple silicon, and CoreML would need its own cosine >= 0.999 proof per model
/// variant, a compiled-model cache and a silent fallback first.
#[cfg(not(windows))]
fn dml_session(_vm: VerifiedModel, _device_id: u32) -> std::result::Result<TextEmbedding, String> {
    Err("DirectML is only available on Windows".into())
}

// ---------------------------------------------------------------------------------- outputs (O3)

/// Output names tried in order when a model has several outputs (fastembed's precedence).
const OUTPUT_NAMES: [&str; 3] = ["text_embeds", "last_hidden_state", "sentence_embedding"];

/// Raw ORT output → `(shape, f32 data, dtype name)`. f16 is widened exactly (every f16 is an f32).
pub(crate) fn extract_f32(
    v: &ort::value::DynValue,
) -> std::result::Result<(Vec<i64>, Vec<f32>, &'static str), String> {
    use ort::value::TensorElementType as T;
    match v.dtype().tensor_type() {
        Some(T::Float32) => {
            let (shape, data) = v.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            Ok((shape.to_vec(), data.to_vec(), "f32"))
        }
        Some(T::Float16) => {
            let (shape, data) = v
                .try_extract_tensor::<half::f16>()
                .map_err(|e| e.to_string())?;
            Ok((
                shape.to_vec(),
                data.iter().map(|x| x.to_f32()).collect(),
                "f16",
            ))
        }
        other => Err(format!("unsupported embedding output type {other:?}")),
    }
}

/// Pool `[batch, seq, dims]` (CLS row or masked mean) or pass `[batch, dims]` through, then
/// L2-normalise. `mask(i, j)` = token `j` of row `i` is real (mean pooling only).
pub(crate) fn pool(
    shape: &[i64],
    data: &[f32],
    pooling: Pooling,
    mask: impl Fn(usize, usize) -> bool,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    let dims: Vec<usize> = shape
        .iter()
        .map(|&d| usize::try_from(d).map_err(|_| format!("bad output shape {shape:?}")))
        .collect::<std::result::Result<_, _>>()?;
    let want: usize = dims.iter().product();
    if want != data.len() {
        return Err(format!(
            "output shape {shape:?} does not match {} values",
            data.len()
        ));
    }
    let rows: Vec<Vec<f32>> = match dims.as_slice() {
        [b, d] => (0..*b).map(|i| data[i * d..(i + 1) * d].to_vec()).collect(),
        [b, s, d] => (0..*b)
            .map(|i| {
                let base = i * s * d;
                match pooling {
                    Pooling::Cls => data[base..base + d].to_vec(),
                    Pooling::Mean => {
                        let mut acc = vec![0f32; *d];
                        let mut n = 0f32;
                        for j in 0..*s {
                            if mask(i, j) {
                                n += 1.0;
                                for (a, x) in
                                    acc.iter_mut().zip(&data[base + j * d..base + (j + 1) * d])
                                {
                                    *a += x;
                                }
                            }
                        }
                        acc.iter_mut().for_each(|a| *a /= n.max(1.0));
                        acc
                    }
                }
            })
            .collect(),
        _ => return Err(format!("expected a 2-D or 3-D output, got {shape:?}")),
    };
    Ok(rows.into_iter().map(|r| normalize(&r)).collect())
}

fn normalize(v: &[f32]) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / (n + 1e-12)).collect()
}

fn pool_batch(
    b: &SingleBatchOutput,
    pooling: Pooling,
) -> std::result::Result<(Vec<Vec<f32>>, &'static str), String> {
    let value = if b.outputs.len() == 1 {
        b.outputs.first().map(|(_, v)| v)
    } else {
        OUTPUT_NAMES
            .iter()
            .find_map(|n| b.outputs.iter().find(|(k, _)| k == n).map(|(_, v)| v))
    }
    .ok_or_else(|| {
        format!(
            "no embedding output among {:?}",
            b.outputs.iter().map(|(k, _)| k).collect::<Vec<_>>()
        )
    })?;
    let (shape, data, dtype) = extract_f32(value)?;
    let mask = &b.attention_mask_array;
    let rows = pool(&shape, &data, pooling, |i, j| {
        mask.get((i, j)).is_some_and(|m| *m != 0)
    })?;
    Ok((rows, dtype))
}

/// One model call over `texts` as a single batch.
fn run_once(
    model: &mut TextEmbedding,
    texts: &[String],
    pooling: Pooling,
) -> std::result::Result<(Vec<Vec<f32>>, &'static str), String> {
    if texts.is_empty() {
        return Ok((Vec::new(), "f32"));
    }
    let out = model
        .transform(texts, Some(texts.len()))
        .map_err(|e| e.to_string())?;
    let mut rows = Vec::with_capacity(texts.len());
    let mut dtype = "f32";
    for b in out.into_raw() {
        let (r, d) = pool_batch(&b, pooling)?;
        rows.extend(r);
        dtype = d;
    }
    Ok((rows, dtype))
}

/// `texts` in batches of `batch` (CPU path and load-time checks).
fn run(
    model: &mut TextEmbedding,
    texts: &[String],
    batch: usize,
    pooling: Pooling,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    let mut out = Vec::with_capacity(texts.len());
    for part in texts.chunks(batch.max(1)) {
        out.extend(run_once(model, part, pooling)?.0);
    }
    Ok(out)
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let (mut d, mut na, mut nb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        d += x * y;
        na += x * x;
        nb += y * y;
    }
    d / (na.sqrt() * nb.sqrt()).max(1e-12)
}

/// Minimum per-row cosine between two embedding sets (−1 if shapes differ).
pub fn min_cosine(a: &[Vec<f32>], b: &[Vec<f32>]) -> f32 {
    if a.len() != b.len() || a.iter().zip(b).any(|(x, y)| x.len() != y.len()) {
        return -1.0;
    }
    a.iter().zip(b).map(|(x, y)| cos(x, y)).fold(1.0, f32::min)
}

fn canary_texts() -> Vec<String> {
    CANARY.iter().map(|s| (*s).to_owned()).collect()
}

/// ~400-token synthetic chunks for the iGPU probe timing.
fn probe_texts(n: usize) -> Vec<String> {
    let base = CANARY[1];
    (0..n)
        .map(|i| format!("{i} {base} {base} {base}"))
        .collect()
}

// ------------------------------------------------------------------------------------ the ladder

/// The GPU was not used: why (documents go to the CPU, nothing is shown to the user).
struct GpuRefused {
    reason: EpReason,
    detail: Option<String>,
    dml: Option<DmlModule>,
    canary_min_cos: Option<f32>,
    probe_speedup: Option<f32>,
}

impl GpuRefused {
    fn new(reason: EpReason, detail: Option<String>, dml: Option<DmlModule>) -> Self {
        Self {
            reason,
            detail,
            dml,
            canary_min_cos: None,
            probe_speedup: None,
        }
    }
}

struct GpuPassed {
    model: TextEmbedding,
    dml: DmlModule,
    canary_min_cos: f32,
    probe_speedup: Option<f32>,
}

/// Seconds for one warm batch of the probe texts.
fn probe_time(model: &mut TextEmbedding, pooling: Pooling) -> std::result::Result<f64, String> {
    let texts = probe_texts(8);
    run(model, &texts, texts.len(), pooling)?; // warm-up (DirectML compiles per shape)
    let t = Instant::now();
    run(model, &texts, texts.len(), pooling)?;
    Ok(t.elapsed().as_secs_f64())
}

impl LocalEmbedder {
    /// Check the model files cheaply (present, right size, tokenizer pins) and hold no session:
    /// the first batch or query loads what it needs.
    pub async fn open(opts: LocalOptions, sink: Arc<dyn EventSink>) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            check_present(opts.tier, &opts.file, &opts.paths)?;
            Ok(Self::unloaded(opts, sink))
        })
        .await
        .map_err(|e| internal(format!("embedder open task: {e}")))?
    }

    /// Verify the model, build the document session per the ladder above and emit the first
    /// `EpChanged`. Runs on the blocking pool.
    pub async fn load(opts: LocalOptions, sink: Arc<dyn EventSink>) -> Result<Self> {
        tokio::task::spawn_blocking(move || Self::load_blocking(opts, sink))
            .await
            .map_err(|e| internal(format!("embedder load task: {e}")))?
    }

    /// Blocking variant (startup code that is not on a runtime yet).
    pub fn load_blocking(opts: LocalOptions, sink: Arc<dyn EventSink>) -> Result<Self> {
        let e = Self::unloaded(opts, sink);
        e.inner.load_documents()?;
        Ok(e)
    }

    fn unloaded(opts: LocalOptions, sink: Arc<dyn EventSink>) -> Self {
        let planned = match opts.gpu_plan() {
            Ok(_) => LoadReport::new(EpActive::DirectMl, EpReason::Planned),
            Err(reason) => LoadReport::new(EpActive::Cpu, reason),
        };
        let start = opts.batch_for(planned.ep);
        let floor = opts.tier.batch_cpu;
        let faults = usize::from(opts.fault == FaultInjection::DmlRunFailsOnce);
        Self {
            inner: Arc::new(Inner {
                profile: EmbeddingProfile::local(opts.tier, &opts.file),
                gpu: Mutex::new(None),
                cpu: Mutex::new(None),
                docs_on_gpu: AtomicBool::new(planned.ep == EpActive::DirectMl),
                planned,
                decided: OnceLock::new(),
                cpu_canary: OnceLock::new(),
                started: Instant::now(),
                gpu_used: LastUse::default(),
                cpu_docs_used: LastUse::default(),
                cpu_queries_used: LastUse::default(),
                unloader: Mutex::new(false),
                session_loads: AtomicUsize::new(0),
                max_batch: AtomicUsize::new(start),
                governor: Mutex::new(GpuBatchGovernor::new(start as u32, floor)),
                sink,
                faults_left: AtomicUsize::new(faults),
                opts: Arc::new(opts),
            }),
        }
    }

    /// How the provider got onto its first EP; before the first load: what the plan asks for.
    pub fn load_report(&self) -> &LoadReport {
        self.inner.decided.get().unwrap_or(&self.inner.planned)
    }

    /// EP documents run on (planned until the first load; changes to CPU after a runtime fault).
    /// Queries always run on the CPU (4.27).
    pub fn active_ep(&self) -> EpActive {
        if self.inner.docs_on_gpu.load(Ordering::Acquire) {
            EpActive::DirectMl
        } else {
            EpActive::Cpu
        }
    }

    /// Current document batch size (halves on slow GPU batches; CPU batch after a fault).
    pub fn current_batch(&self) -> usize {
        self.inner.max_batch.load(Ordering::Relaxed)
    }

    /// Model sessions in memory now (one that is loading or running counts).
    pub fn loaded_sessions(&self) -> usize {
        let held = |m: &Mutex<Option<TextEmbedding>>| match m.try_lock() {
            Ok(s) => s.is_some(),
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Poisoned(_)) => false,
        };
        usize::from(held(&self.inner.gpu)) + usize::from(held(&self.inner.cpu))
    }

    /// Sessions built since construction (diagnostics and tests).
    pub fn session_loads(&self) -> usize {
        self.inner.session_loads.load(Ordering::Relaxed)
    }

    /// Synchronous embed (blocking). The async trait method runs this on the blocking pool.
    pub fn embed_blocking(&self, kind: EmbedKind, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.inner.embed_blocking(kind, texts, None)
    }

    /// [`Self::embed_blocking`] that gives up with `Cancelled` while paused for a fullscreen app
    /// once `cancel` fires (a GPU run that already started still finishes).
    pub fn embed_blocking_cancellable(
        &self,
        kind: EmbedKind,
        texts: &[&str],
        cancel: &CancellationToken,
    ) -> Result<Vec<Vec<f32>>> {
        self.inner.embed_blocking(kind, texts, Some(cancel))
    }
}

type SessionSlot<'a> = MutexGuard<'a, Option<TextEmbedding>>;

impl Inner {
    fn embed_blocking(
        self: &Arc<Self>,
        kind: EmbedKind,
        texts: &[&str],
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let prepared: Vec<String> = texts
            .iter()
            .map(|t| self.profile.prepare(kind, t))
            .collect();
        let on_gpu = match kind {
            // Never queued behind a GPU batch (4.27).
            EmbedKind::Query => None,
            EmbedKind::Doc => self.embed_docs_on_gpu(&prepared, cancel)?,
        };
        let out = match on_gpu {
            Some(v) => v,
            None => self.embed_on_cpu(kind, &prepared)?,
        };
        check_vectors(self.profile.dims, texts.len(), &out)?;
        Ok(out)
    }

    fn cpu_slot(&self) -> Result<SessionSlot<'_>> {
        self.cpu
            .lock()
            .map_err(|_| internal("CPU embedder session poisoned"))
    }

    fn gpu_slot(&self) -> Result<SessionSlot<'_>> {
        self.gpu
            .lock()
            .map_err(|_| internal("GPU embedder session poisoned"))
    }

    fn embed_on_cpu(
        self: &Arc<Self>,
        kind: EmbedKind,
        prepared: &[String],
    ) -> Result<Vec<Vec<f32>>> {
        let used = match kind {
            EmbedKind::Query => &self.cpu_queries_used,
            EmbedKind::Doc => &self.cpu_docs_used,
        };
        // Before waiting for the slot, so neither an unload nor the GPU ladder drops a session
        // this call is about to use; and after the run, because that is when idling starts.
        used.touch(self.started);
        let mut slot = self.cpu_slot()?;
        let model = self.ensure_cpu(&mut slot)?;
        let out = run(
            model,
            prepared,
            self.opts.batch_for(EpActive::Cpu),
            self.opts.tier.pooling,
        );
        used.touch(self.started);
        out.map_err(|e| internal(format!("CPU embed: {e}")))
    }

    /// Documents on the GPU; `None` when they belong on the CPU (including after a GPU failure in
    /// this very call: the whole batch is then run there and the caller never sees the error).
    fn embed_docs_on_gpu(
        self: &Arc<Self>,
        prepared: &[String],
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Vec<f32>>>> {
        if !self.docs_on_gpu.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut slot = self.gpu_slot()?;
        // The batch before this one may have left the GPU while we waited.
        if !self.docs_on_gpu.load(Ordering::Acquire) {
            return Ok(None);
        }
        if slot.is_none() {
            // Don't fill a full-screen game's video memory either.
            match self.wait_while_paused(cancel) {
                Ok(()) => self.load_gpu(&mut slot)?,
                Err(_) => return Err(Error::new(ErrorCode::Cancelled)),
            }
        }
        let Some(model) = slot.as_mut() else {
            return Ok(None);
        };
        let r = self.run_gpu(model, prepared, cancel);
        self.gpu_used.touch(self.started);
        match r {
            Ok(v) => Ok(Some(v)),
            Err(GpuRunError::Cancelled) => Err(Error::new(ErrorCode::Cancelled)),
            Err(GpuRunError::Fault(e)) => {
                // 4. Runtime fault: one CPU session now serves documents and queries.
                tracing::warn!(error = %e, "DirectML run failed; continuing on CPU");
                *slot = None;
                self.docs_to_cpu();
                self.emit_ep(
                    Some(EpActive::DirectMl),
                    EpActive::Cpu,
                    EpReason::RuntimeFault,
                    Some(e),
                );
                Ok(None)
            }
        }
    }

    fn docs_to_cpu(&self) {
        self.max_batch
            .store(self.opts.batch_for(EpActive::Cpu), Ordering::Relaxed);
        self.docs_on_gpu.store(false, Ordering::Release);
    }

    fn emit_ep(
        &self,
        from: Option<EpActive>,
        to: EpActive,
        reason_code: EpReason,
        detail: Option<String>,
    ) {
        self.sink.emit(ProviderEvent::EpChanged {
            model_id: self.profile.model.clone(),
            from,
            to,
            reason_code,
            detail,
        });
    }

    /// Record and announce the outcome of the first load (later loads change nothing).
    fn decide(&self, r: LoadReport) {
        let (ep, reason, detail) = (r.ep, r.reason, r.detail.clone());
        tracing::info!(model = self.opts.tier.model_id, ?ep, ?reason, ?detail, output = ?r.output_dtype, load_ms = r.load_ms, "local embedder ready");
        if self.decided.set(r).is_ok() {
            self.emit_ep(None, ep, reason, detail);
        }
    }

    // --------------------------------------------------------------------------------- loading

    /// [`LocalEmbedder::load`]: the document session, now.
    fn load_documents(self: &Arc<Self>) -> Result<()> {
        if self.docs_on_gpu.load(Ordering::Acquire) {
            let mut slot = self.gpu_slot()?;
            self.load_gpu(&mut slot)?;
            if slot.is_some() {
                return Ok(());
            }
        }
        self.cpu_docs_used.touch(self.started);
        let mut slot = self.cpu_slot()?;
        self.ensure_cpu(&mut slot).map(|_| ())
    }

    fn load_verified(&self) -> Result<VerifiedModel> {
        dml::harden_dll_search();
        load_verified(self.opts.tier, &self.opts.file, &self.opts.paths)
    }

    /// The CPU session in `slot`, built if it is not loaded (steps 1 and 2 of the ladder).
    fn ensure_cpu<'s>(
        self: &Arc<Self>,
        slot: &'s mut Option<TextEmbedding>,
    ) -> Result<&'s mut TextEmbedding> {
        if slot.is_none() {
            let t0 = Instant::now();
            let model = self.build_cpu().inspect_err(|e| {
                if let Some(hook) = &self.opts.on_load_error {
                    hook(e);
                }
            })?;
            *slot = Some(model);
            let load_ms = t0.elapsed().as_millis() as u64;
            self.session_loaded(EpActive::Cpu, load_ms);
            // While documents are planned for the GPU, only its ladder decides.
            if self.decided.get().is_none() && !self.docs_on_gpu.load(Ordering::Acquire) {
                self.decide(LoadReport {
                    output_dtype: self.output_dtype(),
                    load_ms,
                    ..self.planned.clone()
                });
            }
        }
        slot.as_mut()
            .ok_or_else(|| internal("CPU embedder session missing after its load"))
    }

    fn build_cpu(&self) -> Result<TextEmbedding> {
        let tier = self.opts.tier;
        let fail = |what: &str, detail: String| -> Error {
            let code = if tier.bundled {
                ErrorCode::Internal
            } else {
                ErrorCode::ModelIncompatible
            };
            let mut e = Error::new(code).with_detail(format!("{what}: {detail}"));
            e.ctx.model = Some(tier.model_id.to_owned());
            e
        };
        let mut cpu = cpu_session(self.load_verified()?, self.opts.cpu_threads())
            .map_err(|e| fail("CPU session", e))?;
        if self.cpu_canary.get().is_none() {
            let canary = canary_texts();
            let (v, dtype) =
                run_once(&mut cpu, &canary, tier.pooling).map_err(|e| fail("CPU canary", e))?;
            check_vectors(tier.dims, canary.len(), &v).map_err(|e| {
                let mut e = model_incompatible(e.ctx.detail.clone().unwrap_or_default());
                e.ctx.model = Some(tier.model_id.to_owned());
                e
            })?;
            let _ = self.cpu_canary.set((v, dtype));
        }
        Ok(cpu)
    }

    fn output_dtype(&self) -> Option<String> {
        self.cpu_canary.get().map(|(_, d)| (*d).to_owned())
    }

    /// Fill the GPU slot, or leave it empty and move documents to the CPU for good (3.).
    fn load_gpu(self: &Arc<Self>, slot: &mut Option<TextEmbedding>) -> Result<()> {
        let t0 = Instant::now();
        let outcome = self.gpu_ladder()?;
        let load_ms = t0.elapsed().as_millis() as u64;
        let report = match outcome {
            Ok(g) => {
                *slot = Some(g.model);
                self.gpu_used.touch(self.started);
                // Fresh kernels: the first batch is a warm-up again, not a slow batch.
                if let Ok(mut gov) = self.governor.lock() {
                    *gov = GpuBatchGovernor::new(gov.batch(), self.opts.tier.batch_cpu);
                }
                self.session_loaded(EpActive::DirectMl, load_ms);
                LoadReport {
                    dml: Some(g.dml),
                    canary_min_cos: Some(g.canary_min_cos),
                    probe_speedup: g.probe_speedup,
                    output_dtype: self.output_dtype(),
                    load_ms,
                    ..LoadReport::new(EpActive::DirectMl, EpReason::Planned)
                }
            }
            Err(r) => {
                self.docs_to_cpu();
                LoadReport {
                    detail: r.detail,
                    dml: r.dml,
                    canary_min_cos: r.canary_min_cos,
                    probe_speedup: r.probe_speedup,
                    output_dtype: self.output_dtype(),
                    load_ms,
                    ..LoadReport::new(EpActive::Cpu, r.reason)
                }
            }
        };
        if self.decided.get().is_none() {
            self.decide(report);
        } else if report.ep == EpActive::Cpu {
            // It worked before an unload and does not any more.
            tracing::warn!(reason = ?report.reason, detail = ?report.detail, "GPU session could not be loaded again; continuing on CPU");
            self.emit_ep(
                Some(EpActive::DirectMl),
                EpActive::Cpu,
                report.reason,
                report.detail,
            );
        }
        Ok(())
    }

    /// Step 3. The outer error is a model that does not even work on the CPU.
    fn gpu_ladder(self: &Arc<Self>) -> Result<std::result::Result<GpuPassed, GpuRefused>> {
        let pooling = self.opts.tier.pooling;
        let (device, probe) = match self.opts.gpu_plan() {
            Ok(p) => p,
            Err(reason) => return Ok(Err(GpuRefused::new(reason, None, None))),
        };
        let mut cpu = self.cpu_slot()?;
        if probe || self.cpu_canary.get().is_none() {
            self.cpu_docs_used.touch(self.started);
            self.ensure_cpu(&mut cpu)?;
        }
        let Some((cpu_canary, _)) = self.cpu_canary.get() else {
            return Err(internal("no CPU canary after a CPU load"));
        };
        let module = match dml::load_directml(&self.opts.dml_search_dirs) {
            Ok(m) => m,
            Err(e) => {
                let reason = match e {
                    dml::DmlError::Unsupported => EpReason::Unsupported,
                    dml::DmlError::Missing => EpReason::DllMissing,
                    // Too old (O2) is reported as untrusted: same outcome (CPU), detail says why.
                    dml::DmlError::Untrusted { .. } | dml::DmlError::TooOld { .. } => {
                        EpReason::DllUntrusted
                    }
                    dml::DmlError::LoadFailed { .. } => EpReason::DllLoadFailed,
                };
                return Ok(Err(GpuRefused::new(reason, Some(e.to_string()), None)));
            }
        };
        // The probe times both devices. Otherwise the CPU session has done its part: unless
        // queries use it, free it before the GPU session takes the same memory again.
        let mut probe_cpu = None;
        if probe {
            probe_cpu = Some(cpu);
        } else {
            let idle = self.opts.idle.queries;
            if self.cpu_queries_used.left(self.started, idle).is_zero() {
                *cpu = None;
            }
            drop(cpu);
        }
        let refused = |reason, detail| GpuRefused::new(reason, detail, Some(module.clone()));
        let vm = self.load_verified()?;
        let mut gpu = match dml_session(vm, device) {
            Ok(s) => s,
            Err(e) => return Ok(Err(refused(EpReason::RegistrationFailed, Some(e)))),
        };
        let mut gpu_canary = match run_once(&mut gpu, &canary_texts(), pooling) {
            Ok((v, _)) => v,
            Err(e) => {
                return Ok(Err(refused(
                    EpReason::RegistrationFailed,
                    Some(format!("canary run: {e}")),
                )));
            }
        };
        match self.opts.fault {
            FaultInjection::DmlCanaryNonFinite => gpu_canary[0][0] = f32::NAN,
            FaultInjection::DmlCanaryMismatch => {
                for v in &mut gpu_canary {
                    v.reverse();
                }
            }
            _ => {}
        }
        if gpu_canary.iter().flatten().any(|x| !x.is_finite())
            || gpu_canary
                .iter()
                .any(|v| v.len() != self.opts.tier.dims as usize)
        {
            return Ok(Err(refused(EpReason::CanaryNonFinite, None)));
        }
        let min_cos = min_cosine(&gpu_canary, cpu_canary);
        if min_cos < CANARY_MIN_COS {
            return Ok(Err(GpuRefused {
                canary_min_cos: Some(min_cos),
                ..refused(
                    EpReason::CanaryMismatch,
                    Some(format!("min cos {min_cos:.6}")),
                )
            }));
        }
        let mut speedup = None;
        if let Some(cpu) = probe_cpu.as_mut().and_then(|s| s.as_mut()) {
            let times = probe_time(&mut gpu, pooling)
                .and_then(|g| probe_time(cpu, pooling).map(|c| (g, c)));
            let (g, c) = match times {
                Ok(t) => t,
                Err(e) => {
                    return Ok(Err(GpuRefused {
                        canary_min_cos: Some(min_cos),
                        ..refused(EpReason::RegistrationFailed, Some(format!("probe: {e}")))
                    }));
                }
            };
            let s = (c / g.max(1e-9)) as f32;
            speedup = Some(s);
            if s < self.opts.thresholds.probe_min_speedup {
                return Ok(Err(GpuRefused {
                    canary_min_cos: Some(min_cos),
                    probe_speedup: speedup,
                    ..refused(EpReason::ProbeTooSlow, Some(format!("speedup {s:.2}")))
                }));
            }
        }
        Ok(Ok(GpuPassed {
            model: gpu,
            dml: module,
            canary_min_cos: min_cos,
            probe_speedup: speedup,
        }))
    }

    // -------------------------------------------------------------------------------- unloading

    /// Bookkeeping of a session that was just put into its (still locked) slot.
    fn session_loaded(self: &Arc<Self>, ep: EpActive, load_ms: u64) {
        self.session_loads.fetch_add(1, Ordering::Relaxed);
        tracing::info!(
            model = self.opts.tier.model_id,
            ?ep,
            load_ms,
            "embedding session loaded"
        );
        let mut running = self
            .unloader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *running {
            return;
        }
        let me = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("sr-embed-idle".into())
            .spawn(move || {
                let mut wait = Duration::ZERO;
                loop {
                    std::thread::sleep(wait);
                    let Some(inner) = me.upgrade() else { return };
                    // Under this lock, so a session loaded meanwhile either is seen here or
                    // starts the next thread.
                    let mut running = inner
                        .unloader
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match inner.drop_idle_sessions() {
                        Some(next) => wait = next.max(Duration::from_millis(5)),
                        None => {
                            *running = false;
                            return;
                        }
                    }
                }
            });
        match spawned {
            Ok(_) => *running = true,
            Err(e) => {
                tracing::warn!(error = %e, "no thread to unload idle embedding sessions")
            }
        }
    }

    /// Drop every session that has been idle long enough. Returns when to look again, `None` when
    /// nothing is loaded. A slot that is busy (loading, running) is in use by definition.
    fn drop_idle_sessions(&self) -> Option<Duration> {
        let IdleUnload { documents, queries } = self.opts.idle;
        let left = |u: &LastUse, idle: Duration| u.left(self.started, idle);
        let mut next: Option<Duration> = None;
        for (ep, slot) in [(EpActive::DirectMl, &self.gpu), (EpActive::Cpu, &self.cpu)] {
            let wait = match slot.try_lock() {
                Ok(mut s) => {
                    if s.is_none() {
                        continue;
                    }
                    let wait = match ep {
                        EpActive::DirectMl => left(&self.gpu_used, documents),
                        EpActive::Cpu => left(&self.cpu_docs_used, documents)
                            .max(left(&self.cpu_queries_used, queries)),
                    };
                    if wait.is_zero() {
                        *s = None;
                        tracing::info!(
                            model = self.opts.tier.model_id,
                            ?ep,
                            "idle embedding session unloaded"
                        );
                        continue;
                    }
                    wait
                }
                Err(TryLockError::WouldBlock) => documents,
                Err(TryLockError::Poisoned(_)) => continue,
            };
            // Never longer than the short limit: a session with that limit may load meanwhile.
            let wait = wait.min(documents);
            next = Some(next.map_or(wait, |n| n.min(wait)));
        }
        next
    }

    /// GPU batches with the fullscreen pause and the > 500 ms halving rule.
    fn run_gpu(
        &self,
        model: &mut TextEmbedding,
        texts: &[String],
        cancel: Option<&CancellationToken>,
    ) -> std::result::Result<Vec<Vec<f32>>, GpuRunError> {
        let pooling = self.opts.tier.pooling;
        let mut out = Vec::with_capacity(texts.len());
        let mut rest = texts;
        while !rest.is_empty() {
            self.wait_while_paused(cancel)?;
            let b = self
                .governor
                .lock()
                .map(|g| g.batch() as usize)
                .unwrap_or(1)
                .max(1);
            let (part, tail) = rest.split_at(b.min(rest.len()));
            rest = tail;
            // One-shot test fault (0 in production).
            if self.faults_left.swap(0, Ordering::AcqRel) > 0 {
                return Err(GpuRunError::Fault(
                    "injected DirectML run failure (FaultInjection::DmlRunFailsOnce)".into(),
                ));
            }
            let t = Instant::now();
            let (v, _) = run_once(model, part, pooling).map_err(GpuRunError::Fault)?;
            if self.opts.fault == FaultInjection::DmlSlowBatches {
                std::thread::sleep(Duration::from_millis(550));
            }
            let ms = t.elapsed().as_millis() as u64;
            out.extend(v);
            if let Ok(mut g) = self.governor.lock()
                && let Some(nb) = g.observe(part.len() as u32, ms)
            {
                self.max_batch.store(nb as usize, Ordering::Relaxed);
                tracing::info!(target: "sr_providers::gpu", batch = nb, ms, "GPU batch over 500 ms: batch size halved");
            }
        }
        Ok(out)
    }

    fn wait_while_paused(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> std::result::Result<(), GpuRunError> {
        let Some(hook) = &self.opts.gpu_pause else {
            return Ok(());
        };
        let mut logged = false;
        while hook() {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(GpuRunError::Cancelled);
            }
            if !logged {
                tracing::info!(target: "sr_providers::gpu", "fullscreen app in front: GPU indexing paused");
                logged = true;
            }
            std::thread::sleep(GPU_PAUSE_POLL);
        }
        if logged {
            tracing::info!(target: "sr_providers::gpu", "GPU indexing resumed");
        }
        Ok(())
    }
}

enum GpuRunError {
    Cancelled,
    Fault(String),
}

impl EmbeddingProvider for LocalEmbedder {
    fn profile(&self) -> &EmbeddingProfile {
        &self.inner.profile
    }
    fn max_batch(&self) -> usize {
        self.inner.max_batch.load(Ordering::Relaxed)
    }
    fn embed_batch<'a>(
        &'a self,
        kind: EmbedKind,
        texts: &'a [&'a str],
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(Error::new(ErrorCode::Cancelled));
            }
            let inner = self.inner.clone();
            let owned: Vec<String> = texts.iter().map(|s| (*s).to_owned()).collect();
            let c = cancel.clone();
            let task = tokio::task::spawn_blocking(move || {
                let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                inner.embed_blocking(kind, &refs, Some(&c))
            });
            tokio::select! {
                // A run that already started can't be interrupted; it finishes in the
                // background and its result is dropped.
                () = cancel.cancelled() => Err(Error::new(ErrorCode::Cancelled)),
                r = task => r.map_err(|e| internal(format!("embed task: {e}")))?,
            }
        })
    }
}

/// `Arc<dyn EventSink>` that drops everything.
pub fn noop_sink() -> Arc<dyn EventSink> {
    Arc::new(NoopSink)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cls_and_mean_pooling_normalise() {
        // batch 2, seq 3, dims 2
        let data = [
            3.0, 4.0, /* tok1 */ 1.0, 0.0, /* tok2 */ 9.0, 9.0, // row 0
            0.0, 2.0, /* tok1 */ 0.0, 4.0, /* pad */ 7.0, 7.0, // row 1
        ];
        let cls = pool(&[2, 3, 2], &data, Pooling::Cls, |_, _| true).unwrap();
        assert_eq!(cls[0], vec![0.6, 0.8]);
        assert_eq!(cls[1], vec![0.0, 1.0]);
        // mean over real tokens only (row 1's third token is padding)
        let mean = pool(&[2, 3, 2], &data, Pooling::Mean, |i, j| !(i == 1 && j == 2)).unwrap();
        let m0 = normalize(&[13.0 / 3.0, 13.0 / 3.0]);
        assert!((mean[0][0] - m0[0]).abs() < 1e-6);
        assert!((mean[1][0]).abs() < 1e-6 && (mean[1][1] - 1.0).abs() < 1e-6);
        // already pooled [batch, dims]
        let p = pool(&[1, 2], &[0.0, 5.0], Pooling::Cls, |_, _| true).unwrap();
        assert_eq!(p, vec![vec![0.0, 1.0]]);
        // shape errors
        assert!(pool(&[2, 2], &[1.0], Pooling::Cls, |_, _| true).is_err());
        assert!(pool(&[1, 1, 1, 1], &[1.0], Pooling::Cls, |_, _| true).is_err());
        assert!(pool(&[-1, 2], &[1.0, 2.0], Pooling::Cls, |_, _| true).is_err());
    }

    #[test]
    fn f16_outputs_are_widened_exactly() {
        // O3: an fp16 graph without keep_io_types emits an f16 last_hidden_state.
        let vals: Vec<half::f16> = [0.5f32, -1.25, 3.0, 65504.0, 0.0, 1e-3]
            .iter()
            .map(|x| half::f16::from_f32(*x))
            .collect();
        let t = ort::value::Tensor::from_array(([1usize, 2, 3], vals.clone())).unwrap();
        let dynv = t.into_dyn();
        let (shape, data, dtype) = extract_f32(&dynv).unwrap();
        assert_eq!(dtype, "f16");
        assert_eq!(shape, vec![1, 2, 3]);
        let want: Vec<f32> = vals.iter().map(|x| x.to_f32()).collect();
        assert_eq!(data, want);
        // and f32 passes through
        let t = ort::value::Tensor::from_array(([1usize, 2], vec![1.0f32, 2.0])).unwrap();
        let (_, d, dt) = extract_f32(&t.into_dyn()).unwrap();
        assert_eq!((d, dt), (vec![1.0, 2.0], "f32"));
        // other element types are refused, not misread
        let t = ort::value::Tensor::from_array(([2usize], vec![1i64, 2])).unwrap();
        assert!(extract_f32(&t.into_dyn()).is_err());
    }
}
