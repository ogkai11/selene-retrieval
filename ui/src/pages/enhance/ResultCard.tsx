// Page 28 · one version of the improved prompt: the text to copy, what to answer or change for the
// next version, and what the look through the folders found (or didn't).
import { useId, type ReactNode, type RefObject } from "react";
import { Coverage, MissingList } from "@/components/Findings";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { announce } from "@/lib/announce";
import { copyText } from "@/lib/app";
import { editPrompt, improveWithFullLook, setNote, showVersion, startEnhance, updateJob, type Version } from "@/lib/enhance";
import { cn } from "@/lib/utils";
import { Places } from "@/pages/enhance/Places";
import { Questions } from "@/pages/enhance/Questions";
import { ChevronLeft, ChevronRight, ClipboardCopy, Sparkles } from "lucide-react";

function Versions({ shown, total }: { shown: number; total: number }) {
  if (total < 2) return null;
  // `aria-disabled`, not `disabled`: the button at the end of the row keeps the keyboard focus.
  const go = (to: number) => {
    if (to < 0 || to >= total) return;
    showVersion(to);
    announce(`Version ${to + 1} of ${total}`);
  };
  return (
    <div role="group" aria-label="Versions" className="flex items-center gap-1">
      <Button type="button" size="sm" variant="ghost" className="px-2" aria-label="Previous version" aria-disabled={shown === 0} onClick={() => go(shown - 1)}>
        <ChevronLeft />
      </Button>
      <span className="text-sm text-muted-foreground">
        Version {shown + 1} of {total}
      </span>
      <Button type="button" size="sm" variant="ghost" className="px-2" aria-label="Next version" aria-disabled={shown === total - 1} onClick={() => go(shown + 1)}>
        <ChevronRight />
      </Button>
    </div>
  );
}

export function ResultCard({
  version: v,
  shown,
  total,
  working,
  status,
  cardRef,
  headingRef,
}: {
  version: Version;
  shown: number;
  total: number;
  working: boolean;
  /** Progress or outcome of [Update prompt]. */
  status: ReactNode;
  cardRef: RefObject<HTMLDivElement | null>;
  headingRef: RefObject<HTMLHeadingElement | null>;
}) {
  const ids = useId();
  const job = updateJob(v);
  const dim = cn("transition-opacity", working && "opacity-60");
  return (
    <Card ref={cardRef} className="space-y-5" role="region" aria-labelledby={`${ids}-h`}>
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <h2 ref={headingRef} id={`${ids}-h`} tabIndex={-1} className="scroll-mt-20 text-base font-semibold leading-tight focus:outline-none">
              Improved prompt
            </h2>
            <Versions shown={shown} total={total} />
          </div>
          <Button type="button" onClick={() => void copyText(v.text, "Prompt copied.")}>
            <ClipboardCopy /> Copy
          </Button>
        </div>
        <textarea
          value={v.text}
          rows={14}
          readOnly={working}
          aria-labelledby={`${ids}-h`}
          aria-describedby={v.text === v.view.prompt ? undefined : `${ids}-e`}
          onChange={(e) => editPrompt(e.target.value)}
          className={cn(
            "field-sizing-content max-h-[32rem] min-h-[9rem] w-full resize-y rounded-md border border-control-off bg-background p-3 text-sm leading-relaxed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-background",
            dim,
          )}
        />
        {v.text !== v.view.prompt && (
          <p id={`${ids}-e`} className="text-xs text-muted-foreground">
            Copy and Update prompt use the text as you changed it.
          </p>
        )}
      </div>

      <form
        className="space-y-4 border-t border-border pt-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (job && !working) void startEnhance(job);
        }}
      >
        <div className={cn("space-y-4", dim)}>
          <Questions questions={v.view.questions} picks={v.draft.picks} disabled={working} />
          <div className="space-y-1.5">
            <label htmlFor={`${ids}-n`} className="block text-sm font-medium">
              What should be different?
            </label>
            <input
              id={`${ids}-n`}
              type="text"
              value={v.draft.note}
              readOnly={working}
              placeholder="For example: shorter, or only the part about saving"
              onChange={(e) => setNote(e.target.value)}
              className="h-9 w-full rounded-md border border-control-off bg-background px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-background"
            />
          </div>
        </div>
        {/* While it works the button stays focusable, so the keyboard isn't thrown back to the top. */}
        <Button type="submit" variant="outline" disabled={!job} aria-disabled={working}>
          <Sparkles /> Update prompt
        </Button>
        {status}
      </form>

      <div className={cn("space-y-4 border-t border-border pt-4", dim)}>
        <MissingList missing={v.view.missing} />
        <Coverage
          coverage={v.view.coverage}
          notes={v.view.notes}
          disabled={working}
          onAllowFullLook={() => void improveWithFullLook(v.from)}
        />
        <Places places={v.view.places} />
      </div>
    </Card>
  );
}
