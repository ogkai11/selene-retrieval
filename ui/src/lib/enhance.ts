// Prompt Enhancer (page 28) state: the rough prompt, every version made during this visit and the
// running request. It lives outside the page, so leaving the page loses nothing and a running
// request finishes. In memory only: prompts are never written to disk.
import { commands, type EnhanceView, type PlaceView, type QuestionView, type ReplyInput, type UiError } from "@/bindings";
import { asUiError, newRequestId, unwrap } from "@/lib/app";
import { allowFullLook, askFor, askForSurvey, currentProvider, isAllowed, readConsents } from "@/lib/consent";
import { errorCode } from "@/lib/errors";
import { createStore, setRequestLine } from "@/lib/store";

/** What the user chose for one question. No entry = not answered (the prompt keeps its assumption). */
export type Pick = { kind: "option"; index: number } | { kind: "other"; text: string };
/** The reply being written under a version. `picks` is keyed by the question's position. */
export type Draft = { picks: Record<number, Pick>; note: string };
type Source = { prompt: string; scope: string[] | null };

export type Version = {
  view: EnhanceView;
  /** The prompt with the user's own edits. */
  text: string;
  draft: Draft;
  /** The rough prompt this version goes back to. */
  from: Source;
};

export type Job =
  | ({ kind: "improve" } & Source)
  | { kind: "update"; thread: string; replies: ReplyInput[]; note: string | null; edited: string | null; from: Source };

export type Run =
  | { kind: "idle" }
  | { kind: "working"; id: string; job: Job }
  | { kind: "done" }
  | { kind: "stopped"; job: Job }
  /** "Don't allow" on sending the prompt: nothing was sent. */
  | { kind: "not_allowed"; job: Job }
  | { kind: "error"; job: Job; error: UiError };

export type EnhanceState = {
  text: string;
  scope: string[] | null;
  versions: Version[];
  /** Position of the version on screen. */
  shown: number;
  run: Run;
};

export const enhanceStore = createStore<EnhanceState>({ text: "", scope: null, versions: [], shown: 0, run: { kind: "idle" } });

function patch(next: Partial<EnhanceState>) {
  enhanceStore.set({ ...enhanceStore.get(), ...next });
}

function patchShown(change: (v: Version) => Version) {
  const { versions, shown } = enhanceStore.get();
  patch({ versions: versions.map((v, i) => (i === shown ? change(v) : v)) });
}

export const setRoughPrompt = (text: string) => patch({ text });
export const setScope = (scope: string[] | null) => patch({ scope });

/** [Clear] empties the box; the versions stay (they can't be brought back). */
export function clearRoughPrompt() {
  const working = enhanceStore.get().run.kind === "working";
  patch(working ? { text: "" } : { text: "", run: { kind: "idle" } });
}

export const editPrompt = (text: string) => patchShown((v) => ({ ...v, text }));
export const setNote = (note: string) => patchShown((v) => ({ ...v, draft: { ...v.draft, note } }));

/** `null` takes the answer back: the question is unanswered again. */
export function setPick(question: number, pick: Pick | null) {
  patchShown((v) => {
    const picks = { ...v.draft.picks };
    if (pick) picks[question] = pick;
    else delete picks[question];
    return { ...v, draft: { ...v.draft, picks } };
  });
}

/** Shows an existing version; a finished run's message belongs to the version it was about. */
export function showVersion(index: number) {
  const { versions, run } = enhanceStore.get();
  if (index < 0 || index >= versions.length) return;
  patch({ shown: index, run: run.kind === "working" ? run : { kind: "idle" } });
}

/** Only what the user really answered: an assumed option they didn't pick is not an answer. */
export function collectReplies(questions: QuestionView[], picks: Draft["picks"]): ReplyInput[] {
  return questions.flatMap((q, i) => {
    const p = picks[i];
    if (!p) return [];
    const answer = (p.kind === "option" ? (q.options[p.index] ?? "") : p.text).trim();
    return answer ? [{ question: q.question, answer }] : [];
  });
}

/** [Update prompt] for this version, or `null` while there is nothing to send. */
export function updateJob(v: Version): Job | null {
  const replies = collectReplies(v.view.questions, v.draft.picks);
  const note = v.draft.note.trim() || null;
  if (replies.length === 0 && !note) return null;
  // The next version starts from the prompt as the user left it.
  const edited = v.text === v.view.prompt ? null : v.text;
  return { kind: "update", thread: v.view.thread, replies, note, edited, from: v.from };
}

/** The service keeps a prompt only for a while (and not across a restart). */
export function isForgotten(run: Run): boolean {
  return run.kind === "error" && run.job.kind === "update" && errorCode(run.error) === "NotFound";
}

/** Asked once per visit and provider, whatever the answer was. */
let surveyAskedFor: string | null = null;

/** Asks for what isn't allowed yet (the prompt first, then the full look), then runs the job. */
export async function startEnhance(job: Job) {
  const rows = await readConsents();
  if (rows && !isAllowed(rows, "enhance") && !(await askFor("enhance"))) {
    if (enhanceStore.get().run.kind !== "working") patch({ run: { kind: "not_allowed", job } });
    return;
  }
  const provider = currentProvider();
  if (rows && !isAllowed(rows, "survey") && surveyAskedFor !== provider) {
    surveyAskedFor = provider;
    await askForSurvey(); // "Don't allow": the service uses matching passages only
  }
  await runJob(job);
}

/** [Allow a full look]: the version's rough prompt again, this time over every file. */
export async function improveWithFullLook(from: Source) {
  if (await allowFullLook()) await startEnhance({ kind: "improve", ...from });
}

async function runJob(job: Job) {
  if (enhanceStore.get().run.kind === "working") return;
  const id = newRequestId();
  patch({ run: { kind: "working", id, job } });
  const current = () => {
    const { run } = enhanceStore.get();
    return run.kind === "working" && run.id === id;
  };
  try {
    const view = await unwrap(
      job.kind === "improve"
        ? commands.enhancePrompt(job.prompt, job.scope, id)
        : commands.refinePrompt(job.thread, job.replies, job.note, job.edited, id),
    );
    if (!current()) return;
    const { versions } = enhanceStore.get();
    const from = job.kind === "improve" ? { prompt: job.prompt, scope: job.scope } : job.from;
    const next: Version = { view, text: view.prompt, draft: { picks: {}, note: "" }, from };
    patch({ versions: [...versions, next], shown: versions.length, run: { kind: "done" } });
  } catch (e) {
    if (!current()) return;
    const error = asUiError(e);
    patch({ run: error.details.startsWith("Cancelled") ? { kind: "stopped", job } : { kind: "error", job, error } });
  } finally {
    setRequestLine(id, null);
  }
}

export function stopEnhance() {
  const { run } = enhanceStore.get();
  if (run.kind !== "working") return;
  patch({ run: { kind: "stopped", job: run.job } });
  unwrap(commands.cancelRequest(run.id)).catch(() => undefined);
}

export type PlaceGroup = { path: string; file_name: string; rel_path: string; folder_name: string; places: PlaceView[] };

/** One group per file. Files with an essential place come first, and inside a file those places. */
export function groupPlaces(places: PlaceView[]): PlaceGroup[] {
  const groups = new Map<string, PlaceGroup>();
  for (const p of [...places].sort((a, b) => Number(b.essential) - Number(a.essential))) {
    const g = groups.get(p.path);
    if (g) g.places.push(p);
    else
      groups.set(p.path, {
        path: p.path,
        file_name: p.file_name,
        rel_path: p.rel_path,
        folder_name: p.folder_name,
        places: [p],
      });
  }
  return [...groups.values()];
}
