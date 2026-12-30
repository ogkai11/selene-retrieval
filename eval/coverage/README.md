# Coverage benchmark

When someone types a rough request, how much of what the job really needs does an agent, or a prompt enhancer, find? This benchmark counts what each one **misses**, and what finding it cost in time, tokens and money.

It is a small benchmark: 10 tasks, 2 code bases, model judges, one run per arm. Read [Limits](#limits) before you quote a number.

## Results (2026-12-30)

Means over the 10 tasks. "Essential" places are the ones the job can't be done properly without (127 in total). "Needed" adds the ones that really help (598 in total). Lower is better for "missed".

| Arm | Missed essential places | Missed needed places | Missed needed files | Precision (places) | False claims | Absent things named |
|---|---|---|---|---|---|---|
| `agent` (Claude Opus 5.5, read and search tools) | 9 % | 57 % | 41 % | 96 % | 2 % | 4 of 4 |
| `agent5` (the same with 5 subagents) | 6 % | 39 % | 20 % | 80 % | 3 % | 4 of 4 |
| `external:survey` (the new enhancer's prompt) | 3 % | 22 % | 14 % | 60 % | 3 % | 4 of 4 |
| `external:survey-facts` (all facts behind it; scored, not pooled) | 1 % | 9 % | 7 % | 50 % | not judged | 4 of 4 |
| `external:old-enhancer` (names files, no lines) | not measurable | not measurable | 80 % | not measurable | not judged | 0 of 4 |
| `prompt:survey` (`agent`, given the new prompt) | 5 % | 40 % | 25 % | 84 % | 2 % | 4 of 4 |
| `prompt:old-enhancer` (`agent`, given the old prompt) | 10 % | 59 % | 44 % | 90 % | 3 % | 4 of 4 |

Medians per task. For the `prompt:` arms the total includes writing the prompt; the agent alone is in brackets.

| Arm | Time | Main context tokens | Total tokens | Cost |
|---|---|---|---|---|
| `agent` | 77 s | 64k | 520k | $0.71 |
| `agent5` | 146 s | 41k | 1,720k | $2.53 |
| `external:survey` | 141 s | 10k (the prompt only) | 1,448k | $0.66 |
| `external:old-enhancer` | 13 s | 1.1k (the prompt only) | 12k | not reported |
| `prompt:survey` | 252 s (117 s) | 72k | 2,081k (486k) | $1.48 ($0.83) |
| `prompt:old-enhancer` | 113 s (101 s) | 82k | 627k (614k) | $0.91 without the enhancer |

How many times more does the usual agent miss? Ratio of the mean missed shares, with a bootstrap 95 % interval over the tasks. 1 means no difference.

| Comparison | Essential places | Needed places |
|---|---|---|
| `agent` : `external:survey` | 3.3 [1.1, 9.7] | 2.5 [2.1, 3.1] |
| `agent5` : `external:survey` | 2.1 [0.0, 5.4] | 1.8 [1.4, 2.1] |
| `agent` : `prompt:survey` | 1.6 [0.9, no upper limit] | 1.4 [1.2, 1.9] |
| `agent5` : `prompt:survey` | 1.1 [0.7, no upper limit] | 1.0 [0.8, 1.2] |

"No upper limit" means that some of the resamples had no missed place at all on the right-hand side.

What this shows:

- **The usual agent is already good at the essentials.** It finds 113 of 127, five subagents find 119, the new enhancer 123. The gap to five subagents is not statistically clear.
- **The clear gain is in the other needed places.** The new enhancer's prompt misses about 2.5 times fewer than one agent and 1.8 times fewer than five subagents. It does not reach 5 or 10 times.
- **Much of the gain is lost when an agent works from that prompt.** `prompt:survey` lists as much as `agent5`, not more. It is better than `agent` on needed places; on essential places the difference is not clear. The score only sees what the agent lists in its reply, not what it had read in the prompt.
- **Where the new enhancer is worse:** 40 % of the judged places it names are not needed (`agent`: 4 %, `agent5`: 20 %). It takes about twice as long as `agent` and uses about 2.8 times the tokens. As a full chain, `prompt:survey` costs about twice as much as `agent`, takes about three times as long, and does not reduce the main context.
- **Against five subagents** the new enhancer takes about the same time and costs about a quarter. The full chain costs about 40 % less, but takes about 1.7 times as long.
- **The old enhancer does not help the agent** find more: no clear difference in recall, slightly lower precision.
- **Naming what doesn't exist** separates nothing here: every arm except the old enhancer's prompt named all 4.

`results.json` has all numbers with their intervals.

**Changed since this run.** The app now keeps checked places in a separate panel. The prompt mentions individual paths in sentences when useful. AI clients can request the evidence directly with `context_answer(factsOnly: true)`. The results above predate these changes.

## Comparing two saved surveys

Use identical indexed content, permissions, provider settings and a saved question. Record the exact UTF-8 service question in `question.txt` and the full `structuredContent` object in `structured.json` in each run directory. Keep these files and the comparison output private because they can contain project text. Run the comparison offline with `python3 eval/coverage/compare_surveys.py <control-dir> <candidate-dir>`.

The report compares token counts, gaps and numbered fact locations. A control location overlaps when a candidate fact touches any of its lines in the same file. The script also reports reader-marked essential locations separately. Optionally save each complete enhancement as `prompt.md`. The comparison reports overlap with the control prompt’s inline references. It also checks whether each backticked path and line range exactly matches a fact in that run. Two different facts can overlap, and a fact can be supported elsewhere. Check the evidence and both final prompts against requirements recorded before the trial. Only the benchmark above uses the judged gold set.

### Trace a specific gap

Before testing a change, save the source locations for the requirements you want to check. Use one JSON object per line with an exact path and inclusive line numbers in the same indexed snapshot. For example, a row could be `{"id":"refusal","path":"src/adapter.rs","line_start":34,"line_end":42}`.

For a saved run directory, also save the test harness’s complete `looked_at` array as `looked_at.json` if available. Each row has a `part` such as `"src/adapter.rs:31-46"` and a boolean `read`. A bare path represents a single-part file. The public MCP response alone does not identify which passages were read.

```text
python3 -I eval/coverage/compare_surveys.py --targets targets.jsonl <run-directory>
python3 -I eval/coverage/compare_surveys.py --targets eval/coverage/gold.jsonl <saved-benchmark.jsonl> --task chunk-size-stuck
```

The second form reads saved `sr-bench-engine` prompt results. Omit `--task` to trace every task in the results file. For multiple tasks, include the task ID as `task` on each target. The output retains any `grade` and includes all grades in its counts.

The report checks selection, completed reads, checked fact ranges and verified inline references separately. A reference counts only when its backticked path and range match a checked fact exactly. Each stage reports `full`, `partial` or `none` for the target lines after merging overlapping and adjacent ranges. A missing read trace or prompt gives `unknown` for the affected stages. This diagnostic uses exact lines without the benchmark’s ten-line allowance.

Read the facts and final prose to check meaning. A reader can quote a branch without noticing an exception, a different location may establish the same point, and the writer may keep a requirement without citing its source.

## How it works

**Corpora.** `sr` is this repository at commit `350f9ab`, without what `.seleneignore` excludes and without binary files (541 files). `selene` is the public Selene repository at the commit in `../corpora/selene-src/manifest.json`, only the files listed there, checked by sha256 (342 files). Both are data: nothing in them is run.

**Tasks.** `tasks.jsonl` has 5 tasks per corpus, typed the way an owner types: short, vague, lower case. GPT-6.3 Astra drafted 18 and 10 were picked. In 4 of them the request relies on something that does not exist (`absent`); searches of the corpus confirmed that.

**Arms.** Each arm returns places (file, lines, one sentence), what is missing, and a plan.

| Arm | What it is |
|---|---|
| `agent` | Claude Code in print mode, `claude-opus-5-5`, only Read, Grep and Glob, no MCP, no user settings |
| `agent5` | the same plus the subagent tool, told to split the search over 5 parallel subagents |
| `prompt:<name>` | `agent`, with the rough prompt replaced by the text in a file |
| `external:<name>` | results made elsewhere, read from a file |
| `oracle-opus`, `oracle-astra`, `oracle-gemini` | Claude Opus 5.5, GPT-6.3 Astra and Gemini 4 Neon, high effort, told to be exhaustive; they exist to fill the pool |

**Gold by pooling.** All places from all pooled arms are merged when they are in the same file and overlap or are within 10 lines. A claim over more than 200 lines does not join separate places into one, but it still counts for each place it covers. This gave 6,415 distinct claims on 1,427 places.

Two judges from different vendors, GPT-6.3 Astra and Gemini 4 Neon, saw the request, the real lines and the claims, but not who made them. They graded each place `essential`, `useful` or `not_needed`, and marked claims that are not true of the lines. Claude Opus 5.5 decided where they disagreed. A place where every claim is false gets the grade `false`. `gold.jsonl` has every place with its grade and votes.

| Agreement of the two judges | Same answer | Cohen's kappa |
|---|---|---|
| Essential or not | 95 % | 0.75 |
| Needed or not | 75 % | 0.53 |
| Claim false or not | 92 % | 0.24 |
| Absent thing named or not | 100 % | 1.00 |

**Scores.** An arm found a place when it names the same file and lines within 10 lines of it. Precision is the share of the judged places an arm names that are needed. Main context is the largest context the main agent reached; for an `external` arm it is the size of its prompt, so it can't be compared with an agent that has done the work.

## Limits

- **Small.** 10 tasks, 2 code bases, one run per arm. A second run would give other numbers, and that spread was not measured. The intervals cover the choice of tasks only.
- **The tasks were not held out.** The new enhancer was run on these same 10 tasks in five earlier rounds while it was being built (not every task in every round). The gold did not exist then, but the result can still be better than on new tasks. A fair confirmation needs new tasks.
- **Model judges.** No person checked the grades. "Needed or not" has only moderate agreement: Astra is more generous than Neon, so Opus decided a quarter of the places. "False claim" is weak evidence (kappa 0.24).
- **The vendors overlap.** Opus is an arm, an oracle and the tie-break; Astra and Neon are oracles and judges.
- **The pool is not complete.** What no arm found is not counted, so real recall is lower for everyone. `survey-facts` was scored but its extra places were not judged, so its recall can only be understated, and its precision covers judged places only.
- **Long lists have an advantage in recall.** The new enhancer names about 200 places per task, `agent` about 28. Read recall together with precision.
- **Listing is not doing.** The benchmark measures what an arm names, not whether the change made from it is correct.
- **Costs are not measured the same way.** Claude Code reports its own cost, with cache discounts. For the new enhancer it is token counts times list price, without caching. The old enhancer reported none. Total tokens include cache reads for the agents.
- **Times are rough.** Up to 4 runs shared one machine, and the machine was much busier during the `agent` and `agent5` runs than during the later ones.
- 9 of the 7,924 votes of the second judge, all about absent things, came from Gemini 4 Carbon after a quota error on Neon.

How much do the choices matter? Missed shares under other rules:

| Rule | `agent` | `agent5` | `external:survey` | `prompt:survey` |
|---|---|---|---|---|
| Needed places, as above | 57 % | 39 % | 22 % | 40 % |
| Only places that both judges call needed (516) | 53 % | 35 % | 21 % | 35 % |
| Without places that only the arm itself found | 57 % | 40 % | 24 % | 40 % |
| Without claims over more than 200 lines | 57 % | 44 % | 22 % | 41 % |
| Essential places, as above | 9 % | 6 % | 3 % | 5 % |
| Essential places, without claims over more than 200 lines | 9 % | 10 % | 3 % | 6 % |
| Essential if either judge says so (182) | 17 % | 10 % | 3 % | 11 % |

`external:survey` misses least under all of them. The lead of `agent5` over `agent` on essential places depends on counting its very long claims.

## Reproduce

You need Python 3.9 or later, git, and the `claude`, `codex` and `agy` command-line tools, signed in. Gemini runs use the macOS `sandbox-exec`, because `agy` runs commands without asking. Run everything from the repository root. `-I` keeps Python from importing anything out of the corpora.

```text
python3 -I eval/coverage/coverage.py corpora
python3 -I eval/coverage/coverage.py tasks
python3 -I eval/coverage/coverage.py run --arm agent --jobs 2       # also agent5, oracle-opus, oracle-astra, oracle-gemini
python3 -I eval/coverage/coverage.py pool
python3 -I eval/coverage/coverage.py judge
python3 -I eval/coverage/coverage.py score
python3 -I eval/coverage/coverage.py report
```

Raw runs, judge replies, `score.json` and `report.md` go to `eval/.cache/coverage/`, which is not committed. Finished work is kept: a repeated command only does what is missing. When a quota runs out, run the same command again later. Claude runs stop at 90 % of a quota window.

Judging again on another machine needs all arms' runs there. `gold.jsonl` alone is enough to score new arms, but the false-claim numbers need the judge votes from the cache.

### Add an arm

To test better prompts with the usual agent, write one line per task, `{"id", "prompt"}`. Add `ms`, `input_tokens`, `output_tokens` and `cost_usd` if you know what writing the prompt took:

```text
python3 -I eval/coverage/coverage.py run --arm prompt:<name> --prompts <file.jsonl> --jobs 2
```

To score results made elsewhere, write one line per task:

```json
{"id": "chunk-size-stuck", "items": [{"path": "crates/x.rs", "line_start": 10, "line_end": 42, "what": "..."}], "missing": ["..."], "ms": 41000, "input_tokens": 120000, "output_tokens": 6000, "cost_usd": 0.12, "main_context_tokens": 3100, "prompt": "..."}
```

```text
python3 -I eval/coverage/coverage.py run --arm external:<name> --results <file.jsonl>
```

Without `main_context_tokens` the size of the prompt is estimated at 4 characters per token. Here it was measured from the first request of the `prompt:` runs, and it was nearer to 2.6.

Then run `pool`, `judge`, `score` and `report` again. Only new places and new claims are judged. New places add to the gold, so the numbers of the older arms change too. `--not-pooled` on an external arm scores it without judging what only it has. `pool --fresh` merges everything from the start; use it when you add several arms at once.
