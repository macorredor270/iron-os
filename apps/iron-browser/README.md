# IRON Browser

From-scratch Rust browser engine for IRON OS. The same `no_std` engine runs
as a Linux command-line program and as `/bin/iron-browser`, a static
user-space executable inside IRON OS. See `docs/IRON-BROWSER.md` for the
specification, the real status and the limitations.

```sh
cargo test
cargo run --release -p iron-browser-linux -- fixtures/basic.html --png /tmp/basic.png
cargo run --release -p iron-browser-linux -- --self-test
../../tools/tests/test-iron-browser.sh     # IRON OS in QEMU (x86-64, x86-32)
```

Inside IRON OS: `run iron-browser` opens the interactive text-mode browser;
`run iron-browser --self-test` runs the B1 check; from `sh`:
`iron-browser /tmp/page.html`. On Linux, `cargo run -p iron-browser-linux` opens
the same browser in the terminal.
