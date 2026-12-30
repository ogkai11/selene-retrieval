// Page 28 · the checked places behind the prompt, one group per file, folded away.
import { commands, type PlaceView } from "@/bindings";
import { Button } from "@/components/ui/button";
import { unwrap, useErrorToast } from "@/lib/app";
import { groupPlaces } from "@/lib/enhance";
import { thousands } from "@/lib/format";
import { FILE_MANAGER, isMac } from "@/lib/platform";
import { FolderOpen } from "lucide-react";

export function Places({ places }: { places: PlaceView[] }) {
  const showError = useErrorToast();
  if (places.length === 0) return null;
  const show = (path: string) => unwrap(commands.showInFolder(path)).catch((e) => showError(e, () => void show(path)));
  const groups = groupPlaces(places);
  return (
    <details className="text-sm">
      <summary className="cursor-pointer select-none font-medium">
        Places in your files ({thousands(places.length)} in {thousands(groups.length)} file{groups.length === 1 ? "" : "s"})
      </summary>
      <ul className="mt-3 space-y-4">
        {groups.map((g) => (
          <li key={g.path} className="space-y-1.5">
            <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
              <div className="min-w-0">
                <h3 className="break-words font-medium">{g.file_name}</h3>
                <p className="break-all text-xs text-muted-foreground">
                  {g.folder_name} · {isMac ? g.rel_path : g.rel_path.replace(/\//g, "\\")}
                </p>
              </div>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                aria-label={`Show in ${FILE_MANAGER}: ${g.file_name}`}
                onClick={() => void show(g.path)}
              >
                <FolderOpen /> Show in {FILE_MANAGER}
              </Button>
            </div>
            <ul className="space-y-1 border-l-2 border-border pl-3">
              {g.places.map((p, i) => (
                <li key={i} className="break-words">
                  <span className="text-muted-foreground">
                    {p.line_start === p.line_end ? `line ${p.line_start}` : `lines ${p.line_start}–${p.line_end}`}
                  </span>{" "}
                  {p.text}
                </li>
              ))}
            </ul>
          </li>
        ))}
      </ul>
    </details>
  );
}
