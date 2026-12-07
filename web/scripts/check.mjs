#!/usr/bin/env node
// Fast check of what the website reads from the repository (no npm install
// needed): the "Orden de trabajo" table and final objectives of docs/PLAN.md
// parse, every tracked .md is readable, and the code areas are not empty.
// The full site is built by `npm run build` (and by the Pages workflow).
import path from "node:path";
import { readPlan, readDocuments, readCode, BuildError } from "../lib/repo.mjs";

const root = path.resolve(import.meta.dirname, "../..");
try {
  const plan = readPlan(root);
  const docs = readDocuments(root);
  const code = readCode(root);
  if (code.areas.some((a) => a.lines === 0)) throw new BuildError("a code area has no files (web/lib/repo.mjs CODE_AREAS)");
  console.log(`PASS: web data: ${plan.steps.length} steps, ${plan.objectives.length} objectives, ${docs.length} documents, ${code.lines} lines of code`);
} catch (error) {
  if (!(error instanceof BuildError)) throw error;
  console.error(`web check: ${error.message}`);
  process.exit(1);
}
