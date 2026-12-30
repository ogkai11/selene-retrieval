// Page 28 · Prompt Enhancer: turn a rough prompt into one an AI can start from, with what matters
// from the user's folders, then keep improving it version by version. Reachable from "More" only
// once a provider exists (D-21); a direct visit without one shows the empty state.
import { useEffect, useId, useRef, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { useProviderStatus } from "@/components/ConsentDialog";
import { EmptyState } from "@/components/EmptyState";
import { ScopeMenu } from "@/components/ScopeMenu";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { useAppView } from "@/lib/app";
import { clearRoughPrompt, enhanceStore, setRoughPrompt, setScope, startEnhance, type Run } from "@/lib/enhance";
import { thousands } from "@/lib/format";
import { isMac } from "@/lib/platform";
import { requestLineStore, useStore } from "@/lib/store";
import { ResultCard } from "@/pages/enhance/ResultCard";
import { RunStatus } from "@/pages/enhance/RunStatus";
import { Sparkles } from "lucide-react";

/** Page 28: phase lines and the outcome are announced once; the prompt itself never is. */
function spoken(run: Run, line: string): string {
  switch (run.kind) {
    case "working":
      return line;
    case "done":
      return "Improved prompt ready.";
    case "stopped":
      return "Stopped.";
    case "not_allowed":
      return "Nothing was sent.";
    default:
      return ""; // the error panel is an alert of its own
  }
}

export function EnhancePage() {
  const view = useAppView();
  const navigate = useNavigate();
  const provider = useProviderStatus();
  const lines = useStore(requestLineStore);
  const { text, scope, versions, shown, run } = useStore(enhanceStore);
  const ids = useId();
  const cardRef = useRef<HTMLDivElement>(null);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const outcomeRef = useRef<HTMLDivElement>(null);
  // What ended before the page was opened is old news: not announced again.
  const [atOpen] = useState(run);

  const working = run.kind === "working";
  const wasWorking = useRef(working);
  // The request ended: bring the new version (or what happened) to the user, unless they are
  // writing in the box above or using something outside the page (the menu, a dialog).
  useEffect(() => {
    const ended = wasWorking.current && !working;
    wasWorking.current = working;
    if (!ended) return;
    const at = document.activeElement;
    const lost = !at || at === document.body;
    const inCard = cardRef.current?.contains(at) ?? false;
    const onButton = at instanceof HTMLButtonElement && at.closest("main") !== null;
    if (run.kind === "done" && (lost || inCard || onButton)) {
      headingRef.current?.scrollIntoView({ block: "start" });
      headingRef.current?.focus({ preventScroll: true });
    } else if (lost) {
      outcomeRef.current?.focus();
    }
  }, [run, working]);

  if (provider.data && !provider.data.provider) {
    return (
      <div className="space-y-4">
        <h1 className="text-lg font-semibold">Prompt Enhancer</h1>
        <Card>
          <EmptyState
            icon={Sparkles}
            title="Add an AI provider to improve prompts."
            action={<Button onClick={() => void navigate({ to: "/providers" })}>Add a provider</Button>}
          />
        </Card>
      </div>
    );
  }

  const line = working ? (lines[run.id] ?? "Improving your prompt…") : "";
  const version = versions[shown];
  const updating = "job" in run && run.job.kind === "update" && version !== undefined;
  const improve = () => void startEnhance({ kind: "improve", prompt: text, scope });
  const status = (
    <RunStatus run={run} line={line} providerName={provider.data?.provider_name ?? "Your AI provider"} outcomeRef={outcomeRef} />
  );

  return (
    <div className="space-y-4">
      <h1 className="text-lg font-semibold">Prompt Enhancer</h1>
      <p className="text-sm text-muted-foreground">
        Write roughly what you want an AI to do. Selene Retrieval looks through your folders and writes a complete prompt from it.
      </p>
      <Card className="space-y-3">
        <div className="flex items-baseline justify-between gap-3">
          <label htmlFor={`${ids}-p`} className="text-sm font-medium">
            Your prompt
          </label>
          <span id={`${ids}-c`} className="text-xs text-muted-foreground">
            {thousands(text.length)} characters
          </span>
        </div>
        <textarea
          id={`${ids}-p`}
          value={text}
          rows={6}
          aria-describedby={`${ids}-c`}
          onChange={(e) => setRoughPrompt(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.ctrlKey || (isMac && e.metaKey)) && text.trim() && !working) {
              e.preventDefault();
              improve();
            }
          }}
          className="field-sizing-content max-h-[24rem] min-h-[9rem] w-full resize-y rounded-md border border-control-off bg-background p-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-background"
        />
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap gap-2">
            <Button disabled={!text.trim() || working} busy={working && !updating} onClick={improve}>
              <Sparkles /> Improve prompt
            </Button>
            <Button variant="ghost" onClick={clearRoughPrompt}>
              Clear
            </Button>
          </div>
          <span className="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
            Use context from:
            <ScopeMenu folders={view?.folders ?? []} value={scope} onChange={setScope} label="Use context from" />
          </span>
        </div>
      </Card>

      <p className="sr-only" role="status" aria-live="polite" aria-atomic="true">
        {run === atOpen && !working ? "" : spoken(run, line)}
      </p>
      {!updating && run.kind !== "idle" && run.kind !== "done" && <Card>{status}</Card>}
      {version && (
        <ResultCard
          key={shown}
          version={version}
          shown={shown}
          total={versions.length}
          working={working}
          status={updating ? status : null}
          cardRef={cardRef}
          headingRef={headingRef}
        />
      )}
    </div>
  );
}
