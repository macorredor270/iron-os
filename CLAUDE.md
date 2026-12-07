# Instructions for agents working on IRON OS

These rules are mandatory for every agent and contributor.

## Several agents at once

Three agents work in this repository at the same time. Before changing anything, read
`apps/iron-browser/crates/iron-js/COORDINACION.md`: it says who owns each file, how to ask
for changes outside your area, and to format only your own crates (`cargo fmt -p`, never `--all`).

## Keep the progress web up to date (every time, no exceptions)

The page in `web/` is generated from the repository's `.md` files. CI fails if it is out of date.

When you finish a step, before committing:

1. Update **`docs/PLAN.md`**:
   - In the **"Orden de trabajo"** table: mark the step `✅`, or write what is missing (`⏳ falta …`). Correct the **"Horas"** column with what remains.
   - In the milestone section: sub-items `- ✅ **H7.1 …**` / `- ⏳ **H7.2 …**` (the web draws them as partial progress).
   - In the **final objectives** list: put `✅` on any objective you reached.
2. Update **`CHANGELOG.md`** (`[Unreleased]`) and, if something new works, the README tables (`README.md` and `README.es.md`).
3. Regenerate the web and commit it with the change:

   ```sh
   python3 scripts/build-web.py
   python3 scripts/build-web.py --check
   ```

Never edit `web/data.js` by hand. Local preview: open `web/index.html` in a browser.

## Work rules

- Everything original: no third-party code in the system (only Rust `core`/`alloc`). GRUB and glibc only in tests.
- x86-64, x86-32 and AArch64 advance together; a step is closed only when `./scripts/test-all.sh` passes on all three.
- Commits: identity `macorredor270 <331623901+macorredor270@users.noreply.github.com>`. Do not put personal names or e-mail addresses in code, tests or documents.
