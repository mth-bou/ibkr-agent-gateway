# Paper-to-Live Checklist

## Before enabling live trading

- Complete an [authenticated paper cycle](broker-qualification.md#paper-cycle)
  with the intended account family. Check one-use approvals, replay after
  restart, uncertain outcomes and cancellation.
- Verify the live account, operator access, market data and order permissions.
  Review allowed instruments, limits, quote age and session budgets.
- Check audit storage, [retention](audit-retention.md), backups and recovery.
  Identify who can stop the gateway and manage open orders directly at IBKR.
- Review the [incident procedure](live-runbook.md#emergency-disable). Rehearse
  the switch in an isolated setup with live configuration enabled and the
  writer set to `refusing`. Open, close, then confirm the closed state from
  a second process. Keep the production switch closed.

## Controlled activation

After review, [enable the live configuration](live-runbook.md#enablement)
with the switch still closed. Opening the switch requires enabled live settings.
Check the [deployment evidence](production-readiness.md#live-qualification)
before authorizing a broker writer. Treat opening the production switch as a
separate operator decision. A simulated receipt qualifies only the simulation.
