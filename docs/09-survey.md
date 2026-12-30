# 09. The survey: thorough answers and the Prompt Enhancer

Status: Built 2026-12-30 (owner request of 2026-12-29). Decision record: Amendment 19 in [00-review-and-decisions.md](00-review-and-decisions.md).

> Binding: Product Principles P1 (average-user simplicity, never weakening security) and P2 (standing check), see [product-principles.md](product-principles.md).

## 1. The problem

The owner's words: retrieval fails because "missed information goes unnoticed". A search returns the best few passages and is silent about the rest. The model that reads them can't know what it did not see, and neither can the user. Better ranking makes the gap smaller but never visible.

Two features suffered most:

- **Thorough answers** ("Deeper answers") searched again a few times for what the model asked for. The model can only ask for what it already suspects.
- **The Prompt Enhancer** put a handful of passages into one request to the model. Its prompts named files, sometimes, and almost never the exact place.

Research before the design (papers and products on agentic search, "lost in the middle", LLM relevance judging and systematic reviews) pointed the same way: long-context models are good at judging a *list*, small models are good at reading a *short text in full*, and filtering with a model alone loses recall. Systematic reviews in medicine have the same goal, find everything, and use the same steps: screen every title, read in full what may matter, read twice, report what was not found.

## 2. How it works

`sr_core::scout`; one request is one survey.

| Step | Who | What |
|---|---|---|
| Map | code | Every indexed file has a path and an outline of its definitions, headings or opening words. Sections of up to about 20,000 characters have separate IDs, with line numbers for names and headings. Continuations share the path. |
| Plan | the user's model | Identifies what the request requires, different ways the files might describe it and distinctive literal terms to look up. |
| Sweep | map grader | Reviews every section outline against the original request and context. Independently nominates exact lines, ranges or entries to locate by meaning. Grades them must, likely or maybe. |
| Gather | code | Searches the entire scoped index for the request, each need, the plan's searches and literal terms. A hit selects the passages touching it. An explicit range selects every passage touching those lines. A single landmark opens its containing indexed chunk. A nomination by ID opens the strongest local match within its entry. **Neither route can veto the other.** |
| Read | readers | Read the union in parallel, including maybes. The grade, number of routes and search rank set priority. Each fact comes with 3 to 8 words copied from the passage. |
| Check | code | Verify the quote in the supplied passage and correct the line range. Reject a fact without matching words. |
| Follow | code + readers | Readers can request missing evidence. Once the initial reads finish, verify outstanding requests from follow-ups and second looks alongside other readers. |
| Second look | reader model | A second reader revisits all units in the verified range of each essential fact, including conditions and outcomes beyond the quoted words. Small verification requests can share a batch across initial priorities. |
| Decide | user’s model | For answers and prompts, check the evidence and ask for another round if needed, or write the result. With `context_answer(factsOnly: true)`, return the evidence directly, without this step. |
| Places | code | In answers, expand lists such as `[[3, 8-12]]` and `[[rest]]`. In the Prompt Enhancer, expand inline references only. All places stay in the separate panel. |

The grader starts alongside the planner. It sees each file path and an outline of every section, even for files that have no search hits. It can select several locations in the same section. Batches use local IDs and count the bytes of the escaped rows. When the entire scope fits one reading batch, the readers get it all and grading is unnecessary.

The first local search informs the planner. The instructions ask for 4 to 9 questions, 5 to 12 distinct searches and up to 12 exact terms. The search can cover alternative names, callers, dependencies, tests and documentation. The engine runs each need and each distinct query, skipping repeats of the original request. An invalid or oversized plan gets one retry. If that fails, the original request guides the search and the result carries a warning. The grader proceeds independently. Reading can begin while other batches are still being graded. Planning, grading and reading share a concurrency limit.

The service keeps valid nominations from each reply. A malformed location with a valid entry number triggers one retry for the affected entries. An unknown number or unusable reply triggers one retry on each half of the affected list, with fresh numbering and full paths at the start. The retries share the original grader’s slot. A failed retry leaves a gap only for the rows still in doubt. A search can still find and read passages from those rows. The count of files with a complete list review is independent of the count of files read.

For unlocated nominations, one local scan scores each indexed chunk against the plan needs by cosine similarity. The best score across needs ranks passages within an entry. This works even in a file outside the global top results. It uses the existing scoped embeddings. A missing vector cannot veto a nomination. If ranking fails, the first passage of the entry is still available and a failure note accompanies the result.

Each map section has smaller reading units of about 720 characters, split between lines. A unit can span an index chunk boundary so a narrow hit can include surrounding conditions and outcomes. One hybrid search selects up to 20 ranked hits. Literal terms occurring on up to 60 lines select every hit. More common terms get a separate ranked search across the whole index and a note. A hit spanning multiple units selects all of them. Where a parser identifies a declaration, the reader also gets its attached documentation and the opening chunk when the hit ends at the signature. Overlaps share the same units, and neighbouring units can travel together. Each displayed passage has a number within its batch. The engine checks the quote against that specific passage and keeps different facts supported by the same words. Readers can request precise continuations by number or path and line range. To trace repeated uses of a name, a reader can also give a file number or unambiguous path from its current batch and a literal. The engine checks every indexed line of that file locally, resolves each matching passage and shares overlapping reads. The reader can provide a target as text or include a reason in a structured entry. Unusable facts and follow-ups are counted and reported alongside the valid ones. It reports invalid references and unsuccessful lookups. An unqualified file lead asks for the best local passage there. Up to 60 leads get follow-up searches of three hits each. Independent initial reads have priority over requests from follow-ups and second looks. Outstanding requests can use the remaining search allowance for one final check while other readers finish. That check cannot start another round. Known unread locations go in `not_read` and unresolved topics go in the notes.

The 24,000-character target sizes individual reader requests. It does not cap the total. A longer line is delivered across multiple requests with its original number. The app and survey no longer stop at a wall-clock deadline. Cancellation, provider failures and network connection and idle protections still apply. Progress counts distinct files with successfully returned passages after each report. A partial file counts once. Failed reads and ungraded sections that were not read stay in `not_read`, including on refinement. Adjacent unread passages in the same file with the same cause share a line range. A successful read splits the range. The optional `unassessed` list is the exact subset of `not_read` that lacked a reliable list grade and had no other nomination. Display those separately so that a failed list review does not look like thousands of missed selections.

The app writes the author's full request in natural language, with the goal, current behaviour, decisions, constraints, risks, edge cases, uncertainties and criteria for completion as appropriate. A request for a review or plan keeps its approval boundary. Paths belong in sentences where they help. The result panel carries the coverage details.

An AI app that writes its own result can ask for `factsOnly: true` with `sources: "none"`. This implies a thorough survey. The `text` field groups all checked facts by path with line ranges and includes quotes for essential facts. Needs without checked evidence appear in `missing`. This is not proof of absence. `coverage`, `not_read`, `notes`, `input_tokens` and `output_tokens` travel separately. Without survey consent the caller receives only matching passages, with a notice. No extra MCP tool is required.

**No judgement in code.** Which files matter, what a fact is worth and when it is enough are the models' calls. The engine keeps the books: files looked at, read, read in part, not read, searches, facts, refused facts. The result shows these numbers, and names the files that may matter and were not read.

**Going on from a result.** The facts, the plan and the result stay in memory for two hours. An answer to a question, a wish ("shorter", "also the tests") or the user's own edits continue from there; nothing that is known is read again.

**What the index can't see** is part of the result: a paused folder, files still waiting, files that can't be read, and file types that are left out (`9 files of other types in … are not searchable: .abc (3), …`). The benchmark found this gap: an uninstall script mattered for two tasks and its type (`.nsh`) was not indexed. It is now, with about 30 other text formats, and what is still left out is said.

### Models

The answer model plans and, when needed, decides and writes. **Providers & Keys** lets the user choose the file list reviewer (`provider.sweep_model`) and passage reader (`provider.reader_model`) independently. Automatic uses the provider table. Claude defaults to Haiku 5.5 for the list and Sonnet 5.6 for passages, both at low effort. Codex defaults to GPT-6.3 Astra Medium for answers and GPT-6 Luna Low for both survey steps. An explicit Codex effort wins over the step's usual effort. A provider refusal falls back to the answer model for that role. The evaluation overrides `--sweeper` and `--reader` take precedence over the saved choices.

In two earlier same-file comparisons with 12 readers, one run per task, Haiku 5.5 found 86% and 82% in 52 and 39 seconds. Sonnet 5.6 found 100% and 97% in 30 and 21 seconds. Listed costs per task were about $0.07 and $0.82–$0.90 respectively. These were reader comparisons only.

### Consent

The `survey` consent covers the map and selected text, which can include a whole file. Earlier consents do not cover it. Without it the searches still run on this computer and only matching passages go to the model.

## 3. Historical reader experiments

Offline experiment on 3 of the benchmark's tasks: the same files, the same known places in them, only the reader changes. Haiku 5.5 at low effort unless noted.

| Reader | Places found | Cost (3 tasks) |
|---|---|---|
| First prompt ("5 to 20 facts, be brief"), piles of 48,000 characters | 65 % | $0.14 |
| First prompt, piles of 24,000 | 79 % | $0.19 |
| New prompt ("one place, one entry, the minor ones too"), 48,000 | 85 % | $0.21 |
| **New prompt, 24,000** | **88 %** | $0.26 |
| New prompt, 48,000, medium effort | 88 % | $0.32 |
| New prompt, 48,000, Sonnet 5.5 | 84 % | $2.14 |

A second reader adds 4 to 5 points, a little more when it is told what the first one found (90 % → 95 %) than when it reads independently (→ 94 %).

What the rounds of tuning changed, over whole surveys (places that at least two of three thorough models had named, no judge):

| Version | Found |
|---|---|
| One reading pass, 1.2 M characters, piles of 48,000 (6 tasks) | 65 % |
| New prompt, piles of 24,000 | 82 % |
| Budget for everything anybody pointed to (2.4 M characters) | 85 % |
| Second look at the essential parts | 91 % |

## 4. Costs and memory

- **Sign-in programs cost more than they had to.** Claude Code sent the whole prompt a second time to name the session, and wrote every prompt to a one-hour cache at twice the input price, which a one-shot call never reads. Both are switched off for our calls (`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_DISABLE_TERMINAL_TITLE`, `DISABLE_PROMPT_CACHING`): the same call costs half with Opus, a third with Haiku. It also means a file's text is sent once, to the model the user chose.
- **One reader process takes about 250 MB** for the seconds it runs (16 at a time: 3.8 GB). The number of readers follows the memory that is free: a quarter of it, between 3 and 16.
- **A used-up plan is said at once.** The rate limiter used to sit out a provider's `Retry-After` of up to ten minutes in silence. Now only indexing in the background waits that long; a survey returns an error on quota exhaustion or a rate limit without an explicit retry interval of 15 seconds or less. This covers CLI errors with a reset time in prose.

### The background service at rest

Private memory of `sr-daemon.exe` on Windows (RTX graphics card, DirectML), the same 341 files, first with the bundled model, then with the large one (`snowflake-arctic-embed-l`):

| State | Before | After |
|---|---|---|
| Just started | 709 MB, 2 extract workers | **27 MB**, none |
| Large model, indexing done | 4,976 MB | **106 MB** |
| Right after a search | 4,976 MB | 1,833 MB |
| Idle | 4,976 MB, for good | **111 MB** |

While files are being indexed DirectML still takes about 3 GB. The first search after a rest loads the large model again: 1.2 s, the bundled one 0.1 to 0.2 s. On a Mac a fresh start takes 38 MB instead of 349 MB; macOS keeps some freed memory with the process for a while.

## 5. Historical results before passage selection and the separate places panel

Method, tasks, judges and all numbers: [eval/coverage](../eval/coverage/README.md). Ten rough prompts over two repositories, written before anything was measured. Every place that any of nine runs named was graded blind by two models from other vendors, with a third for ties: 127 places are essential, 598 are needed. Run of 2026-12-30.

| Arm | Essential places found | Needed places found | Of its places needed | Time | Cost |
|---|---|---|---|---|---|
| One AI agent (Claude Opus 5.5 with grep, glob, read) | 91 % | 43 % | 96 % | 77 s | $0.71 |
| The same agent with five subagents | 94 % | 61 % | 80 % | 146 s | $2.53 |
| **The survey's prompt**: places written out | **97 %** | **78 %** | 60 % | 141 s | $0.66 |
| **All its checked facts** (the earlier prompt included a compact list) | **99 %** | **91 %** | 50 % | 141 s | $0.66 |
| The old Prompt Enhancer's prompt | 0 % (names files only) | 0 % | – | 13 s | – |
| One agent given the old enhancer's prompt | 90 % | 41 % | 90 % | 113 s | $0.91 |
| One agent given the survey's prompt | 95 % | 60 % | 84 % | 252 s | $1.48 |

What that means:

- **Against one agent the survey misses 6.5 times fewer needed places** (95 % interval 4.4 to 10.0) at the same cost and twice the time; against five subagents 4.5 times fewer (3.2 to 6.7), in the same time at a quarter of the cost. Counting only the places written out with text it is 2.5 and 1.8 times fewer.
- **It is dense.** An agent's context holds 0.4 needed places per 1,000 tokens after exploring by hand, 0.8 with subagents, and 4.6 with the survey's prompt.
- **The old enhancer did not help.** An agent did no better with its prompt than with the rough one (−2 points, −8 to +4). With the survey's prompt it does better by 17 points (9 to 25): as complete as five subagents, for 58 % of their cost.
- **Where it is worse.** Half of what it passes on is not strictly needed (an agent: 4 %), so its lists are for looking up, not for reading through. It takes twice as long as one agent and about 2.8 times the tokens, most of them of the cheap reader model. The agent that got the prompt still explored on its own and named fewer places than the prompt had given it. On essential places alone the lead over five subagents is within the noise.

Limits of the measurement: **the engine was tuned on these same ten tasks** (§3; against places other models had named, before any judging), so on new tasks the lead may be smaller; a fair confirmation needs new ones. Ten tasks, two code repositories, one run per arm, models as judges (they agree on needed or not in 75 % of the places, on essential or not in 95 %). The row "all its checked facts" was scored against the finished gold and added nothing to it, which can only understate it.

### What the offline check measures

The earlier readers' checked facts covered 125 of 127 essential and 545 of 598 needed places. In a local check, the saved nominations for those ten tasks overlapped 126 essential and 568 needed places. Combining those same ranges with local hybrid hits overlapped 126 and 572. The counts were the same with the earlier reading units and with just the exact saved ranges and hit lines. This used the ten original requests and the three available saved plans, 103 local queries in total, with a median query time of 21.8 ms on the Windows PC. The check counted a place if any of its lines overlapped. It treats earlier nominations as explicit line ranges. It does not measure new grading, automatic placement of unlocated nominations, or the checked facts of new readers. It cannot establish that coverage held. Fresh tasks and a comparison of work completed with each prompt remain open.

### One large-folder check, 2026-12-30

Two extension inputs used the same project with 4,542 files on the survey map. The earlier input was a 9,375-character re-enhancement. The later one was the original 833-character request. These observations cannot isolate the effect of the service change.

| Measure | Earlier service | Revised service |
|---|---:|---:|
| Total, including extension | 207.1 s | 121.1 s |
| Service only | 163.2 s | 88.7 s |
| Input tokens, including extension | about 800,000 (estimate) | 1,202,318 |
| Files with completed reads | 46 | 560 (479 in part) |
| Checked facts | 633 | 1,035 |

An intermediate version was cancelled after about six minutes and 515 grading or reading calls. That version opened every unit of a nominated map section and allowed follow-ups to start further investigations. The revised version locates nominations within files and follows leads one hop. Its service used 1,139,183 input tokens. Its final writer received all 1,035 facts, five unread locations and the notes. No reader timed out. Elapsed time was lower in this example, but input usage exceeded the earlier estimate. Neither the number of facts nor the time establishes recall.

### Matched questions on 4,542 files, 2026-12-30

The following comparisons record experiments. The smaller surveys missed evidence, so the service returned to the controls’ independent review of every section outline, multiple search phrasings and surrounding lines. It kept passage-specific quote checks, tracing of local names and verification of the full ranges of essential facts. The combined version has no new live timing, usage or recall measurement.

For each of two drafts, the extension generated its question once. The control and each candidate received that exact question. The larger draft asked for research, a review and a plan. The smaller one asked for a quota fix and a unit test. Token counts here include provider-reported input, including cached input, for the service alone. The extension's planning and writing calls are separate.

| Service test | Input tokens | Output tokens | Seconds | Files read | Checked facts |
|---|---:|---:|---:|---:|---:|
| Larger control | 1,264,313 | 147,213 | 99.7 | 644 | 1,112 |
| Larger first path review | 996,187 | 159,595 | 107.8 | 933 | 1,176 |
| Larger focused review | 644,239 | 97,689 | 101.9 | 473 | 715 |
| Larger overlapping reads | 843,535 | 141,404 | 118.7 | 564 | 715 |
| Smaller control | 827,344 | 69,518 | 58.0 | 293 | 411 |
| Smaller first path review | 535,923 | 71,533 | 60.1 | 312 | 403 |
| Smaller focused review | 314,876 | 35,607 | 82.9 | 120 | 207 |
| Smaller overlapping reads | 356,875 | 49,127 | 74.6 | 138 | 194 |

The first path review still selected more files and took longer on both requests. Its evidence overlapped 16 of 22 ranges cited in the larger control prompt and all 15 in the smaller one. A different question generated from the same larger draft previously used 1,430,437 service input tokens.

The controls and first path reviews ran through a service. The focused review used a Rust test with an unoptimized engine and a copy of the same index. Timing includes loading the map and vector index. It does not establish a production speedup. The focused review reported zero unread selections but its evidence overlapped only 13 of 22 previously cited ranges on the larger request and 13 of 15 on the smaller one. A review of the facts found a real omission involving access to other people's data. Ranges alone cannot establish coverage.

A subsequent experiment hit a provider limit. Nineteen reader calls failed. Its recorded 514,977 input tokens omit failed calls, and it produced no model rewrite. It is excluded from comparisons. The service now treats a rate limit without an explicit short retry as terminal.

The last Claude test overlapped follow-up work with the remaining reads in the same unoptimized test environment. Both runs reported zero unread selections and zero unassessed locations. Checked facts overlapped 14 of 22 control citations on the larger task and 14 of 15 on the smaller one. The larger rewrite described a conditional confirmation rule as unconditional. The smaller one omitted how an adapter reports a refusal. Input fell by a factor of 1.50 and 2.32 respectively against the matched controls. Neither the threefold reduction nor equal coverage was demonstrated. The ten-task checked-fact benchmark has not been repeated on this version.

For two further edits per draft, the Pi extension used the complete saved control evidence. The live planner and writer took 21.2 and 22.1 seconds for the larger request and 12.7 and 15.6 seconds for the smaller one. No new survey ran during these four edits. Switching topics caused the planner to request a new survey in both directions. These are individual runs with a replayed service response.

### Codex service checks, 2026-12-30

These tests used the same two saved questions and 4,542-file index, with the Codex CLI as Selene's provider in an isolated test. Astra 6.3 Medium planned each survey. Luna graded every path. The tests used Luna and then Terra 6.1 at low effort for reading. It left the installed provider settings and the model registry unchanged. Each cell shows service input tokens and elapsed seconds from one run. The extension and its writer were excluded.

| Reader and change | Larger request | Smaller request |
|---|---:|---:|
| Luna, initial Codex test | 1,582,104 / 121.3 s | 434,283 / 59.5 s |
| Luna, compact instructions and batching | 899,177 / 138.2 s | 307,396 / 76.1 s |
| Terra 6.1, same code | 1,857,787 / 279.3 s | 385,874 / 101.6 s |
| Terra 6.1, revised file review and follow-up instructions | 992,540 / 526.9 s | 304,139 / 73.8 s |

These were unoptimized test runs. The last pair ran alongside Clippy with 11 concurrent slots available, compared with 12 in the preceding pair. In the large run four CLI calls remained outstanding during a gap of 240 seconds between results. All four eventually returned. Initial reads accounted for 614,046 input tokens on their own.

Both Terra pairs finished every selected passage. The evidence included a conditional confirmation exception, a server-verified action token and a caller-specific refusal message. Other evidence was missing. The second pair overlapped 11 of 22 and 13 of 15 earlier citation ranges respectively, down from 12 and 14 in the first pair. Neither equivalent coverage nor a threefold reduction was demonstrated. There was no final writer in these checks.

Two later tests used only the smaller request. Combining small verification reads and asking readers to trace local names used 259,719 input tokens in 73.0 seconds. The result omitted several outage test cases. After specifying the follow-up format and accepting text targets, another run used 414,154 input tokens in 124.0 seconds. It covered all five outage assertions checked manually, including a failed lookup, timeout, malformed response and HTTP failures. It still missed a separate route-test assertion. Follow-ups accounted for 124,819 input tokens. The larger request has not been rerun with those last changes.

## 6. Limits

- Duration and usage depend on the scope, the selections and the provider. Quick answers and `context_search` remain available.
- It works on the index, so a file the user has not indexed is not seen; its type is named, its content is not guessed.
- Facts are checked word for word, but whether a fact *matters* is a model's opinion, and the written text is a model's text.
- The model can miss relevant passages or report incomplete facts. A client with its own timeout can stop waiting, and provider limits can interrupt a call. Large surveys can cost more with Sonnet.

**P2 check.** Can an average user do this without documentation? One text field and one button, as before. The first time, one question asks whether the file list and whole files may be sent, in plain words. Questions come with short answers to click. Nothing has to be configured.
