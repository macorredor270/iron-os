# Instructions for agents working on IRON OS

These rules are mandatory for every agent and contributor.

## Several agents at once

Several agents work in this repository at the same time. Before changing anything, read
`apps/iron-browser/crates/iron-js/COORDINACION.md`: it says who owns each file, how to ask
for changes outside your area, and to format only your own crates. The repository root is
not a Cargo workspace, so use `cargo fmt --manifest-path crates/<crate>/Cargo.toml` (never
`cargo fmt --all`).

## Keep the website up to date (every time, no exceptions)

The website in `web/` (Next.js, static export) is built from the repository's `.md` files and code by the Pages workflow on every push to `main`. Nothing generated is committed: what it shows is only as current as `docs/PLAN.md`, `CHANGELOG.md` and the READMEs.

When you finish a step, before committing:

1. Update **`docs/PLAN.md`**:
   - In the **"Orden de trabajo"** table: mark the step `✅`, or write what is missing (`⏳ falta …`). Correct the **"Horas"** column with what remains.
   - In the milestone section: sub-items `- ✅ **H7.1 …**` / `- ⏳ **H7.2 …**` (the web draws them as partial progress).
   - In the **final objectives** list: put `✅` on any objective you reached.
2. Update **`CHANGELOG.md`** (`[Unreleased]`) and, if something new works, the README tables (`README.md` and `README.es.md`).
3. Check that the website can still read them (CI and `test-all.sh` run this too):

   ```sh
   node web/scripts/check.mjs
   ```

Local preview: `cd web && npm ci && npm run dev` (or `npm run build && npm run preview`). Screenshots shown on the home page live in `web/public/capturas/`.

## Work rules

- Everything original: no third-party code in the system (only Rust `core`/`alloc`). GRUB and glibc only in tests.
- x86-64, x86-32 and AArch64 advance together; a step is closed only when `./scripts/test-all.sh` passes on all three.
- Commits: identity `macorredor270 <331623901+macorredor270@users.noreply.github.com>`. Do not put personal names or e-mail addresses in source code, tests or user-facing documents; the commit identity above is the only exception.
