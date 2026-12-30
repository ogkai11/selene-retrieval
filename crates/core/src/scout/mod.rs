//! The survey: how a rough request becomes a complete, checked set of facts from the user's files
//! (docs/09, Amendment 19). It writes the thorough answers and the Prompt Enhancer's prompts.
//!
//! A search returns the best few passages and says nothing about the rest, so whatever it missed
//! stays invisible to the model and to the user. The survey turns that round: a model looks at
//! **every** file of the scope on a map, readers go through the files that matter in full, and
//! what was not found is said.
//!
//! ```text
//! map        every indexed file, long ones in parts: path, lines, what is defined there
//!            (`outline`, no model)
//! plan  ┐    lead model: what has to be known (needs), where it may be called something else
//! sweep ┘    reader model, in parallel: grades every line of the map  must / likely / maybe
//! gather     the plan's searches and literal terms run over the whole index (no model);
//!            their files join the swept ones: neither route can veto the other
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

pub mod outline;
mod places;
mod protocol;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

use protocol::{Claim, Decision, More, block, fence};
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
}

/// A stretch of a file: one line of the map, and the least a reader is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub first_line: u32,
    pub last_line: u32,
    /// Characters, line numbers included.
    pub chars: usize,
    /// What is defined there ([`outline::parts`]).
    pub outline: String,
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

/// The indexed files of one scope. Everything here runs on this computer.
pub trait Library: Send + Sync {
    /// Every indexed file, in path order.
    fn cards(&self) -> BoxFuture<'_, Result<Vec<Card>>>;
    /// The whole indexed text of these files.
    fn texts(&self, files: Vec<FileId>) -> BoxFuture<'_, Result<HashMap<FileId, FileText>>>;
    /// Hybrid search, best first.
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<Found>>>;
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
    /// Files a model saw on the map.
    pub files_considered: usize,
    pub files_read: usize,
    /// Of those, read only in part (very long files).
    pub files_read_in_part: usize,
    /// Judged relevant and not read (no room left, or a reader failed).
    pub not_read: Vec<String>,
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
    /// "Reading {files} files…"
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
    /// Lines on the map; files past it are reported as not considered.
    pub map: usize,
    /// One reader's pile. Half the size finds a tenth more places (docs/09 §3).
    pub read_part: usize,
    /// Everything the readers get before the lead decides, and in each later round. The second
    /// look at the essential parts gets `read_again` too.
    pub read_first: usize,
    pub read_again: usize,
    /// A scope this small is read in full; no sweep.
    pub read_all: usize,
    /// Facts shown to the lead.
    pub facts: usize,
    /// Passages shown to the lead without the survey consent.
    pub passages: usize,
    pub context: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sweep_part: 30_000,
            outlines: 600_000,
            map: 16_000,
            read_part: 24_000,
            read_first: 2_400_000,
            read_again: 480_000,
            read_all: 380_000,
            facts: 150_000,
            passages: 60_000,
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
    /// Whole survey; the readers get the first part of it, the lead always the rest.
    pub deadline: Duration,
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
            deadline: Duration::from_secs(170),
            limits: Limits::default(),
            egress: EgressCtx::default(),
        }
    }
}

const PLAN_TOKENS: u32 = 1_500;
const SWEEP_TOKENS: u32 = 2_500;
const READ_TOKENS: u32 = 5_000;
const RESULT_TOKENS: u32 = 7_000;
/// One sweep or read; a straggler is dropped and its files are reported as not read.
const READER_TIMEOUT: Duration = Duration::from_secs(60);
/// Readers stop at this share of the deadline: slow models cost coverage (which is reported), never
/// the result, because the lead always keeps the rest of the time to write.
const READERS_SHARE: f64 = 0.6;
/// The sweep stops even earlier, so there is time to read what it found.
const SWEEP_SHARE: f64 = 0.3;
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
    limit: Duration,
}

impl Desk<'_> {
    fn left(&self) -> Duration {
        self.cfg.deadline.saturating_sub(self.started.elapsed())
    }

    /// Time left until this share of the deadline has passed.
    fn left_of(&self, share: f64) -> Duration {
        self.cfg
            .deadline
            .mul_f64(share)
            .saturating_sub(self.started.elapsed())
    }

    /// Enough reading time left for one more pile, or one more round.
    fn may_read_more(&self) -> bool {
        self.left_of(READERS_SHARE) > self.cfg.deadline / 10
    }

    async fn ask(&self, a: Ask<'_>) -> Result<String> {
        let (who, purpose, system, user, limit) = (a.who, a.purpose, a.system, &a.user, a.limit);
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
            if limit.is_zero() {
                return Err(
                    Error::new(ErrorCode::Timeout).with_detail("no time left for this step")
                );
            }
            let r = tokio::time::timeout(limit, self.llm.chat(&req, self.cancel))
                .await
                .unwrap_or_else(|_| {
                    Err(Error::new(ErrorCode::Timeout).with_detail("a model took too long"))
                });
            match r {
                Ok(resp) => {
                    let input = resp
                        .input_tokens
                        .map_or_else(|| (sent as u64).div_ceil(4), u64::from);
                    let output = resp
                        .output_tokens
                        .map_or_else(|| (resp.text.len() as u64).div_ceil(4), u64::from);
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
/// or a long rate limit; a short one is only this call's bad luck.
fn is_final(e: &Error) -> bool {
    let long = Duration::from_secs(15);
    if e.code == ErrorCode::RateLimited {
        return e.retry_after.is_some_and(|d| d > long);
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

/// How strongly a part was asked for.
#[derive(Debug, Clone, Default)]
struct Claimed {
    /// 0 must, 1 likely, 2 maybe; `None`: the sweep left it out.
    grade: Option<u8>,
    /// Independent searches and terms that found it.
    routes: u32,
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
        r = tokio::time::timeout(cfg.deadline, work) => r.unwrap_or_else(|_| {
            Err(Error::new(ErrorCode::Timeout).with_detail("the survey took too long"))
        }),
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
    claimed: BTreeMap<usize, Claimed>,
    /// Every claim of the whole survey ([`Looked`]).
    seen: BTreeMap<usize, Claimed>,
    facts: Vec<Fact>,
    leads: Vec<Lead>,
    /// `(file, first line)` of every part read.
    read: HashSet<(FileId, u32)>,
    /// Wanted (must or likely) and not read, by map index.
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
                index_notes: lib.notes().await.unwrap_or_default(),
                ..Coverage::default()
            },
            cards,
            map,
            starts,
            desk,
            req,
            lib,
            plan: Plan::default(),
            claimed: BTreeMap::new(),
            seen: BTreeMap::new(),
            facts: Vec::new(),
            leads: Vec::new(),
            read: HashSet::new(),
            not_read: BTreeSet::new(),
            passages: Vec::new(),
        };
        if let Some(m) = req.previous {
            w.resume(m);
        } else {
            w.first_look(progress).await?;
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
            not_read: Vec::new(),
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

    /// Map indexes of the parts of `card` that touch these lines (all of them for `None`).
    fn parts_at(&self, card: usize, lines: Option<(u32, u32)>) -> Vec<usize> {
        self.cards[card]
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| lines.is_none_or(|(a, b)| a <= p.last_line && p.first_line <= b))
            .map(|(k, _)| self.starts[card] + k)
            .collect()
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
        let first = self
            .lib
            .search(self.req.text, SEARCH_HITS)
            .await
            .unwrap_or_default();
        let plan = self.make_plan(&first);
        let (plan, (grades, considered)) = if self.desk.cfg.wide && !read_all {
            let (p, g) = tokio::join!(plan, self.sweep());
            (p?, g?)
        } else {
            (plan.await?, (BTreeMap::new(), 0))
        };
        self.plan = plan;
        self.coverage.files_considered = considered;
        for (i, grade) in grades {
            self.claimed.entry(i).or_default().grade = Some(grade);
        }
        if self.desk.cfg.wide && read_all {
            for i in 0..self.map.len() {
                self.claimed.entry(i).or_default().grade = Some(0);
            }
            self.coverage.files_considered = self.cards.len();
        }
        self.note_found(&first);
        let (searches, exact) = (self.plan.searches.clone(), self.plan.exact.clone());
        self.gather(&searches, &exact).await?;
        if self.desk.cfg.wide {
            self.read(limits.read_first, "", true, progress).await?;
        }
        Ok(())
    }

    async fn make_plan(&self, first: &[Found]) -> Result<Plan> {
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
                    words.chars().take(160).collect::<String>()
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
                    limit: self.desk.left(),
                })
                .await?;
            if let Some(p) = protocol::parse_plan(&text) {
                return Ok(p);
            }
            tracing::debug!(target: "sr_core::scout", attempt, "the plan was not readable");
        }
        // The request itself is the one need: the survey still runs, only less directed.
        Ok(Plan {
            intent: String::new(),
            needs: vec![self.req.text.trim().chars().take(400).collect()],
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

    /// Every file on the map gets a grade or none. A part that fails twice is reported: its files
    /// were not considered.
    async fn sweep(&self) -> Result<(BTreeMap<usize, u8>, usize)> {
        let limits = self.desk.cfg.limits;
        let shown = self.map.len().min(limits.map);
        let per_line = (limits.outlines / shown.max(1)).clamp(60, 420);
        let mut parts: Vec<(String, Vec<usize>)> = Vec::new();
        for i in 0..shown {
            let p = self.part(i);
            let line = format!(
                "{} | {} | {} | {}\n",
                i + 1,
                self.name(self.map[i].card),
                format_args!("{}-{}", p.first_line, p.last_line),
                p.outline.chars().take(per_line).collect::<String>()
            );
            match parts.last_mut() {
                Some((text, ids)) if text.len() + line.len() <= limits.sweep_part => {
                    text.push_str(&line);
                    ids.push(i);
                }
                _ => parts.push((line, vec![i])),
            }
        }
        let n = parts.len();
        let head = format!("{}{}", block("request", self.req.text), self.context);
        // Collected first: a lazy `map` over borrowed parts can't be proven `Send` across the await.
        let runs = parts.iter().enumerate().map(|(k, (text, ids))| {
            let user = format!(
                "{head}<files part=\"{} of {n}\">\n{}</files>\n\nReply with one JSON object.",
                k + 1,
                fence(text)
            );
            async move {
                let mut last = None;
                for _ in 0..2 {
                    match self
                        .desk
                        .ask(Ask {
                            who: Who::Sweeper,
                            purpose: Purpose::Survey,
                            system: protocol::SWEEP,
                            user: user.clone(),
                            max_tokens: SWEEP_TOKENS,
                            effort: Effort::Low,
                            limit: self.desk.left_of(SWEEP_SHARE).min(READER_TIMEOUT),
                        })
                        .await
                    {
                        Ok(t) => {
                            if let Some(g) = protocol::parse_sweep(&t) {
                                return Ok((ids, Some(g)));
                            }
                        }
                        Err(e) if is_final(&e) => return Err(e),
                        Err(e) => last = Some(e),
                    }
                }
                if let Some(e) = last {
                    tracing::warn!(target: "sr_core::scout", code = %e.code, files = ids.len(), "a part of the map was not looked at");
                }
                Ok((ids, None))
            }
        });
        let runs: Vec<_> = runs.collect();
        type Graded<'a> = (&'a Vec<usize>, Option<[Vec<usize>; 3]>);
        let done: Vec<Result<Graded<'_>>> = stream::iter(runs)
            .buffer_unordered(self.desk.cfg.parallel.max(1))
            .collect()
            .await;
        let mut out: BTreeMap<usize, u8> = BTreeMap::new();
        let mut considered: HashSet<usize> = HashSet::new();
        for r in done {
            let (ids, grades) = r?;
            let Some(grades) = grades else { continue };
            considered.extend(ids.iter().map(|i| self.map[*i].card));
            for (grade, numbers) in (0u8..).zip(grades) {
                for n in numbers {
                    // Only numbers it was shown: a model can't grade what it didn't see.
                    if n >= 1 && ids.contains(&(n - 1)) {
                        let g = out.entry(n - 1).or_insert(grade);
                        *g = (*g).min(grade);
                    }
                }
            }
        }
        Ok((out, considered.len()))
    }

    // ------------------------------------------------------------------------------------ gather

    fn note_found(&mut self, found: &[Found]) {
        let mut hit: HashSet<usize> = HashSet::new();
        for f in found {
            let Some(&card) = self.by_file.get(&f.file) else {
                continue;
            };
            hit.extend(self.parts_at(card, Some((f.line_start, f.line_end))));
            if !self.desk.cfg.wide
                && !self.passages.iter().any(|p| {
                    p.file == f.file && p.line_start <= f.line_end && f.line_start <= p.line_end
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
        let runs: Vec<_> = searches
            .iter()
            .map(|q| lib.search(q, SEARCH_HITS))
            .collect();
        let results: Vec<Result<Vec<Found>>> = stream::iter(runs).buffered(4).collect().await;
        let mut ok = 0;
        for r in results {
            match r {
                Ok(found) => {
                    ok += 1;
                    self.note_found(&found);
                }
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(e) => {
                    tracing::warn!(target: "sr_core::scout", code = %e.code, "a search failed");
                }
            }
        }
        if !exact.is_empty() {
            for found in lib.exact(exact, EXACT_LINES).await? {
                ok += 1;
                // A term that is everywhere points nowhere.
                if found.len() < EXACT_LINES {
                    self.note_found(&found);
                }
            }
        }
        self.coverage.searches += ok;
        Ok(())
    }

    // -------------------------------------------------------------------------------------- read

    /// Reads the claimed parts, most wanted first, within `budget` characters. Readers don't wait
    /// for each other: when one reports, the next pile starts, and what it saw mentioned and
    /// defined elsewhere is looked up meanwhile. No search for the request's own words can know
    /// those places. `twice`: when every part has a reader, a second one goes over the essential
    /// parts for what the first overlooked (one in ten places, docs/09 §3).
    async fn read(
        &mut self,
        budget: usize,
        look_for: &str,
        twice: bool,
        progress: &(dyn Fn(Phase) + Send + Sync),
    ) -> Result<()> {
        let (desk, lib) = (self.desk, self.lib);
        let head = self.reader_head();
        // The second look has its own share, or a large folder would never get one.
        let (mut room, mut room_again) = (budget, desk.cfg.limits.read_again);
        let mut said = self.files_within(budget);
        if said > 0 {
            progress(Phase::Reading { files: said });
        }
        let mut taken: HashSet<usize> = HashSet::new();
        // Parts with essential facts, and how many: where a second look pays most.
        let mut essential: BTreeMap<usize, usize> = BTreeMap::new();
        let mut files: HashSet<usize> = HashSet::new();
        let mut first_error = None;
        let mut readers = 0;
        let mut running: FuturesUnordered<BoxFuture<'a, Step>> = FuturesUnordered::new();
        loop {
            while readers < desk.cfg.parallel.max(1) && desk.may_read_more() {
                let mut pile = self.next_pile(self.open_parts(&taken), room);
                let second = pile.is_empty();
                if second {
                    let mut open: Vec<usize> = essential.keys().copied().collect();
                    open.sort_by_key(|i| {
                        (self.claimed[i].tier(), std::cmp::Reverse(essential[i]), *i)
                    });
                    pile = self.next_pile(open, room_again);
                    essential.retain(|i, _| !pile.contains(i));
                }
                if pile.is_empty() {
                    break;
                }
                let chars = pile.iter().map(|i| self.part(*i).chars).sum::<usize>();
                if second {
                    room_again -= chars;
                } else {
                    room -= chars;
                }
                taken.extend(&pile);
                files.extend(pile.iter().map(|i| self.map[*i].card));
                // Leads can bring in many more files than the start knew of.
                if files.len() * 4 > said * 5 {
                    said = files.len();
                    progress(Phase::Reading { files: said });
                }
                let mut head = self.pile_head(&head, look_for, &pile);
                if second {
                    head.push_str(&block("already_reported", &self.reported_in(&pile)));
                }
                let pieces: Vec<Piece> = pile.iter().map(|i| self.piece(*i)).collect();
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
                        pile,
                        second,
                        texts,
                        found: report,
                    })
                }));
            }
            match running.next().await {
                Some(Step::Report(Report {
                    pile,
                    second,
                    texts,
                    found: Ok((claims, leads)),
                })) => {
                    readers -= 1;
                    for i in &pile {
                        self.read.insert(self.read_key(*i));
                    }
                    for c in claims {
                        if let Some(i) = self.check(c, &pile, &texts)
                            && twice
                            && !second
                        {
                            *essential.entry(i).or_default() += 1;
                        }
                    }
                    let fresh = self.new_leads(leads);
                    if !fresh.is_empty() {
                        running.push(Box::pin(async move {
                            let mut found = Vec::with_capacity(fresh.len());
                            for l in fresh {
                                let hits = lib.search(&l.look_for, LEAD_HITS).await;
                                found.push((l, hits.unwrap_or_default()));
                            }
                            Step::Found(found)
                        }));
                    }
                }
                Some(Step::Report(Report {
                    pile,
                    second,
                    found: Err(e),
                    ..
                })) => {
                    readers -= 1;
                    if is_final(&e) {
                        return Err(e);
                    }
                    tracing::warn!(target: "sr_core::scout", code = %e.code, parts = pile.len(), second, "a reader failed");
                    if !second {
                        self.not_read.extend(pile);
                        first_error.get_or_insert(e);
                    }
                }
                Some(Step::Found(found)) => {
                    for (lead, hits) in found {
                        self.follow(&lead, &hits);
                    }
                }
                None => break,
            }
        }
        if self.read.is_empty()
            && let Some(e) = first_error
        {
            // Nobody could read anything so far: that is an error, not a result.
            return Err(e);
        }
        let wanted = self.claimed.iter().filter(|(_, c)| c.tier() < 2);
        self.not_read.extend(wanted.map(|(i, _)| *i));
        let mut not_read = std::mem::take(&mut self.not_read);
        not_read.retain(|i| !self.read.contains(&self.read_key(*i)));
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
            (c.tier(), std::cmp::Reverse(c.routes), *i)
        });
        open
    }

    /// The first of `open` with others as much wanted, closest in the tree first: neighbours
    /// explain each other. Never filled up with less wanted ones, the room may run out.
    fn next_pile(&self, mut open: Vec<usize>, room: usize) -> Vec<usize> {
        let max = self.desk.cfg.limits.read_part.min(room);
        let Some(&first) = open.first() else {
            return Vec::new();
        };
        let tier = self.claimed[&first].tier();
        open.retain(|i| self.claimed[i].tier() == tier);
        open.sort_by_key(|i| i.abs_diff(first));
        let (mut used, mut pile) = (0, Vec::new());
        for i in open {
            let chars = self.part(i).chars;
            // A part larger than a pile goes alone.
            if used + chars <= max || (pile.is_empty() && chars <= room) {
                used += chars;
                pile.push(i);
            }
        }
        pile.sort_unstable();
        pile
    }

    /// How many files the claimed parts within `budget` belong to.
    fn files_within(&self, budget: usize) -> usize {
        let mut used = 0;
        let mut files = HashSet::new();
        for i in self.open_parts(&HashSet::new()) {
            used += self.part(i).chars;
            if used > budget {
                break;
            }
            files.insert(self.map[i].card);
        }
        files.len()
    }

    /// Keeps the leads nobody reported before, up to [`LEADS`].
    fn new_leads(&mut self, leads: Vec<Lead>) -> Vec<Lead> {
        let mut fresh = Vec::new();
        for l in leads {
            if self.leads.len() < LEADS && !self.leads.iter().any(|x| x.look_for == l.look_for) {
                self.leads.push(l.clone());
                fresh.push(l);
            }
        }
        fresh
    }

    /// The places a lead points to are wanted now, with the reader's reason.
    fn follow(&mut self, lead: &Lead, hits: &[Found]) {
        self.coverage.searches += 1;
        self.note_found(hits);
        let mut at: BTreeSet<usize> = self.find_parts(&lead.look_for).into_iter().collect();
        for f in hits {
            if let Some(&card) = self.by_file.get(&f.file) {
                at.extend(self.parts_at(card, Some((f.line_start, f.line_end))));
            }
        }
        for i in at {
            let c = self.claimed.entry(i).or_default();
            c.grade = Some(c.grade.map_or(1, |g| g.min(1)));
            c.why.push(format!("- {}: {}", lead.look_for, lead.why));
        }
    }

    fn piece(&self, i: usize) -> Piece {
        let (card, p) = (self.map[i].card, self.part(i));
        Piece {
            n: i + 1,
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
            if why.len() < 12 && !why.contains(&w.as_str()) {
                why.push(w);
            }
        }
        format!("{head}{}", block("look_for", &why.join("\n")))
    }

    /// What is known about these parts, for the reader of the second look.
    fn reported_in(&self, pile: &[usize]) -> String {
        let mut out = String::new();
        for &i in pile {
            let (card, p) = (self.map[i].card, self.part(i));
            for f in &self.facts {
                if f.file == self.cards[card].file
                    && (p.first_line..=p.last_line).contains(&f.line_start)
                {
                    let at = format!("{}:{}-{}", self.name(card), f.line_start, f.line_end);
                    out.push_str(&format!("{at} {}\n", f.text));
                }
            }
        }
        out
    }

    /// A claim becomes a fact when its words are in the file it names, at the place they stand.
    /// Returns the part it is in when the fact is new and essential.
    fn check(
        &mut self,
        c: Claim,
        pile: &[usize],
        texts: &HashMap<FileId, FileText>,
    ) -> Option<usize> {
        let place = c
            .file
            .checked_sub(1)
            .filter(|i| pile.contains(i))
            .map(|i| self.map[i].card)
            .and_then(|card| Some((card, texts.get(&self.cards[card].file)?)))
            .and_then(|(card, t)| Some((card, protocol::locate(t, &c.quote, c.lines)?)));
        let Some((card, (a, b))) = place else {
            self.coverage.facts_refused += 1;
            return None;
        };
        // The reader's own range when it holds the words (it may cover the whole definition).
        let (line_start, line_end) = match c.lines {
            Some((x, y)) if x <= a && b <= y && y - x <= 400 => (x, y),
            _ => (a, b),
        };
        let card = &self.cards[card];
        let same = |f: &Fact| {
            f.file == card.file
                && f.line_start <= line_end
                && line_start <= f.line_end
                && (f.quote == c.quote || f.text == c.text)
        };
        if self.facts.iter().any(same) {
            return None;
        }
        let part = (c.essential)
            .then(|| pile.iter().copied().find(|i| i + 1 == c.file))
            .flatten();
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
            let left = if self.desk.may_read_more() {
                max.saturating_sub(self.coverage.rounds)
            } else {
                0
            };
            let text = self
                .desk
                .ask(Ask {
                    who: Who::Lead,
                    purpose: self.desk.cfg.purpose,
                    system: &protocol::decide(answer, left),
                    user: self.evidence(),
                    max_tokens: RESULT_TOKENS,
                    effort: Effort::Medium,
                    limit: self.desk.left(),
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
            for i in self.find_parts(name) {
                self.claimed.entry(i).or_default().grade = Some(0);
            }
        }
        self.gather(&more.searches, &more.exact).await?;
        if self.desk.cfg.wide {
            let budget = self.desk.cfg.limits.read_again;
            self.read(budget, &more.look_for, false, progress).await?;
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
        let limits = self.desk.cfg.limits;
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
            u.push_str(&block("facts", &self.facts_text(limits.facts)));
        }
        if !self.passages.is_empty() {
            u.push_str(&block("matches", &self.passages_text(limits.passages)));
        }
        let leads: Vec<String> = self
            .leads
            .iter()
            .take(60)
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

    /// Facts grouped by file; when there are too many, the essential ones stay.
    fn facts_text(&self, max: usize) -> String {
        let size = |f: &Fact| f.text.len() + 20 + if f.essential { f.quote.len() + 20 } else { 0 };
        let mut keep: Vec<&Fact> = self.facts.iter().collect();
        if keep.iter().map(|f| size(f)).sum::<usize>() > max {
            keep.sort_by_key(|f| !f.essential);
            let mut used = 0;
            keep.retain(|f| {
                used += size(f);
                used <= max
            });
            keep.sort_by_key(|f| f.n);
        }
        let mut out = String::new();
        let mut file = None;
        for f in keep {
            if file != Some(f.file) {
                file = Some(f.file);
                let name = self
                    .by_file
                    .get(&f.file)
                    .map_or_else(|| f.rel_path.clone(), |i| self.name(*i));
                out.push_str(&format!("### {name}\n"));
            }
            out.push_str(&format!("[{}] :{}-{}", f.n, f.line_start, f.line_end));
            if f.essential {
                // The exact words matter where the work can go wrong; elsewhere they only cost.
                let quote: String = f.quote.split_whitespace().collect::<Vec<_>>().join(" ");
                let quote: String = quote.chars().take(200).collect();
                out.push_str(&format!(
                    " (essential) {} \u{201c}{quote}\u{201d}\n",
                    f.text
                ));
            } else {
                out.push_str(&format!(" {}\n", f.text));
            }
        }
        out
    }

    fn passages_text(&self, max: usize) -> String {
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
            if out.len() + next.len() > max {
                break;
            }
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
            let names: Vec<String> = self
                .not_read
                .iter()
                .take(60)
                .map(|i| self.part_name(*i))
                .collect();
            s.push_str(&format!(
                "\nNot read, although they may matter: {}",
                names.join(", ")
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
        coverage.not_read = self.not_read.iter().map(|i| self.part_name(*i)).collect();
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
        let text = places::expand(&text, &facts, name, self.req.goal == Goal::Answer);
        let spent = self.desk.spent.lock().map(|s| *s).unwrap_or_default();
        tracing::info!(target: "sr_core::scout",
            files = coverage.files_in_scope, considered = coverage.files_considered,
            read = coverage.files_read, facts = coverage.facts, refused = coverage.facts_refused,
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
    /// Its number on the map.
    n: usize,
    file: FileId,
    name: String,
    lines: (u32, u32),
}

/// What comes back while the readers are at work.
enum Step {
    Report(Report),
    Found(Vec<(Lead, Vec<Found>)>),
}

/// One reader's report.
struct Report {
    pile: Vec<usize>,
    /// Somebody read these parts before.
    second: bool,
    texts: HashMap<FileId, FileText>,
    found: Result<(Vec<Claim>, Vec<Lead>)>,
}

/// One reader's report on its pile.
async fn read_pile(
    desk: &Desk<'_>,
    head: &str,
    pieces: &[Piece],
    texts: &HashMap<FileId, FileText>,
) -> Result<(Vec<Claim>, Vec<Lead>)> {
    let mut user = head.to_string();
    for p in pieces {
        let Some(t) = texts.get(&p.file) else {
            continue;
        };
        let mut body = String::new();
        for (n, line) in &t.lines {
            if (p.lines.0..=p.lines.1).contains(n) {
                body.push_str(&format!("{n}|{line}\n"));
            }
        }
        user.push_str(&format!(
            "<file n=\"{}\" path=\"{}\">\n{}</file>\n\n",
            p.n,
            p.name,
            fence(&body)
        ));
    }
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
                limit: desk.left_of(READERS_SHARE).min(READER_TIMEOUT),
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
