# Contributing to LiteBox

LiteBox is a dependency-free Rust workspace. Contributions are welcome as
issues or pull requests on [GitHub](https://github.com/loak7993-code/litebox).

## Ground rules

- **Zero third-party crates.** JSON, ZIP/DEFLATE, DEX parsing, hashing,
  base64, PNG encoding and everything else stay implemented in-tree. The
  workspace has no `[dependencies]` on external crates; please keep it that
  way.
- **Keep the design intact.** LiteBox is a headless DEX runtime with a
  deterministic virtual clock/RNG, a pre-decoded flat instruction enum, a
  cooperative scheduler, snapshot save/restore, and three control surfaces
  (CLI, JSON-RPC HTTP, MCP) sharing one dispatcher.
- **No panics on untrusted input.** Parsers must use checked reads and capped
  allocations. Prefer returning errors over `unwrap`/`expect` in non-test code.
  Malformed HTTP, APK, DEX, AXML, ZIP, JSON, snapshot or bytecode input must
  produce an error response or a catchable fault, not a crash.
- **Keep the server closed by default.** New HTTP/WebSocket/MCP routes must go
  through the auth gate, enforce the configured limits and return structured
  JSON errors.

## Development setup

Requirements:

- Rust 1.82+ (`rustfmt` and `clippy` components)
- Optional, for smoke tests: JDK 17+, Android SDK platform 35 and build-tools
  35.0.0 (install with `scripts/setup-android-sdk.sh`)

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release --workspace
```

## Tests

The Android smoke tests use a real toolchain-built APK. Resolve it portably:

```sh
scripts/setup-android-sdk.sh
export ANDROID_HOME="${ANDROID_HOME:-$HOME/android-sdk}"
examples/smoke/build.sh
LITEBOX_REQUIRE_SMOKE_APK=1 cargo test --release --workspace
```

- `LITEBOX_SMOKE_APK` overrides the APK path; the default is
  `examples/smoke/build/smoke.apk` relative to the repository.
- Without the APK, smoke tests print a `SKIP` reason and return early; the
  rest of the suite still passes.
- `LITEBOX_REQUIRE_SMOKE_APK=1` turns a missing APK into a test failure; CI
  runs with this set.

Run the benchmark with
`cargo run --release -p litebox-android --example bench-vm` (requires the
smoke APK).

## Project layout

| Crate | Responsibility |
|---|---|
| `litebox-json` | Insertion-ordered JSON parser/writer, nesting depth limit |
| `litebox-zip` | ZIP reader/writer, DEFLATE inflate with output bounds, CRC32 |
| `litebox-dex` | DEX parser (strings, types, protos, class data, code, values) |
| `litebox-core` | Virtual clock, seeded RNG, event bus, sandbox FS, screen, config |
| `litebox-dalvik` | Pre-decoder, interpreter, object model + GC, scheduler, snapshots |
| `litebox-android` | Framework shims/natives, view renderer, AXML, package manager |
| `litebox-agent` | Dispatcher, HTTP/WS server, MCP, CLI/REPL, adb bridge |

## Pull request checklist

1. `cargo fmt --all -- --check` passes.
2. `cargo clippy --workspace --all-targets -- -D warnings` passes.
3. `LITEBOX_REQUIRE_SMOKE_APK=1 cargo test --release --workspace` passes (or
   explain why the smoke fixture could not be built).
4. New behavior has tests; parser changes include malformed/truncated input
   cases.
5. Public API or configuration changes are reflected in `README.md` and
   `CHANGELOG.md`.
6. No new dependencies, no committed binaries or secrets, no changes to
   `LICENSE` without discussion.

## Release process

1. Update `version` in the workspace `Cargo.toml` (all crates inherit it),
   `Cargo.lock`, `CHANGELOG.md`, and any version references in docs.
2. Run the full verification above.
3. Commit, tag `vX.Y.Z`, and push `main` plus the tag.
4. The `Release` workflow builds the release binary, publishes a
   `litebox-x86_64-unknown-linux-gnu.tar.gz` asset with a SHA-256 checksum,
   and attaches `scripts/install.sh`.
