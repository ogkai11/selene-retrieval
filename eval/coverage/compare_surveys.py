"""Compare two saved factsOnly responses without querying any provider.

Each run directory contains question.txt and the MCP structuredContent in
structured.json. Locations measure overlap, not whether two facts mean the
same thing. Review the non-overlapping evidence before accepting a change.
"""

import argparse
import json
import re
from collections import defaultdict
from pathlib import Path


def load(run):
    reply = json.loads((run / "structured.json").read_text(encoding="utf-8"))
    if not reply.get("input_tokens") or not reply.get("coverage"):
        raise ValueError(f"{run} has no measured survey")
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
        references = [(path, int(start), int(end)) for path, start, end in
                      re.findall(r"`([^`\n]+):(\d+)-(\d+)`", text)]
        exact = {row[:3] for row in rows}
        result[name]["references"] = len(references)
        result[name]["unverified_references"] = [r for r in references if r not in exact]
        if name == "control":
            result["control_prompt_locations"] = report(references)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    print(json.dumps(compare(args.control, args.candidate), ensure_ascii=False, indent=2))
