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
| Map | code | Each indexed file appears by path, with its definitions, headings or opening words. Sections of up to about 20,000 characters have separate IDs, with line numbers for names and headings. Continuations share the path. |
| Plan | the user's model | What has to be known (needs), searches in the words the files would use, literal names. |
| Sweep | map grader | Independently nominates exact lines, ranges or entries to locate by meaning. Grades them must, likely or maybe. |
| Gather | code | Searches the entire scoped index for the request, each need, the plan's searches and literal terms. A hit selects the passages touching it. An explicit range selects every passage touching those lines. A single landmark opens its containing indexed chunk. A nomination by ID opens the strongest local match within its entry. **Neither route can veto the other.** |
| Read | readers | Read the union in parallel, including maybes. The grade, number of routes and search rank set priority. Each fact comes with 3 to 8 words copied from the passage. |
| Check | code | Verify the quote in the supplied passage and correct the line range. Reject a fact without matching words. |
| Follow | code + readers | Readers can request a follow-up for missing evidence. Follow-ups and second looks do not start further investigations. |
| Second look | reader model | A second reader revisits units containing essential quotes, knowing what the first one found. |
| Decide | user’s model | For answers and prompts, check the evidence and ask for another round if needed, or write the result. With `context_answer(factsOnly: true)`, return the evidence directly, without this step. |
| Places | code | In answers, expand lists such as `[[3, 8-12]]` and `[[rest]]`. In the Prompt Enhancer, expand inline references only. All places stay in the separate panel. |

Planning and grading overlap. When the plan's local searches return, reading can begin while other map batches are still being graded. The map and readers share the same concurrency limit. A scope that fits one reading batch skips grading.

The service keeps valid nominations from each reply. A malformed location with a valid entry number triggers one retry for the affected entries. An unknown number or unusable reply triggers one retry on each half of the affected list, with fresh numbering and full paths at the start. The retries share the original grader’s slot. A failed retry leaves a gap only for the rows still in doubt. A search can still find and read passages from those rows. The count of files with a complete list review is independent of the count of files read.

For unlocated nominations, one local scan scores each indexed chunk against the plan needs by cosine similarity. The best score across needs ranks passages within an entry. This works even in a file outside the global top results. It uses the existing scoped embeddings. A missing vector cannot veto a nomination. If ranking fails, the first passage of the entry is still available and a failure note accompanies the result.

Each map section has smaller reading units of about 720 characters, split at line boundaries. One hybrid search selects up to 20 ranked hits. Literal terms occurring on up to 60 lines select every hit. More common terms get a separate ranked search across the whole index and a note. A hit spanning multiple units selects all of them. Overlaps share the same units, and neighbouring units can travel together. Readers can request precise continuations by path and line range. An unqualified file lead asks for the best local passage there. Up to 60 leads get follow-up searches of three hits each. A suggestion from a follow-up cannot block an independent first reader from requesting the same evidence. For suggestions beyond that hop, known unread locations go in `not_read` and unresolved topics go in the notes.

The 24,000-character target sizes individual reader requests. It does not cap the total. A longer line is delivered across multiple requests with its original number. The app and survey no longer stop at a wall-clock deadline. Cancellation, provider failures and network connection and idle protections still apply. Progress counts distinct files with successfully returned passages after each report. A partial file counts once. Failed reads and ungraded sections that were not read stay in `not_read`, including on refinement. Adjacent unread passages in the same file with the same cause share a line range. A successful read splits the range. The optional `unassessed` list is the exact subset of `not_read` that lacked a reliable list grade and had no other nomination. Display those separately so that a failed list review does not look like thousands of missed selections.

The app writes the author's full request in natural language, with the goal, current behaviour, decisions, constraints, risks, edge cases, uncertainties and criteria for completion as appropriate. A request for a review or plan keeps its approval boundary. Paths belong in sentences where they help. The result panel carries the coverage details.

An AI app that writes its own result can ask for `factsOnly: true` with `sources: "none"`. This implies a thorough survey. The `text` field groups all checked facts by path with line ranges and includes quotes for essential facts. Needs without checked evidence appear in `missing`. This is not proof of absence. `coverage`, `not_read`, `notes`, `input_tokens` and `output_tokens` travel separately. Without survey consent the caller receives only matching passages, with a notice. No extra MCP tool is required.

**No judgement in code.** Which files matter, what a fact is worth and when it is enough are the models' calls. The engine keeps the books: files looked at, read, read in part, not read, searches, facts, refused facts. The result shows these numbers, and names the files that may matter and were not read.

**Going on from a result.** The facts, the plan and the result stay in memory for two hours. An answer to a question, a wish ("shorter", "also the tests") or the user's own edits continue from there; nothing that is known is read again.

**What the index can't see** is part of the result: a paused folder, files still waiting, files that can't be read, and file types that are left out (`9 files of other types in … are not searchable: .abc (3), …`). The benchmark found this gap: an uninstall script mattered for two tasks and its type (`.nsh`) was not indexed. It is now, with about 30 other text formats, and what is still left out is said.

### Models

The user's model plans and, when needed, decides and writes. The provider table has a `sweep_model` for the list and a `reader_model` for reading. Claude uses Haiku 5.5 and Sonnet 5.6 respectively, both at low effort. Other providers default to the reader for both roles. A provider refusal falls back to the user's model for that role. The evaluation overrides are `--sweeper` and `--reader`.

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
- **A used-up plan is said at once.** The rate limiter used to sit out a provider's `Retry-After` of up to ten minutes in silence. Now only indexing in the background waits that long; whoever waits for an answer is told after 20 seconds, with the time left.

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

The earlier readers' checked facts covered 125 of 127 essential and 545 of 598 needed places. In a local check, the saved nominations for those ten tasks overlapped 126 essential and 568 needed places. Splitting those same ranges into the new units and adding local hybrid hits overlapped 126 and 572. This used the ten original requests and the three available saved plans, 103 local queries in total, with a median query time of 21.8 ms on the Windows PC. The check counted a place if any of its lines overlapped. It treats earlier nominations as explicit line ranges. It does not measure new grading, automatic placement of unlocated nominations, or the checked facts of new readers. It cannot establish that coverage held. Fresh tasks and a comparison of work completed with each prompt remain open.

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

## 6. Limits

- Duration and usage depend on the scope, the selections and the provider. Quick answers and `context_search` remain available.
- It works on the index, so a file the user has not indexed is not seen; its type is named, its content is not guessed.
- Facts are checked word for word, but whether a fact *matters* is a model's opinion, and the written text is a model's text.
- The model can miss relevant passages or report incomplete facts. A client with its own timeout can stop waiting, and provider limits can interrupt a call. Large surveys can cost more with Sonnet.

**P2 check.** Can an average user do this without documentation? One text field and one button, as before. The first time, one question asks whether the file list and whole files may be sent, in plain words. Questions come with short answers to click. Nothing has to be configured.
