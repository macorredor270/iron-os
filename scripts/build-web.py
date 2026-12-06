#!/usr/bin/env python3
"""Generates web/data.js (the progress page data) from the repository's .md files.

The page shows the roadmap of docs/PLAN.md ("Orden de trabajo" table and
"Objetivos finales" list) and every tracked Markdown document as a note.

    scripts/build-web.py          regenerate web/data.js
    scripts/build-web.py --check  fail if web/data.js is out of date (CI)
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "web" / "data.js"
PLAN = ROOT / "docs" / "PLAN.md"

# Which step of the work order completes each final objective.
OBJECTIVE_STEP = {
    "Unicode": "Base",
    "Node.js": "H9",
    "Claude Code": "H12",
    "SSH": "H11",
    "Docker": "H13",
    "Hardware real": "H16",
}


def fail(message):
    sys.exit(f"build-web: {message}")


def section(text, heading):
    """Body of a '## heading' section."""
    match = re.search(rf"^## {re.escape(heading)}\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not match:
        fail(f"docs/PLAN.md has no '## {heading}' section")
    return match.group(1)


def plain(cell):
    return re.sub(r"\*\*|`", "", cell).strip()


def hours(cell):
    numbers = [float(n) for n in re.findall(r"\d+(?:\.\d+)?", cell)]
    if not numbers:
        fail(f"no hours in '{cell}'")
    return numbers[0], numbers[-1]


def substeps(text, code):
    """(done, total) of the '- ✅ **H6.1' style items of a milestone section."""
    match = re.search(rf"^### {re.escape(code)} .*?\n(.*?)(?=^### |^## |\Z)", text, re.M | re.S)
    if not match:
        return 0, 0
    items = re.findall(rf"^- (✅|⏳) \*\*{re.escape(code)}\.\d", match.group(1), re.M)
    return items.count("✅"), len(items)


def roadmap(text):
    steps = []
    for line in section(text, "Orden de trabajo").splitlines():
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) != 5 or not cells[0].isdigit():
            continue
        number, name, gives, hour_cell, state = cells
        name = plain(name)
        code = name.split(" — ")[0].strip()
        low, high = hours(hour_cell)
        done = state.startswith("✅")
        parts_done, parts = substeps(text, code)
        steps.append({
            "number": int(number),
            "code": code,
            "name": name,
            "gives": plain(gives),
            "hours": [low, high],
            "hoursText": hour_cell,
            "state": state,
            "done": done,
            "parts": [parts_done, parts],
            "highlight": "**" in line.split("|")[2],
        })
    if not steps:
        fail("the 'Orden de trabajo' table is empty or malformed")
    objectives = []
    preamble = text.split("\n## ")[0]
    for match in re.finditer(r"^\d+\. (✅ )?\*\*(.+?)\*\*:?(.*)$", preamble, re.M):
        done, title, rest = match.groups()
        key = next((key for key in OBJECTIVE_STEP if key.lower() in title.lower()), None)
        if key is None:
            fail(f"objective '{title}' has no step in OBJECTIVE_STEP")
        objectives.append({
            "title": title.rstrip(":"),
            "detail": plain(rest).lstrip(": ").rstrip("."),
            "done": bool(done),
            "step": OBJECTIVE_STEP[key],
        })
    if not objectives:
        fail("no final objectives found at the top of docs/PLAN.md")
    codes = {step["code"].split()[0] for step in steps}
    for objective in objectives:
        if objective["step"] not in codes:
            fail(f"objective step {objective['step']} is not in the work order table")
    return steps, objectives


def outside_code(body):
    """Lines of `body` that are not inside fenced code blocks."""
    lines, fenced = [], False
    for line in body.splitlines():
        if line.startswith("```"):
            fenced = not fenced
        elif not fenced:
            lines.append(line)
    return lines


def documents():
    files = subprocess.run(
        ["git", "ls-files", "*.md"], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout.split()
    notes = []
    for name in sorted(files, key=lambda f: (f.count("/"), f.lower())):
        if (ROOT / name).is_symlink():
            continue  # AGENTS.md -> CLAUDE.md
        body = (ROOT / name).read_text(encoding="utf-8")
        prose = outside_code(body)
        title = next((l[2:].strip() for l in prose if l.startswith("# ")), None)
        if title is None:
            stem = Path(name).stem
            title = {"README": "README (English)", "README.es": "README (español)"}.get(stem, stem)
        sections = [l[3:].strip() for l in prose if l.startswith("## ")]
        group = name.split("/")[0] if "/" in name else "raíz"
        notes.append({
            "path": name,
            "title": title,
            "group": group,
            "sections": sections[:8],
            "words": len(body.split()),
            "body": body,
        })
    return notes


def build():
    text = PLAN.read_text(encoding="utf-8")
    steps, objectives = roadmap(text)
    data = {"steps": steps, "objectives": objectives, "documents": documents()}
    payload = json.dumps(data, ensure_ascii=False, indent=1)
    return (
        "// Generated by scripts/build-web.py from the repository's .md files. Do not edit.\n"
        f"window.IRON_DATA = {payload};\n"
    )


def main():
    content = build()
    if "--check" in sys.argv:
        current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if current != content:
            fail("web/data.js is out of date: run scripts/build-web.py and commit it")
        print("PASS: progress web is up to date with the .md files")
        return
    OUT.write_text(content, encoding="utf-8")
    print(f"web/data.js written ({len(content)} bytes)")


if __name__ == "__main__":
    main()
