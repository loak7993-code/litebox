# Security Policy

## Supported versions

Security fixes are provided for the latest release on `main` (currently the
0.2.x line).

## Reporting a vulnerability

Please report security issues privately through
[GitHub Security Advisories](https://github.com/loak7993-code/litebox/security/advisories/new)
for this repository. Include the affected version, a description, and a
reproduction (input file or request) if possible. Non-sensitive hardening
reports can be filed as regular issues.

## Trust model

LiteBox is an automation runtime, not a sandbox for untrusted attackers. The
JSON-RPC/MCP surface is intentionally powerful:

- `pm.install`, snapshot and screenshot tools accept host paths, and
  `snapshot.save`/`snapshot.load` read and write files chosen by the caller.
- `adb.*` tools execute the host's `adb` binary with arguments supplied by
  the caller and can drive connected devices.
- Installed APKs execute DEX bytecode against the emulated framework. Native
  `.so` code is not executed, but app logic, loops, and memory allocation are
  bounded only by the configured instruction budget and heap budget.

Treat anyone who can reach the control plane as having the same file access
as the LiteBox process.

## Deployment guidance

- Keep the default bind address `127.0.0.1` unless remote access is required.
- Set `LITEBOX_TOKEN` to a long random secret before exposing `serve`. Every
  route, including `/events` WebSocket upgrades and `/mcp`, checks it in
  constant time. `?token=` is accepted only on `/events` because browser
  WebSocket clients cannot set request headers; prefer the header where
  possible.
- LiteBox serves plaintext HTTP. Terminate TLS in front of it (Caddy, nginx,
  a named Cloudflare tunnel, or similar) and restrict network access.
- Run as an unprivileged user/container (the provided Dockerfile does this)
  with a dedicated `LITEBOX_HOME`.
- Tune `LITEBOX_MAX_BODY_BYTES` and `LITEBOX_MAX_CONNECTIONS` for your
  workload. Defaults: 64 KiB headers, 128 headers, 8 MiB body, 128 concurrent
  connections, 30 s read/write timeouts.
- Only install APKs and load snapshots from sources you trust. Snapshots
  restore arbitrary VM state (including heap objects and tasks) and are not
  a security boundary.

## Hardening in 0.2.0

- Constant-time token comparison (`ct_eq`).
- Authentication enforced on `/rpc`, `/mcp`, `/status`, `/tools`, and
  `/events` (including WebSocket upgrades), with consistent 401 responses.
- Request header/body/connection limits, read/write timeouts, duplicate
  `Content-Length` rejection, and rejection of unsupported
  `Transfer-Encoding`; malformed requests return structured JSON errors.
- Bounds-checked, allocation-capped parsers for ZIP, DEFLATE, DEX, AXML,
  JSON, encoded values, and snapshots.
- Decoded Dalvik instructions are validated against `registers_size` before
  execution; non-test code avoids `unwrap`/`expect`.
- CI runs `cargo fmt --check`, `cargo clippy -- -D warnings`, release build,
  and the full test suite against a freshly built smoke APK.
