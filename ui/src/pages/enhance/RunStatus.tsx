// Page 28 · the running request and how it ended, shown where the user started it: under the rough
// prompt for [Improve prompt], under the questions for [Update prompt].
import type { RefObject } from "react";
import { ErrorPanel } from "@/components/ErrorPanel";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { isForgotten, startEnhance, stopEnhance, type Run } from "@/lib/enhance";
import { Square } from "lucide-react";

export function RunStatus({
  run,
  line,
  providerName,
  outcomeRef,
}: {
  run: Run;
  line: string;
  providerName: string;
  /** Takes focus when the request ends without a new version. */
  outcomeRef: RefObject<HTMLDivElement | null>;
}) {
  if (run.kind === "idle" || run.kind === "done") return null;
  if (run.kind === "working") {
    return (
      <div className="space-y-2" aria-busy="true">
        <p className="text-sm">{line}</p>
        <Progress value={null} label="Prompt Enhancer" valueText={line} />
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="text-xs text-muted-foreground">
            This can take a minute or two. You can use other pages meanwhile.
          </p>
          <Button type="button" size="sm" variant="ghost" onClick={stopEnhance}>
            <Square /> Stop
          </Button>
        </div>
      </div>
    );
  }
  const { job } = run;
  const again = () => void startEnhance(job);
  return (
    <div ref={outcomeRef} tabIndex={-1} className="space-y-2 focus:outline-none">
      {run.kind === "stopped" && <p className="text-sm">Stopped.</p>}
      {run.kind === "not_allowed" && (
        <div className="flex flex-wrap items-center gap-3">
          <p className="text-sm">Nothing was sent. {providerName} needs to see your prompt to improve it.</p>
          <Button type="button" size="sm" variant="outline" onClick={again}>
            Ask me again
          </Button>
        </div>
      )}
      {run.kind === "error" &&
        (isForgotten(run) && job.kind === "update" ? (
          <ErrorPanel
            error={{
              ...run.error,
              title: "This prompt is no longer kept",
              body: "Selene Retrieval remembers a prompt only for a while. Improve it again to go on. Your versions stay here.",
              action: { kind: "retry" },
              action_label: "Improve prompt",
            }}
            onRetry={() => void startEnhance({ kind: "improve", ...job.from })}
          />
        ) : (
          <ErrorPanel error={run.error} onRetry={again} />
        ))}
    </div>
  );
}
