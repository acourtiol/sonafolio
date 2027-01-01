# Sonafolio

Sonafolio records meetings locally and produces transcripts and reviewable minutes. A useful end-to-end check is a French Teams call from a fresh profile through a saved transcript and a draft with links back to the meeting.

## Engineering and architecture

- **Keep it simple (KISS, YAGNI).** Implement only the requested behavior. Use descriptive names, guard clauses and straightforward control flow. Omit speculative flags, parameters and extension points. Introduce factories, builders or strategies only when multiple implementations are needed now.
- **Delay abstraction (AHA, rule of three).** Define core business rules, shared constants and validation schemas in one place from the start. For other code, wait until three uses express the same rule before extracting shared logic. Prefer a little repetition to a helper full of switches.
- **Give each function one job.** Separate decisions from UI, storage and network I/O. Pass in values or concrete dependencies such as clocks and clients. Keep interfaces narrow. Avoid reaching through unrelated objects or passing the entire desktop `Reader` into business logic.
- **Prefer composition.** Combine small functions and data structures. Limit inheritance hierarchies to two levels.
- **Make behavior predictable.** Validate external input at entry and return specific errors before side effects. Keep queries free of writes and name mutations explicitly. Explain non-obvious constraints in comments. Limit incidental cleanup to the lines already being changed.

Before handing off, remove unnecessary files, wrappers and abstractions you added. Check that each changed function has one clear purpose and that boundary tests cover edge cases and invalid input.

## Find the relevant workflow

- **Desktop and companion UI** — Start with [DESIGN.md](DESIGN.md). Reuse the text styles in `crates/desktop/src/typography.rs`. Update both English and French [Fluent catalogs](crates/desktop/locales) together, preserving message IDs and variables. See [translation guidance](docs/translating.md).
- **Recording and notebooks** — Follow audio from `crates/capture` through `crates/recorder` to `crates/notebook`. When changing transcript versions, reopen a notebook copy and check playback timestamps, edits, speaker assignments and integrity. Exercise cancellation or failure and confirm the previous transcript remains usable.
- **Local inference** — Check [routing decisions](docs/runtime-routing-decisions.md) before changing defaults. Automatic prefers an eligible NPU, then GPU, then CPU. Respect explicit choices. Report the device actually used and distinguish local probes from physical hardware qualification.
- **Chrome** — Read [capture boundaries and verification](browser/chrome/README.md) before changing the extension or `crates/browser-bridge`. Preserve the selected-tab boundary, origin checks and explicit opt-in for tab audio.
- **Installers and runtime updates** — See [packaging](packaging/README.md) for what ships here and what the separate `sonafolio-runtimes` repository publishes. Preserve download verification, staging, health checks and rollback. Use the [qualification recipes](packaging/qualification/README.md) for native changes.

## Protect meeting data

Use synthetic fixtures or an authorized private copy in an isolated profile. Keep recordings, meeting text, credentials and identifying screenshots out of commits, logs and benchmark reports. Report timings and counts. Keep private notes separate from generated drafts and preserve the user's control over what leaves the device.

## Run and verify

Commands run from the repository root. See [development](docs/development.md) for platform prerequisites, bundling and website setup. Rust is pinned in `rust-toolchain.toml`.

- Launch the desktop with `cargo run --locked -p sonafolio-desktop`. Append `-- /path/to/session` to open a notebook.
- Start with the affected crate, for example `cargo test --locked -p sonafolio-desktop`. **Plain `cargo test` skips the desktop** because the workspace has a smaller set of default members.
- For integrated Rust changes, run the workspace checks below. Keep `--locked` during verification. Update `Cargo.lock` deliberately with dependency changes.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Choose additional checks for the affected surface.

| Surface | Checks |
| --- | --- |
| Desktop UI | Exercise the changed interaction in English and French. For layout changes, check narrow windows, both themes and keyboard focus. |
| Chrome | `npm test --prefix browser/chrome` and `cargo test --locked -p sonafolio-browser-bridge` |
| Packaging | `python3 -B -m unittest discover -s packaging/release` |
| Qualification tools | `python3 -B -m unittest discover -s packaging/qualification` skips speaker scoring unless NumPy and SciPy are installed. |
| Website | From `website/`, run `npm ci`, `node --test scripts/*.test.mjs` and `npm run build` |
| Documentation site | In a virtual environment with `requirements-docs.txt` installed, run `zensical build --strict --clean` |

For capture, permissions, native menus and runtime loading, check the packaged app on the target OS. Record which build, OS and hardware you exercised. Call out ignored tests and any checks that still need a device or a real meeting.
