// Reads what the site shows from the repository: the roadmap and final
// objectives of docs/PLAN.md, every tracked Markdown document, and the lines
// of code per component.

import { execFileSync } from "node:child_process";
import { readFileSync, lstatSync } from "node:fs";
import path from "node:path";

export class BuildError extends Error {}
const fail = (message) => { throw new BuildError(message); };

const git = (root, args) => execFileSync("git", args, { cwd: root, encoding: "utf8", maxBuffer: 64 << 20 });

// Which step of the work order completes each final objective.
const OBJECTIVE_STEP = {
  "Unicode": "Base",
  "Node.js": "H9",
  "Red de sistema": "H10",
  "Claude Code": "H12",
  "SSH": "H11",
  "Docker": "H13",
  "Hardware real": "H16",
  "IRON Browser": "Extra",
};

const plain = (cell) => cell.replace(/\*\*|`/g, "").trim();
const escape = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function section(text, heading) {
  const start = text.search(new RegExp(`^## ${escape(heading)}\\n`, "m"));
  if (start === -1) fail(`docs/PLAN.md has no '## ${heading}' section`);
  const rest = text.slice(start).split("\n").slice(1).join("\n");
  const end = rest.search(/^## /m);
  return end === -1 ? rest : rest.slice(0, end);
}

function hours(cell) {
  const numbers = (cell.match(/\d+(?:\.\d+)?/g) || []).map(Number);
  if (!numbers.length) fail(`no hours in '${cell}'`);
  return [numbers[0], numbers.at(-1)];
}

/** [done, partial, total] numbered sub-items of a "### CODE …" section. */
function substeps(text, code) {
  const start = text.search(new RegExp(`^#{2,4} ${escape(code)}[ —]`, "m"));
  if (start === -1) return [0, 0, 0];
  const rest = text.slice(start).split("\n").slice(1).join("\n");
  // The section ends at the next level-2 or level-3 heading. Level-4 headings
  // (#### H9.1) belong to the same step, and their numbered items count too.
  const end = rest.search(/^#{2,3} /m);
  const body = end === -1 ? rest : rest.slice(0, end);
  const items = [...body.matchAll(new RegExp(`^\\s*- (✅|🔄|⏳) \\*\\*${escape(code)}\\.\\d`, "gm"))].map((m) => m[1]);
  return [items.filter((s) => s === "✅").length, items.filter((s) => s === "🔄").length, items.length];
}

/** The browser phases B1–B8 listed under "### Fases del navegador". */
function browserPhases(text) {
  const start = text.search(/^#{2,4} Fases del navegador\s*$/m);
  if (start === -1) return [];
  const rest = text.slice(start).split("\n").slice(1).join("\n");
  const end = rest.search(/^#{2,3} /m);
  const body = end === -1 ? rest : rest.slice(0, end);
  const phases = [];
  for (const line of body.split("\n")) {
    const m = line.match(/^\s*- (✅|🔄|⏳) \*\*(B\d+) — (.+?):\*\*/);
    if (m) phases.push({ state: m[1], code: m[2], title: m[3] });
  }
  return phases;
}

export function readPlan(root) {
  const text = readFileSync(path.join(root, "docs/PLAN.md"), "utf8");
  const steps = [];
  for (const line of section(text, "Orden de trabajo").split("\n")) {
    const cells = line.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());
    if (cells.length !== 5 || !/^\d+$/.test(cells[0])) continue;
    const [number, nameCell, gives, hourCell, state] = cells;
    const name = plain(nameCell);
    const code = name.split(" — ")[0].trim();
    const [low, high] = hours(hourCell);
    steps.push({
      number: Number(number),
      code,
      key: code.split(" ")[0],
      name,
      gives: plain(gives),
      hours: [low, high],
      hoursText: hourCell,
      state,
      done: state.startsWith("✅"),
      parts: substeps(text, code),
      highlight: nameCell.includes("**"),
    });
  }
  if (!steps.length) fail("the 'Orden de trabajo' table is empty or malformed");

  const objectives = [];
  for (const m of section(text, "Objetivo del proyecto").matchAll(/^\d+\. (✅ )?\*\*(.+?)\*\*:?(.*)$/gm)) {
    const [, done, title, rest] = m;
    const key = Object.keys(OBJECTIVE_STEP).find((k) => title.toLowerCase().includes(k.toLowerCase()));
    if (!key) fail(`objective '${title}' has no step in OBJECTIVE_STEP (web/lib/repo.mjs)`);
    objectives.push({
      title: title.replace(/:$/, ""),
      detail: plain(rest).replace(/^[:\s]+/, "").replace(/\.$/, ""),
      done: Boolean(done),
      step: OBJECTIVE_STEP[key],
    });
  }
  if (!objectives.length) fail("no final objectives found at the top of docs/PLAN.md");
  const keys = new Set(steps.map((s) => s.key));
  for (const o of objectives) if (!keys.has(o.step)) fail(`objective step ${o.step} is not in the work order table`);
  return { steps, objectives, browser: browserPhases(text) };
}

const FEATURED = new Set(["README.es.md", "README.md", "docs/PLAN.md", "docs/SISTEMA.md", "CHANGELOG.md"]);
const TITLE_FALLBACKS = { "README": "README (English)", "README.es": "README (español)", "PULL_REQUEST_TEMPLATE": "Plantilla de Pull Request" };

const stripMarkdown = (text) => text
  .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
  .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
  .replace(/`([^`]+)`/g, "$1")
  .replace(/\*\*([^*]+)\*\*/g, "$1")
  .replace(/\*([^*]+)\*/g, "$1")
  .replace(/<[^>]+>/g, " ")
  .replace(/\s+/g, " ")
  .trim();

function outsideCode(body) {
  const lines = [];
  let fenced = false;
  for (const line of body.split("\n")) {
    if (line.startsWith("```")) fenced = !fenced;
    else if (!fenced) lines.push(line);
  }
  return lines;
}

function excerpt(prose) {
  const chunks = [];
  let html = false;
  for (const raw of prose) {
    let line = raw.trim();
    if (!line) { if (chunks.length && !chunks.at(-1).endsWith(":")) break; continue; }
    if (line.startsWith("<")) { html = !line.endsWith(">") && !line.includes("</"); continue; }
    if (html) { if (line.includes("</")) html = false; continue; }
    if (/^(#|---|\||\[)/.test(line)) { if (chunks.length) break; continue; }
    if (line.startsWith(">")) line = line.replace(/^>+\s*/, "");
    else line = line.replace(/^([-*]|\d+\.)\s+(?:\[[ xX]\]\s+)?/, "");
    const clean = stripMarkdown(line);
    if (!clean) continue;
    chunks.push(clean);
    if (chunks.join(" ").length >= 145) break;
  }
  let summary = chunks.join(" ");
  if (summary.length > 155) summary = summary.slice(0, 152).replace(/\s\S*$/, "").replace(/[.,;:]+$/, "") + "…";
  return summary;
}

export function readDocuments(root) {
  const files = git(root, ["ls-files", "*.md"]).split("\n").filter(Boolean);
  files.sort((a, b) => (a.split("/").length - b.split("/").length) || a.toLowerCase().localeCompare(b.toLowerCase()));
  const docs = [];
  for (const name of files) {
    const full = path.join(root, name);
    let info;
    try { info = lstatSync(full); } catch { continue; } // deleted but still tracked
    if (info.isSymbolicLink()) continue; // CLAUDE.md, GEMINI.md -> AGENTS.md
    const body = readFileSync(full, "utf8");
    const prose = outsideCode(body);
    const heading = prose.find((l) => l.startsWith("# "));
    const stem = path.basename(name, ".md");
    const words = body.split(/\s+/).filter(Boolean).length;
    docs.push({
      path: name,
      title: stripMarkdown(heading ? heading.slice(2) : TITLE_FALLBACKS[stem] || stem),
      group: name.includes("/") ? name.split("/")[0] : "raíz",
      featured: FEATURED.has(name),
      excerpt: excerpt(prose),
      sections: prose.filter((l) => l.startsWith("## ")).map((l) => stripMarkdown(l.slice(3))),
      words,
      readMin: Math.max(1, Math.round(words / 180)),
      body,
    });
  }
  return docs;
}

// Components of the "Código" page: [name, description, path prefixes].
// The first matching prefix wins.
const CODE_AREAS = [
  ["IRON Core", "Kernel común: memoria, procesos, VFS, red, TTY y pseudo-terminales", ["kernel/"]],
  ["Arquitecturas", "x86-64, x86-32, AArch64 y ARMv7: arranque, interrupciones y llamadas al sistema", ["platforms/"]],
  ["Espacio de usuario", "iron-rt, IRON Shell y las utilidades de iron-box", ["userland/"]],
  ["IRON Guardian", "Entorno de rescate que arranca antes del sistema", ["guardian/"]],
  ["IRON Browser", "Navegador propio: HTML, CSS, layout, imágenes, TLS, escritorio y JavaScript", ["apps/iron-browser/"]],
  ["Herramientas y pruebas", "Construcción del sistema y pruebas en QEMU", ["tools/", "tests/"]],
];
const LANGUAGES = { ".rs": "Rust", ".sh": "Shell", ".py": "Python", ".mjs": "JavaScript", ".S": "Ensamblador", ".s": "Ensamblador", ".ld": "Enlazador" };

export function readCode(root) {
  const files = git(root, ["ls-files", "--cached", "--others", "--exclude-standard"]).split("\n").filter(Boolean);
  const areas = CODE_AREAS.map(([name, about, prefixes]) => ({ name, about, link: prefixes[prefixes.length - 1], prefixes, lines: 0, files: 0, tests: 0, parts: new Map() }));
  const languages = new Map();
  for (const name of files) {
    const lang = LANGUAGES[path.extname(name)];
    const area = lang && areas.find((a) => a.prefixes.some((p) => name.startsWith(p)));
    if (!area) continue;
    let text;
    try {
      if (!lstatSync(path.join(root, name)).isFile()) continue;
      text = readFileSync(path.join(root, name), "utf8");
    } catch { continue; }
    const lines = text.split("\n").filter((l) => l.trim()).length;
    const tests = text.split("#[test]").length - 1;
    area.lines += lines;
    area.files += 1;
    area.tests += tests;
    languages.set(lang, (languages.get(lang) || 0) + lines);
    // Crates are listed under their component.
    const crate = name.match(/^((?:apps\/iron-browser\/crates|crates|platforms)\/([^/]+))\//) || name.match(/^((src))\//);
    if (crate) {
      const label = crate[2] === "src" ? "src (x86-64)" : crate[2];
      const part = area.parts.get(label) || { name: label, link: `${crate[1]}/`, lines: 0, tests: 0 };
      part.lines += lines;
      part.tests += tests;
      area.parts.set(label, part);
    }
  }
  const list = areas.map(({ prefixes, parts, ...a }) => ({ ...a, parts: [...parts.values()].sort((x, y) => y.lines - x.lines) }));
  return {
    areas: list,
    languages: [...languages].sort((a, b) => b[1] - a[1]),
    lines: list.reduce((s, a) => s + a.lines, 0),
    files: list.reduce((s, a) => s + a.files, 0),
    tests: list.reduce((s, a) => s + a.tests, 0),
  };
}

export function readCommit(root) {
  try {
    const [hash, date] = git(root, ["log", "-1", "--format=%h %cs"]).trim().split(" ");
    return { hash, date, count: Number(git(root, ["rev-list", "--count", "HEAD"]).trim()) };
  } catch {
    return null;
  }
}
