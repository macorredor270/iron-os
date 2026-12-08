#!/usr/bin/env node
// Fast check of what the website reads from the repository (no npm install
// needed): the "Orden de trabajo" table, final objectives and browser phases
// of docs/PLAN.md parse, every tracked .md is readable, and the code areas are
// not empty. The full site is built by `npm run build` (and by Pages).
import path from "node:path";
import { readPlan, readDocuments, readCode, BuildError } from "../lib/repo.mjs";

const root = path.resolve(import.meta.dirname, "../..");
try {
  const plan = readPlan(root);
  const docs = readDocuments(root);
  const code = readCode(root);
  if (!plan.browser.length) throw new BuildError("no browser phases (B1–B8) found in docs/PLAN.md");
  if (code.areas.some((a) => a.lines === 0)) throw new BuildError("a code area has no files (web/lib/repo.mjs CODE_AREAS)");
  console.log(`PASS: web data: ${plan.steps.length} steps, ${plan.objectives.length} objectives, ${plan.browser.length} browser phases, ${docs.length} documents, ${code.lines} lines of code`);
} catch (error) {
  if (!(error instanceof BuildError)) throw error;
  console.error(`web check: ${error.message}`);
  process.exit(1);
}
