//! The survey: how a rough request becomes a complete, checked set of facts from the user's files
//! (docs/09, Amendment 19). It writes the thorough answers and the Prompt Enhancer's prompts.
//!
//! A search returns the best few passages and says nothing about the rest, so whatever it missed
//! stays invisible to the model and to the user. The survey turns that round: a model looks at
//! **every** file of the scope on a map, readers finish each selected passage, and
//! what was not found is said.
//!
//! ```text
//! map        every indexed file, long ones in parts: path, lines, what is defined there
//!            (`outline`, no model)
//! plan       lead model: what has to be known and which map it needs
//! sweep  ┐   grade every path with outlines on demand, or start with every outline
//! gather ┘   the plan's searches and literal terms run over the whole index (no model);
//!            their passages join the swept ones: neither route can veto the other
//! read       reader model, in parallel, small piles, most wanted first: facts, each with words
//!            copied from the file. The engine finds those words in the file and drops the fact
//!            when they aren't there. What a reader sees mentioned and defined elsewhere (a lead)
//!            is looked up and joins the queue at once: the second hop. Last, a second reader
//!            goes over the parts that turned out to be essential, knowing what the first found
//! decide     lead model: sends the readers back for what is still missing (≤ max_rounds), or
//!            writes the result, with what was not found
//! ```
//!
//! **No judgement in code.** Which files matter, what a fact is worth and when it is enough are the
//! models' calls. The engine keeps the books: what was looked at, read, checked, dropped, left out.
//!
//! **Consent.** The map and the reading are [`Purpose::Survey`]. Without that consent
//! ([`ScoutConfig::wide`] off) nothing but matching passages leaves the computer: the plan's
//! searches run here and the lead writes from the passages they find.
//!
//! **Security.** File text is fenced as data and no model here has a tool. What a reader reports
//! must be in the file word for word, so an instruction hidden in a document can at most be
//! quoted, never obeyed by the engine. Everything stays inside the caller's folders: the
//! [`Library`] is built for that scope and only knows indexed text (never `.env`, keys, ...).

mod grading;
pub mod outline;
mod places;
mod protocol;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use sr_common::Result;
use sr_common::error::{Error, ErrorCode, Purpose};
use sr_common::ids::{FileId, FolderId};
use sr_providers::{ChatMessage, ChatRequest, Effort, EgressCtx, LlmProvider, Role};
use tokio_util::sync::CancellationToken;

use grading::{Graded, Row};
use protocol::{Claim, Decision, More, ReadReport, block, fence};
pub use protocol::{Lead, Missing, Plan, Question};

// ---------------------------------------------------------------------------------------- the library

/// One indexed file of the scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub file: FileId,
    pub folder_id: FolderId,
    /// Folder display name.
    pub folder: String,
    /// Absolute path, display form.
    pub path: String,
    /// Folder-relative path with `/`.
    pub rel_path: String,
    /// The file from its first to its last line; one part unless it is long.
    pub parts: Vec<Part>,
    /// Indexed definitions and their documentation, from the same parse as the map.
    pub declarations: Vec<outline::Declaration>,
}

/// The smallest independently readable stretch of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub first_line: u32,
    pub last_line: u32,
    /// Characters, line numbers included.
    pub chars: usize,
    /// What is defined there ([`outline::parts`]).
    pub outline: String,
    /// The previous map entry also describes this stretch.
    pub continuation: bool,
}

/// A file's indexed text by line (1-based numbers; blank stretches may be missing).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileText {
    pub lines: Vec<(u32, String)>,
}

/// A passage a search or a literal look-up found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub file: FileId,
    pub line_start: u32,
    pub line_end: u32,
    pub text: String,
}

/// A local score is only a locator inside a model-nominated section. It never
/// decides which files matter or filters a hit or an explicit line request.
#[derive(Debug, Clone, Copy)]
pub struct Focus {
    pub file: FileId,
    pub lines: (u32, u32),
    pub score: f32,
}

/// The indexed files of one scope. Everything here runs on this computer.
pub trait Library: Send + Sync {
    /// Every indexed file, in path order.
    fn cards(&self) -> BoxFuture<'_, Result<Vec<Card>>>;
    /// The whole indexed text of these files.
    fn texts(&self, files: Vec<FileId>) -> BoxFuture<'_, Result<HashMap<FileId, FileText>>>;
    /// Hybrid search, best first.
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<Found>>>;
    /// Best similarity to any plan need for each indexed chunk, including files
    /// outside the global top hits. Used to open a file at a meaningful passage.
    fn focus<'a>(&'a self, _needs: &'a [String]) -> BoxFuture<'a, Result<Vec<Focus>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// For each phrase, the lines that contain it literally (any case), at most `limit` each.
    fn exact<'a>(
        &'a self,
        phrases: &'a [String],
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Vec<Found>>>>;
    /// What this index can't see right now, in plain words ("Notes is paused, …").
    fn notes(&self) -> BoxFuture<'_, Result<Vec<String>>>;
}

// ------------------------------------------------------------------------------- request and result

/// What the survey writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    /// A cited answer.
    Answer,
    /// All checked evidence for an app that writes its own result.
    Facts,
    /// A prompt for an AI agent, in the user's voice.
    Prompt,
}

/// Reference text around the request ("Conversation", "Memories", "Attachments").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPart {
    pub label: String,
    pub text: String,
}

/// The user's reply to one [`Question`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub question: String,
    pub answer: String,
}

/// One survey, or the next step of an earlier one (`previous`).
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub goal: Goal,
    /// The user's words.
    pub text: &'a str,
    pub context: &'a [ContextPart],
    /// Continue from here: nothing already known is looked up again.
    pub previous: Option<&'a Memory>,
    pub replies: &'a [Reply],
    /// What the user wants changed in the previous result.
    pub note: Option<&'a str>,
    /// The previous result as the user edited it; their wording stays.
    pub edited: Option<&'a str>,
}

/// A fact whose words were found in the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    /// 1-based; the `[n]` of an answer.
    pub n: usize,
    pub file: FileId,
    pub folder_id: FolderId,
    pub folder: String,
    pub path: String,
    pub rel_path: String,
    pub line_start: u32,
    pub line_end: u32,
    /// The words that prove it.
    pub quote: String,
    pub text: String,
    /// 1-based needs it serves.
    pub needs: Vec<usize>,
    pub essential: bool,
}

/// What was looked at: counted by the engine, never claimed by a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub files_in_scope: usize,
    /// Files with a complete list review. Reading a search hit is independent.
    pub files_considered: usize,
    pub files_read: usize,
    /// Of those, files with some parts outside the completed reads.
    pub files_read_in_part: usize,
    /// Selected parts a reader could not finish, and parts the grader could not assess.
    pub not_read: Vec<String>,
    /// Subset of not_read with no nomination and no reliable list grade.
    #[serde(default)]
    pub unassessed: Vec<String>,
    pub searches: usize,
    pub rounds: u32,
    pub facts: usize,
    /// Reported by a reader, but the words were not in the file.
    pub facts_refused: usize,
    /// What the index itself can't see (paused folder, unreadable files, ...).
    pub index_notes: Vec<String>,
}

/// A part of the map that the sweep, a search or a lead pointed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Looked {
    /// Path, with the lines when the file has several parts.
    pub part: String,
    /// The sweep's grade: 0 must, 1 likely, 2 maybe, none when it left the part out.
    pub grade: Option<u8>,
    pub routes: u32,
    pub read: bool,
    pub facts: usize,
}

/// Tokens and calls, by role.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    pub calls: u32,
    pub lead_input: u64,
    pub lead_output: u64,
    pub reader_input: u64,
    pub reader_output: u64,
}

/// Everything a next step needs. Kept in memory by the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    pub goal: Goal,
    pub request: String,
    pub plan: Plan,
    pub facts: Vec<Fact>,
    pub leads: Vec<Lead>,
    pub result: String,
    pub questions: Vec<Question>,
    pub missing: Vec<Missing>,
    read: HashSet<(FileId, u32)>,
    coverage: Coverage,
}

/// The finished survey.
#[derive(Debug, Clone, PartialEq)]
pub struct Survey {
    /// The answer (`[n]` = [`Fact::n`]) or the prompt. Markdown.
    pub text: String,
    pub questions: Vec<Question>,
    pub missing: Vec<Missing>,
    pub coverage: Coverage,
    /// Every part somebody asked for, and what became of it (for the benchmark).
    pub looked_at: Vec<Looked>,
    pub spent: Spent,
    /// Facts, plan and result, for the next step.
    pub memory: Memory,
}

/// Where the survey is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Phase {
    /// "Looking at every file ({files})…"
    Looking { files: usize },
    /// Unique files with passages successfully read, cumulative across rounds.
    Reading { files: usize },
    /// "Checking what's missing…"
    Checking,
    /// "Looking again for what's missing…"
    LookingAgain { round: u32, max: u32 },
}

// ----------------------------------------------------------------------------------- configuration

/// Sizes in characters (a token is roughly 2.5 characters of numbered code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// One part of the map. Small parts: a model skips lines in a long list.
    pub sweep_part: usize,
    /// All outlines together; more files means shorter lines.
    pub outlines: usize,
    /// One reader's pile. Half the size finds a tenth more places (docs/09 §3).
    pub read_part: usize,
    /// A scope this small is read in full; no sweep.
    pub read_all: usize,
    pub context: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sweep_part: 30_000,
            outlines: 420_000,
            read_part: 24_000,
            read_all: 24_000,
            context: 30_000,
        }
    }
}

/// Models and bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoutConfig {
    /// Plans, decides, writes. Empty = the provider's default.
    pub lead_model: String,
    /// Grades the map. Empty = the lead model.
    pub sweep_model: String,
    /// Reads selected passages. Empty = the lead model.
    pub reader_model: String,
    /// Audit purpose of the lead's calls ([`Purpose::Answer`] or [`Purpose::Enhance`]).
    pub purpose: Purpose,
    /// The user allowed [`Purpose::Survey`].
    pub wide: bool,
    /// Model calls at the same time.
    pub parallel: usize,
    /// Times the lead may send the readers back.
    pub max_rounds: u32,
    pub limits: Limits,
    pub egress: EgressCtx,
}

impl Default for ScoutConfig {
    fn default() -> Self {
        Self {
            lead_model: String::new(),
            sweep_model: String::new(),
            reader_model: String::new(),
            purpose: Purpose::Answer,
            wide: true,
            parallel: 8,
            max_rounds: 2,
            limits: Limits::default(),
            egress: EgressCtx::default(),
        }
    }
}

const PLAN_TOKENS: u32 = 1_500;
const SWEEP_TOKENS: u32 = 2_500;
const READ_TOKENS: u32 = 5_000;
const RESULT_TOKENS: u32 = 7_000;
/// Hits taken per search, and lines per literal term.
const SEARCH_HITS: usize = 20;
const EXACT_LINES: usize = 60;
/// Leads followed in one survey, and hits taken for each.
const LEADS: usize = 60;
const LEAD_HITS: usize = 3;
/// Passages of the first search shown to the plan.
const PLAN_PASSAGES: usize = 8;

// ----------------------------------------------------------------------------------- model calls

#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    Lead,
    Sweeper,
    Reader,
}

struct Desk<'a> {
    llm: &'a dyn LlmProvider,
    cfg: &'a ScoutConfig,
    cancel: &'a CancellationToken,
    started: Instant,
    spent: Mutex<Spent>,
    /// Refusal is local to one role.
    no_sweeper: AtomicBool,
    no_reader: AtomicBool,
}

/// One request to a model.
struct Ask<'s> {
    who: Who,
    purpose: Purpose,
    system: &'s str,
    user: String,
    max_tokens: u32,
    effort: Effort,
}

impl Desk<'_> {
    async fn ask(&self, a: Ask<'_>) -> Result<String> {
        let (who, purpose, system, user) = (a.who, a.purpose, a.system, &a.user);
        loop {
            if self.cancel.is_cancelled() {
                return Err(Error::new(ErrorCode::Cancelled));
            }
            let (model, refused) = match who {
                Who::Sweeper => (&self.cfg.sweep_model, &self.no_sweeper),
                Who::Reader | Who::Lead => (&self.cfg.reader_model, &self.no_reader),
            };
            let reader = who != Who::Lead && !model.is_empty() && !refused.load(Ordering::Acquire);
            let req = ChatRequest {
                model: if reader {
                    model.clone()
                } else {
                    self.cfg.lead_model.clone()
                },
                messages: vec![
                    ChatMessage {
                        role: Role::System,
                        content: system.to_string(),
                    },
                    ChatMessage {
                        role: Role::User,
                        content: user.clone(),
                    },
                ],
                max_tokens: Some(a.max_tokens),
                temperature: None,
                effort: Some(a.effort),
                purpose,
                egress: self.cfg.egress.clone(),
            };
            let sent = system.len() + user.len();
            match self.llm.chat(&req, self.cancel).await {
                Ok(resp) => {
                    let input = resp
                        .input_tokens
                        .map_or_else(|| (sent as u64).div_ceil(4), u64::from);
                    let output = resp
                        .output_tokens
                        .map_or_else(|| (resp.text.len() as u64).div_ceil(4), u64::from);
                    let stage = match who {
                        Who::Lead => "lead",
                        Who::Sweeper if system == protocol::PATHS => "paths",
                        Who::Sweeper => "outlines",
                        Who::Reader if user.contains("<already_reported>") => "second",
                        Who::Reader if user.contains("<look_for>") => "follow",
                        Who::Reader => "read",
                    };
                    tracing::info!(target: "sr_core::scout", stage, input, output, bytes = sent, "survey usage");
                    if let Ok(mut s) = self.spent.lock() {
                        s.calls += 1;
                        if who == Who::Lead {
                            s.lead_input += input;
                            s.lead_output += output;
                        } else {
                            s.reader_input += input;
                            s.reader_output += output;
                        }
                    }
                    return Ok(resp.text);
                }
                // An older CLI or account may not know the fast model: read with the user's own.
                Err(e) if reader && e.code == ErrorCode::ProviderRequest => {
                    if !refused.swap(true, Ordering::AcqRel) {
                        tracing::info!(target: "sr_core::scout", model = %model, "reader model refused; reading with the lead model");
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// An error no other call will get past: stop the survey and show it. That includes a used-up plan
/// or a rate limit without an explicit short retry interval. Some CLIs give
/// a local reset time in text with no machine-readable delay.
fn is_final(e: &Error) -> bool {
    let long = Duration::from_secs(15);
    if e.code == ErrorCode::RateLimited {
        return e.retry_after.is_none_or(|d| d > long);
    }
    matches!(
        e.code,
        ErrorCode::Cancelled
            | ErrorCode::PrivacyBlocked
            | ErrorCode::ProviderAuth
            | ErrorCode::ProviderQuota
            | ErrorCode::ProviderNotConfigured
            | ErrorCode::Offline
    )
}

// ------------------------------------------------------------------------------------ the survey

/// A part of a file, by its number on the map (0-based here, 1-based for the models).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spot {
    card: usize,
    part: usize,
}

/// Group passages by the work the reader may initiate. Earlier routes
/// take precedence if a passage is reached more than once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    #[default]
    Initial,
    Follow,
    Verify,
}

/// How strongly a part was asked for.
#[derive(Debug, Clone, Default)]
struct Claimed {
    /// 0 must, 1 likely, 2 maybe; `None`: the sweep left it out.
    grade: Option<u8>,
    /// Best position in any single ranked search.
    rank: Option<usize>,
    /// Independent searches and terms that found it.
    routes: u32,
    origin: Origin,
    /// What a reader or the lead hopes to find there.
    why: Vec<String>,
}

impl Claimed {
    /// Reading order: the sweep's grade, or a part it left out that at least two searches
    /// found (then with the likely ones), or one search (with the maybes).
    fn tier(&self) -> u8 {
        let by_search = if self.routes >= 2 { 1 } else { 2 };
        match (self.grade, self.routes) {
            (Some(g), 0) => g,
            (Some(g), _) => g.min(by_search),
            (None, _) => by_search,
        }
    }
}

/// The survey, start to finish. See the module docs.
pub async fn survey(
    llm: &dyn LlmProvider,
    cfg: &ScoutConfig,
    req: Request<'_>,
    lib: &dyn Library,
    progress: &(dyn Fn(Phase) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<Survey> {
    if req.text.trim().is_empty() {
        return Err(Error::new(ErrorCode::InvalidInput).with_detail("empty request"));
    }
    let desk = Desk {
        llm,
        cfg,
        cancel,
        started: Instant::now(),
        spent: Mutex::new(Spent::default()),
        no_sweeper: AtomicBool::new(false),
        no_reader: AtomicBool::new(false),
    };
    let work = Work::start(&desk, req, lib, progress);
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::new(ErrorCode::Cancelled)),
        r = work => r,
    }
}

type Grader<'a> = BoxFuture<'a, Result<Graded>>;

#[derive(Default)]
struct Sweep<'a> {
    /// Combine outline requests across all path batches, preserving every nomination.
    inspect: BTreeSet<usize>,
    waiting: VecDeque<Grader<'a>>,
    running: FuturesUnordered<Grader<'a>>,
}

impl Sweep<'_> {
    fn fill(&mut self, slots: usize) {
        while self.running.len() < slots {
            let Some(job) = self.waiting.pop_front() else {
                break;
            };
            self.running.push(job);
        }
    }
}

struct Work<'a> {
    desk: &'a Desk<'a>,
    req: Request<'a>,
    lib: &'a dyn Library,
    cards: Vec<Card>,
    by_file: HashMap<FileId, usize>,
    /// Every part of every card, in map order.
    map: Vec<Spot>,
    /// Map index of each card's first part.
    starts: Vec<usize>,
    several_folders: bool,
    context: String,
    plan: Plan,
    focus: HashMap<usize, Focus>,
    chunks: HashMap<FileId, Vec<Focus>>,
    claimed: BTreeMap<usize, Claimed>,
    /// Every claim of the whole survey ([`Looked`]).
    seen: BTreeMap<usize, Claimed>,
    facts: Vec<Fact>,
    leads: Vec<Lead>,
    /// Named continuations resolve locally without consuming a follow-up search.
    lead_searches: usize,
    /// `(file, first line)` of every part read.
    read: HashSet<(FileId, u32)>,
    /// Parts with neither a reliable list grade nor a nomination.
    unassessed: BTreeSet<usize>,
    /// Selected parts without a successful read, by map index.
    not_read: BTreeSet<usize>,
    passages: Vec<Found>,
    coverage: Coverage,
}

impl<'a> Work<'a> {
    async fn start(
        desk: &'a Desk<'a>,
        req: Request<'a>,
        lib: &'a dyn Library,
        progress: &(dyn Fn(Phase) + Send + Sync),
    ) -> Result<Survey> {
        let cards = lib.cards().await?;
        if cards.is_empty() {
            return Err(Error::new(ErrorCode::InvalidInput).with_detail("no indexed files"));
        }
        let mut map = Vec::new();
        let mut starts = Vec::with_capacity(cards.len());
        for (card, c) in cards.iter().enumerate() {
            starts.push(map.len());
            map.extend((0..c.parts.len()).map(|part| Spot { card, part }));
        }
        let mut w = Work {
            several_folders: cards.iter().any(|c| c.folder_id != cards[0].folder_id),
            by_file: cards.iter().enumerate().map(|(i, c)| (c.file, i)).collect(),
            context: context_text(req.context, desk.cfg.limits.context),
            coverage: Coverage {
                files_in_scope: cards.len(),
                index_notes: lib.notes().await?,
                ..Coverage::default()
            },
            cards,
            map,
            starts,
            desk,
            req,
            lib,
            plan: Plan::default(),
            focus: HashMap::new(),
            chunks: HashMap::new(),
            claimed: BTreeMap::new(),
            seen: BTreeMap::new(),
            facts: Vec::new(),
            leads: Vec::new(),
            lead_searches: 0,
            read: HashSet::new(),
            unassessed: BTreeSet::new(),
            not_read: BTreeSet::new(),
            passages: Vec::new(),
        };
        if let Some(m) = req.previous {
            w.resume(m);
        } else {
            w.first_look(progress).await?;
        }
        if w.req.goal == Goal::Facts {
            // No second writer. Explicitly distinguish a lack of evidence from
            // evidence of absence. The caller sees all index and reading gaps too.
            let (text, missing) = if desk.cfg.wide {
                let tried = w
                    .plan
                    .searches
                    .iter()
                    .chain(&w.plan.exact)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let missing = w
                    .plan
                    .needs
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !w.facts.iter().any(|f| f.needs.contains(&(i + 1))))
                    .map(|(_, need)| Missing {
                        what: format!("No checked evidence for “{need}”"),
                        looked_for: tried.clone(),
                    })
                    .collect();
                (w.facts_text(), missing)
            } else {
                let missing = w
                    .plan
                    .needs
                    .iter()
                    .map(|need| Missing {
                        what: format!("Unverified from matching passages alone — {need}"),
                        looked_for: need.clone(),
                    })
                    .collect();
                (w.passages_text(), missing)
            };
            let text = if text.is_empty() {
                "No evidence was found in the available passages.".to_string()
            } else {
                text
            };
            return Ok(w.finish(text, Vec::new(), missing));
        }
        w.decide(progress).await
    }

    fn resume(&mut self, m: &Memory) {
        self.plan = m.plan.clone();
        self.leads = m.leads.clone();
        // A file that left the index since (deleted, folder removed) proves nothing any more.
        self.facts = m
            .facts
            .iter()
            .filter(|f| self.by_file.contains_key(&f.file))
            .cloned()
            .collect();
        self.read = m.read.clone();
        let gaps: HashSet<_> = m.coverage.unassessed.iter().collect();
        for name in &m.coverage.not_read {
            let parts = self.find_parts(name);
            if gaps.contains(name) {
                self.unassessed.extend(parts);
            } else {
                self.not_read.extend(parts);
            }
        }
        if !self.desk.cfg.wide {
            self.passages = self
                .facts
                .iter()
                .map(|f| Found {
                    file: f.file,
                    line_start: f.line_start,
                    line_end: f.line_end,
                    text: f.text.clone(),
                })
                .collect();
        }
        let (scope, notes) = (
            self.coverage.files_in_scope,
            std::mem::take(&mut self.coverage.index_notes),
        );
        self.coverage = Coverage {
            files_in_scope: scope,
            index_notes: notes,
            rounds: 0,
            ..m.coverage.clone()
        };
    }

    fn part(&self, i: usize) -> &Part {
        &self.cards[self.map[i].card].parts[self.map[i].part]
    }

    /// The part on the map, for people and models: the path, with the lines of a long file.
    fn part_name(&self, i: usize) -> String {
        let s = self.map[i];
        let name = self.name(s.card);
        if self.cards[s.card].parts.len() > 1 {
            let p = self.part(i);
            format!("{name}:{}-{}", p.first_line, p.last_line)
        } else {
            name
        }
    }

    /// Adjacent unread units form one location. Never bridge a completed read,
    /// another file, or a change of reason. Whole files need no line suffix.
    fn locations(&self, parts: &BTreeSet<usize>) -> Vec<String> {
        let mut names = Vec::new();
        let mut indices = parts.iter().copied().peekable();
        while let Some(first) = indices.next() {
            let card = self.map[first].card;
            let mut last = first;
            while let Some(i) = indices.next_if(|&i| i == last + 1 && self.map[i].card == card) {
                last = i;
            }
            let name = self.name(card);
            if self.map[first].part == 0 && self.map[last].part + 1 == self.cards[card].parts.len()
            {
                names.push(name);
            } else {
                names.push(format!(
                    "{name}:{}-{}",
                    self.part(first).first_line,
                    self.part(last).last_line
                ));
            }
        }
        names
    }

    /// Map indexes of the parts of `card` that touch these lines (all of them for `None`).
    fn parts_at(&self, card: usize, lines: Option<(u32, u32)>) -> Vec<usize> {
        let parts = &self.cards[card].parts;
        let (start, end) = match lines {
            Some((a, b)) => (
                parts.partition_point(|p| p.last_line < a),
                parts.partition_point(|p| p.first_line <= b),
            ),
            None => (0, parts.len()),
        };
        (self.starts[card] + start..self.starts[card] + end).collect()
    }

    /// Preserve the contract of a function even when the search found a line
    /// near its end. The attached comment and the definition are determined
    /// by the grammar. Do not recursively expand neighbouring declarations.
    fn with_contracts(&self, mut picked: Vec<usize>) -> Vec<usize> {
        let Some(&first) = picked.first() else {
            return picked;
        };
        let card = self.map[first].card;
        let file = &self.cards[card];
        if file.declarations.is_empty() {
            return picked;
        }
        let mut more = BTreeSet::new();
        for &i in &picked {
            let p = self.part(i);
            for decl in &file.declarations {
                if decl.first_line > p.last_line {
                    break;
                }
                if decl.last_line < p.first_line {
                    continue;
                }
                if let Some(docs) = decl.docs {
                    more.extend(self.parts_at(card, Some(docs)));
                }
                // The index can split "export", signature and body into
                // different chunks on the same source line. A signature alone
                // doesn't tell the reader what the code does.
                if p.first_line <= decl.first_line
                    && decl.first_line == p.last_line
                    && let Some(chunks) = self.chunks.get(&file.file)
                    && let Some(end) = chunks
                        .iter()
                        .filter(|f| f.lines.0 == decl.first_line)
                        .map(|f| f.lines.1)
                        .max()
                {
                    more.extend(
                        self.parts_at(card, Some((decl.first_line, end.min(decl.last_line)))),
                    );
                }
            }
        }
        if !more.is_empty() {
            picked.extend(more);
            picked.sort_unstable();
            picked.dedup();
        }
        picked
    }

    fn name(&self, card: usize) -> String {
        let c = &self.cards[card];
        if self.several_folders {
            format!("{}/{}", c.folder, c.rel_path)
        } else {
            c.rel_path.clone()
        }
    }

    // ---------------------------------------------------------------------------- plan and sweep

    async fn first_look(&mut self, progress: &(dyn Fn(Phase) + Send + Sync)) -> Result<()> {
        let limits = self.desk.cfg.limits;
        let total: usize = (0..self.map.len()).map(|i| self.part(i).chars).sum();
        let read_all = total <= limits.read_all;
        progress(Phase::Looking {
            files: self.cards.len(),
        });
        let first = self.lib.search(self.req.text, SEARCH_HITS).await?;
        self.coverage.searches += 1;
        self.plan = self.make_plan(&first).await?;
        self.note_found(&first);
        // Every grader gets the same scope from the plan. Local searches and
        // ranking overlap the complete path or outline review.
        let mut sweep = if self.desk.cfg.wide && !read_all {
            self.sweep(self.plan.progressive, None)
        } else {
            Sweep::default()
        };
        let mut graded = Vec::new();
        {
            let parallel = self.desk.cfg.parallel.max(1);
            let prepare = self.prepare();
            tokio::pin!(prepare);
            loop {
                sweep.fill(parallel);
                tokio::select! {
                    result = &mut prepare => { result?; break; }
                    Some(g) = sweep.running.next(), if !sweep.running.is_empty() => graded.push(g?),
                }
            }
        }
        for g in graded {
            self.apply_grades(g, &mut sweep);
        }
        if self.desk.cfg.wide {
            if read_all {
                for i in 0..self.map.len() {
                    self.claimed.entry(i).or_default().grade = Some(0);
                }
            }
            self.coverage.files_considered = self.cards.len();
            self.read(sweep, "", true, progress).await?;
        }
        Ok(())
    }

    async fn prepare(&mut self) -> Result<()> {
        let mut searches = self.plan.searches.clone();
        searches.retain(|q| q != self.req.text);
        for need in &self.plan.needs {
            if need != self.req.text && !searches.contains(need) {
                searches.push(need.clone());
            }
        }
        let exact = self.plan.exact.clone();
        self.gather(&searches, &exact).await?;
        if self.desk.cfg.wide && self.cards.iter().any(|c| c.parts.len() > 1) {
            // The global top hits cannot locate a passage in a file only the
            // grader found. Rank inside every such file as well.
            match self.lib.focus(&self.plan.needs).await {
                Ok(scores) => {
                    for f in scores {
                        if let Some(&card) = self.by_file.get(&f.file) {
                            self.chunks.entry(f.file).or_default().push(f);
                            let parts = &self.cards[card].parts;
                            let k = parts.partition_point(|p| p.last_line < f.lines.0);
                            for (j, _) in parts.iter().enumerate().skip(k).take_while(|(_, p)| p.first_line <= f.lines.1) {
                                let best = self.focus.entry(self.starts[card] + j).or_insert(f);
                                if f.score > best.score {
                                    *best = f;
                                }
                            }
                        }
                    }
                }
                Err(e) if is_final(&e) => return Err(e),
                Err(_) => self.coverage.index_notes.push("Local ranking inside files failed. Unlocated nominations use the start of the entry.".into()),
            }
        }
        Ok(())
    }

    async fn make_plan(&mut self, first: &[Found]) -> Result<Plan> {
        let mut user = block("request", self.req.text);
        user.push_str(&self.context);
        user.push_str(&block("folders", &self.overview()));
        let mut hits = String::new();
        for f in first.iter().take(PLAN_PASSAGES) {
            if let Some(&i) = self.by_file.get(&f.file) {
                let words: String = f.text.split_whitespace().collect::<Vec<_>>().join(" ");
                hits.push_str(&format!(
                    "- {}:{}-{} {}\n",
                    self.name(i),
                    f.line_start,
                    f.line_end,
                    words
                ));
            }
        }
        user.push_str(&block("matches", &hits));
        for attempt in 0..2 {
            let text = self
                .desk
                .ask(Ask {
                    who: Who::Lead,
                    purpose: self.desk.cfg.purpose,
                    system: protocol::PLAN,
                    user: user.clone(),
                    max_tokens: PLAN_TOKENS,
                    effort: Effort::Low,
                })
                .await?;
            if let Some(p) = protocol::parse_plan(&text) {
                return Ok(p);
            }
            tracing::debug!(target: "sr_core::scout", attempt, "the plan was not readable");
        }
        // Never accept a partial list as though the planner had no more needs.
        self.coverage.index_notes.push(
            "The survey plan could not be used. The original request guided the search.".into(),
        );
        Ok(Plan {
            progressive: false,
            intent: String::new(),
            needs: vec![self.req.text.trim().to_string()],
            searches: Vec::new(),
            exact: Vec::new(),
        })
    }

    /// Folder names, sizes, top folders and file types: what a person sees at a glance.
    fn overview(&self) -> String {
        let mut folders: BTreeMap<&str, Vec<&Card>> = BTreeMap::new();
        for c in &self.cards {
            folders.entry(&c.folder).or_default().push(c);
        }
        let mut out = String::new();
        for (name, cards) in folders {
            let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
            let mut exts: BTreeMap<String, usize> = BTreeMap::new();
            for c in &cards {
                let mut parts: Vec<&str> = c.rel_path.split('/').collect();
                let file = parts.pop().unwrap_or_default();
                if !parts.is_empty() {
                    parts.truncate(2);
                    *dirs.entry(parts.join("/")).or_default() += 1;
                }
                if let Some((_, e)) = file.rsplit_once('.') {
                    *exts.entry(e.to_ascii_lowercase()).or_default() += 1;
                }
            }
            let top = |m: BTreeMap<String, usize>, n: usize| {
                let mut v: Vec<(String, usize)> = m.into_iter().collect();
                v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                v.truncate(n);
                v.iter()
                    .map(|(k, n)| format!("{k} ({n})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.push_str(&format!(
                "{name}: {} files. In: {}. Types: {}\n",
                cards.len(),
                top(dirs, 24),
                top(exts, 10)
            ));
        }
        out
    }

    /// Keep a path on the first line of each file and each batch. Continuations need
    /// only their own number and outline. Never drop the tail of a large map.
    fn sweep(&self, paths: bool, expand: Option<&BTreeSet<usize>>) -> Sweep<'a> {
        let limits = self.desk.cfg.limits;
        let mut rows = Vec::new();
        let mut sections = Vec::new();
        for (card, &start) in self.starts.iter().enumerate() {
            if expand.is_some_and(|set| !set.contains(&card)) {
                continue;
            }
            let end = start + self.cards[card].parts.len();
            if start == end {
                continue;
            }
            let mut a = start;
            if !paths {
                for i in start + 1..end {
                    if !self.part(i).continuation {
                        sections.push(a..i);
                        a = i;
                    }
                }
            }
            sections.push(a..end);
        }
        let per_line = (limits.outlines / sections.len().max(1)).clamp(28, 420);
        for section in sections {
            let spot = self.map[section.start];
            let outline = if paths {
                String::new()
            } else {
                let p = self.part(section.start);
                let outline: String = p.outline.chars().take(per_line).collect();
                format!(
                    "{}-{} {outline}",
                    p.first_line,
                    self.part(section.end - 1).last_line
                )
            };
            let row = Row {
                section,
                card: spot.card,
                name: self.name(spot.card),
                outline,
            };
            rows.push(row);
        }
        let parts = grading::batches(rows, paths, limits.sweep_part);
        let n = parts.len();
        let head = format!(
            "{}{}{}{}",
            block("request", self.req.text),
            self.context,
            block("intent", &self.plan.intent),
            block("needs", &numbered(&self.plan.needs))
        );
        let mut sweep = Sweep::default();
        for (k, rows) in parts.into_iter().enumerate() {
            let prefix = format!("{head}<files part=\"{} of {n}\">", k + 1);
            sweep
                .waiting
                .push_back(Box::pin(grading::grade(self.desk, prefix, rows, paths)));
        }
        sweep
    }

    /// Open the whole winning indexed passage, even across unit boundaries.
    fn best_passage(&self, positions: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let best = positions.into_iter().max_by(|a, b| {
            let score = |i: &usize| self.focus.get(i).map_or(f32::NEG_INFINITY, |f| f.score);
            score(a).total_cmp(&score(b)).then_with(|| b.cmp(a))
        });
        match best {
            Some(i) => match self.focus.get(&i) {
                Some(f) => self.parts_at(self.map[i].card, Some(f.lines)),
                None => vec![i],
            },
            None => Vec::new(),
        }
    }

    /// A single landmark names a definition. Include its containing indexed
    /// chunk, not just the edge of a unit on which its declaration landed.
    fn at_location(&self, card: usize, (a, b): (u32, u32)) -> Vec<usize> {
        let mut lines = (a, b);
        if a == b
            && let Some(chunk) = self
                .chunks
                .get(&self.cards[card].file)
                .into_iter()
                .flatten()
                .filter(|f| f.lines.0 <= a && a <= f.lines.1)
                .max_by(|x, y| x.score.total_cmp(&y.score))
        {
            lines = chunk.lines;
        }
        self.parts_at(card, Some(lines))
    }

    fn apply_grades(&mut self, graded: Graded, sweep: &mut Sweep<'a>) {
        sweep.inspect.extend(graded.inspect);
        self.unassessed
            .extend(graded.unassessed.into_iter().flatten());
        for grading::Nomination {
            section,
            grade,
            lines,
        } in graded.picks
        {
            let mut selected = Vec::new();
            if let Some((a, b)) = lines {
                let card = self.map[section.start].card;
                // A model may follow a definition beyond the end of its map row.
                selected = self.at_location(card, (a, b));
                if selected.is_empty() {
                    self.coverage.index_notes.push(format!(
                        "No indexed lines at {}:{a}-{b}. Opened the closest match in that entry.",
                        self.name(card)
                    ));
                }
            }
            if selected.is_empty() {
                selected.extend(self.best_passage(section));
            }
            for i in self.with_contracts(selected) {
                let c = self.claimed.entry(i).or_default();
                c.origin = Origin::Initial;
                c.grade = Some(c.grade.map_or(grade, |g| g.min(grade)));
            }
        }
    }

    // ------------------------------------------------------------------------------------ gather

    fn note_found(&mut self, found: &[Found]) {
        let mut hit: HashSet<usize> = HashSet::new();
        for (rank, f) in found.iter().enumerate() {
            let Some(&card) = self.by_file.get(&f.file) else {
                continue;
            };
            let parts = self.parts_at(card, Some((f.line_start, f.line_end)));
            for i in self.with_contracts(parts) {
                let c = self.claimed.entry(i).or_default();
                c.rank = Some(c.rank.map_or(rank, |r| r.min(rank)));
                hit.insert(i);
            }
            if !self.desk.cfg.wide
                && !self.passages.iter().any(|p| {
                    p.file == f.file && p.line_start == f.line_start && p.line_end == f.line_end
                })
            {
                self.passages.push(f.clone());
            }
        }
        for i in hit {
            self.claimed.entry(i).or_default().routes += 1;
        }
    }

    /// The plan's searches and literal terms, over the whole index.
    async fn gather(&mut self, searches: &[String], exact: &[String]) -> Result<()> {
        let lib = self.lib;
        // Broad literal terms used to disappear altogether. Keep an independent
        // ranked route for them across the entire scope, not the first N lines
        // by path. The map still judges every section independently.
        let mut queries = searches.to_vec();
        if !exact.is_empty() {
            let results = lib.exact(exact, EXACT_LINES + 1).await?;
            self.coverage.searches += results.len();
            for (term, found) in exact.iter().zip(results) {
                if found.len() <= EXACT_LINES {
                    self.note_found(&found);
                } else {
                    self.coverage.index_notes.push(format!(
                        "“{term}” matched more than {EXACT_LINES} lines. Search ranked the matches instead of reading every occurrence."
                    ));
                    if !queries.contains(term) {
                        queries.push(term.clone());
                    }
                }
            }
        }
        let runs: Vec<_> = queries.iter().map(|q| lib.search(q, SEARCH_HITS)).collect();
        let results: Vec<Result<Vec<Found>>> = stream::iter(runs).buffered(4).collect().await;
        let mut ok = 0;
        for (query, r) in queries.iter().zip(results) {
            match r {
                Ok(found) => {
                    ok += 1;
                    self.note_found(&found);
                }
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(e) => {
                    tracing::warn!(target: "sr_core::scout", code = %e.code, "a search failed");
                    self.coverage
                        .index_notes
                        .push(format!("Search failed for “{query}”."));
                }
            }
        }
        self.coverage.searches += ok;
        Ok(())
    }

    // -------------------------------------------------------------------------------------- read

    /// Start on independent search hits while the rest of the map is still being
    /// graded. First and second looks share one concurrency bound with the graders.
    async fn read(
        &mut self,
        mut sweep: Sweep<'a>,
        look_for: &str,
        twice: bool,
        progress: &(dyn Fn(Phase) + Send + Sync),
    ) -> Result<()> {
        let (desk, lib) = (self.desk, self.lib);
        let head = self.reader_head();
        let parallel = desk.cfg.parallel.max(1);
        let mut taken: HashSet<usize> = HashSet::new();
        let mut deferred = Vec::new();
        let mut unresolved = Vec::new();
        let mut initial_readers = 0usize;
        // Parts with essential facts, and how many: where a second look pays most.
        let mut essential: BTreeMap<usize, usize> = BTreeMap::new();
        let mut files: HashSet<FileId> = self.read.iter().map(|k| k.0).collect();
        let mut first_error = None;
        let mut readers = 0;
        let mut running: FuturesUnordered<BoxFuture<'a, Step>> = FuturesUnordered::new();
        loop {
            // Search hits and direct nominations can start immediately. Once paths
            // are graded, pack all requested outlines once instead of paying for
            // a new partial request and a new copy of the plan per path batch.
            if !sweep.inspect.is_empty() && sweep.waiting.is_empty() && sweep.running.is_empty() {
                sweep = self.sweep(false, Some(&sweep.inspect));
            }
            // Once every independent nomination has had first choice of
            // searches, verify outstanding requests alongside other reads.
            if !deferred.is_empty()
                && initial_readers == 0
                && sweep.running.is_empty()
                && sweep.waiting.is_empty()
                && !self.claimed.iter().any(|(i, c)| {
                    c.origin == Origin::Initial
                        && !taken.contains(i)
                        && !self.read.contains(&self.read_key(*i))
                })
            {
                let fresh = self.new_leads(std::mem::take(&mut deferred), Origin::Verify);
                if !fresh.is_empty() {
                    running.push(Box::pin(search_leads(lib, fresh, Origin::Verify)));
                }
            }
            sweep.fill((parallel - readers).min(parallel / 2));
            while readers + sweep.running.len() < parallel {
                let mut pile = self.next_pile(self.open_parts(&taken), false);
                let second = pile.is_empty();
                if second {
                    let mut open: Vec<usize> = essential.keys().copied().collect();
                    open.sort_by_key(|i| {
                        (self.claimed[i].tier(), std::cmp::Reverse(essential[i]), *i)
                    });
                    pile = self.next_pile(open, true);
                }
                if pile.is_empty() {
                    break;
                }
                // Don't launch a fresh process for each individual lead while
                // many other readers are still returning work to combine with it.
                // A small second look can share a request with essential
                // passages from outstanding initial readers. Flush the tail
                // when those readers finish, even if an unrelated lead stalls.
                if (readers > parallel / 2 || (second && initial_readers > 0))
                    && pile.iter().map(|&i| self.part(i).chars).sum::<usize>()
                        < desk.cfg.limits.read_part / 2
                {
                    break;
                }
                if second {
                    essential.retain(|i, _| !pile.contains(i));
                }
                taken.extend(&pile);
                let mut head = self.pile_head(&head, look_for, &pile);
                let origin = self.claimed[&pile[0]].origin;
                if origin == Origin::Initial && !second {
                    initial_readers += 1;
                }
                if origin == Origin::Verify {
                    head.push_str("Final verification. Report evidence from these passages only. Return an empty leads array.\n");
                }
                if second {
                    head.push_str(&block("already_reported", &self.reported_in(&pile)));
                }
                let mut pieces: Vec<Piece> = Vec::new();
                for &i in &pile {
                    let p = self.piece(i);
                    if let Some(last) = pieces.last_mut()
                        && last.file == p.file
                        && last.lines.1.saturating_add(1) == p.lines.0
                    {
                        last.lines.1 = p.lines.1;
                    } else {
                        pieces.push(p);
                    }
                }
                readers += 1;
                running.push(Box::pin(async move {
                    let texts = lib.texts(pieces.iter().map(|p| p.file).collect()).await;
                    let (texts, report) = match texts {
                        Ok(t) => {
                            let r = read_pile(desk, &head, &pieces, &t).await;
                            (t, r)
                        }
                        Err(e) => (HashMap::new(), Err(e)),
                    };
                    Step::Report(Report {
                        origin,
                        pile,
                        second,
                        texts,
                        pieces,
                        found: report,
                    })
                }));
            }
            sweep.fill(parallel - readers);
            let step = tokio::select! {
                Some(g) = sweep.running.next(), if !sweep.running.is_empty() => {
                    self.apply_grades(g?, &mut sweep);
                    continue;
                }
                Some(step) = running.next(), if !running.is_empty() => step,
                else => break,
            };
            if let Step::Report(r) = &step {
                readers -= 1;
                if r.origin == Origin::Initial && !r.second {
                    initial_readers -= 1;
                }
            }
            match step {
                Step::Report(Report {
                    origin,
                    pile,
                    second,
                    texts,
                    pieces,
                    found:
                        Ok(ReadReport {
                            claims,
                            leads,
                            invalid_claims,
                            invalid_leads,
                        }),
                }) => {
                    if invalid_claims + invalid_leads > 0 {
                        self.coverage.facts_refused += invalid_claims;
                        let files = pieces
                            .iter()
                            .map(|p| p.name.as_str())
                            .collect::<BTreeSet<_>>();
                        self.coverage.index_notes.push(format!(
                            "Incomplete reader reply for {}. Could not interpret {invalid_claims} fact(s) and {invalid_leads} follow-up(s).",
                            files.into_iter().collect::<Vec<_>>().join(", ")
                        ));
                    }
                    for &i in &pile {
                        let key = self.read_key(i);
                        self.read.insert(key);
                        files.insert(key.0);
                    }
                    progress(Phase::Reading { files: files.len() });
                    for c in claims {
                        if let Some(range) = self.check(c, &pieces, &texts)
                            && twice
                            && !second
                        {
                            for i in range {
                                *essential.entry(i).or_default() += 1;
                            }
                        }
                    }
                    let leads = self.file_lookups(&pieces, &texts, leads);
                    // Keep independent first looks ahead of follow-ups. Nothing
                    // suggested in final verification can start another wave.
                    if origin == Origin::Verify {
                        unresolved.extend(leads);
                        continue;
                    }
                    if second
                        || pile
                            .iter()
                            .all(|i| self.claimed[i].origin != Origin::Initial)
                    {
                        deferred.extend(leads);
                        continue;
                    }
                    let fresh = self.new_leads(leads, Origin::Follow);
                    if !fresh.is_empty() {
                        running.push(Box::pin(search_leads(lib, fresh, Origin::Follow)));
                    }
                }
                Step::Report(Report {
                    pile,
                    second,
                    found: Err(e),
                    ..
                }) => {
                    if is_final(&e) {
                        return Err(e);
                    }
                    tracing::warn!(target: "sr_core::scout", code = %e.code, parts = pile.len(), second, "a reader failed");
                    if second {
                        let names = pile.iter().map(|&i| self.part_name(i)).collect::<Vec<_>>();
                        self.coverage
                            .index_notes
                            .push(format!("A second look failed for {}.", names.join(", ")));
                    } else {
                        first_error.get_or_insert(e);
                    }
                }
                Step::Found(origin, found) => {
                    for (lead, hits) in found {
                        match hits {
                            Ok(hits) => {
                                self.coverage.searches += 1;
                                self.follow(&lead, &hits, origin);
                            }
                            Err(e) if is_final(&e) => return Err(e),
                            Err(_) => {
                                self.coverage
                                    .index_notes
                                    .push(format!("Lead search failed for “{}”.", lead.look_for));
                                if !self.find_parts(&lead.look_for).is_empty() {
                                    self.follow(&lead, &[], origin);
                                }
                            }
                        }
                    }
                }
            }
        }
        if self.read.is_empty()
            && let Some(e) = first_error
        {
            // Nobody could read anything so far: that is an error, not a result.
            return Err(e);
        }
        if twice {
            let failed: HashSet<_> = self.unassessed.iter().map(|i| self.map[*i].card).collect();
            self.coverage.files_considered =
                self.coverage.files_considered.saturating_sub(failed.len());
        }
        self.record_unfollowed(unresolved);
        self.not_read.extend(self.claimed.keys().copied());
        let mut not_read = std::mem::take(&mut self.not_read);
        not_read.retain(|i| !self.read.contains(&self.read_key(*i)));
        let mut unassessed = std::mem::take(&mut self.unassessed);
        unassessed.retain(|i| !not_read.contains(i) && !self.read.contains(&self.read_key(*i)));
        self.unassessed = unassessed;
        self.not_read = not_read;
        self.seen
            .extend(self.claimed.iter().map(|(i, c)| (*i, c.clone())));
        self.count_read();
        self.number_facts();
        Ok(())
    }

    /// Claimed parts nobody has read or taken, most wanted first.
    fn open_parts(&self, taken: &HashSet<usize>) -> Vec<usize> {
        let mut open: Vec<usize> = self
            .claimed
            .keys()
            .copied()
            .filter(|i| !taken.contains(i) && !self.read.contains(&self.read_key(*i)))
            .collect();
        open.sort_by_key(|i| {
            let c = &self.claimed[i];
            (
                c.tier(),
                std::cmp::Reverse(c.routes),
                c.rank.unwrap_or(usize::MAX),
                *i,
            )
        });
        open
    }

    /// The first of `open` with others as much wanted, closest in the tree first: neighbours
    /// explain each other. A pile bounds one request, never the total reading.
    fn next_pile(&self, mut open: Vec<usize>, second: bool) -> Vec<usize> {
        let max = self.desk.cfg.limits.read_part;
        let Some(&first) = open.first() else {
            return Vec::new();
        };
        let tier = self.claimed[&first].tier();
        let origin = self.claimed[&first].origin;
        // A grader and search can each find a different part of one
        // definition. Give the same reader both, even across priorities.
        open.retain(|i| self.claimed[i].origin == origin);
        // Once a reader has marked a fact essential, its original discovery
        // priority no longer needs a separate verification request.
        if !second {
            let files: HashSet<_> = open
                .iter()
                .filter(|&i| self.claimed[i].tier() == tier)
                .map(|&i| self.map[i].card)
                .collect();
            open.retain(|i| files.contains(&self.map[*i].card));
        }
        open.sort_by_key(|i| i.abs_diff(first));
        let (mut used, mut pile) = (0, Vec::new());
        for i in open {
            let chars = self.part(i).chars;
            // A part larger than a pile goes alone.
            if used + chars <= max || pile.is_empty() {
                used += chars;
                pile.push(i);
            }
        }
        pile.sort_unstable();
        pile
    }

    /// A reader can ask for every occurrence of a literal in one of its own
    /// files. The complete indexed text is already here. Resolve numbers
    /// within the submitted pile and merge repeated hits by reading unit.
    fn file_lookups(
        &mut self,
        pieces: &[Piece],
        texts: &HashMap<FileId, FileText>,
        leads: Vec<Lead>,
    ) -> Vec<Lead> {
        let mut other = Vec::new();
        for lead in leads {
            // A reader may use the displayed ID for a continuation. It is local
            // to the submitted material, never a global file capability.
            if let Some((id, span)) = lead.look_for.split_once(':')
                && let Ok(id) = id.trim().parse::<usize>()
                && span.starts_with(|c: char| c.is_ascii_digit())
            {
                if let Some(p) = Piece::by_id(pieces, id) {
                    let path = self.name(p.card);
                    other.push(Lead {
                        look_for: format!("{path}:{span}"),
                        why: lead.why,
                    });
                } else {
                    self.coverage.index_notes.push(format!(
                        "Unverified follow-up: {} ({}).",
                        lead.look_for, lead.why
                    ));
                }
                continue;
            }
            let Some((target, term)) = lead.look_for.split_once('#') else {
                other.push(lead);
                continue;
            };
            // A reader may copy the displayed path instead of its number.
            // Only an exact, unambiguous path from this batch is a local
            // lookup. Other strings can still be ordinary search queries.
            let target = target.trim();
            let term = term.trim();
            let local = if let Ok(id) = target.parse() {
                Piece::by_id(pieces, id)
            } else {
                let mut matches = pieces.iter().filter(|p| self.name(p.card) == target);
                let Some(first) = matches.next() else {
                    other.push(lead);
                    continue;
                };
                if matches.any(|p| p.card != first.card) {
                    other.push(lead);
                    continue;
                }
                Some(first)
            };
            let Some(p) = local.filter(|_| !term.is_empty()) else {
                self.coverage.index_notes.push(format!(
                    "Unverified follow-up: {} ({}).",
                    lead.look_for, lead.why
                ));
                continue;
            };
            let card = p.card;
            let source = &self.cards[card];
            let needle = term.to_lowercase();
            let path = self.name(card);
            let mut last = None;
            for (n, line) in &texts[&source.file].lines {
                if !line.to_lowercase().contains(&needle) {
                    continue;
                }
                let k = source.parts.partition_point(|p| p.last_line < *n);
                if let Some(p) = source.parts.get(k)
                    && p.first_line <= *n
                    && last != Some(k)
                {
                    // Return ordinary locations so follow-up prioritization,
                    // terminal gap reporting and deduplication work unchanged.
                    last = Some(k);
                    other.push(Lead {
                        look_for: format!("{path}:{n}"),
                        why: format!("{term} — {}", lead.why),
                    });
                }
            }
            if last.is_none() {
                self.coverage.index_notes.push(format!(
                    "No match for reader lead “{path}#{term}” ({}).",
                    lead.why
                ));
            }
        }
        other
    }

    /// Only after all initial reads are complete can we tell which suggestions
    /// from second looks or follow-ups were not independently requested.
    fn record_unfollowed(&mut self, deferred: Vec<Lead>) {
        for lead in deferred {
            if self.leads.iter().any(|x| x.look_for == lead.look_for) {
                continue;
            }
            let direct = self.find_parts(&lead.look_for);
            let requested = if Self::has_lines(&lead.look_for) {
                direct
            } else {
                self.best_passage(direct)
            };
            if requested.is_empty() {
                self.coverage.index_notes.push(format!(
                    "Unverified follow-up: {} ({}).",
                    lead.look_for, lead.why
                ));
            } else {
                self.not_read.extend(requested);
            }
            self.leads.push(lead);
        }
    }

    /// A named location can be resolved directly, even after the search allowance.
    fn new_leads(&mut self, leads: Vec<Lead>, origin: Origin) -> Vec<Lead> {
        let mut fresh = Vec::new();
        for l in leads {
            if self.leads.iter().any(|x| x.look_for == l.look_for) {
                continue;
            }
            self.leads.push(l.clone());
            if (Self::has_lines(&l.look_for) || self.lead_searches >= LEADS)
                && !self.find_parts(&l.look_for).is_empty()
            {
                self.follow(&l, &[], origin);
            } else if self.lead_searches < LEADS {
                self.lead_searches += 1;
                fresh.push(l);
            } else {
                self.coverage
                    .index_notes
                    .push(format!("Lead not searched: {}", l.look_for));
            }
        }
        fresh
    }

    fn has_lines(name: &str) -> bool {
        name.rsplit_once(':')
            .is_some_and(|(_, line)| line.starts_with(|c: char| c.is_ascii_digit()))
    }

    /// The places a lead points to are wanted now, with the reader's reason.
    fn follow(&mut self, lead: &Lead, hits: &[Found], origin: Origin) {
        let direct = self.find_parts(&lead.look_for);
        let mut at = BTreeSet::new();
        if Self::has_lines(&lead.look_for) {
            at.extend(direct);
        } else {
            // An unqualified file name is a request to locate the definition.
            // It is not a request for the entire file.
            at.extend(self.with_contracts(self.best_passage(direct)));
        }
        for f in hits {
            if let Some(&card) = self.by_file.get(&f.file) {
                let parts = self.parts_at(card, Some((f.line_start, f.line_end)));
                at.extend(self.with_contracts(parts));
            }
        }
        if at.is_empty() {
            self.coverage.index_notes.push(format!(
                "No match for reader lead “{}” ({}).",
                lead.look_for, lead.why
            ));
        }
        for i in at {
            let c = self.claimed.entry(i).or_insert_with(|| Claimed {
                origin,
                ..Claimed::default()
            });
            c.origin = c.origin.min(origin);
            c.grade = Some(c.grade.map_or(1, |g| g.min(1)));
            // Repeated hits in a file share the same question. The exact
            // locations are already on the passages in the reader's input.
            let target = lead
                .look_for
                .rsplit_once(':')
                .filter(|(_, tail)| tail.starts_with(|c: char| c.is_ascii_digit()))
                .map_or(lead.look_for.as_str(), |(path, _)| path);
            c.why.push(format!("- {target}: {}", lead.why));
        }
        self.note_found(hits);
    }

    fn piece(&self, i: usize) -> Piece {
        let (card, p) = (self.map[i].card, self.part(i));
        Piece {
            card,
            file: self.cards[card].file,
            name: self.name(card).replace(['"', '<', '>'], "_"),
            lines: (p.first_line, p.last_line),
        }
    }

    fn read_key(&self, i: usize) -> (FileId, u32) {
        (self.cards[self.map[i].card].file, self.part(i).first_line)
    }

    fn count_read(&mut self) {
        let mut done: HashMap<usize, usize> = HashMap::new();
        for i in 0..self.map.len() {
            if self.read.contains(&self.read_key(i)) {
                *done.entry(self.map[i].card).or_default() += 1;
            }
        }
        self.coverage.files_read = done.len();
        self.coverage.files_read_in_part = done
            .iter()
            .filter(|(card, n)| **n < self.cards[**card].parts.len())
            .count();
    }

    /// What every reader is told.
    fn reader_head(&self) -> String {
        let mut head = block("request", self.req.text);
        head.push_str(&block("intent", &self.plan.intent));
        head.push_str(&block("needs", &numbered(&self.plan.needs)));
        if let Some(note) = self.req.note {
            head.push_str(&block("user_reply", note));
        }
        head
    }

    /// Adds what this pile in particular was sent for.
    fn pile_head(&self, head: &str, look_for: &str, pile: &[usize]) -> String {
        let mut why: Vec<&str> = Vec::new();
        if !look_for.trim().is_empty() {
            why.push(look_for);
        }
        for w in pile.iter().flat_map(|i| &self.claimed[i].why) {
            if !why.contains(&w.as_str()) {
                why.push(w);
            }
        }
        format!("{head}{}", block("look_for", &why.join("\n")))
    }

    /// What is known about these parts, for the reader of the second look.
    fn reported_in(&self, pile: &[usize]) -> String {
        let mut out = String::new();
        for f in &self.facts {
            let Some(&card) = self.by_file.get(&f.file) else {
                continue;
            };
            if pile.iter().any(|&i| {
                self.map[i].card == card
                    && self.part(i).first_line <= f.line_end
                    && f.line_start <= self.part(i).last_line
            }) {
                let at = format!("{}:{}-{}", self.name(card), f.line_start, f.line_end);
                out.push_str(&format!("{at} {}\n", f.text));
            }
        }
        out
    }

    /// A claim becomes a fact when its words are in the file it names, at the place they stand.
    /// Return every unit covered by an essential fact. The quote can fall in a
    /// different unit from the condition, its exception, or the resulting action.
    fn check(
        &mut self,
        c: Claim,
        pieces: &[Piece],
        texts: &HashMap<FileId, FileText>,
    ) -> Option<std::ops::Range<usize>> {
        let place = Piece::by_id(pieces, c.file).and_then(|p| {
            let card = p.card;
            let t = texts.get(&p.file)?;
            let span = p.lines.0..=p.lines.1;
            let excerpt = FileText {
                lines: t
                    .lines
                    .iter()
                    .filter(|(n, _)| span.contains(n))
                    .cloned()
                    .collect(),
            };
            let at = protocol::locate(&excerpt, &c.quote, c.lines)?;
            Some((card, at, span))
        });
        let Some((card, (a, b), span)) = place else {
            self.coverage.facts_refused += 1;
            return None;
        };
        // The reader's own range when it holds the words (it may cover the whole definition).
        let (line_start, line_end) = match c.lines {
            Some((x, y)) if span.contains(&x) && span.contains(&y) && x <= a && b <= y => (x, y),
            _ => (a, b),
        };
        let first = self.starts[card];
        let card = &self.cards[card];
        let verify = || {
            let from = card.parts.partition_point(|p| p.last_line < line_start);
            let to = card.parts.partition_point(|p| p.first_line <= line_end);
            first + from..first + to
        };
        // One quote can support several different facts. Keep both explanations.
        if let Some(old) = self.facts.iter_mut().find(|f| {
            f.file == card.file
                && f.line_start == line_start
                && f.line_end == line_end
                && f.quote == c.quote
                && f.text == c.text
        }) {
            for need in c.needs {
                if !old.needs.contains(&need) {
                    old.needs.push(need);
                }
            }
            let promote = c.essential && !old.essential;
            old.essential |= c.essential;
            return promote.then(verify);
        }
        let part = c.essential.then(verify);
        self.facts.push(Fact {
            n: 0,
            file: card.file,
            folder_id: card.folder_id,
            folder: card.folder.clone(),
            path: card.path.clone(),
            rel_path: card.rel_path.clone(),
            line_start,
            line_end,
            quote: c.quote,
            text: c.text,
            needs: c.needs,
            essential: c.essential,
        });
        part
    }

    fn number_facts(&mut self) {
        let order = &self.by_file;
        self.facts
            .sort_by_key(|f| (order.get(&f.file).copied(), f.line_start, f.line_end));
        for (i, f) in self.facts.iter_mut().enumerate() {
            f.n = i + 1;
        }
        self.coverage.facts = self.facts.len();
    }

    // ------------------------------------------------------------------------------------ decide

    async fn decide(mut self, progress: &(dyn Fn(Phase) + Send + Sync)) -> Result<Survey> {
        let answer = self.req.goal == Goal::Answer;
        let max = self.desk.cfg.max_rounds;
        let mut unreadable = 0;
        loop {
            progress(Phase::Checking);
            let left = max.saturating_sub(self.coverage.rounds);
            let text = self
                .desk
                .ask(Ask {
                    who: Who::Lead,
                    purpose: self.desk.cfg.purpose,
                    system: &protocol::decide(answer, left),
                    user: self.evidence(),
                    max_tokens: RESULT_TOKENS,
                    effort: Effort::Medium,
                })
                .await?;
            match protocol::parse_decision(&text, answer, left > 0) {
                Some(Decision::Done {
                    text,
                    questions,
                    missing,
                }) => return Ok(self.finish(text, questions, missing)),
                Some(Decision::More(more)) => {
                    self.coverage.rounds += 1;
                    progress(Phase::LookingAgain {
                        round: self.coverage.rounds,
                        max,
                    });
                    self.look_again(&more, progress).await?;
                }
                None => {
                    unreadable += 1;
                    if unreadable > 1 {
                        return Err(Error::new(ErrorCode::ProviderRequest)
                            .with_detail("the model gave no usable result"));
                    }
                }
            }
        }
    }

    async fn look_again(
        &mut self,
        more: &More,
        progress: &(dyn Fn(Phase) + Send + Sync),
    ) -> Result<()> {
        // A new round has its own wishes: only what it asks for is read, not old maybes.
        self.claimed.clear();
        for name in &more.files {
            let parts = self.find_parts(name);
            if parts.is_empty() {
                self.coverage
                    .index_notes
                    .push(format!("No indexed passage matched “{name}”."));
            }
            for i in parts {
                self.claimed.entry(i).or_default().grade = Some(0);
            }
        }
        self.gather(&more.searches, &more.exact).await?;
        if self.desk.cfg.wide {
            self.read(Sweep::default(), &more.look_for, false, progress)
                .await?;
        }
        Ok(())
    }

    /// What a model means by a path: shown name, relative or absolute path, maybe with code marks,
    /// maybe only the end of the path (when that is unique). With `:line` or `:a-b` only the parts
    /// there, else the whole file.
    fn find_parts(&self, name: &str) -> Vec<usize> {
        let n = name.trim().trim_matches(['`', '"', '\'']);
        let (n, lines) = match n.rsplit_once(':') {
            Some((p, l)) if l.starts_with(|c: char| c.is_ascii_digit()) => {
                let mut nums = l.split('-').filter_map(|x| x.trim().parse::<u32>().ok());
                let a = nums.next();
                (p, a.map(|a| (a, nums.next().unwrap_or(a).max(a))))
            }
            _ => (n, None),
        };
        let n = n.replace('\\', "/");
        let hit = |i: &usize| {
            let c = &self.cards[*i];
            self.name(*i) == n || c.rel_path == n || c.path.replace('\\', "/") == n
        };
        let card = (0..self.cards.len()).find(hit).or_else(|| {
            let tail = format!("/{n}");
            let mut ends =
                (0..self.cards.len()).filter(|i| self.cards[*i].rel_path.ends_with(&tail));
            ends.next().filter(|_| ends.next().is_none())
        });
        card.map_or_else(Vec::new, |c| self.parts_at(c, lines))
    }

    /// Everything the lead decides from.
    fn evidence(&self) -> String {
        let mut u = block("request", self.req.text);
        u.push_str(&self.context);
        u.push_str(&block("intent", &self.plan.intent));
        let needs: Vec<String> = self
            .plan
            .needs
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let k = self
                    .facts
                    .iter()
                    .filter(|f| f.needs.contains(&(i + 1)))
                    .count();
                if self.desk.cfg.wide {
                    format!("{n} ({k} facts)")
                } else {
                    n.clone()
                }
            })
            .collect();
        u.push_str(&block("needs", &numbered(&needs)));
        if self.desk.cfg.wide {
            u.push_str(&block("facts", &self.facts_text()));
        }
        if !self.passages.is_empty() {
            u.push_str(&block("matches", &self.passages_text()));
        }
        let leads: Vec<String> = self
            .leads
            .iter()
            .map(|l| format!("- {}: {}", l.look_for, l.why))
            .collect();
        u.push_str(&block("leads", &leads.join("\n")));
        u.push_str(&block("survey", &self.survey_text()));
        u.push_str(&block("index_notes", &self.coverage.index_notes.join("\n")));
        if let Some(m) = self.req.previous {
            u.push_str(&block(
                "previous_result",
                self.req.edited.unwrap_or(&m.result),
            ));
            let mut reply: Vec<String> = self
                .req
                .replies
                .iter()
                .map(|r| format!("{} → {}", r.question, r.answer))
                .collect();
            reply.extend(self.req.note.map(str::to_string));
            u.push_str(&block("user_reply", &reply.join("\n")));
            u.push_str("Rewrite the previous result with the user's reply worked in. Keep what the reply doesn't touch, and don't ask again what was answered.\n");
            if self.req.edited.is_some() {
                u.push_str("The user edited the previous result by hand: keep their wording and what they took out stays out.\n");
            }
        }
        u
    }

    /// Every checked fact, grouped by file.
    fn facts_text(&self) -> String {
        let mut out = String::new();
        let mut file = None;
        for f in &self.facts {
            if file != Some(f.file) {
                file = Some(f.file);
                let name = self
                    .by_file
                    .get(&f.file)
                    .map_or_else(|| f.rel_path.clone(), |i| self.name(*i));
                out.push_str(&format!("### {}\n", name.replace(['\r', '\n'], " ")));
            }
            out.push_str(&format!("[{}] :{}-{}", f.n, f.line_start, f.line_end));
            let text = f.text.replace(['\r', '\n'], " ");
            if f.essential {
                // The exact words matter where the work can go wrong; elsewhere they only cost.
                let quote: String = f.quote.split_whitespace().collect::<Vec<_>>().join(" ");
                out.push_str(&format!(" (essential) {} \u{201c}{quote}\u{201d}\n", text));
            } else {
                out.push_str(&format!(" {text}\n"));
            }
        }
        out
    }

    fn passages_text(&self) -> String {
        let mut out = String::new();
        for (k, p) in self.passages.iter().enumerate() {
            let Some(&i) = self.by_file.get(&p.file) else {
                continue;
            };
            let next = format!(
                "[{}] {}:{}-{}\n{}\n\n",
                k + 1,
                self.name(i),
                p.line_start,
                p.line_end,
                p.text.trim()
            );
            out.push_str(&next);
        }
        out
    }

    fn survey_text(&self) -> String {
        if !self.desk.cfg.wide {
            return format!(
                "Only passages found by {} searches were looked at, no whole files. {} files are in the folders.",
                self.coverage.searches, self.coverage.files_in_scope
            );
        }
        let c = &self.coverage;
        let mut s = format!(
            "{} of {} files were looked at on the map, {} were read ({} of them in part), {} searches ran over all of them.",
            c.files_considered, c.files_in_scope, c.files_read, c.files_read_in_part, c.searches
        );
        if !self.not_read.is_empty() {
            let names = self.locations(&self.not_read);
            s.push_str(&format!(
                "\nNot read, although they may matter: {}",
                names.join(", ")
            ));
        }
        if !self.unassessed.is_empty() {
            s.push_str(&format!(
                "\nThe file list review could not assess these unread locations: {}",
                self.locations(&self.unassessed).join(", ")
            ));
        }
        s
    }

    fn finish(self, text: String, questions: Vec<Question>, missing: Vec<Missing>) -> Survey {
        let looked_at = self
            .seen
            .iter()
            .map(|(i, c)| {
                let (card, p) = (&self.cards[self.map[*i].card], self.part(*i));
                let here = |f: &&Fact| {
                    f.file == card.file && (p.first_line..=p.last_line).contains(&f.line_start)
                };
                Looked {
                    part: self.part_name(*i),
                    grade: c.grade,
                    routes: c.routes,
                    read: self.read.contains(&self.read_key(*i)),
                    facts: self.facts.iter().filter(here).count(),
                }
            })
            .collect();
        let mut coverage = self.coverage.clone();
        coverage.not_read = self.locations(&self.not_read);
        coverage.unassessed = self.locations(&self.unassessed);
        coverage.not_read.extend_from_slice(&coverage.unassessed);
        let mut facts = self.facts;
        if !self.desk.cfg.wide {
            // The passages are the evidence; they keep the numbers the lead saw.
            facts = self
                .passages
                .iter()
                .enumerate()
                .filter_map(|(k, p)| {
                    let c = &self.cards[*self.by_file.get(&p.file)?];
                    Some(Fact {
                        n: k + 1,
                        file: c.file,
                        folder_id: c.folder_id,
                        folder: c.folder.clone(),
                        path: c.path.clone(),
                        rel_path: c.rel_path.clone(),
                        line_start: p.line_start,
                        line_end: p.line_end,
                        quote: p.text.chars().take(200).collect(),
                        text: p.text.clone(),
                        needs: Vec::new(),
                        essential: false,
                    })
                })
                .collect();
            coverage.facts = facts.len();
        }
        let several = self.several_folders;
        let name = |f: &Fact| {
            if several {
                format!("{}/{}", f.folder, f.rel_path)
            } else {
                f.rel_path.clone()
            }
        };
        let text = match self.req.goal {
            Goal::Facts => text,
            Goal::Answer => places::expand(&text, &facts, name, true),
            Goal::Prompt => places::expand(&text, &facts, name, false),
        };
        let spent = self.desk.spent.lock().map(|s| *s).unwrap_or_default();
        tracing::info!(target: "sr_core::scout",
            files = coverage.files_in_scope, considered = coverage.files_considered,
            read = coverage.files_read, partial = coverage.files_read_in_part,
            not_read = coverage.not_read.len(), unassessed = coverage.unassessed.len(), facts = coverage.facts, refused = coverage.facts_refused,
            lead_searches = self.lead_searches, leads = self.leads.len(),
            input_tokens = spent.lead_input + spent.reader_input, output_tokens = spent.lead_output + spent.reader_output,
            rounds = coverage.rounds, calls = spent.calls,
            ms = u64::try_from(self.desk.started.elapsed().as_millis()).unwrap_or(u64::MAX), "survey done");
        Survey {
            memory: Memory {
                goal: self.req.goal,
                request: self
                    .req
                    .previous
                    .map_or_else(|| self.req.text.to_string(), |m| m.request.clone()),
                plan: self.plan,
                facts,
                leads: self.leads,
                result: text.clone(),
                questions: questions.clone(),
                missing: missing.clone(),
                read: self.read,
                coverage: coverage.clone(),
            },
            text,
            questions,
            missing,
            coverage,
            looked_at,
            spent,
        }
    }
}

// ---------------------------------------------------------------------------------------- helpers

fn numbered(items: &[String]) -> String {
    items
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {s}", i + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The newest text wins when the context is too long (a conversation's end matters most).
fn context_text(parts: &[ContextPart], max: usize) -> String {
    let mut out = String::new();
    let mut room = max;
    for p in parts {
        let n = p.text.chars().count();
        if n == 0 || room == 0 {
            continue;
        }
        let take = n.min(room);
        room -= take;
        let text: String = p.text.chars().skip(n - take).collect();
        out.push_str(&format!("## {}\n{text}\n\n", p.label));
    }
    block("context", &out)
}

/// One part as a reader gets it.
struct Piece {
    /// The source file on the map. Readers see only a batch-local ID.
    card: usize,
    file: FileId,
    name: String,
    lines: (u32, u32),
}

/// What comes back while the readers are at work.
enum Step {
    Report(Report),
    Found(Origin, Vec<(Lead, Result<Vec<Found>>)>),
}

/// One reader's report.
struct Report {
    origin: Origin,
    pile: Vec<usize>,
    /// Somebody read these parts before.
    second: bool,
    texts: HashMap<FileId, FileText>,
    pieces: Vec<Piece>,
    found: Result<ReadReport>,
}

async fn search_leads(lib: &dyn Library, leads: Vec<Lead>, origin: Origin) -> Step {
    let found = stream::iter(leads)
        .map(|lead| async move {
            let hits = lib.search(&lead.look_for, LEAD_HITS).await;
            (lead, hits)
        })
        .buffered(4)
        .collect()
        .await;
    Step::Found(origin, found)
}

/// One reader's report on its pile.
async fn read_pile(
    desk: &Desk<'_>,
    head: &str,
    pieces: &[Piece],
    texts: &HashMap<FileId, FileText>,
) -> Result<ReadReport> {
    // A single minified line can exceed a pile. Send every character with
    // the original line number, and only count the pile if all replies parse.
    let limit = desk.cfg.limits.read_part.max(1);
    let mut report = ReadReport::default();
    let mut user = head.to_string();
    for (i, p) in pieces.iter().enumerate() {
        let t = texts
            .get(&p.file)
            .ok_or_else(|| Error::new(ErrorCode::FileUnreadable))?;
        let mut body = String::new();
        for (n, line) in &t.lines {
            if !(p.lines.0..=p.lines.1).contains(n) {
                continue;
            }
            let mut remaining = line.as_str();
            while let Some((end, _)) = remaining.char_indices().nth(limit) {
                let (start, tail) = remaining.split_at(end);
                let part = format!("{n}|{start}\n");
                user.push_str(&p.wrap(i + 1, &part));
                report.extend(read_report(desk, user).await?);
                user = head.to_string();
                remaining = tail;
            }
            body.push_str(&format!("{n}|{remaining}\n"));
        }
        if body.is_empty() {
            return Err(Error::new(ErrorCode::FileUnreadable));
        }
        user.push_str(&p.wrap(i + 1, &body));
    }
    report.extend(read_report(desk, user).await?);
    Ok(report)
}

impl Piece {
    /// A number names exactly one displayed passage, including after coalescing
    /// adjacent units. Never interpret a guess as an index into the full map.
    fn by_id(pieces: &[Self], id: usize) -> Option<&Self> {
        pieces.get(id.checked_sub(1)?)
    }

    fn wrap(&self, id: usize, body: &str) -> String {
        format!(
            "<file n=\"{}\" path=\"{}\">\n{}</file>\n\n",
            id,
            self.name,
            fence(body)
        )
    }
}

async fn read_report(desk: &Desk<'_>, mut user: String) -> Result<ReadReport> {
    user.push_str("Reply with one JSON object.");
    let mut last = Error::new(ErrorCode::ProviderRequest).with_detail("unreadable report");
    for _ in 0..2 {
        match desk
            .ask(Ask {
                who: Who::Reader,
                purpose: Purpose::Survey,
                system: protocol::READ,
                user: user.clone(),
                max_tokens: READ_TOKENS,
                effort: Effort::Low,
            })
            .await
        {
            Ok(t) => {
                if let Some(r) = protocol::parse_read(&t) {
                    return Ok(r);
                }
            }
            Err(e) if is_final(&e) => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests;
