# Bracket Orders

Bracket workflows are explicit grouped-order tools. They do not use the generic
`ibkr_order_submit` or `ibkr_order_modify` names.

| Tool | Scope |
|------|-------|
| `ibkr_bracket_order_preview` | `ibkr:orders:preview` |
| `ibkr_paper_bracket_order_submit` | `ibkr:orders:paper:submit` |
| `ibkr_live_bracket_order_submit` | `ibkr:orders:live:submit` |

The preview tool creates three non-executable legs: parent entry, take-profit
limit, and stop-loss stop. The gateway persists the bracket preview as one
server-owned group record. Submit tools reload the three approvals, reload the
matching persisted group by its leg preview ids, and reject approvals mixed from
different bracket previews before any writer call.

Paper bracket submit uses the same durable idempotency boundary as other MCP
order writes: it checks for a persisted replay payload first, writes pending
idempotency state before calling the writer, persists the successful replay
payload, and marks all three approvals consumed. Repeating the same request
with the same idempotency key replays the original payload even after those
approvals are consumed.

Live bracket submit uses the same live gates as single-order live writes:
enabled live config, allowlisted account, live scope, open kill switch, audit
availability, live limit checks for each leg, and paper-to-live
acknowledgement. The MCP handler also inserts durable pending idempotency state
before the writer boundary, persists the successful replay payload, and marks
all three approvals consumed after success.

The bundled Client Portal writer does not declare broker-native linked-bracket
capability. Real grouped submission is therefore refused before the first leg
is sent. The sequential group writer can exercise local-candidate simulations;
it is not an implementation of native IBKR parent/child or OCA linkage.
A deployment needs a dedicated linked-capable broker group writer and real
paper qualification before enabling that workflow.

All approvals are reserved exclusively before a grouped writer call and are
consumed atomically with the successful persisted receipt. Pending/uncertain
results retain ownership for reconciliation. Configured live notional caps also
refuse a stop-loss leg with no limit price; removing a production cap to make a
bracket simulation pass is not qualification.
