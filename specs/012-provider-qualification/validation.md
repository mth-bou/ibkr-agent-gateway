# Validation: R054 local preparation

Date: 2026-10-22. Branch: `feat/provider-qualification`.

## Evidence boundary

This validation run did not deploy or access an external OAuth MCP server and
made no OpenAI call. No OpenAI, Anthropic, Cursor or Continue application/provider
session is claimed. R054 remains open for actual client-session evidence.
Local stdio usage and its application qualification do not require OAuth.

The product scope preserves consumers' choice of embedded SDK, local CLI/stdio,
secured remote HTTP/OAuth and optional sidecar reads. The maintainer's personal
deployment choice is not a constraint on the published crate. Remote evidence
can use a temporary test service or an explicitly authorized operator endpoint;
no permanent maintainer service is required. This documentation clarification
changes no runtime code, existing test result or measured coverage below.

The official Rust MCP SDK tests exercise the real CLI stdio process and the
production HTTP TCP listener. HTTP uses synthetic RS256 JWTs and an in-memory
seeded JWKS cache. This verifies MCP/auth/dispatch/framing interoperability, not
external OAuth discovery, an actual identity provider, a deployed TLS proxy,
client application sessions or a broker login.

Client-profile contracts execute the shipped argument vectors against mock
CPAPI and check selected scopes/audit. They do not launch Cursor/Continue.
Probe tests use loopback mock servers; only the private test helper bypasses
HTTPS URL validation. The actual CLI rejects HTTP and never disables TLS.

## Final local gates

Measured at 2026-10-22 20:50 UTC, code commit `6131b77`; subsequent changes
reconcile documentation and its local-link contracts. Rust/cargo 1.94.1,
cargo-llvm-cov 0.9.1 with llvm-tools-preview, mdBook 0.5.2 and cargo-audit 0.22.1.
Package version remains 0.5.2; changes are unreleased.

| Check | Local result |
|-------|--------------|
| `cargo fmt --check` | Passed |
| Strict Clippy, workspace/all targets/internal feature | Passed |
| Global instrumented workspace, internal test feature | **489 passed**, 0 failed, 0 ignored |
| `--fail-under-lines 90`, no source exclusions | **18,824 / 20,598 = 91.3875133508%** |
| Default workspace tests | **182 passed**, 0 failed, 0 ignored |
| `cargo doc --locked --workspace --no-deps` | Passed |
| `mdbook build` | Passed |
| `cargo audit --deny warnings` | 0 vulnerabilities, 0 warnings; 354 dependencies |
| `cargo package --locked --allow-dirty` | Passed: 369 entries, extracted archive compiled |
| Isolated debug install, `/tmp/ibkr-r054-install` | Passed; health/help and HTTP refusal outside checkout |

Reproduce the instrumented gate with:

```bash
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --json --output-path target/coverage/coverage.json --fail-under-lines 90
cargo llvm-cov report --lcov --output-path target/coverage/lcov.info
cargo llvm-cov report --html --output-dir target/coverage/html
```

Local reports: `target/coverage/coverage.json`, `target/coverage/lcov.info`,
`target/coverage/html/html/index.html`. No source paths were excluded or measured
surface reduced. The report covers 144 files under `src/`, including inline
unit tests; integration-test files are not counted in this source-line total.
This is a line metric, not branch or security proof.
Remote CI, publishing, deployment, real broker operations and external provider
sessions were not executed.

## Commits and regressions

- `2851c92`: metadata issuer identifier and incorrect `jwks_uri`; three tests
  reproduced failures before the fix.
- `dda1f3d`: unauthenticated requests returned 503 while fetching unavailable
  JWKS; regression verifies 401 with no issuer connection and durable audit.
- `48db70e`: ignored config variable selected 45 default tools instead of seven
  explicitly enabled tools; three real CLI regressions failed before the fix.
- `edf1657`: absolute path-aware challenges, alias routing and untrusted headers.
- `03f5fa6`: native Continue and public-client Cursor OAuth profiles.
- `2ad8024`, `da87ab1`: independent SDK stdio and production HTTP contracts.
- `6131b77`: bounded optional diagnostic. Independent review exposed two proof
  defects; tests first reproduced both, then verified signature alteration and
  separate probe/remote version fields. Failed probes never print remote bodies.


## Artifact checks

The 369-entry archive includes the native Continue and Cursor OAuth profiles,
external-session record template, independent SDK tests and synthetic RSA test
fixtures. The extracted archive compiled successfully. The isolated installed
binary ran health and `compat-probe --help` from `/tmp` and refused an HTTP
endpoint with structured `CONFIG_INVALID` before any credential/network access.
Archive/install smoke checks do not establish a successful deployed probe.
