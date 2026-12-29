# Reviewing orders in an MCP client

Client confirmation lets the agent call a tool. The gateway checks the
[permissions](scopes.md) and stored order decision separately.

## Before a call

Show the account, mode, instrument, side, quantity, prices, expiry and
relevant IDs. Distinguish the requested action from its effect.

| Action | Effect |
|---|---|
| `ibkr_order_preview` | Saves a candidate without submitting an order. |
| `ibkr_paper_order_simulate` | Produces an [offline receipt](mcp-local.md#offline-paper-simulation) with `broker_submitted: false` and no reusable approval. |
| `ibkr_approvals_create` | Records a paper approval for an unexpired paper preview on the same account. Requires enabled paper trading and `ibkr:approvals:create`. |
| Paper submission | Consumes the matching approval on completion. The [Client Portal writer](paper-orders.md) can send a paper order. |
| Live submission or modification | Requires a [local operator decision](live-runbook.md#approval-scope) for that operation. Modification binds the broker order ID and replacement ticket. |

## After a call

Show the receipt status even when `isError` is false. For business errors,
display the sanitized message and any `_meta.user_action`. A temporary failure
can set `_meta.retryable`. Avoid automatic write retries and reconcile uncertain
outcomes before submitting again.

Keep credentials, session material, raw headers and local paths out of prompts
and logs. See the [MCP result contract](mcp-local.md#result-contract).
