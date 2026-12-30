//! `answer` and `enhance_prompt` over the engine (M3-Q; Amendment 19; decision 7 / 0.A Q4 "answer
//! scope = the queried collections only").
//!
//! * **Scope.** The question's scope is the folders the caller named, else every *indexed* folder
//!   (access-grant folders only when named). Every search, read and file list is limited to exactly
//!   those folders.
//! * **Quick answer** (`sr_core::answer`): one search, one look at the best passages, a few
//!   `read_file` steps through the same `SandboxFs` checks and secret denylist as app-RPC
//!   `files.read`. When the search finds nothing close (R-UX18) the provider is not called.
//! * **Survey** (`sr_core::scout`): deeper answers and the Prompt Enhancer. Every file is looked
//!   at, the ones that matter are read in full, every fact is checked, gaps are named.
//! * **Consent.** The remote provider's egress gate refuses until the user allowed "answers" or
//!   "better prompts" (page 22); the refusal is `PrivacyBlocked` with the AllowRemote action, and
//!   the app is told through `consent.needed`. The file list and whole files are a consent of
//!   their own ([`Purpose::Survey`]): without it the survey works from matching passages only,
//!   the app is told once, and the result says what it could not look at.
//! * **Next steps.** A prompt keeps a thread in memory ([`Threads`]), so the user's reply
//!   continues from what is already known. Never on disk.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sr_catalog::model::FolderKind;
use sr_catalog::repo::folders;
use sr_common::api::{RequestPhase, RequestStep};
use sr_common::error::{Error, ErrorCode, Purpose};
use sr_common::ids::FolderId;
pub use sr_core::answer::Citation;
use sr_core::answer::{AlsoAt, AnswerConfig, AnswerPhase, AnswerTools, FileExcerpt, Source};
use sr_core::scout::{self, ContextPart, Goal, Memory, Phase, ScoutConfig, Survey};
pub use sr_core::scout::{Coverage, Missing, Question, Reply, Spent};
use sr_providers::EgressCtx;
use tokio_util::sync::CancellationToken;

use crate::EngineHandle;
use crate::files::ReadFileRequest;
use crate::handle::{AlsoAtOut, SearchArgs, SearchHitOut};
use crate::library::ScopeLibrary;
use crate::llm::LlmSlot;

/// Default `maxSources`: the most passages one quick answer shows the model, reads included (the
/// first search takes 9 of them, docs/06 issue 1, picked from a wider search file by file,
/// docs/08).
pub const ANSWER_SOURCES: u32 = 12;

/// Where a request is, for the app and for MCP progress.
pub type Report = Arc<dyn Fn(RequestStep) + Send + Sync>;

/// Shown with a result that had to do without the survey consent.
pub const NARROW_NOTE: &str = "Only passages that matched a search were used. For complete results, allow Selene Retrieval to look at your file list and read the files that matter (the app asks, or Providers & Keys).";

/// Longest thorough answer: AI apps end a tool call after a few minutes.
const ANSWER_TIME: Duration = Duration::from_secs(170);
/// Longest prompt: it is written in our own window, so completeness goes first.
const PROMPT_TIME: Duration = Duration::from_secs(240);
/// Prompts kept for a next step.
const THREADS: usize = 16;
/// An unfinished prompt is forgotten after this long without a reply.
const THREAD_LIFE: Duration = Duration::from_secs(2 * 60 * 60);

impl sr_core::query::Passage for SearchHitOut {
    fn passage_folder(&self) -> FolderId {
        self.folder_id
    }
    fn passage_path(&self) -> &str {
        &self.rel_path
    }
    fn passage_score(&self) -> f32 {
        self.score
    }
}

/// `answer` arguments (after MCP parsing).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AnswerArgs {
    pub question: String,
    /// Limit to these folders (`None` = every indexed folder).
    #[serde(default)]
    pub folder_ids: Option<Vec<FolderId>>,
    /// Quick answer: passages to use in total (default 12, max 30).
    #[serde(default)]
    pub max_sources: Option<u32>,
    /// Look at every file instead of the best passages. `None` = the user's "Deeper answers".
    #[serde(default)]
    pub thorough: Option<bool>,
    /// MCP client id (audit only).
    #[serde(default)]
    pub client_id: Option<String>,
}

/// One source as returned to the caller (no full text: the snippet only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceOut {
    pub n: usize,
    pub path: String,
    pub rel_path: String,
    pub folder_name: String,
    /// The folder's id and root (display form), so clients can print the root once and
    /// `read_file` stays unambiguous (docs/06 change 2).
    #[serde(default)]
    pub folder_id: Option<FolderId>,
    #[serde(default)]
    pub folder_root: String,
    pub line_start: u32,
    pub line_end: u32,
    pub snippet: String,
    pub from_read: bool,
    /// Other copies of this exact text (collapsed by the search, docs/06 change 4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_at: Vec<AlsoAtOut>,
}

/// Folder id → display name, or → root (display form).
type FolderNames = HashMap<FolderId, String>;

/// A search hit as an answer source (numbered later).
fn hit_source(h: SearchHitOut) -> Source {
    Source {
        n: 0,
        path: h.path,
        rel_path: h.rel_path,
        folder: h.folder_name,
        line_start: h.line_start,
        line_end: h.line_end,
        text: h.snippet,
        from_read: false,
        folder_id: Some(h.folder_id),
        also_at: h
            .also_at
            .into_iter()
            .map(|a| AlsoAt {
                folder_id: a.folder_id,
                path: a.rel_path,
                line_start: a.line_start,
                line_end: a.line_end,
            })
            .collect(),
    }
}

/// `answer` result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AnswerOutput {
    pub text: String,
    pub citations: Vec<Citation>,
    pub sources: Vec<SourceOut>,
    /// What was looked for and not found. Empty = nothing known to be missing.
    #[serde(default)]
    pub missing: Vec<Missing>,
    /// What the index can't see right now, and what the result had to do without.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Counted by the engine; only for a survey.
    #[serde(default)]
    pub coverage: Option<Coverage>,
    /// Nothing in the folders matched: no provider call was made.
    pub no_good_match: bool,
    /// No folder has been added yet.
    pub no_folders: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Times a survey went back to the files.
    pub rounds: u32,
    pub tool_steps: usize,
    pub files_read: Vec<String>,
    pub structured: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// `enhance_prompt` arguments.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnhanceArgs {
    /// The rough prompt (with `thread`: ignored, the thread knows it).
    #[serde(default)]
    pub prompt: String,
    /// What belongs to the prompt but isn't in the files: conversation, notes, attachments.
    #[serde(default)]
    pub context: Vec<ContextPart>,
    /// Continue an earlier result with `replies` and / or `note`.
    #[serde(default)]
    pub thread: Option<sr_common::ids::ThreadId>,
    #[serde(default)]
    pub replies: Vec<Reply>,
    /// What to change, in the user's words.
    #[serde(default)]
    pub note: Option<String>,
    /// The thread's prompt after the user edited it.
    #[serde(default)]
    pub edited: Option<String>,
    #[serde(default)]
    pub folder_ids: Option<Vec<FolderId>>,
    #[serde(default)]
    pub client_id: Option<String>,
}

/// A checked fact behind a prompt: where it is and what is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub path: String,
    pub rel_path: String,
    pub folder_name: String,
    pub line_start: u32,
    pub line_end: u32,
    pub text: String,
    pub essential: bool,
}

/// `enhance_prompt` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnhanceOutput {
    /// Markdown, ready to hand to an AI agent.
    pub prompt: String,
    /// Send it back with `replies` or a `note` to go on from here.
    pub thread: sr_common::ids::ThreadId,
    pub questions: Vec<Question>,
    pub missing: Vec<Missing>,
    pub places: Vec<Place>,
    pub coverage: Coverage,
    pub notes: Vec<String>,
    pub spent: Spent,
    /// For the benchmark; no caller needs it.
    #[serde(skip)]
    pub looked_at: Vec<scout::Looked>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

fn not_configured() -> Error {
    Error::new(ErrorCode::ProviderNotConfigured)
}

// ---------------------------------------------------------------------------------------- threads

struct Thread {
    id: sr_common::ids::ThreadId,
    scope: Vec<FolderId>,
    client: Option<String>,
    memory: Arc<Memory>,
    used: Instant,
}

/// Prompts being worked out, newest last. In memory only: gone after two hours or a restart.
#[derive(Default)]
pub(crate) struct Threads(Mutex<VecDeque<Thread>>);

impl std::fmt::Debug for Threads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Threads").finish_non_exhaustive()
    }
}

impl Threads {
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Thread>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(
        &self,
        id: sr_common::ids::ThreadId,
        client: Option<&str>,
    ) -> Option<(Vec<FolderId>, Arc<Memory>)> {
        let mut t = self.lock();
        t.retain(|x| x.used.elapsed() < THREAD_LIFE);
        t.iter_mut()
            // An app can only go on with its own thread.
            .find(|x| x.id == id && x.client.as_deref() == client)
            .map(|x| {
                x.used = Instant::now();
                (x.scope.clone(), x.memory.clone())
            })
    }

    /// Each step is a thread of its own, so going back to an earlier version stays possible.
    fn keep(
        &self,
        scope: Vec<FolderId>,
        client: Option<String>,
        memory: Memory,
    ) -> sr_common::ids::ThreadId {
        let id = sr_common::ids::ThreadId::new();
        let mut t = self.lock();
        t.retain(|x| x.used.elapsed() < THREAD_LIFE);
        while t.len() >= THREADS {
            t.pop_front();
        }
        t.push_back(Thread {
            id,
            scope,
            client,
            memory: Arc::new(memory),
            used: Instant::now(),
        });
        id
    }
}

// ----------------------------------------------------------------------------------------- reads

/// The quick answer's reads, limited to `scope`.
struct ScopedTools {
    engine: EngineHandle,
    scope: Vec<FolderId>,
    names: FolderNames,
}

impl AnswerTools for ScopedTools {
    fn read<'a>(
        &'a self,
        path: &'a str,
        start_line: Option<u32>,
        end_line: Option<u32>,
    ) -> BoxFuture<'a, sr_common::Result<FileExcerpt>> {
        Box::pin(async move {
            let req = ReadFileRequest {
                path: path.to_string(),
                start_line: start_line.map(u64::from),
                end_line: end_line.map(u64::from),
                head: None,
                tail: None,
                folder_ids: Some(self.scope.clone()),
            };
            let r = self.engine.read_file(req).await?;
            if r.is_binary {
                return Err(Error::new(ErrorCode::FileUnreadable).with_name(r.rel_path));
            }
            let u = |x: u64| u32::try_from(x).unwrap_or(u32::MAX);
            Ok(FileExcerpt {
                folder: self.names.get(&r.folder_id).cloned().unwrap_or_default(),
                folder_id: Some(r.folder_id),
                path: r.path,
                rel_path: r.rel_path,
                line_start: u(r.start_line),
                line_end: u(r.end_line),
                total_lines: u(r.total_lines),
                text: r.content,
            })
        })
    }
}

/// A survey phase as the step callers show.
fn survey_step(p: Phase) -> RequestStep {
    let n = |x: usize| u32::try_from(x).ok();
    match p {
        Phase::Looking { files } => RequestStep {
            files: n(files),
            ..RequestStep::new(RequestPhase::Looking)
        },
        Phase::Reading { files } => RequestStep {
            files: n(files),
            ..RequestStep::new(RequestPhase::ReadingFiles)
        },
        Phase::Checking => RequestStep::new(RequestPhase::Checking),
        Phase::LookingAgain { round, max } => RequestStep {
            round: Some(round),
            max: Some(max),
            ..RequestStep::new(RequestPhase::SearchingAgain)
        },
    }
}

impl EngineHandle {
    /// The passages an answer starts from (docs/08): the question as an answer query
    /// ([`sr_core::query::answer_query`]: the name of the folder it is about taken out, the search
    /// kept to that folder, base forms of its `-ing` / `-ed` words added), a search
    /// [`sr_core::query::passage_width`] wide, then at most `budget` passages picked file by file
    /// ([`sr_core::query::select_passages`]). `min_score` `None` = the search default. The eval
    /// bench calls this too, so the harness measures exactly what the model receives.
    pub async fn answer_passages(
        &self,
        query: &str,
        budget: usize,
        folder_ids: Option<Vec<FolderId>>,
        min_score: Option<f32>,
    ) -> Result<crate::handle::SearchOutput, Error> {
        let width = sr_core::query::passage_width(budget);
        // Each folder of the scope by its display name and its directory name.
        let names: Vec<(FolderId, String)> = self
            .inner()
            .cat
            .read_async(folders::folders)
            .await?
            .into_iter()
            .filter(|f| folder_ids.as_ref().is_none_or(|ids| ids.contains(&f.id)))
            .flat_map(|f| {
                let dir = f
                    .root_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                [(f.id, f.settings.display_name), (f.id, dir)]
            })
            .collect();
        let scope: Vec<(FolderId, &str)> = names.iter().map(|(id, n)| (*id, n.as_str())).collect();
        let aq = sr_core::query::answer_query(query, &scope);
        if aq.text != query.trim() || aq.folders.is_some() {
            tracing::debug!(target: "sr_engine::answer", named_folders = aq.folders.as_ref().map_or(0, Vec::len), "answer query adjusted");
        }
        let mut out = self
            .search(SearchArgs {
                query: aq.text,
                max_results: Some(u32::try_from(width).unwrap_or(u32::MAX)),
                min_score,
                folder_ids: aq.folders.or(folder_ids),
                mode: None,
                collapse_duplicates: None,
            })
            .await?;
        out.hits = sr_core::query::select_passages(std::mem::take(&mut out.hits), budget, query);
        Ok(out)
    }

    /// The folders a question may use: the named ones (they must exist), else every indexed
    /// folder. Access-grant folders are used only when named (0.A Q4).
    async fn answer_scope(
        &self,
        named: Option<&[FolderId]>,
    ) -> Result<(Vec<FolderId>, FolderNames), Error> {
        let all = self.inner().cat.read_async(folders::folders).await?;
        let names = all
            .iter()
            .map(|f| (f.id, f.settings.display_name.clone()))
            .collect();
        let scope = match named {
            Some(ids) => {
                for id in ids {
                    if !all.iter().any(|f| f.id == *id) {
                        return Err(
                            Error::new(ErrorCode::NotFound).with_detail("unknown folder id")
                        );
                    }
                }
                ids.to_vec()
            }
            None => all
                .iter()
                .filter(|f| f.kind == FolderKind::Indexed)
                .map(|f| f.id)
                .collect(),
        };
        Ok((scope, names))
    }

    /// May the file list and whole files go to this provider? Without an answer yet the app is
    /// asked (once: a "Don't allow" is remembered until the user changes it).
    async fn may_survey(&self, provider: &str) -> Result<bool, Error> {
        let (p, declined_key) = (provider.to_string(), survey_declined_key(provider));
        let (allowed, declined) = self
            .inner()
            .cat
            .read_async(move |c| {
                Ok((
                    sr_catalog::repo::privacy::has_consent(c, &p, Purpose::Survey)?,
                    sr_catalog::repo::meta::get(c, &declined_key)?.is_some(),
                ))
            })
            .await?;
        if !allowed && !declined {
            // Refused, remembered as the pending question and pushed to the app.
            let _ = self.privacy_gate().check(provider, Purpose::Survey);
        }
        Ok(allowed)
    }

    fn scout_config(
        &self,
        slot: &LlmSlot,
        purpose: Purpose,
        wide: bool,
        client_id: Option<String>,
    ) -> ScoutConfig {
        let max_rounds = self
            .inner()
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .answers
            .max_rounds
            .clamp(1, 5);
        ScoutConfig {
            lead_model: slot.model.clone(),
            sweep_model: slot.sweeper.clone(),
            reader_model: slot.reader.clone(),
            purpose,
            wide,
            parallel: slot.parallel,
            max_rounds,
            deadline: if purpose == Purpose::Enhance {
                PROMPT_TIME
            } else {
                ANSWER_TIME
            },
            egress: EgressCtx {
                collection_id: Some(self.inner().default_collection.to_string()),
                client_id,
            },
            ..ScoutConfig::default()
        }
    }

    /// `answer`: a written answer with citations from the user's folders. `report` gets the steps.
    pub async fn answer(
        &self,
        args: AnswerArgs,
        report: Report,
        cancel: &CancellationToken,
    ) -> Result<AnswerOutput, Error> {
        let question = args.question.trim().to_string();
        if question.is_empty() {
            return Err(Error::new(ErrorCode::InvalidInput).with_detail("empty question"));
        }
        let slot = self.llm_slot().ok_or_else(not_configured)?;
        let answers = self
            .inner()
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .answers
            .clone();
        if !answers.answers_enabled {
            return Err(not_configured().with_detail("answers are turned off in Selene Retrieval"));
        }
        let (scope, names) = self.answer_scope(args.folder_ids.as_deref()).await?;
        // Folder roots (display form) for the sources' `folder_root` (docs/06 change 2).
        let roots: FolderNames = self
            .inner()
            .cat
            .read_async(folders::folders)
            .await?
            .into_iter()
            .map(|f| (f.id, f.root_path.to_string_lossy().into_owned()))
            .collect();
        if scope.is_empty() {
            return Ok(AnswerOutput {
                no_folders: true,
                provider: Some(slot.display_name),
                ..AnswerOutput::default()
            });
        }
        if args.thorough.unwrap_or(answers.deeper_answers) {
            let wide = self.may_survey(&slot.provider_id).await?;
            let cfg = self.scout_config(&slot, Purpose::Answer, wide, args.client_id);
            let lib = ScopeLibrary::new(self.clone(), scope);
            let req = scout::Request {
                goal: Goal::Answer,
                text: &question,
                context: &[],
                previous: None,
                replies: &[],
                note: None,
                edited: None,
            };
            let on_phase = move |p| report(survey_step(p));
            let s = scout::survey(&*slot.llm, &cfg, req, &lib, &on_phase, cancel).await?;
            return Ok(survey_answer(s, &slot, wide, &roots));
        }
        self.quick_answer(&slot, question, args, scope, (names, roots), report, cancel)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn quick_answer(
        &self,
        slot: &LlmSlot,
        question: String,
        args: AnswerArgs,
        scope: Vec<FolderId>,
        (names, roots): (FolderNames, FolderNames),
        report: Report,
        cancel: &CancellationToken,
    ) -> Result<AnswerOutput, Error> {
        // docs/06 issue 1: `maxSources` is the total the model sees; the first search leaves a
        // quarter of it for `read_file` excerpts.
        let max = args.max_sources.unwrap_or(ANSWER_SOURCES).clamp(1, 30);
        // docs/08: the first search looks wider than its share and picks file by file.
        let first = sr_core::answer::first_search_sources(max as usize);
        let found = self
            .answer_passages(&question, first, Some(scope.clone()), None)
            .await?;
        // What the index can't see matters most when little was found.
        let notes = self.index_notes(Some(&scope), true).await?;
        if found.no_folders || found.hits.is_empty() {
            // R-UX18 / page 27: nothing to answer from, so the provider is not called.
            return Ok(AnswerOutput {
                no_folders: found.no_folders,
                no_good_match: !found.no_folders,
                notes,
                provider: Some(slot.display_name.clone()),
                ..AnswerOutput::default()
            });
        }
        let sources: Vec<Source> = found.hits.into_iter().map(hit_source).collect();
        let cfg = AnswerConfig {
            model: slot.model.clone(),
            max_sources: max as usize,
            egress: EgressCtx {
                collection_id: Some(self.inner().default_collection.to_string()),
                client_id: args.client_id,
            },
            ..AnswerConfig::default()
        };
        let tools = ScopedTools {
            engine: self.clone(),
            scope,
            names: names.clone(),
        };
        let on_phase = move |p| {
            report(RequestStep::new(match p {
                AnswerPhase::ReadingFiles { .. } => RequestPhase::ReadingFiles,
                AnswerPhase::Writing => RequestPhase::Writing,
            }));
        };
        let a = sr_core::answer::answer(
            &*slot.llm, &cfg, &question, sources, &tools, &on_phase, cancel,
        )
        .await?;
        tracing::info!(target: "sr_engine::answer", steps = a.tool_steps, sources = a.sources.len(), missing = a.missing.len(), structured = a.structured, "answer written");
        Ok(AnswerOutput {
            text: a.text,
            citations: a.citations,
            missing: a
                .missing
                .into_iter()
                .map(|what| Missing {
                    what,
                    looked_for: String::new(),
                })
                .collect(),
            notes,
            sources: a
                .sources
                .into_iter()
                .map(|s| source_out(s, &names, &roots))
                .collect(),
            provider: Some(slot.display_name.clone()),
            model: (!slot.model.is_empty()).then(|| slot.model.clone()),
            tool_steps: a.tool_steps,
            files_read: a.files_read,
            structured: a.structured,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            ..AnswerOutput::default()
        })
    }

    /// `enhance_prompt`: a rough prompt becomes one an AI agent can start from, with every place
    /// that matters, what doesn't exist, and at most three questions to the user. With `thread`
    /// it goes on from an earlier result.
    pub async fn enhance_prompt(
        &self,
        args: EnhanceArgs,
        report: Report,
        cancel: &CancellationToken,
    ) -> Result<EnhanceOutput, Error> {
        let slot = self.llm_slot().ok_or_else(not_configured)?;
        let earlier = match args.thread {
            Some(id) => Some(
                self.inner()
                    .threads
                    .get(id, args.client_id.as_deref())
                    .ok_or_else(|| {
                        Error::new(ErrorCode::NotFound).with_detail("this prompt is no longer kept")
                    })?,
            ),
            None => None,
        };
        let (scope, memory) = match earlier {
            Some((scope, m)) => (scope, Some(m)),
            None => (self.answer_scope(args.folder_ids.as_deref()).await?.0, None),
        };
        let trimmed = |t: &Option<String>| {
            t.as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        let (note, edited) = (trimmed(&args.note), trimmed(&args.edited));
        let text = memory
            .as_ref()
            .map_or_else(|| args.prompt.trim().to_string(), |m| m.request.clone());
        if text.is_empty() {
            return Err(Error::new(ErrorCode::InvalidInput).with_detail("empty prompt"));
        }
        let wide = self.may_survey(&slot.provider_id).await?;
        let cfg = self.scout_config(&slot, Purpose::Enhance, wide, args.client_id.clone());
        let lib = ScopeLibrary::new(self.clone(), scope.clone());
        let req = scout::Request {
            goal: Goal::Prompt,
            text: &text,
            context: &args.context,
            previous: memory.as_deref(),
            replies: &args.replies,
            note: note.as_deref(),
            edited: edited.as_deref(),
        };
        let on_phase = move |p| report(survey_step(p));
        let s = scout::survey(&*slot.llm, &cfg, req, &lib, &on_phase, cancel).await?;
        let places = s
            .memory
            .facts
            .iter()
            .filter(|_| wide)
            .map(|f| Place {
                path: f.path.clone(),
                rel_path: f.rel_path.clone(),
                folder_name: f.folder.clone(),
                line_start: f.line_start,
                line_end: f.line_end,
                text: f.text.clone(),
                essential: f.essential,
            })
            .collect();
        let notes = result_notes(&s.coverage, wide);
        Ok(EnhanceOutput {
            thread: self.inner().threads.keep(scope, args.client_id, s.memory),
            prompt: s.text,
            questions: s.questions,
            missing: s.missing,
            places,
            coverage: s.coverage,
            notes,
            spent: s.spent,
            looked_at: s.looked_at,
            provider: Some(slot.display_name.clone()),
            model: (!slot.model.is_empty()).then(|| slot.model.clone()),
        })
    }
}

/// Catalog `meta` key: the user answered "Don't allow" for the survey.
pub(crate) fn survey_declined_key(provider: &str) -> String {
    format!("survey_declined:{provider}")
}

/// What a result had to do without: the index's own gaps, the missing consent.
fn result_notes(c: &Coverage, wide: bool) -> Vec<String> {
    let mut notes = c.index_notes.clone();
    if !wide {
        notes.push(NARROW_NOTE.into());
    }
    notes
}

fn source_out(s: Source, names: &FolderNames, roots: &FolderNames) -> SourceOut {
    let root = |f: &FolderId| roots.get(f).cloned().unwrap_or_default();
    SourceOut {
        snippet: s.text.chars().take(600).collect(),
        n: s.n,
        path: s.path,
        rel_path: s.rel_path,
        folder_name: s.folder,
        folder_root: s.folder_id.as_ref().map(root).unwrap_or_default(),
        folder_id: s.folder_id,
        line_start: s.line_start,
        line_end: s.line_end,
        from_read: s.from_read,
        also_at: s
            .also_at
            .into_iter()
            .map(|a| AlsoAtOut {
                folder_name: names.get(&a.folder_id).cloned().unwrap_or_default(),
                folder_root: root(&a.folder_id),
                folder_id: a.folder_id,
                rel_path: a.path,
                line_start: a.line_start,
                line_end: a.line_end,
            })
            .collect(),
    }
}

/// A survey's result in the shape of every answer: the facts are the sources, `[n]` the fact.
fn survey_answer(s: Survey, slot: &LlmSlot, wide: bool, roots: &FolderNames) -> AnswerOutput {
    let sources: Vec<Source> = s
        .memory
        .facts
        .iter()
        .map(|f| Source {
            n: f.n,
            path: f.path.clone(),
            rel_path: f.rel_path.clone(),
            folder: f.folder.clone(),
            line_start: f.line_start,
            line_end: f.line_end,
            text: f.quote.clone(),
            from_read: true,
            folder_id: Some(f.folder_id),
            also_at: Vec::new(),
        })
        .collect();
    let none = FolderNames::new();
    AnswerOutput {
        citations: sr_core::answer::validate_citations(&s.text, &[], &sources),
        sources: sources
            .into_iter()
            .map(|x| source_out(x, &none, roots))
            .collect(),
        text: s.text,
        missing: s.missing,
        notes: result_notes(&s.coverage, wide),
        rounds: s.coverage.rounds,
        coverage: Some(s.coverage),
        provider: Some(slot.display_name.clone()),
        model: (!slot.model.is_empty()).then(|| slot.model.clone()),
        structured: true,
        input_tokens: s.spent.lead_input + s.spent.reader_input,
        output_tokens: s.spent.lead_output + s.spent.reader_output,
        ..AnswerOutput::default()
    }
}
