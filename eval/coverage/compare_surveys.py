"""Compare two saved factsOnly responses or trace targets in one saved run.

Each run directory contains question.txt and the MCP structuredContent in
structured.json. With --targets, pass one directory or one sr-bench-engine
prompt JSONL file. Range overlap cannot measure meaning. Runs stay offline.
"""

import argparse
import json
import re
from collections import Counter, defaultdict
from pathlib import Path


def load(run):
    reply = json.loads((run / "structured.json").read_text(encoding="utf-8"))
    if not reply.get("input_tokens") or not reply.get("coverage"):
        raise ValueError(f"{run} has no measured survey")
    if reply["text"] == "No evidence was found in the available passages.":
        return reply, []
    places = []
    path = None
    for line in reply["text"].splitlines():
        if line.startswith("### "):
            path = line[4:]
        elif line.strip():
            match = re.fullmatch(r"\[(\d+)] :(\d+)-(\d+) (.*)", line)
            if not path or not match or int(match[1]) != len(places) + 1:
                raise ValueError(f"{run} has missing or unrecognised evidence")
            first, last = int(match[2]), int(match[3])
            if not 1 <= first <= last:
                raise ValueError(f"{run} has an invalid line range")
            places.append((path, first, last, match[4]))
    if not places:
        raise ValueError(f"{run} has no numbered facts")
    return reply, places


def references(text):
    return [(path, int(start), int(end)) for path, start, end in
            re.findall(r"`([^`\n]+):(\d+)-(\d+)`", text)]


def compare(control, candidate):
    question = (control / "question.txt").read_bytes()
    if not question.strip() or question != (candidate / "question.txt").read_bytes():
        raise ValueError("The two service questions differ")
    before, old = load(control)
    after, new = load(candidate)
    spans = defaultdict(list)
    for path, start, end, _ in new:
        spans[path].append((start, end))

    def overlap(path, start, end):
        return any(start <= b and a <= end for a, b in spans.get(path, []))

    def report(rows):
        return {
            "control": len(rows),
            "overlapping": sum(overlap(*row[:3]) for row in rows),
            "no_overlap": [row for row in rows if not overlap(*row[:3])],
        }

    def usage(reply, places):
        return {
            "input": reply["input_tokens"],
            "output": reply["output_tokens"],
            "coverage": reply["coverage"],
            "facts": len(places),
            "files_with_facts": len({p[0] for p in places}),
            "not_read": reply.get("not_read", []),
            "unassessed": reply.get("unassessed", []),
            "missing": reply.get("missing", []),
            "notes": reply.get("notes", []),
        }

    result = {
        "control": usage(before, old),
        "candidate": usage(after, new),
        "input_ratio": before["input_tokens"] / after["input_tokens"],
        "all_locations": report(old),
        "marked_essential_by_readers": report([r for r in old if r[3].startswith("(essential) ")]),
    }
    for name, directory, rows in (("control", control, old), ("candidate", candidate, new)):
        prompt = directory / "prompt.md"
        if not prompt.is_file():
            continue
        text = prompt.read_text(encoding="utf-8")
        refs = references(text)
        exact = {row[:3] for row in rows}
        result[name]["references"] = len(refs)
        result[name]["unverified_references"] = [r for r in refs if r not in exact]
        if name == "control":
            result["control_prompt_locations"] = report(refs)
    return result


def location(row):
    path, start, end = row["path"], row["line_start"], row["line_end"]
    if (not isinstance(path, str) or not path or type(start) is not int or
            type(end) is not int or not 1 <= start <= end):
        raise ValueError(f"Invalid target or fact range in {row!r}")
    return path, start, end


def index(spans):
    by_path = defaultdict(list)
    for path, start, end in sorted(spans):
        runs = by_path[path]
        if runs and start <= runs[-1][1] + 1:
            runs[-1] = (runs[-1][0], max(end, runs[-1][1]))
        else:
            runs.append((start, end))
    return by_path


def extent(spans, path, start, end):
    if spans is None:
        return "unknown"
    for a, b in spans.get(path, ()):
        if a <= end and start <= b:
            return "full" if a <= start and end <= b else "partial"
    return "none"


def stages(looked_at, facts, prompt):
    """Record selection, completed reads, checked facts and exact references separately."""
    facts = set(facts)
    stages = dict(selected=None, read=None, facts=index(facts), verified_inline=None)
    if prompt is not None:
        stages["verified_inline"] = index(facts.intersection(references(prompt)))
    if looked_at is not None:
        if not isinstance(looked_at, list):
            raise ValueError("Expected a looked_at array")
        selected, read = [], []
        for row in looked_at:
            part = row["part"]
            suffix = re.fullmatch(r"(.+):(\d+)-(\d+)", part)
            # A bare path in Looked denotes a single-part file.
            span = (suffix[1], int(suffix[2]), int(suffix[3])) if suffix else (part, 1, 2**32 - 1)
            if not part or type(row["read"]) is not bool or not 1 <= span[1] <= span[2]:
                raise ValueError(f"Invalid looked_at row {row!r}")
            selected.append(span)
            if row["read"]:
                read.append(span)
        stages.update(selected=index(selected), read=index(read))
    return stages


def json_lines(path):
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            if line.strip():
                yield json.loads(line)


def trace(run, targets, task=None):
    groups = defaultdict(list)
    for target in json_lines(targets):
        groups[target.get("task")].append(target)
    if run.is_dir():
        if not task and len(groups) > 1:
            raise ValueError("Choose one task with --task for a single saved survey")
        _, places = load(run)
        artifact, prompt = run / "looked_at.json", run / "prompt.md"
        data = stages(json.loads(artifact.read_text(encoding="utf-8")) if artifact.is_file() else None,
                      (p[:3] for p in places), prompt.read_text(encoding="utf-8") if prompt.is_file() else None)
        runs = {task or next(iter(groups), None): data}
    else:
        runs = {}
        for row in json_lines(run):
            key = row["id"]
            if task and task != key:
                continue
            if key in runs:
                raise ValueError(f"Duplicate benchmark run for {key}")
            runs[key] = stages(row.get("looked_at"), map(location, row["items"]), row.get("prompt"))
    if not runs:
        raise ValueError("No matching saved run")
    if None in groups and (len(groups) > 1 or len(runs) > 1):
        raise ValueError("Targets need task IDs when tracing more than one task")
    rows = []
    counts = defaultdict(Counter)
    for key, data in runs.items():
        subset = groups.get(key) or groups.get(None)
        if not subset:
            raise ValueError(f"No targets for {key}")
        for target in subset:
            span = location(target)
            out = {k: target[k] for k in ("id", "grade", "path", "line_start", "line_end") if k in target}
            out["task"] = key
            for stage, spans in data.items():
                out[stage] = extent(spans, *span)
                counts[stage][out[stage]] += 1
            rows.append(out)
    return {"counts": counts, "targets": rows}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("candidate", type=Path, nargs="?")
    parser.add_argument("--targets", type=Path, help="JSONL with path and inclusive line_start and line_end")
    parser.add_argument("--task", help="Trace just this task ID")
    args = parser.parse_args()
    if args.targets and args.candidate is None:
        result = trace(args.run, args.targets, args.task)
    elif args.candidate and not (args.targets or args.task):
        result = compare(args.run, args.candidate)
    else:
        parser.error("Give two run directories or one run with --targets")
    print(json.dumps(result, ensure_ascii=False, indent=2))
