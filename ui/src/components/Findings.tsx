// What a look through the folders came back with, besides the text itself: what isn't there, what
// was looked at, and notes. Shared by the Prompt Enhancer (page 28) and answers (page 27).
import type { ReactNode } from "react";
import type { CoverageView, MissingView } from "@/bindings";
import { Button } from "@/components/ui/button";
import { thousands } from "@/lib/format";
import { Info, ScanSearch, SearchX } from "lucide-react";

export const NOT_FOUND_TITLE = "Not found in your folders";

/** Start of the service's note for a result without the full look (`NARROW_NOTE`, sr-engine). */
const NARROW_NOTE_START = "Only passages that matched a search were used.";

/** Something that isn't there is a finding, not an error: always visible, no warning colours. */
export function MissingList({ missing }: { missing: MissingView[] }) {
  if (missing.length === 0) return null;
  return (
    <div data-surface className="space-y-2 rounded-lg bg-muted p-3 text-sm">
      <h3 className="flex items-center gap-2 font-semibold">
        <SearchX className="size-4 shrink-0" aria-hidden />
        {NOT_FOUND_TITLE}
      </h3>
      <ul className="space-y-1.5 pl-6">
        {missing.map((m, i) => (
          <li key={i} className="break-words">
            {m.what}
            {m.looked_for && <span className="block text-xs text-muted-foreground">Looked for: {m.looked_for}</span>}
          </li>
        ))}
      </ul>
    </div>
  );
}

const count = (n: number, one: string) => `${thousands(n)} ${one}${n === 1 ? "" : "s"}`;

/** "Looked at all 503 files, read 41, checked 77 facts." */
export function coverageText(c: CoverageView): string {
  const partial = c.files_read_in_part ? ` (${thousands(c.files_read_in_part)} in part)` : "";
  const files =
    c.files_considered < c.files_in_scope
      ? `${thousands(c.files_considered)} of ${count(c.files_in_scope, "file")}`
      : `${c.files_considered > 1 ? "all " : ""}${count(c.files_considered, "file")}`;
  return `Looked at ${files}, read ${thousands(c.files_read)}${partial}, checked ${count(c.facts, "fact")}.`;
}

function InfoLine({ icon: Icon, children }: { icon: typeof Info; children: ReactNode }) {
  return (
    <p className="flex items-start gap-1.5 text-xs text-muted-foreground">
      <Icon className="mt-px size-3.5 shrink-0" aria-hidden />
      <span className="min-w-0 break-words">{children}</span>
    </p>
  );
}

function UnreadFiles({ locations, unassessed = false }: { locations: string[]; unassessed?: boolean }) {
  if (!locations.length) return null;
  const files = new Set(locations.map((name) => name.replace(/:\d+-\d+$/, "")));
  const label = unassessed
    ? "File list review incomplete for " + count(files.size, "file")
    : "Potentially relevant passages left unread in " + count(files.size, "file");
  return (
    <details className="text-xs text-muted-foreground">
      <summary className="cursor-pointer select-none">{label}</summary>
      <ul className="mt-1 list-disc space-y-0.5 pl-5">
        {locations.map((f, i) => (
          <li key={i} className="break-all">
            {f}
          </li>
        ))}
      </ul>
    </details>
  );
}

/** The quiet line of trust, what wasn't read, and the notes. */
export function Coverage({
  coverage,
  notes,
  onAllowFullLook,
  disabled = false,
}: {
  coverage: CoverageView | null;
  notes: string[];
  /** Shown as [Allow a full look] when only matching passages were used. */
  onAllowFullLook: () => void;
  disabled?: boolean;
}) {
  // A failed list review can also have zero files considered.
  const narrow = notes.some((n) => n.startsWith(NARROW_NOTE_START));
  const unassessed = coverage?.unassessed ?? [];
  const gaps = new Set(unassessed);
  const unread = (coverage?.not_read ?? []).filter((name) => !gaps.has(name));
  // The line and its button already say what the service's own note says.
  const shown = coverage && narrow ? notes.filter((n) => !n.startsWith(NARROW_NOTE_START)) : notes;
  if (!coverage && shown.length === 0) return null;
  return (
    <div className="space-y-2">
      {coverage && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <InfoLine icon={ScanSearch}>{narrow ? "Used matching passages only." : coverageText(coverage)}</InfoLine>
          {narrow && (
            <Button type="button" size="sm" variant="outline" disabled={disabled} onClick={onAllowFullLook}>
              Allow a full look
            </Button>
          )}
        </div>
      )}
      <UnreadFiles locations={unread} />
      <UnreadFiles locations={unassessed} unassessed />
      {shown.map((n, i) => (
        <InfoLine key={i} icon={Info}>
          {n}
        </InfoLine>
      ))}
    </div>
  );
}
