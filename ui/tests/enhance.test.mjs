// Page 28 · Prompt Enhancer in the real UI bundle: the consent order, what [Update prompt] sends,
// the versions, and how a request that ends badly leaves the page. Plus the parts it shares with
// the answer panel (page 27) and the switch that uses the same consent (page 23).
import { afterEach, test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { ANSWER, COVERAGE, enhanced, uiError } from "./a11y/fixtures.mjs";
import { describe, mount } from "./a11y/harness.mjs";

const open = [];
afterEach(() => {
  while (open.length) open.pop().close();
});

const consents = (allowed) => ["answer", "enhance", "survey"].map((purpose) => ({ purpose, allowed: allowed.includes(purpose) }));

/** The app with a service that remembers consents; `allowed` = what is allowed at the start. */
async function app({ allowed = ["answer", "enhance", "survey"], handlers = {} } = {}) {
  let now = [...allowed];
  const a = await mount({
    handlers: {
      get_consents: () => consents(now),
      set_consent: ({ purpose, allowed: on }) => {
        now = on ? [...now, purpose] : now.filter((p) => p !== purpose);
        return consents(now);
      },
      enhance_prompt: enhanced(),
      refine_prompt: enhanced({ prompt: "Second version", thread: "01JTHREAD2", questions: [], missing: [] }),
      ...handlers,
    },
  });
  open.push(a);
  return a;
}

const rough = (a) => a.document.querySelector("main textarea");
const result = (a) => a.document.querySelectorAll("main textarea")[1];
const sent = (a, cmd) => a.calls.filter((c) => c.cmd === cmd).map((c) => structuredClone(c.args));
const radio = (a, name) => [...a.document.querySelectorAll('[role="radio"]')].filter((r) => r.textContent.startsWith(name));
const main = (a) => a.document.querySelector("main").textContent;
const dialog = (a) => a.document.querySelector('[role="alertdialog"]');
const spoken = (a) => a.document.querySelector('main [role="status"]').textContent;
const noteField = (a) => a.document.getElementById(a.one("What should be different?", "label").getAttribute("for"));

async function improve(a, text = "show paused") {
  await a.nav("Prompt Enhancer");
  await a.type(rough(a), text);
  a.one("Improve prompt").focus();
  await a.click(a.one("Improve prompt"));
  await a.settle(30);
}

/** A promise answered by hand, for a request that is still running. */
function later() {
  let resolve;
  const promise = new Promise((r) => (resolve = r));
  return { promise, resolve };
}

// --------------------------------------------------------------------------------- consent order

test("consent: the prompt first, then the full look, then one request", async () => {
  const a = await app({ allowed: ["answer"] });
  await improve(a);
  assert.match(dialog(a).textContent, /Send your prompt to OpenAI\?/);
  assert.equal(sent(a, "enhance_prompt").length, 0, "nothing is sent before the answer");
  await a.click(a.one("Allow"));
  await a.settle(30);
  assert.match(dialog(a).textContent, /Let OpenAI read the files that matter\?/);
  assert.equal(a.document.activeElement?.textContent.trim(), "Don't allow", "[Allow] is not the default");
  assert.equal(sent(a, "enhance_prompt").length, 0);
  await a.click(a.one("Allow"));
  await a.settle(30);
  assert.equal(dialog(a), null);
  assert.deepEqual(sent(a, "set_consent").map((c) => [c.purpose, c.allowed]), [["enhance", true], ["survey", true]]);
  assert.equal(sent(a, "enhance_prompt").length, 1);
  assert.equal(sent(a, "enhance_prompt")[0].prompt, "show paused");
});

test("consent: no full look still improves the prompt, tells the service first, and isn't asked twice", async () => {
  const a = await app({
    allowed: ["enhance"],
    handlers: {
      enhance_prompt: enhanced({ coverage: { ...COVERAGE, files_considered: 0 }, notes: ["Only passages that matched a search were used. For complete results, allow it."] }),
    },
  });
  await improve(a);
  await a.click(a.one("Don't allow"));
  await a.settle(30);
  const order = a.calls.map((c) => c.cmd).filter((c) => c === "set_consent" || c === "enhance_prompt");
  assert.deepEqual(order, ["set_consent", "enhance_prompt"], "the service knows before it could ask by itself");
  assert.equal(sent(a, "set_consent")[0].allowed, false);
  assert.ok(main(a).includes("Used matching passages only."));
  assert.ok(!main(a).includes("Only passages that matched a search"), "said once, not twice");
  await a.click(a.one("Improve prompt"));
  await a.settle(30);
  assert.equal(dialog(a), null, "not asked again during this visit");
  assert.equal(sent(a, "enhance_prompt").length, 2);
  // [Allow a full look] is the way back.
  await a.click(a.one("Allow a full look"));
  assert.match(dialog(a).textContent, /read the files that matter/);
  await a.click(a.one("Allow"));
  await a.settle(30);
  assert.equal(sent(a, "enhance_prompt").length, 3, "allowed → improved again");
});

test("consent: refusing to send the prompt sends nothing and asks nothing more", async () => {
  const a = await app({ allowed: [] });
  await improve(a);
  await a.click(a.one("Don't allow"));
  await a.settle(30);
  assert.equal(dialog(a), null);
  assert.equal(sent(a, "enhance_prompt").length, 0);
  assert.ok(main(a).includes("Nothing was sent."));
  await a.click(a.one("Ask me again"));
  assert.match(dialog(a).textContent, /Send your prompt to OpenAI\?/);
});

// ----------------------------------------------------------------------------------- the reply

test("reply: only picked answers and a non-empty note are sent", async () => {
  const a = await app();
  await improve(a);
  const update = () => a.one("Update prompt");
  assert.equal(update().disabled, true, "nothing to send yet");
  // The assumed option looks selected, but isn't an answer.
  const [warn] = radio(a, "Warn");
  assert.equal(warn.getAttribute("aria-checked"), "true");
  assert.ok(warn.textContent.includes("Assumed"));
  await a.type(noteField(a), "   ");
  assert.equal(update().disabled, true, "spaces are not a note");
  await a.click(radio(a, "Refuse")[0]);
  assert.equal(update().disabled, false);
  await a.click(update());
  await a.settle(30);
  const [r] = sent(a, "refine_prompt");
  assert.deepEqual(r.replies, [{ question: "Warn or refuse?", answer: "Refuse" }], "the untouched question is not sent");
  assert.equal(r.note, null);
  assert.equal(r.thread, "01JTHREAD1");
});

test("reply: the assumed option can be confirmed, answers can be typed or taken back", async () => {
  const a = await app();
  await improve(a);
  await a.click(radio(a, "Warn")[0]);
  const [, otherLanguages] = radio(a, "Something else");
  await a.click(otherLanguages);
  await a.click(radio(a, "Refuse")[0]);
  const back = a.byText("Take back this answer");
  assert.equal(back.length, 2);
  await a.click(back[0]);
  assert.equal(a.document.activeElement, radio(a, "Warn")[0], "focus stays in the question");
  assert.equal(a.one("Update prompt").disabled, true, "“Something else” without text is no answer");
  const field = a.document.querySelector('input[aria-label="Your answer: Which languages?"]');
  await a.type(field, " English and Turkish ");
  await a.click(radio(a, "Warn")[0]);
  await a.type(noteField(a), " shorter ");
  await a.click(a.one("Update prompt"));
  await a.settle(30);
  const [r] = sent(a, "refine_prompt");
  assert.deepEqual(r.replies, [
    { question: "Warn or refuse?", answer: "Warn" },
    { question: "Which languages?", answer: "English and Turkish" },
  ]);
  assert.equal(r.note, "shorter");
});

test("questions are radio groups: one tab stop, arrows move and select", async () => {
  const a = await app();
  await improve(a);
  const group = a.document.querySelector('[role="radiogroup"]');
  const name = a.document.getElementById(group.getAttribute("aria-labelledby")).textContent;
  assert.equal(name, "Warn or refuse?");
  const radios = [...group.querySelectorAll('[role="radio"]')];
  assert.deepEqual(radios.map((r) => r.tabIndex), [0, -1, -1]);
  radios[0].focus();
  await a.key(radios[0], "ArrowRight");
  assert.equal(a.document.activeElement, radios[1]);
  assert.deepEqual(radios.map((r) => r.getAttribute("aria-checked")), ["false", "true", "false"]);
  await a.key(radios[1], "ArrowLeft");
  await a.key(radios[0], "ArrowLeft");
  assert.equal(a.document.activeElement, radios[2], "wraps around");
});

// ------------------------------------------------------------------------------------ versions

test("versions: each keeps its own edits and thread, and survives leaving the page", async () => {
  const a = await app();
  await improve(a);
  assert.ok(!main(a).includes("Version 1"), "one version needs no counter");
  await a.type(result(a), "My own words");
  await a.type(noteField(a), "shorter");
  await a.click(a.one("Update prompt"));
  await a.settle(30);
  assert.ok(main(a).includes("Version 2 of 2"));
  assert.equal(result(a).value, "Second version");
  assert.equal(sent(a, "refine_prompt")[0].edited, "My own words", "the update builds on the user's edits");
  assert.equal(noteField(a).value, "", "a new version starts with an empty reply");

  const nav = (label) => a.document.querySelector(`button[aria-label="${label}"]`);
  assert.equal(nav("Next version").getAttribute("aria-disabled"), "true");
  await a.click(nav("Previous version"));
  assert.ok(main(a).includes("Version 1 of 2"));
  assert.equal(result(a).value, "My own words");

  await a.nav("Folders");
  await a.nav("Prompt Enhancer");
  assert.ok(main(a).includes("Version 1 of 2"));
  assert.equal(result(a).value, "My own words");
  assert.equal(rough(a).value, "show paused");
  assert.equal(spoken(a), "", "old news isn't announced on return");

  // From version 1 again: its own thread, and the result goes to the end.
  await a.type(noteField(a), "longer");
  await a.click(a.one("Update prompt"));
  await a.settle(30);
  assert.deepEqual(sent(a, "refine_prompt").map((r) => r.thread), ["01JTHREAD1", "01JTHREAD1"]);
  assert.ok(main(a).includes("Version 3 of 3"));
  await a.type(noteField(a), "more");
  await a.click(a.one("Update prompt"));
  await a.settle(30);
  assert.equal(sent(a, "refine_prompt")[2].thread, "01JTHREAD2", "version 3 has its own thread");
  assert.equal(sent(a, "refine_prompt")[2].edited, null, "an untouched prompt isn't sent back");
});

test("copy takes the edited text", async () => {
  const a = await app();
  const copied = [];
  Object.defineProperty(a.window.navigator, "clipboard", { value: { writeText: async (t) => void copied.push(t) }, configurable: true });
  await improve(a);
  await a.type(result(a), "My own words");
  await a.click(a.one("Copy"));
  assert.deepEqual(copied, ["My own words"]);
});

// ----------------------------------------------------------------------------- while it works

test("update: progress is shown and announced, the old version stays, Stop keeps the reply", async () => {
  const wait = later();
  const a = await app({ handlers: { refine_prompt: () => wait.promise } });
  await improve(a);
  assert.equal(spoken(a), "Improved prompt ready.");
  assert.equal(a.document.activeElement?.textContent.trim(), "Improved prompt", "focus goes to the result");
  const before = result(a).value;
  await a.type(noteField(a), "shorter");
  await a.click(a.one("Update prompt"));
  const { requestId } = sent(a, "refine_prompt")[0];
  await a.emit("service-push", { kind: "request_progress", request_id: requestId, line: "Reading 41 files…" });
  assert.equal(spoken(a), "Reading 41 files…");
  assert.equal(result(a).value, before);
  assert.equal(result(a).readOnly, true);
  await a.click(a.one("Update prompt"));
  assert.equal(sent(a, "refine_prompt").length, 1, "one request at a time");
  await a.click(a.one("Stop"));
  assert.equal(sent(a, "cancel_request")[0].requestId, requestId);
  assert.equal(spoken(a), "Stopped.");
  assert.equal(result(a).value, before);
  assert.equal(noteField(a).value, "shorter");
  assert.equal(a.one("Update prompt").disabled, false);
  // The late answer of the stopped request changes nothing.
  wait.resolve(enhanced({ prompt: "Too late" }));
  await a.settle(20);
  assert.equal(result(a).value, before);
});

test("a request goes on while another page is open", async () => {
  const wait = later();
  const a = await app({ handlers: { enhance_prompt: () => wait.promise } });
  await improve(a);
  assert.ok(main(a).includes("This can take a minute or two."));
  await a.nav("Folders");
  wait.resolve(enhanced());
  await a.settle(20);
  await a.nav("Prompt Enhancer");
  assert.match(result(a).value, /^Show “Paused”/);
});

test("update: an error keeps the version; a forgotten prompt offers [Improve prompt]", async () => {
  const errors = [
    uiError({ title: "The AI provider is busy", action: { kind: "retry" }, action_label: "Retry", details: "RateLimited · trace 1" }),
    uiError({ title: "Not found", action: { kind: "retry" }, action_label: "Retry", details: "NotFound · trace 2" }),
  ];
  const a = await app({ handlers: { refine_prompt: () => ({ __error: errors.shift() }) } });
  await improve(a);
  const before = result(a).value;
  await a.type(noteField(a), "shorter");
  await a.click(a.one("Update prompt"));
  await a.settle(20);
  assert.ok(main(a).includes("The AI provider is busy"));
  assert.equal(result(a).value, before);
  await a.click(a.one("Retry"));
  await a.settle(20);
  const alert = a.document.querySelector('main [role="alert"]');
  assert.ok(alert.textContent.includes("This prompt is no longer kept"));
  assert.ok(!alert.textContent.includes("That folder or file"));
  await a.click([...alert.querySelectorAll("button")].find((b) => b.textContent.trim() === "Improve prompt"));
  await a.settle(30);
  assert.equal(sent(a, "enhance_prompt")[1].prompt, "show paused");
  assert.ok(main(a).includes("Version 2 of 2"), "the earlier version is still there");
});

// ------------------------------------------------------------------------------ what was found

test("a failed file list review does not look like a permission issue", async () => {
  const a = await app({
    handlers: {
      enhance_prompt: enhanced({
        coverage: {
          ...COVERAGE,
          files_considered: 0,
          not_read: ["src/a.rs:3-7", "src/a.rs:15-19", "src/b.rs:1-3", "src/b.rs:10-17"],
          unassessed: ["src/b.rs:1-3", "src/b.rs:10-17"],
        },
      }),
    },
  });
  await improve(a);
  assert.ok(main(a).includes("Looked at 0 of 503 files, read 41 (32 in part)"));
  assert.ok(main(a).includes("Potentially relevant passages left unread in 1 file"));
  assert.ok(main(a).includes("File list review incomplete for 1 file"));
  assert.equal(main(a).split("src/b.rs:10-17").length, 2);
  assert.ok(main(a).includes("src/a.rs:15-19"));
  assert.ok(!main(a).includes("Allow a full look"));
});

test("result: missing, coverage, notes and places are all there, and accessible", async () => {
  const a = await app();
  await improve(a);
  const missing = a.one("Not found in your folders", "h3");
  assert.equal(missing.closest("details"), null, "never folded away");
  assert.ok(main(a).includes("Looked for: banner, notice"));
  assert.ok(main(a).includes("Looked at all 503 files, read 41 (32 in part), checked 77 facts."));
  assert.ok(main(a).includes("Potentially relevant passages left unread in 1 file"));
  assert.ok(main(a).includes("“Backup drive” can't be reached"));
  const places = a.one("Places in your files (3 in 2 files)", "summary").parentElement;
  assert.deepEqual([...places.querySelectorAll("h3")].map((h) => h.textContent), ["status.rs", "README.md"], "essential first");
  assert.match(places.textContent, /lines 12–30 Writes the status line\.lines 40–44 .*line 4 Says/s);
  await a.click(places.querySelector('button[aria-label="Show in File Explorer: status.rs"]'));
  assert.equal(sent(a, "show_in_folder")[0].path, "C:\\Users\\test\\Projects\\src\\status.rs");
  await a.click(radio(a, "Something else")[0]);
  places.open = true;
  const v = await a.axe();
  assert.equal(v.length, 0, describe(v));
  assert.deepEqual(a.problems, []);
  const live = [...a.document.querySelectorAll("[aria-live], [role=status], [role=alert]")].map((e) => e.textContent);
  assert.ok(!live.some((t) => t.includes("Show “Paused”")), "the prompt is never read out by a live region");
});

test("the note the page leaves out is the service's own", () => {
  const read = (rel) => readFileSync(new URL(rel, import.meta.url), "utf8");
  const mine = read("../src/components/Findings.tsx").match(/NARROW_NOTE_START = "([^"]+)"/)[1];
  const theirs = read("../../crates/engine/src/answers.rs").match(/NARROW_NOTE: &str = "([^"]+)"/)[1];
  assert.ok(theirs.startsWith(mine), theirs);
});

test("answer panel: missing, coverage and notes; Copy answer lists what wasn't found", async () => {
  const a = await app({
    handlers: { ask: { ...ANSWER, missing: [{ what: "The deposit", looked_for: "deposit" }], notes: ["One folder is paused."], coverage: COVERAGE } },
  });
  const copied = [];
  Object.defineProperty(a.window.navigator, "clipboard", { value: { writeText: async (t) => void copied.push(t) }, configurable: true });
  await a.nav("Search");
  await a.type(a.document.querySelector('input[aria-label="Search your folders"]'), "lease");
  await a.click(a.one("Ask"));
  await a.settle(30);
  for (const t of ["Not found in your folders", "The deposit", "Looked at all 503 files", "One folder is paused."]) {
    assert.ok(main(a).includes(t), t);
  }
  const v = await a.axe();
  assert.equal(v.length, 0, describe(v));
  await a.click(a.one("Copy answer"));
  assert.match(copied[0], /\n\nSources\n\[1\] .*\n\nNot found in your folders\n- The deposit \(looked for: deposit\)$/s);
});

test("Settings: Deeper answers asks for the full look; Providers lists it", async () => {
  const a = await app({ allowed: ["answer"], handlers: { set_answers_settings: { answers_enabled: true, deeper_answers: true, max_rounds: 2 } } });
  await a.nav("Settings");
  const toggle = () => a.document.getElementById(a.one("Deeper answers", "label").getAttribute("for"));
  await a.click(toggle());
  assert.match(dialog(a).textContent, /read the files that matter/);
  await a.click(a.one("Don't allow"));
  await a.settle(20);
  assert.equal(sent(a, "set_answers_settings").length, 0, "stays off");
  await a.click(toggle());
  await a.click(a.one("Allow"));
  await a.settle(20);
  assert.equal(sent(a, "set_answers_settings")[0].deeperAnswers, true);
  await a.nav("Providers & Keys");
  const label = a.one("File names and the files that matter (for complete answers and prompts)", "label");
  assert.equal(a.document.getElementById(label.getAttribute("for")).getAttribute("aria-checked"), "true");
});
