# Changelog

All notable changes to LiteBox are documented here. Versions follow semver.

## [0.2.0] - 2026-12-28

Production-readiness release. The runtime and control-plane API are unchanged;
this release makes the project portable, hardened, and releaseable.

### Added
- Portable test fixture resolution: `LITEBOX_SMOKE_APK` overrides the smoke APK
  path, otherwise the repo-relative `examples/smoke/build/smoke.apk` is used;
  missing fixtures print a `SKIP` reason, and `LITEBOX_REQUIRE_SMOKE_APK=1`
  makes them a hard failure.
- `scripts/setup-android-sdk.sh` to install cmdline-tools, platform 35, and
  build-tools 35.0.0; `examples/smoke/build.sh` now discovers the SDK, creates
  a debug keystore, and falls back to qemu-user for x86-64 tools on arm64.
- CI workflow (fmt check, clippy with `-D warnings`, release build, Android
  smoke APK build, full test suite) and a tag-driven release workflow that
  publishes a binary tarball, SHA-256 checksum, and `scripts/install.sh`.
- `scripts/install.sh`, multi-stage `Dockerfile` (non-root runtime user), and
  `.dockerignore`.
- `CONTRIBUTING.md`, `SECURITY.md`, and expanded README install/security/test
  documentation.
- HTTP/MCP integration tests for auth on every route (including WebSocket
  upgrades), size/header limits, timeouts, malformed requests, and JSON-RPC
  error responses.
- Malformed-input tests for AXML, ZIP, DEX, encoded values, JSON nesting, and
  decoded register operands.

### Changed
- HTTP server hardened: constant-time token comparison; auth enforced on
  `/rpc`, `/mcp`, `/status`, `/tools`, and `/events` (WebSocket); header
  (64 KiB / 128 headers), body (8 MiB), connection (128) limits and 30 s
  read/write timeouts; `LITEBOX_MAX_BODY_BYTES` and
  `LITEBOX_MAX_CONNECTIONS` tuning; duplicate `Content-Length` and
  unsupported `Transfer-Encoding` rejection; structured JSON errors for
  400/401/404/405/408/413/426/431 and 503; `Cache-Control: no-store` and
  `X-Content-Type-Options: nosniff`.
- Parsers hardened with checked reads, overflow-safe offset arithmetic,
  allocation caps, depth limits, and bounded inflate output.
- Decoded Dalvik instructions are validated against `registers_size`; the
  interpreter handles missing tasks/frames without panicking.
- Non-test `unwrap`/`expect` sites removed from the agent, android, dalvik,
  and example code.
- Workspace formatted with `rustfmt`; clippy clean with `-D warnings`; minimum
  Rust version raised to 1.82.
- Version bumped to 0.2.0.

### Fixed
- Smoke tests no longer hardcode `/root/...` paths.
- `util::base64_vectors` is registered as a test.
- ZIP inflate, DEX, AXML, and snapshot readers no longer panic or allocate
  unbounded memory on truncated or malformed inputs.

## [0.1.0] - 2026-10-11

First release: a headless Android app runtime for AI agents.

### Added
- DEX virtual machine: parses real APKs (classes.dex, multi-dex), pre-decodes
  Dalvik bytecode into resolved instruction streams, and executes it with
  inline caches for direct-invoke and field targets.
- Class registry with lazy structural resolution, inherited-first instance
  layouts, virtual/interface dispatch maps, and compacting mark-and-sweep GC
  driven by an allocation budget.
- Cooperative green-thread scheduler with deterministic virtual time: sleeps,
  joins, monitor wait/notify, and handler posts all advance on the VM clock.
- Android framework shims: java.lang (String, StringBuilder, boxed types,
  Math, System, throwables), java.util (ArrayList + iterator, HashMap,
  HashSet, Arrays, Objects, Random), threads, and android.*
  (Log, Build, Context, Activity lifecycle, View/TextView/Button/EditText/
  LinearLayout, Intent, Bundle, Handler/Looper).
- Software view renderer that draws the shim view tree into an RGBA
  framebuffer; screenshots export as PNG.
- APK package manager: install, list, uninstall; binary AndroidManifest
  (AXML) parser for package name, version, and launcher activity.
- Debugger: pause (manual, exception, unsupported-API), instruction stepping,
  method-level and instruction-level breakpoints, frame/register/object
  inspection, and runtime field patches.
- Snapshot save/restore of the entire VM state (heap, tasks, scheduler,
  clock, RNG, filesystem, event log) for crash replay.
- Control plane with one dispatcher behind three surfaces: JSON-RPC 2.0 over
  HTTP, MCP (stdio and streamable-http), and a CLI with an interactive
  debugger REPL. WebSocket logcat streaming.
- Zero third-party dependencies: JSON, ZIP/DEFLATE, CRC32, SHA-1, base64,
  and PNG encoding are implemented in-tree.
- Smoke-test APK built with the real Android toolchain (javac, d8, aapt2,
  apksigner) plus dex-level cross-verification against Google's dexdump.
