// Everything the pages show, read once per build from the repository (../).

import path from "node:path";
import { readPlan, readDocuments, readCode, readCommit } from "./repo.mjs";
import { renderMarkdown, docRoute } from "./markdown.mjs";

export const ROOT = path.resolve(process.cwd(), "..");
export const basePath = process.env.NEXT_PUBLIC_BASE_PATH || "";

let cache;
export function site() {
  if (!cache) {
    const plan = readPlan(ROOT);
    const docs = readDocuments(ROOT);
    cache = { plan, docs, code: readCode(ROOT), commit: readCommit(ROOT), byPath: new Map(docs.map((d) => [d.path, d])) };
  }
  return cache;
}

const rendered = new Map();
export async function renderDoc(doc) {
  if (!rendered.has(doc.path)) {
    rendered.set(doc.path, renderMarkdown(doc.body, { path: doc.path, docs: site().byPath, basePath }));
  }
  return rendered.get(doc.path);
}

/** Link to a step's section in docs/PLAN.md. */
export async function stepLinks() {
  const { plan, byPath } = site();
  const { outline } = await renderDoc(byPath.get("docs/PLAN.md"));
  const links = {};
  for (const step of plan.steps) {
    const key = step.key;
    const heading = outline.find((h) => h.text.startsWith(`${key} `) || h.text.startsWith(`${key}—`))
      || (key === "Base" && outline.find((h) => h.text.startsWith("H0 ")))
      || outline.find((h) => h.id === "orden-de-trabajo");
    links[key] = docRoute("docs/PLAN.md") + (heading ? `#${heading.id}` : "");
  }
  // The browser segment points at its own phases section.
  const phasesHeading = outline.find((h) => h.text === "Extra — IRON Browser (proyecto independiente)");
  if (links.Extra && phasesHeading) links.Extra = `${docRoute("docs/PLAN.md")}#${phasesHeading.id}`;
  return links;
}

/** Progress of the system's plan; the browser is measured by its own phases. */
export function progress(plan) {
  const middle = (s) => (s.hours[0] + s.hours[1]) / 2;
  const steps = plan.steps.filter((s) => s.key !== "Extra");
  const total = steps.reduce((a, s) => a + middle(s), 0);
  const toGoal = steps.slice(0, steps.findIndex((s) => s.key === "H12") + 1);
  const doneHours = (list) => list.filter((s) => s.done).reduce((a, s) => a + middle(s), 0);
  const left = toGoal.filter((s) => !s.done);
  const phases = plan.browser || [];
  const done = phases.filter((p) => p.state === "✅").length;
  const partial = phases.filter((p) => p.state === "🔄").length;
  return {
    cc: doneHours(toGoal) / toGoal.reduce((a, s) => a + middle(s), 0),
    all: doneHours(steps) / total,
    left: [left.reduce((a, s) => a + s.hours[0], 0), left.reduce((a, s) => a + s.hours[1], 0)],
    closed: steps.filter((s) => s.done).length,
    total: steps.length,
    current: steps.find((s) => !s.done),
    browser: {
      done,
      total: phases.length,
      fraction: phases.length ? (done + partial * 0.5) / phases.length : 0,
    },
  };
}

export const pct = (x) => `${Math.round(x * 100)}\u00a0%`;
export const num = (n) => n.toLocaleString("es-ES", { useGrouping: "always" });
export const plural = (n, one, many) => `${num(n)} ${n === 1 ? one : many}`;
