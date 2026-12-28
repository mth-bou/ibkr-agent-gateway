# Public API

The public Rust API is the package facade exposed by `src/lib.rs`. Downstream
code should import from `ibkr_agent_gateway::*`, not from `src/internal/*`.

The package exposes:

- `Gateway` and `GatewayConfig` at the crate root;
- `prelude` for common read-only domain types;
- `audit`, `config`, `mcp`, and `orders` facade modules.

Implementation modules under `src/internal/*` are not part of the stable public
contract.

## Gateway

`Gateway` is the high-level embeddable read facade. It currently supports:

- session status;
- keepalive;
- account listing;
- contract search.

```rust
use ibkr_agent_gateway::prelude::*;

#[tokio::main]
async fn main() -> Result<(), GatewayError> {
    let gateway = Gateway::new(GatewayConfig::fake_local())?;
    let session = gateway.session_status().await?;
    let accounts = gateway.list_accounts().await?;

    println!("session={:?} accounts={}", session.status, accounts.len());
    Ok(())
}
```

`GatewayConfig::fake_local()` resolves `tests/fixtures/cpapi/` relative to the
process working directory. When embedding outside this checkout, use
`GatewayConfig::fake_with_fixture_root(...)` with a fixture directory or use an
explicit Client Portal configuration. Installing the binary does not install a
fixture directory into every caller's working directory.

## GatewayConfig

Use safe constructors instead of manually assembling internals:

```rust
use ibkr_agent_gateway::{Gateway, GatewayConfig};
use url::Url;

# fn build_fake() -> Result<Gateway, ibkr_agent_gateway::prelude::GatewayError> {
let fake = Gateway::new(GatewayConfig::fake_local())?;
# Ok(fake)
# }

# fn build_cp() -> Result<Gateway, Box<dyn std::error::Error>> {
let url = Url::parse("https://localhost:5000/v1/api")?;
let cpapi = Gateway::new(GatewayConfig::client_portal(url))?;
# Ok(cpapi)
# }
```

HTTPS rejects `with_verify_tls(false)` even on loopback. A private loopback CA
can be configured through [IBKR_CPAPI_LOCAL_CA_FILE](ibkr-client-portal-gateway.md).
Account audit hashes use an ephemeral HMAC key by default; use
`with_audit_hmac_key` when a stable per-deployment audit correlation key is
required.

## Facade Modules

### `prelude`

Common imports for application code:

- `Gateway`, `GatewayConfig`;
- `GatewayError`, `ErrorCode`;
- account, session, contract, market, money, order preview, and read-only order
  domain types.

### `mcp`

Embedding helpers for MCP usage:

- tool schema lists via `broker_tool_schemas()` and
  `broker_tool_schemas_ref()`;
- explicit local tool schema lists via `local_tool_schemas()` and
  `local_tool_schemas_for_scopes(&scopes)`;
- compatibility live discovery via `broker_tool_schemas_with_live(true)`;
- local transport descriptions;
- scope guard helpers and forbidden generic write-tool refusals.

The MCP schema facade declares the local tool surface: consultative
reads, safety visibility, advanced market reads, bracket workflows, contextual
data reads, explicit paper/live write tools, and MCP approval creation. A schema
entry is not a capability guarantee for every backend: unsupported CPAPI reads
return an explicit refusal while fake fixtures remain usable. The
domain DTOs for those internal MCP handlers are intentionally not all re-exported
through the stable public facade in `0.5.x`; consumers should treat the schema
helpers and CLI/MCP transports as the compatibility boundary.

Remote HTTP MCP serving is available through the CLI and uses internal
authorization, protected-resource metadata, and scope-filtered JSON-RPC
routing. Successful transport tool results use the object envelope
`structuredContent: {"data": value}` matching the advertised output schema;
the domain result is inside `data`. Production remote MCP requires OAuth/OIDC
configuration and the independent safety flag.

### `audit`

Audit facade exports:

- audit event and result models;
- SQLite writer and tail/export/verify DTOs;
- redaction helpers and replay helpers.

Audit output must remain redacted: no bearer tokens, cookies, credentials, raw
headers, local secret paths, raw account ids, or broker session material.

### `orders`

Order/risk facade exports:

- order intent, preview, validated order, and read-only order models. Validated
  orders carry resolved symbol and asset-class metadata for later live gates;
- deterministic risk policy and refusal types;
- paper submit/cancel lifecycle functions with approval and idempotency;
- `ApprovalPurpose` binds a decision to paper, live submission, a specific
  live modification target or a live bracket leg. Legacy records default to paper.
- `LiveOrderWriter::modify_live` receives the approved `ValidatedOrder`,
  target ID, `OrderModifyFields` and idempotency key. Custom adapters must
  verify the merged ticket before sending it and return a matching
  `LiveModifyReceipt`. The higher-level modification services remain internal.
- live submit/cancel gate functions with limits, kill switch, audit, and
  paper-to-live checklist checks;
- `LivePolicyRegistry` and `StaticPolicyRegistry` for server-side live policy
  lookup;
- `apply_live_rate_counters` for deriving live submit counters and session
  notional from durable audit workflow state before evaluating limits;
- `LiveOrderWriter` trait and bundled `LocalCandidateLiveWriter` /
  `RefusingLiveWriter` implementations so live submit/cancel return
  writer-provided broker order ids.

Live submit and cancel enforce the gate stack and then delegate the broker
call to a `LiveOrderWriter` chosen at deployment time. Public consumers can use
the bundled local-candidate/refusing writers or implement their own adapter.
The Client Portal live writer is currently wired through the CLI/runtime and
internal test support, not exported as a stable public facade type.

The exported service functions are lower-level building blocks. `IdempotencyStore`
is an in-memory, process-local store: identical completed requests replay cached
receipts, pending/unknown requests refuse, and conflicting requests refuse.
Restart-safe state and concurrent one-use approval reservation are provided by
the CLI/MCP SQLite workflow layer, not automatically by direct SDK embedding.
Applications embedding the lower-level services must supply their own durable
coordination, current broker context, authorization and approval lifecycle.

Preview checks refuse nonpositive prices, invalid trailing percentages,
inconsistent currencies and unrepresentable decimal arithmetic. `RiskPolicy`
fields for frequency, market freshness or preview approval lack contextual data
in the standalone preview evaluator; explicit `*_NOT_EVALUATED` warnings report
that limitation. They are not evidence those controls passed. Live evaluation
has separate contextual limits and strict market-data guards.

### `config`

Configuration facade exports typed config structures:

- runtime gateway config;
- audit retention/storage config;
- remote MCP config;
- sidecar config;
- preview, paper, and live trading config;
- safety flags.

The public config module intentionally does not re-export every internal
`validate_*` helper. Use the typed configuration methods and gateway
constructors as the stable boundary.

## Compatibility Rules for `0.5.x`

- Public consumers should use only crate-root exports and facade modules.
- Internal module layout may change without a semver guarantee.
- Safety behavior must remain stable: fail-closed defaults, redacted output,
  scoped access, idempotency for write-capable flows, and gated live trading.
- Examples must use `ibkr_agent_gateway::*` imports only.

## Examples

Compile-checked examples:

- `examples/embed_gateway.rs`
- `examples/run_mcp_stdio.rs`

Provider client examples:

- `examples/mcp-clients/generic-inspector.json`
- `examples/mcp-clients/cursor.json`
- `examples/mcp-clients/continue.json`

## Complete-State Maintenance

`audit` provides `AuditHmacKey`, `SqliteAuditWriter::backup_state`,
`backup_state_file` and `restore_state` without constructing a broker backend.
The versioned complete-state backup is authenticated and requires a persistent
file-backed database. Restoration targets a new database and quarantines broker
writes. Custom SDK writers must enforce `ensure_workflow_writes_allowed()` when
using restored bundled state. See [package operations](package-operations.md).
