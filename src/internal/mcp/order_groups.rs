//! MCP handlers for bracket order groups.

use super::tool_io::{arg_string, output_error};
use super::tools::order_groups::{
    BRACKET_ORDER_PREVIEW_TOOL, LIVE_BRACKET_ORDER_SUBMIT_TOOL, PAPER_BRACKET_ORDER_SUBMIT_TOOL,
};
use crate::internal::{
    approval::{ApprovalId, ApprovalPurpose, ApprovalRecord, ApprovalStatus},
    audit::{
        OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
        SqliteAuditWriter,
    },
    auth::{ORDERS_LIVE_SUBMIT, ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW, ScopeSet},
    backend::{IbkrBackend, account_context::preview_account_mode},
    config::{LiveTradingConfig, OrderPreviewConfig, PaperTradingConfig},
    domain::{
        AccountId, AccountMode, AssetClass, CurrencyCode, ErrorCode, GatewayError, LocalUserId,
        MarketSnapshot, Money, OrderContractInput, OrderGroupId, OrderGroupLifecycle, OrderIntent,
        OrderIntentId, OrderSide, PreviewOrderType, Quantity, TimeInForce, ValidatedOrderGroup,
    },
    mcp::enforce_scope,
    orders::{
        IdempotencyKey, IdempotencyStore, KillSwitch, LiveGroupSubmitRequest, LiveOrderGroupWriter,
        LocalCandidatePaperGroupWriter, PaperGroupSubmitRequest, PaperToLiveMigrationChecklist,
        build_validated_order, create_bracket_order_preview, handle_pending_order_error,
        inputs::{parse_account_id, parse_currency, parse_decimal, parse_side},
        preview::{AccountPreview, preview_warnings},
        receipt::{receipt_payload, replay_payload},
        stable_request_hash, submit_live_group_order, submit_paper_group_order,
    },
    risk::{
        LiveLimitContext, LiveLimitPolicy, apply_live_rate_counters, live_limit_context_for_order,
    },
};
use serde_json::Value;
use time::OffsetDateTime;

/// Server-owned dependencies for group order MCP handlers.
pub struct McpOrderGroupContext<'a> {
    /// Broker read backend used for contract resolution.
    pub backend: &'a dyn IbkrBackend,
    /// Durable audit and workflow state.
    pub audit_writer: &'a SqliteAuditWriter,
    /// Live config for live group submit.
    pub live_config: LiveTradingConfig,
    /// Live limit policy loaded from trusted runtime config.
    pub live_limit_policy: LiveLimitPolicy,
    /// Server-wired live group writer.
    pub live_group_writer: &'a dyn LiveOrderGroupWriter,
    /// Kill switch for live group submit.
    pub kill_switch: KillSwitch,
    /// Migration acknowledgement.
    pub migration_checklist: PaperToLiveMigrationChecklist,
}

/// Dispatches one explicit group order MCP tool.
pub async fn handle_order_group_tool(
    context: &McpOrderGroupContext<'_>,
    scopes: &ScopeSet,
    tool_name: &str,
    args: &Value,
) -> Result<Value, GatewayError> {
    match tool_name {
        BRACKET_ORDER_PREVIEW_TOOL => handle_bracket_preview(context, scopes, args).await,
        PAPER_BRACKET_ORDER_SUBMIT_TOOL => handle_paper_bracket_submit(context, scopes, args).await,
        LIVE_BRACKET_ORDER_SUBMIT_TOOL => handle_live_bracket_submit(context, scopes, args).await,
        _ => Err(GatewayError::new(
            ErrorCode::ReadonlyWriteForbidden,
            format!("MCP tool {tool_name} is not an order group tool"),
            false,
            Some("Use a registered order group MCP tool".to_string()),
        )),
    }
}

/// Handles `ibkr_bracket_order_preview`.
pub async fn handle_bracket_preview(
    context: &McpOrderGroupContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PREVIEW)?;
    let (group, account_mode) = build_group_from_args(context.backend, args).await?;
    let preview = create_bracket_order_preview(&group)?;
    for (leg, order) in [
        (&preview.parent, &group.parent),
        (&preview.take_profit, &group.take_profit),
        (&preview.stop_loss, &group.stop_loss),
    ] {
        context
            .audit_writer
            .append_order_preview_for_mode(leg, order, account_mode)
            .await?;
    }
    context
        .audit_writer
        .append_order_group(&preview, &group)
        .await?;
    serde_json::to_value(AccountPreview {
        account_mode,
        preview,
    })
    .map_err(output_error)
}

/// Handles `ibkr_paper_bracket_order_submit`.
pub async fn handle_paper_bracket_submit(
    context: &McpOrderGroupContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    submit_bracket(context, scopes, args, OrderIdempotencyWorkflow::Paper).await
}

/// Handles `ibkr_live_bracket_order_submit`.
pub async fn handle_live_bracket_submit(
    context: &McpOrderGroupContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    submit_bracket(context, scopes, args, OrderIdempotencyWorkflow::Live).await
}

enum BracketDispatch<'a> {
    Paper,
    Live(&'a MarketSnapshot),
}

async fn submit_bracket(
    context: &McpOrderGroupContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
    workflow: OrderIdempotencyWorkflow,
) -> Result<Value, GatewayError> {
    let (scope, namespace, purpose) = match workflow {
        OrderIdempotencyWorkflow::Paper => (
            ORDERS_PAPER_SUBMIT,
            "mcp.paper.group.submit",
            ApprovalPurpose::Paper,
        ),
        OrderIdempotencyWorkflow::Live => (
            ORDERS_LIVE_SUBMIT,
            "mcp.live.group.submit",
            ApprovalPurpose::LiveBracket,
        ),
    };
    enforce_scope(scopes, scope)?;
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let idempotency_key = IdempotencyKey::new(arg_string(args, "idempotency_key")?)?;
    let request_hash = stable_request_hash(
        namespace,
        &GroupSubmitMcpFingerprint {
            account_id: account_id.as_str(),
            parent_approval_id: arg_string(args, "parent_approval_id")?,
            take_profit_approval_id: arg_string(args, "take_profit_approval_id")?,
            stop_loss_approval_id: arg_string(args, "stop_loss_approval_id")?,
        },
    )?;
    if let Some(payload) = context
        .audit_writer
        .replay_order_idempotency(&idempotency_key, &request_hash)
        .await?
    {
        return Ok(replay_payload(payload));
    }
    let approved_group =
        load_group_from_approvals(context.audit_writer, &account_id, args, purpose).await?;
    // A quote failure can carry the same error code as a lost write response.
    // Read it before reserving, but evaluate exposure under the account lock.
    let snapshot;
    let dispatch = match workflow {
        OrderIdempotencyWorkflow::Paper => BracketDispatch::Paper,
        OrderIdempotencyWorkflow::Live => {
            snapshot = context
                .backend
                .market_snapshot(&approved_group.group.parent.contract_id)
                .await?;
            BracketDispatch::Live(&snapshot)
        }
    };
    let recovery_context = OrderIdempotencyRecoveryContext {
        workflow,
        operation: OrderIdempotencyOperation::Submit,
        account_id,
        broker_order_id: None,
    };
    context
        .audit_writer
        .insert_order_pending_with_approvals(
            &idempotency_key,
            &request_hash,
            Some(&recovery_context),
            &approved_group.approvals,
        )
        .await?;
    let lifecycle = match submit_reserved_bracket(
        context,
        dispatch,
        idempotency_key.clone(),
        approved_group.group,
        &approved_group.approvals,
    )
    .await
    {
        Ok(lifecycle) => lifecycle,
        Err(error) => {
            handle_pending_order_error(
                context.audit_writer,
                &idempotency_key,
                &request_hash,
                &error,
            )
            .await?;
            return Err(error);
        }
    };
    let simulation = match workflow {
        OrderIdempotencyWorkflow::Paper => true,
        OrderIdempotencyWorkflow::Live => context.live_group_writer.is_simulation(),
    };
    let payload = receipt_payload(&lifecycle, simulation, Some(context.backend.kind()))?;
    context
        .audit_writer
        .complete_order_workflow(
            &idempotency_key,
            &request_hash,
            &payload,
            &approved_group.approvals,
        )
        .await?;
    Ok(payload)
}

async fn submit_reserved_bracket(
    context: &McpOrderGroupContext<'_>,
    dispatch: BracketDispatch<'_>,
    idempotency_key: IdempotencyKey,
    group: ValidatedOrderGroup,
    approvals: &[ApprovalRecord; 3],
) -> Result<OrderGroupLifecycle, GatewayError> {
    let mut store = IdempotencyStore::default();
    match dispatch {
        BracketDispatch::Paper => {
            check_bracket_expiry(&group, approvals, OffsetDateTime::now_utc())?;
            let request = PaperGroupSubmitRequest {
                paper_config: PaperTradingConfig {
                    enabled: true,
                    allowed_accounts: vec![group.account_id.clone()],
                },
                group,
                idempotency_key,
            };
            submit_paper_group_order(request, &LocalCandidatePaperGroupWriter, &mut store).await
        }
        BracketDispatch::Live(snapshot) => {
            let live_limit_contexts = group_limit_contexts(
                snapshot,
                context.audit_writer,
                &group.account_id,
                &context.live_limit_policy,
                &group,
            )
            .await?;
            // Fetching quotes and building the risk context can outlast an approval.
            check_bracket_expiry(&group, approvals, OffsetDateTime::now_utc())?;
            let request = LiveGroupSubmitRequest {
                group,
                idempotency_key,
                live_config: context.live_config.clone(),
                live_scope_granted: true,
                kill_switch: context.kill_switch.clone(),
                audit_available: true,
                live_limit_policy: context.live_limit_policy.clone(),
                live_limit_contexts,
                migration_checklist: context.migration_checklist.clone(),
            };
            submit_live_group_order(request, context.live_group_writer, &mut store).await
        }
    }
}

fn check_bracket_expiry(
    group: &ValidatedOrderGroup,
    approvals: &[ApprovalRecord; 3],
    now: OffsetDateTime,
) -> Result<(), GatewayError> {
    if approvals.iter().any(|approval| approval.expires_at <= now)
        || [&group.parent, &group.take_profit, &group.stop_loss]
            .iter()
            .any(|leg| leg.expires_at <= now)
    {
        return Err(GatewayError::new(
            ErrorCode::PaperApprovalRequired,
            "A bracket approval or preview expired before submission",
            false,
            Some("Create fresh previews and approvals for all bracket legs".to_string()),
        ));
    }
    Ok(())
}

async fn build_group_from_args(
    backend: &dyn IbkrBackend,
    args: &Value,
) -> Result<(ValidatedOrderGroup, AccountMode), GatewayError> {
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let symbol = arg_string(args, "symbol")?;
    let side = parse_side(arg_string(args, "side")?)?;
    let exit_side = match side {
        OrderSide::Buy => OrderSide::Sell,
        OrderSide::Sell => OrderSide::Buy,
    };
    let quantity = parse_decimal(arg_string(args, "quantity")?, "quantity")?;
    let currency = parse_currency(
        args.get("currency")
            .and_then(Value::as_str)
            .unwrap_or("USD"),
    )?;
    let entry = parse_money(args, "entry_limit_price", &currency)?;
    let target = parse_money(args, "take_profit_limit_price", &currency)?;
    let stop = parse_money(args, "stop_loss_stop_price", &currency)?;
    let account_mode = preview_account_mode(backend, &account_id).await?;
    let contract = backend.resolve_contract(symbol).await?;
    let leg = |side, order_type, limit_price, stop_price| {
        let intent = OrderIntent {
            intent_id: OrderIntentId::new(),
            account_id: account_id.clone(),
            account_mode,
            contract: OrderContractInput::Query {
                symbol: symbol.to_string(),
                asset_class: AssetClass::Stock,
                currency: currency.clone(),
                exchange: Some("SMART".to_string()),
            },
            side,
            quantity: Quantity::new(quantity),
            order_type,
            limit_price,
            stop_price,
            trailing_amount: None,
            trailing_percent: None,
            time_in_force: TimeInForce::Day,
            rationale: None,
            created_by: LocalUserId::from_static("mcp-local-user"),
            created_at: OffsetDateTime::now_utc(),
        };
        build_validated_order(
            &intent,
            &contract,
            preview_warnings(&intent)?,
            OrderPreviewConfig::default().preview_expiration_seconds,
        )
    };
    let group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        parent: leg(side, PreviewOrderType::Limit, Some(entry), None)?,
        take_profit: leg(exit_side, PreviewOrderType::Limit, Some(target), None)?,
        stop_loss: leg(exit_side, PreviewOrderType::Stop, None, Some(stop))?,
        account_id,
    };
    Ok((group, account_mode))
}

struct ApprovedOrderGroup {
    group: ValidatedOrderGroup,
    approvals: [ApprovalRecord; 3],
}

async fn load_group_from_approvals(
    audit_writer: &SqliteAuditWriter,
    account_id: &AccountId,
    args: &Value,
    expected: ApprovalPurpose,
) -> Result<ApprovedOrderGroup, GatewayError> {
    let (parent, parent_approval) =
        load_approved_order(audit_writer, account_id, "parent_approval_id", args).await?;
    let (take_profit, take_profit_approval) =
        load_approved_order(audit_writer, account_id, "take_profit_approval_id", args).await?;
    let (stop_loss, stop_loss_approval) =
        load_approved_order(audit_writer, account_id, "stop_loss_approval_id", args).await?;
    if [&parent_approval, &take_profit_approval, &stop_loss_approval]
        .iter()
        .any(|a| a.purpose != expected || a.approved_at.is_none())
    {
        return Err(missing_approval());
    }
    let group = audit_writer
        .load_order_group_for_previews(
            &parent.preview_id,
            &take_profit.preview_id,
            &stop_loss.preview_id,
        )
        .await?
        .ok_or_else(mismatched_bracket)?
        .validated_group;
    if group.account_id != *account_id {
        return Err(GatewayError::new(
            ErrorCode::InputUnauthorizedAccount,
            "Bracket group account does not match requested account",
            false,
            Some("Use the account id from the bracket preview".to_string()),
        ));
    }
    if group.parent != parent || group.take_profit != take_profit || group.stop_loss != stop_loss {
        return Err(mismatched_bracket());
    }
    Ok(ApprovedOrderGroup {
        group,
        approvals: [parent_approval, take_profit_approval, stop_loss_approval],
    })
}

fn mismatched_bracket() -> GatewayError {
    GatewayError::new(
        ErrorCode::ApprovalPreviewMismatch,
        "Bracket legs must match the approved orders in one persisted group",
        false,
        Some("Create approvals from one bracket preview response".to_string()),
    )
}

async fn load_approved_order(
    audit_writer: &SqliteAuditWriter,
    account_id: &AccountId,
    key: &str,
    args: &Value,
) -> Result<(crate::internal::domain::ValidatedOrder, ApprovalRecord), GatewayError> {
    let approval_id = ApprovalId::parse(arg_string(args, key)?)?;
    let approval = audit_writer
        .load_approval(&approval_id)
        .await?
        .ok_or_else(missing_approval)?;
    if &approval.account_id != account_id {
        return Err(GatewayError::new(
            ErrorCode::InputUnauthorizedAccount,
            "Approval account does not match requested group account",
            false,
            Some("Use approvals created for the same account".to_string()),
        ));
    }
    validate_approval_status(&approval)?;
    let preview = audit_writer
        .load_order_preview(&approval.preview_id)
        .await?
        .ok_or_else(missing_preview)?;
    if preview.validated_order.account_id != *account_id
        || preview.validated_order.preview_id != approval.preview_id
    {
        return Err(mismatched_bracket());
    }
    if preview.preview.expires_at <= OffsetDateTime::now_utc() {
        return Err(GatewayError::new(
            ErrorCode::PaperApprovalRequired,
            "Bracket submit cannot use an expired preview",
            false,
            Some("Create fresh bracket previews and approvals".to_string()),
        ));
    }
    preview.require_mode(approval.purpose.account_mode())?;
    Ok((preview.validated_order, approval))
}

async fn group_limit_contexts(
    snapshot: &MarketSnapshot,
    audit_writer: &SqliteAuditWriter,
    account_id: &AccountId,
    policy: &LiveLimitPolicy,
    group: &ValidatedOrderGroup,
) -> Result<Vec<LiveLimitContext>, GatewayError> {
    let mut contexts = Vec::with_capacity(3);
    let mut group_notional: Option<Money> = None;
    let mut baseline = live_limit_context_for_order(&group.parent, None)?;
    apply_live_rate_counters(audit_writer, account_id, policy, &mut baseline).await?;
    for order in [&group.parent, &group.take_profit, &group.stop_loss] {
        if order.contract_id != group.parent.contract_id {
            return Err(missing_approval());
        }
        let mut context = live_limit_context_for_order(order, Some(snapshot.clone()))?;
        context.submitted_in_window = baseline.submitted_in_window;
        context.submitted_in_session = baseline.submitted_in_session;
        context
            .session_notional
            .clone_from(&baseline.session_notional);
        context.submitted_in_window = context
            .submitted_in_window
            .saturating_add(u32::try_from(contexts.len()).unwrap_or(u32::MAX));
        context.submitted_in_session = context
            .submitted_in_session
            .saturating_add(u32::try_from(contexts.len()).unwrap_or(u32::MAX));
        // Bracket legs are evaluated sequentially against the same session
        // budget: each later leg sees prior legs in the order counters, and
        // only limit-priced legs add notional because live limits use
        // limit_price as the deterministic exposure estimate.
        if let (Some(existing), Some(prior)) = (&mut context.session_notional, &group_notional)
            && existing.currency == prior.currency
        {
            existing.amount = existing
                .amount
                .checked_add(prior.amount)
                .ok_or_else(exposure_overflow)?;
        }
        if let Some(notional) = live_order_notional(order) {
            match &mut group_notional {
                Some(total) if total.currency == notional.currency => {
                    total.amount = total
                        .amount
                        .checked_add(notional.amount)
                        .ok_or_else(exposure_overflow)?;
                }
                Some(_) => {}
                None => group_notional = Some(notional),
            }
        }
        contexts.push(context);
    }
    Ok(contexts)
}

fn exposure_overflow() -> GatewayError {
    GatewayError::new(
        ErrorCode::LiveLimitRefused,
        "Bracket exposure exceeds decimal range",
        false,
        None,
    )
}

fn live_order_notional(order: &crate::internal::domain::ValidatedOrder) -> Option<Money> {
    order.limit_price.as_ref().and_then(|limit_price| {
        Some(Money {
            amount: limit_price.amount.checked_mul(order.quantity.value)?,
            currency: limit_price.currency.clone(),
        })
    })
}

fn validate_approval_status(approval: &ApprovalRecord) -> Result<(), GatewayError> {
    match approval.status {
        ApprovalStatus::Approved => {
            if approval.expires_at <= OffsetDateTime::now_utc() {
                return Err(GatewayError::new(
                    ErrorCode::PaperApprovalRequired,
                    "Bracket approval is expired",
                    false,
                    Some("Create fresh approvals for all bracket legs".to_string()),
                ));
            }
            Ok(())
        }
        ApprovalStatus::Consumed => Err(GatewayError::new(
            ErrorCode::ApprovalConsumed,
            "Bracket approval was already consumed",
            false,
            Some("Create fresh approvals for all bracket legs".to_string()),
        )),
        ApprovalStatus::Pending | ApprovalStatus::Expired | ApprovalStatus::Revoked => {
            Err(GatewayError::new(
                ErrorCode::PaperApprovalRequired,
                "Bracket approval is not usable",
                false,
                Some("Create approved records for all bracket legs".to_string()),
            ))
        }
    }
}

#[derive(serde::Serialize)]
struct GroupSubmitMcpFingerprint<'a> {
    account_id: &'a str,
    parent_approval_id: &'a str,
    take_profit_approval_id: &'a str,
    stop_loss_approval_id: &'a str,
}

fn parse_money(args: &Value, key: &str, currency: &CurrencyCode) -> Result<Money, GatewayError> {
    Ok(Money {
        amount: parse_decimal(arg_string(args, key)?, key)?,
        currency: currency.clone(),
    })
}

fn missing_approval() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "Bracket submit requires existing approval records",
        false,
        Some("Create approvals for all bracket previews".to_string()),
    )
}

fn missing_preview() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "Bracket submit requires all approved previews to be present",
        false,
        Some("Create fresh bracket previews and approvals".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::approval::ApprovalService;
    use crate::internal::audit::AuditHmacKey;
    use crate::internal::backend::{FakeBackend, FakeFixtureStore};
    use std::sync::Arc;

    async fn fixture() -> Result<(ValidatedOrderGroup, [ApprovalRecord; 3]), GatewayError> {
        let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
        let (group, mode) = build_group_from_args(&backend, &serde_json::json!({
            "account_id": "DU1234567", "symbol": "AAPL", "side": "buy", "quantity": "1",
            "entry_limit_price": "100", "take_profit_limit_price": "110", "stop_loss_stop_price": "95"
        })).await?;
        assert_eq!(mode, AccountMode::Paper);
        let mut service = ApprovalService::default();
        let approvals = [&group.parent, &group.take_profit, &group.stop_loss].map(|leg| {
            service.create_for(
                leg.preview_id.clone(),
                leg.account_id.clone(),
                LocalUserId::from_static("operator"),
                300,
                ApprovalPurpose::LiveBracket,
            )
        });
        Ok((group, approvals))
    }

    #[tokio::test]
    async fn approval_loading_rejects_missing_cross_account_and_wrong_purpose_legs()
    -> Result<(), Box<dyn std::error::Error>> {
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let (group, approvals) = fixture().await?;
        let args = serde_json::json!({
            "parent_approval_id":approvals[0].approval_id,
            "take_profit_approval_id":approvals[1].approval_id,
            "stop_loss_approval_id":approvals[2].approval_id,
        });
        for approval in &approvals {
            audit.append_approval(approval).await?;
        }
        let missing =
            load_approved_order(&audit, &group.account_id, "parent_approval_id", &args).await;
        assert_eq!(
            missing.err().map(|e| e.code),
            Some(ErrorCode::PaperApprovalRequired)
        );
        let preview = create_bracket_order_preview(&group)?;
        for (leg, order) in [
            (&preview.parent, &group.parent),
            (&preview.take_profit, &group.take_profit),
            (&preview.stop_loss, &group.stop_loss),
        ] {
            audit
                .append_order_preview_for_mode(leg, order, AccountMode::Live)
                .await?;
        }
        audit.append_order_group(&preview, &group).await?;
        let wrong =
            load_group_from_approvals(&audit, &group.account_id, &args, ApprovalPurpose::Paper)
                .await;
        assert_eq!(
            wrong.err().map(|e| e.code),
            Some(ErrorCode::PaperApprovalRequired)
        );
        let approved = load_group_from_approvals(
            &audit,
            &group.account_id,
            &args,
            ApprovalPurpose::LiveBracket,
        )
        .await?;
        assert_eq!(approved.group, group);
        let mut orphan = approvals[0].clone();
        orphan.approval_id = ApprovalId::new();
        orphan.account_id = AccountId::from_static("other");
        audit.append_approval(&orphan).await?;
        let crossed = load_approved_order(
            &audit,
            &orphan.account_id,
            "id",
            &serde_json::json!({"id":orphan.approval_id}),
        )
        .await;
        assert_eq!(
            crossed.err().map(|e| e.code),
            Some(ErrorCode::ApprovalPreviewMismatch)
        );
        Ok(())
    }

    #[tokio::test]
    async fn bracket_counters_include_prior_legs_and_reject_bad_contracts_or_overflow()
    -> Result<(), Box<dyn std::error::Error>> {
        use rust_decimal::Decimal;
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let (mut group, _) = fixture().await?;
        let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
        let snapshot = backend.market_snapshot(&group.parent.contract_id).await?;
        let policy = LiveLimitPolicy::default();
        let contexts =
            group_limit_contexts(&snapshot, &audit, &group.account_id, &policy, &group).await?;
        for (index, prior) in [0, 100, 210].into_iter().enumerate() {
            assert_eq!(contexts[index].submitted_in_session, u32::try_from(index)?);
            assert_eq!(
                contexts[index].session_notional.as_ref().map(|n| n.amount),
                Some(Decimal::from(prior))
            );
        }
        group.take_profit.contract_id = crate::internal::domain::ContractId::from_static("wrong");
        let crossed =
            group_limit_contexts(&snapshot, &audit, &group.account_id, &policy, &group).await;
        assert_eq!(
            crossed.err().map(|e| e.code),
            Some(ErrorCode::PaperApprovalRequired)
        );
        group.take_profit.contract_id = group.parent.contract_id.clone();
        group
            .parent
            .limit_price
            .as_mut()
            .ok_or("parent price")?
            .amount = Decimal::MAX;
        let overflow =
            group_limit_contexts(&snapshot, &audit, &group.account_id, &policy, &group).await;
        assert_eq!(
            overflow.err().map(|e| e.code),
            Some(ErrorCode::LiveLimitRefused)
        );
        Ok(())
    }

    #[tokio::test]
    async fn bracket_deadlines_are_exclusive_at_dispatch() -> Result<(), GatewayError> {
        let (mut group, mut approvals) = fixture().await?;
        let cutoff = OffsetDateTime::now_utc() + time::Duration::SECOND;
        approvals[2].expires_at = cutoff;
        check_bracket_expiry(&group, &approvals, cutoff - time::Duration::NANOSECOND)?;
        assert_eq!(
            check_bracket_expiry(&group, &approvals, cutoff)
                .err()
                .map(|error| error.code),
            Some(ErrorCode::PaperApprovalRequired)
        );
        approvals[2].expires_at = approvals[0].expires_at;
        group.take_profit.expires_at = cutoff;
        assert_eq!(
            check_bracket_expiry(&group, &approvals, cutoff)
                .err()
                .map(|error| error.code),
            Some(ErrorCode::PaperApprovalRequired)
        );
        Ok(())
    }
}
