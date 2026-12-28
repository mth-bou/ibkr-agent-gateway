# Validation: R054 local preparation

Date: 2026-10-22. Branch: `feat/provider-qualification`.

## Evidence boundary

This validation run did not deploy or access an external OAuth MCP server and
made no OpenAI call. No OpenAI, Anthropic, Cursor or Continue application/provider
session is claimed. R054 remains open for actual client-session evidence.
Local stdio usage and its application qualification do not require OAuth.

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

## 2026-10-23 follow-up (Europe/Paris)

Code baseline: `1d91523`. Two additional interoperability regressions were
reproduced and corrected in separate commits:

- `9ef36e5`: valid uppercase/mixed-case Bearer schemes and multiple SP
  separators were refused. RS256 tests now cover accepted syntax and continued
  refusal of invalid signatures, tokens, schemes and separators.
- `1d91523`: the shipped Cursor profile failed to start the gateway when the
  client filtered inherited environment variables. Explicit secret references
  now pass the audit variable. Three profile regressions failed before the fix
  and pass with a cleared child environment afterward.

Cursor CLI `2026.10.22-27dcf5f` executed `mcp list-tools` against the shipped
profile with executable/config paths adapted to a temporary test directory.
The gateway used a fake backend, a synthetic audit key and only
`ibkr:health:read`. Discovery returned the five expected health tools. No model
or broker call was performed. This establishes CLI discovery only; P013 remains
open for tool-call and scope-denial session evidence. Cursor IDE, Continue and
remote provider sessions were not exercised in this follow-up.

[Discovery record](evidence/cursor-cli-discovery.json) and
[client output](evidence/cursor-cli-discovery.txt) retain version, UTC time,
source commit, distribution/output hashes and the tool list without credentials.
Observed UTC time: 2026-10-22T22:29:40Z.

| Check | Local result |
|-------|--------------|
| Full instrumented suite | 491 passed, 0 failed, 0 ignored |
| Global workspace line coverage, no exclusions | 18,824 / 20,595 = **91.4008254431%** |
| Default workspace suite | 184 passed, 0 failed, 0 ignored |
| Strict Clippy, workspace/all targets/internal feature | Passed |
| Rustdoc | Passed |
| Dependency audit | 0 vulnerabilities, 0 warnings; 354 dependencies |
| Format, active-document links and mdBook | Passed |
| Package archive compilation | Passed; 370 entries |
| Isolated debug install | Health and diagnostic help passed outside checkout |

Coverage commands and local report paths are unchanged. External provider
qualification remains incomplete; a client-discovery record does not replace
successful calls and authorization-denial evidence.
