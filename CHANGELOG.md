# Changelog

All notable changes to this project will be documented in this file. The format roughly follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Nothing yet.

## [0.10.1] - 2027-01-02

### Changed

- Crate author and Debian package maintainer contact now uses `hi@esubalew.et` instead of a personal Gmail address.

### Fixed

- Serialize persistent build-cache updates across processes and publish the index atomically; recover malformed indexes from existing cached binaries.
- Drain stdout and stderr while child processes execute to prevent pipe-buffer deadlocks with large output. Close inherited output pipes when the direct child exits or times out, avoiding lingering output readers during repeated watch runs.
- Keep Python REPL state in a persistent interpreter instead of replaying earlier snippets, so file writes and other side effects happen only once.
- Enforce Python REPL timeouts and restart the interpreter with a clean session afterward, without replaying prior inputs.
- Respect explicit language selection in interactive mode; keep workflow names passed as arguments to explicit files or code from being interpreted as Run subcommands.
- Reject reserved workflow names as custom language aliases and report an error for unknown languages in `--versions`.
- Return a JSON execution envelope with exit code 124 on execution timeout when `--json` is requested.
- Correct Debian package and checksum installation instructions; clarify Rust 2024 edition toolchain requirements.

## [0.10.0] - 2026-07-09

### Added

- Custom language aliases via `run alias add`, `run alias set`, and `run alias remove`, persisted in `~/.config/run-kit/aliases.toml`.
- In-repo documentation lives in [esubaalew/run-docs](https://github.com/esubaalew/run-docs) (published at [run.esubalew.et/docs](https://run.esubalew.et/docs/overview)).

### Changed

- `run fmt` and `run share` now detect all 25 supported languages from file extensions.
- Run 2.0 default WASI target aligned to `wasm32-wasip1` across build, deploy, and registry metadata.
- CI runs separate check and test jobs with `--features v2`.

### Fixed

- Unified extension-to-language mapping for workflow commands (previously truncated to ~10 extensions).
- `run.lock.toml` no longer ships misleading placeholder SHA256 hashes; use `run v2 toolchain sync` to populate.

## [0.9.1] - 2026-05-15

### Fixed

- Added `run alias list` so alias discovery is handled by the CLI instead of being misrouted as Python source.

## [0.9.0] - 2026-05-14

### Changed

- Bumped the crate for the full deep-strike release prep pass.
- Added workflow command summaries to `run --help` so `doctor`, `cache`, `fmt`, `snippet`, `watch`, and `share` are discoverable from Clap help output.

### Fixed

- Rebuilt the global C++ precompiled-header cache per compiler identity, preventing stale `.gch` files from breaking C++ stdin, inline, and REPL execution after Clang/Xcode upgrades.

## [0.8.0] - 2026-05-13

### Added

- `run doctor` diagnostics table for supported language toolchains.
- `run cache --stats`, `run cache --clear`, and per-language cache clearing.
- `run fmt <file>` formatter dispatch for Python, JavaScript/TypeScript, Rust, Go, C/C++, and Java.
- `run snippet <lang> <name>` with curated built-in templates for the top languages.
- `run watch <file>` notify-based file watching with debounced re-execution.
- `run share <file>` local HTTP sharing with syntax-highlighted HTML and last output.
- `--json` execution envelope and `--timeout <seconds>` exit-code-124 timeout handling.

### Changed

- Replaced the legacy temp compile cache with a blake3, toolchain-aware cache under the platform cache directory.
- Moved REPL history to per-language XDG/AppData history files with duplicate suppression.
- Deferred startup work for version/cache-only commands.
- Changed the default timeout to unlimited (`0`).

### Fixed

- Prevent PHP REPL session `language_id` recursion.
- Harden Ruby and JavaScript REPL shutdown paths.
- Avoid a panic when the syntect theme map is missing the preferred theme.
- Reject `:bench 0` instead of panicking on empty samples.
- Reset REPL completion/session side state with `:reset`; added `:reset all`.
- Treat broken Zig compiler/linker installs as unavailable during validation so gated tests skip cleanly.
- Normalize CRLF snippets before shebang-based language detection.

## [0.7.0] - 2026-02-10

### Added

- Performance telemetry counters with persistent reporting and reset commands (`--perf-report`, `--perf-reset`).
- Adaptive compiler daemon policy for smoother first-use behavior while preserving daemon acceleration.
- Benchmark harness integration for telemetry reset/report output (`bench/bench.sh`).

### Changed

- File-mode execution for C/C++/Rust now prefers hot workspace binaries before global cache fallback to reduce run-2 spikes.
- Technical paper updated with final architecture and measured optimization results.

## [0.6.1] - 2026-02-09

### Fixed

- Resolve CI clippy warnings (needless return, extend-with-drain, manual strip).
- Restore Zig stdout handling for cached/compiled paths in tests.

## [0.6.0] - 2026-02-09

### Added

- `--versions` (CLI) and `:versions` (REPL) to show installed toolchain versions.
- Per-language package manager overrides via `RUN_INSTALL_COMMAND_<LANG>` (e.g. uv, pnpm).
- Friendly error wrapper that scrubs temp paths in compiler/runtime errors.

### Changed

- Python installs now use `python -m pip` to respect active virtual environments.
- Python REPL now renders and inserts the suggested indent for multiline blocks.
- CLI parsing accepts script arguments after `--code`/files and supports `--` separators.

### Fixed

- Python REPL auto-indent/dedent for nested blocks and `return`/`else` alignment.
- C/C++ preprocessor lines (e.g. `#include`) no longer keep the multiline prompt open.

## [0.5.1] - 2026-02-06

### Fixed

- Fix all clippy warnings across the codebase (collapsible_if, manual_strip, new_without_default, etc.)
- Gate v2 bench and test files behind the `v2` feature flag to fix builds without it.

## [0.5.0] - 2026-02-06

### Added

- **Compilation cache** for compiled languages (Rust, C, C++, Go, Java, Kotlin, Zig). Repeated runs of the same source skip recompilation, dramatically improving execution speed.
- **`--bench N`** CLI flag to benchmark code execution with statistical output (min, max, avg, median, stddev).
- **`--watch` / `-w`** flag for file watching — automatically re-executes on save.
- **`:bench [N] <code>`** REPL command for in-session benchmarking.
- **`:type` / `:which`** REPL command to display the active language and session state.
- **`run install <package>`** per-language package installation (pip, npm, cargo, etc.).
- **Project config files** (`run.toml` / `.runrc`) for default language, timeout, and timing settings.
- **GitHub Actions CI** pipeline with check, test, and build jobs across Linux, macOS, and Windows.

### Changed

- REPL startup banner redesigned with cleaner styling and language count.
- REPL error output now displayed in red for visibility.
- Duration display uses human-readable format (e.g., "1m 3s", "12.34s", "56ms").
- Improved multi-line input handling for Python blocks (def, class, if, for, while, try, with).
- Tab completion for REPL meta-commands and language names.
- Session variable `_` stores the last evaluation result.
- Help output reformatted with categorized commands and descriptions.
- Removed informal comments; professional codebase tone throughout.

### Fixed

- Python dict literals with `:` no longer falsely trigger multi-line block mode.
- Compilation errors in Rust/C/C++ inline snippets now display properly in the REPL.

## [0.4.0] - 2026-02-05

### Added

- Run 2.0 experimental preview (WASI 0.2 runtime, component orchestration, dev server, registry server).
- Run 2.0 documentation and migration guide with explicit opt-in via `run v2`.

### Changed

- Default registry URL now points to `https://registry.esubalew.dev`.

## [0.3.2] - 2026-01-05

### Fixed

- REPL: Improve interactive multiline typing across languages (continue when the line is incomplete, not just when delimiters are unbalanced).
- Python REPL: Auto-indent the first line after `def/if/for/...:` headers to avoid `IndentationError` when typing blocks line-by-line.

## [0.3.1] - 2026-01-05

### Fixed

- C#: REPL now prints more expression forms (method calls, member access like `"Hello".Length`, ternary `?:`) and better handles trailing semicolons.
- C#: Improve REPL output for `null` and common collection results.
- Groovy: REPL now behaves closer to `groovysh` by printing tail expressions (including assignment expressions) and supporting more expression-y forms.
- TypeScript: REPL expression printing now tolerates a single trailing semicolon.
- REPL: Interactive multiline input is now supported (e.g. typing Python `def` blocks line-by-line) via a continuation prompt; use a blank line to finish blocks and `:cancel` to abort.

### Testing

- Add regression suites for C#, Groovy, and TypeScript REPL expression printing and semantics.

## [0.3.0] - 2025-10-31

### Added

- **Syntax highlighting** for all supported languages in the REPL with real-time color coding

  - Automatically adapts when switching languages

- Lua REPL support for `= expr` syntax to evaluate and print expressions

### Fixed

- Zig: File execution and session expression evaluation
- Nim: File execution and compiler message filtering
- Go: Standalone function execution with session imports
- Haskell: Variable scoping and `let` bindings in REPL sessions
- TypeScript: Color code handling in Deno output
- Improved error detection in C# and Kotlin REPL sessions

## [0.2.1] - 2025-10-10

### Fixed

- Preserve top-level import/package lines for Kotlin and Java wrapper flows (avoid imports inside generated main/class).
- Add TypeScript (Deno) guidance and Dart quoting guidance to README; recommend quoted here-docs for shell-sensitive snippets and provide zsh-safe inline examples.

## [0.2.0] - 2025-10-09

### Added

- Groovy language support via the `groovy` CLI, including inline, file, and stdin execution plus new sample scripts in `examples/groovy/`.

## [0.1.1] - 2025-10-04

### Changed

- Polished `README.md`: added a crates.io badge, fixed heading spacing, and corrected typos so the documentation shown on crates.io matches the repository.

## [0.1.0] - 2025-10-03

### Added

- Initial public release of `run` with a universal multi-language runner and REPL.
- Support for inline snippets, file execution, and persistent sessions across 20+ language engines (Python, Bash, Rust, Go, C/C++, Java, TypeScript, Swift, and more).
- Automatic language detection helpers when `--lang` is omitted.
- REPL with language switching commands and persistent snippet history per engine.
- `run --version` / `run -V` print rich build metadata (author, homepage, repository, license, git commit, build target, timestamp, and `rustc` version).
- `scripts/install.sh` provides a cross-shell installer that downloads the latest release, installs `run`, and optionally updates the PATH.
- Automated release workflow powered by `cliff.toml` generates changelog notes and publishes them with each GitHub release.

### Fixed

- Inline snippets invoked with `run <lang> -c` inherit standard input correctly across all engines.
- `-c/--code` and `-f/--file` flags are accepted immediately after the language selector without consuming snippet text.
- Added regression coverage ensuring `run python -c` continues to consume piped input in future releases.

[Unreleased]: https://github.com/esubaalew/run/compare/v0.10.1...HEAD
[0.10.1]: https://github.com/esubaalew/run/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/esubaalew/run/compare/v0.9.1...v0.10.0
[0.9.1]: https://github.com/esubaalew/run/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/esubaalew/run/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/esubaalew/run/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/esubaalew/run/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/esubaalew/run/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/esubaalew/run/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/esubaalew/run/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/esubaalew/run/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/esubaalew/run/compare/v0.3.2...v0.4.0
[0.3.2]: https://github.com/esubaalew/run/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/esubaalew/run/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/esubaalew/run/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/esubaalew/run/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/esubaalew/run/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/esubaalew/run/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/esubaalew/run/releases/tag/v0.1.0
