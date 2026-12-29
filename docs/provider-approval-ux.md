# Provider Approval UX

Client prompts help an operator review a request. The gateway independently
enforces scopes, feature flags, account restrictions, risk policy, approvals,
idempotency and audit requirements. Remote HTTP also requires OAuth. Local
stdio uses the configured [permission profile](scopes.md#local-profiles).

## Before a call

Show the tool name, description, intended account, relevant order parameters
and any preview or approval ID. Use the MCP safety hints to distinguish reads,
session changes and writes. The gateway checks permissions independently of
these hints and any client confirmation.

| Action | Effect |
|--------|--------|
| `ibkr_order_preview` | Saves an expiring preview without submitting an order. |
| `ibkr_paper_order_simulate` | Uses an existing preview in the [offline demo](mcp-local.md#offline-paper-simulation). The receipt has `broker_submitted: false`. No reusable approval is created. |
| `ibkr_approvals_create` | Persists a paper-only approval. Requires `ibkr:approvals:create` and an unexpired stored preview for the same account. |
| Paper submission | Consumes the matching approval through the configured paper workflow. A Client Portal paper writer can send a broker order. |
| Live submission or modification | Requires a separate [operator decision](live-runbook.md#approval-scope) bound to the operation. Modification also binds the broker order ID and resulting ticket. |

## After a call

Show the receipt status even when `isError` is false. For business errors,
display the sanitized message and any `_meta.user_action`. A true
`_meta.retryable` indicates that the failure may be temporary. Avoid automatic
write retries. Reconcile uncertain outcomes before a new submission.

Keep broker session data, credentials, raw headers, OAuth tokens and local
paths out of prompts and logs. See the [MCP result contract](mcp-local.md#result-contract).
