// Page 28 · up to three questions whose answers change the prompt. The option the prompt already
// assumes looks selected, but counts as an answer only once the user picks it.
import { useId, useRef, type KeyboardEvent } from "react";
import type { QuestionView } from "@/bindings";
import { setPick, type Pick } from "@/lib/enhance";
import { cn } from "@/lib/utils";
import { Circle, CircleCheck, CircleDot } from "lucide-react";

const FIELD =
  "h-9 w-full rounded-md border border-control-off bg-background px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-background";

function Question({ q, index, pick, disabled }: { q: QuestionView; index: number; pick: Pick | undefined; disabled: boolean }) {
  const ids = useId();
  const groupRef = useRef<HTMLDivElement>(null);
  const fieldRef = useRef<HTMLInputElement>(null);
  const other = q.options.length; // position of "Something else"
  const selected = pick ? (pick.kind === "option" ? pick.index : other) : q.recommended;
  const typing = other === 0 || pick?.kind === "other";

  const choose = (i: number) => {
    if (disabled) return;
    if (i !== other) setPick(index, { kind: "option", index: i });
    else if (pick?.kind !== "other") setPick(index, { kind: "other", text: "" });
  };
  // Radio group keys: arrows move and select, Tab leaves the group.
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    if (disabled) return;
    const radios = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('[role="radio"]'));
    const at = radios.findIndex((r) => r === document.activeElement);
    const next = (at + step + radios.length) % radios.length;
    radios[next]?.focus();
    choose(next);
  };
  const clear = () => {
    setPick(index, null);
    // This button goes away: keep the keyboard in the question.
    groupRef.current?.querySelectorAll<HTMLElement>('[role="radio"]')[q.recommended]?.focus();
  };

  return (
    <li className="space-y-2">
      <div>
        <p id={`${ids}-q`} className="text-sm font-medium">
          {q.question}
        </p>
        {q.why && (
          <p id={`${ids}-w`} className="text-sm text-muted-foreground">
            {q.why}
          </p>
        )}
      </div>
      {other > 0 && (
        <div
          ref={groupRef}
          role="radiogroup"
          aria-labelledby={`${ids}-q`}
          aria-describedby={q.why ? `${ids}-w` : undefined}
          aria-disabled={disabled || undefined}
          onKeyDown={onKeyDown}
          className="flex flex-wrap gap-2"
        >
          {[...q.options, "Something else"].map((option, i) => {
            const on = i === selected;
            const Icon = !on ? Circle : pick ? CircleCheck : CircleDot;
            return (
              <button
                key={i}
                type="button"
                role="radio"
                aria-checked={on}
                tabIndex={on ? 0 : -1}
                onClick={() => {
                  choose(i);
                  if (i === other) fieldRef.current?.focus();
                }}
                className={cn(
                  "inline-flex min-h-9 max-w-full cursor-pointer items-center gap-2 rounded-md border px-3 py-1.5 text-left text-sm transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-background",
                  on ? "border-primary" : "border-border",
                  on && pick && "bg-primary/5 font-medium",
                )}
              >
                <Icon className={cn("size-4 shrink-0", on ? "text-primary" : "text-control-off")} aria-hidden />
                <span className="min-w-0 break-words">{option}</span>
                {i === q.recommended && i !== other && (
                  <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 text-xs font-normal text-muted-foreground">Assumed</span>
                )}
              </button>
            );
          })}
        </div>
      )}
      {typing && (
        <input
          ref={fieldRef}
          type="text"
          value={pick?.kind === "other" ? pick.text : ""}
          readOnly={disabled}
          aria-label={`Your answer: ${q.question}`}
          placeholder="Type your answer"
          onChange={(e) => setPick(index, { kind: "other", text: e.target.value })}
          className={FIELD}
        />
      )}
      {pick && other > 0 && !disabled && (
        <button
          type="button"
          onClick={clear}
          className="cursor-pointer rounded-sm text-xs text-primary underline-offset-4 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-background"
        >
          Take back this answer
        </button>
      )}
    </li>
  );
}

export function Questions({
  questions,
  picks,
  disabled,
}: {
  questions: QuestionView[];
  picks: Record<number, Pick>;
  disabled: boolean;
}) {
  if (questions.length === 0) return null;
  return (
    <div className="space-y-3">
      <div>
        <h3 className="text-sm font-semibold">{questions.length === 1 ? "A question for you" : "Questions for you"}</h3>
        <p className="text-sm text-muted-foreground">Answer what matters to you. The rest stays as assumed.</p>
      </div>
      <ol className="space-y-5">
        {questions.map((q, i) => (
          <Question key={i} q={q} index={i} pick={picks[i]} disabled={disabled} />
        ))}
      </ol>
    </div>
  );
}
