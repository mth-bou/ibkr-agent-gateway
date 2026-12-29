# Rust SDK

Use the crate-root exports from `ibkr_agent_gateway`. The [published API](https://docs.rs/ibkr-agent-gateway/)
describes released versions. Run `cargo doc --locked --no-deps --open` in
this checkout to inspect the current public types.

## Gateway

`Gateway` supports `session_status`, `keepalive`, `list_accounts` and
`search_contracts`. For portfolio analytics and order workflows, see the
[CLI](tools.md) and [MCP tools](mcp-local.md#tool-registry).

From the repository root, `cargo run --locked --example embed_gateway`
runs this offline example. Success produces no account output.

```rust
use ibkr_agent_gateway::prelude::*;

#[tokio::main]
async fn main() -> Result<(), GatewayError> {
    let gateway = Gateway::new(GatewayConfig::fake_local())?;

    // Keep session and account data out of logs.
    let _session = gateway.session_status().await?;
    let _accounts = gateway.list_accounts().await?;
    Ok(())
}
```

### Use a separate Rust project

`fake_local()` looks for `tests/fixtures/cpapi/` relative to the working
directory. To run elsewhere, create a sibling project from the checkout root
and pass the fixture path explicitly. Use the same shell for both steps.

```bash
gateway_root="$PWD"
cargo new --bin ../ibkr-reader
cd ../ibkr-reader
cargo add ibkr-agent-gateway --path "$gateway_root"
cargo add tokio --features macros,rt-multi-thread
```

Replace `src/main.rs` with the following code.

```rust
use ibkr_agent_gateway::{Gateway, GatewayConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fixtures = std::env::args_os().nth(1).ok_or("Missing fixture directory")?;
    let gateway = Gateway::new(GatewayConfig::fake_with_fixture_root(fixtures))?;
    let _accounts = gateway.list_accounts().await?;
    Ok(())
}
```

```bash
cargo run -- "$gateway_root/tests/fixtures/cpapi"
```

To depend on the published release, use `cargo add ibkr-agent-gateway`
without `--path`. The offline SDK example still needs a fixture directory.

## GatewayConfig

- `client_portal(url)` takes a parsed `url::Url` for an authenticated
  [Client Portal Gateway](ibkr-client-portal-gateway.md). HTTPS rejects
  `with_verify_tls(false)` even on loopback.
- `sidecar_relay(url)` reads through the [relay](sidecar-relay.md) with
  `IBKR_RELAY_GATEWAY_TOKEN` in the gateway process.
- `with_audit_hmac_key(key)` supplies a stable account correlation key.
  Otherwise `Gateway::new` creates an ephemeral key.

## Facade modules

### `prelude`

Common imports include `Gateway`, `GatewayConfig`, `GatewayError`, `ErrorCode`
and domain types for accounts, sessions, contracts, market data and orders.

### `mcp`

Use `broker_tool_schemas_ref()` for shared broker schemas or
`broker_tool_schemas()` for an owned list. `broker_tool_schemas_with_live(true)`
adds live schemas. `local_tool_schemas()` also includes previews, paper
workflows and approvals. `local_tool_schemas_for_scopes(...)` filters the
local catalog by permissions. Actual [MCP discovery](mcp-local.md#discovery-and-calls)
also depends on the backend and active policies. Read successful tool
results from [`structuredContent.data`](mcp-local.md#result-contract).

### `audit`

The module exports events, redaction and replay helpers, `SqliteAuditWriter`
and [audit](audit-log.md) query, export and verification types. Protect
the database and keep credentials and raw account identifiers out of logs.

### `orders`

- Use `create_order_preview_with_optional_cost` for orders that may lack a
  fixed price. It returns `OrderPreview<Option<Money>>`, with `None` for both
  trailing amounts and percentages. SQLite preview reads also use this shape.
  The original `create_order_preview` returns the priced `OrderPreview<Money>`.
- `RiskPolicy` evaluates [preview rules](order-preview.md#risk-policy).
  A `*_NOT_EVALUATED` warning means the evaluator lacked context for a check.
- `ApprovalPurpose` binds a decision to paper, a new live order, a specific
  live modification target or a live bracket leg. Legacy approvals default
  to paper.
- Submit and cancel functions use `PaperOrderWriter` or `LiveOrderWriter`.
  SDK adapters include simulated and refusing writers. The bundled Client
  Portal writers are internal to the runtime. Implement the corresponding
  writer trait to integrate a custom broker adapter.
- For live limits, supply a trusted `LivePolicyRegistry` such as
  `StaticPolicyRegistry` and derive counters from durable state with
  `apply_live_rate_counters`. A custom `modify_live` implementation must
  verify the merged ticket against the approved `ValidatedOrder` and target
  before sending, then return a matching `LiveModifyReceipt`.

Share an `IdempotencyStore` across calls. It keeps pending attempts and
prevents an approval from being used with a second key in that store.
Receipt retention starts at completion. A full store refuses new writes
when all slots are protected. Independent instances and process restarts
do not share these guarantees. Embedded hosts must provide authorization,
current broker context and durable coordination of approvals and receipts.
The CLI and MCP runtime use SQLite for this.

### `config`

`RuntimeGatewayConfig` and related types cover audit storage, remote MCP,
sidecar, order policies and safety flags. The SDK field
`safety.remote_public_mcp_enabled` corresponds to `safety.remote_mcp_enabled`
in the CLI configuration.

<a id="compatibility-rules-for-05x"></a>

## Compatibility rules

The supported Rust interface consists of the public facade and crate-root
exports. Internal handler types and module paths may change. The
`unstable-internal-test-support` feature is for repository tests only.

## Examples

`examples/embed_gateway.rs` performs offline reads. `examples/run_mcp_stdio.rs`
prints a transport description and exits. To start a server, follow the
[local stdio guide](mcp-local.md#local-stdio).

## Complete-state maintenance

`audit::backup_state_file`, `SqliteAuditWriter::backup_state` and
`audit::restore_state` work without a broker session. Restore targets a new
database and quarantines writes. Custom writers using bundled state must
enforce `ensure_workflow_writes_allowed()`. See [package operations](package-operations.md).
