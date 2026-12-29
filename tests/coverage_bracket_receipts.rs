#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use async_trait::async_trait;
use ibkr_agent_gateway::testing::{
    config::PaperTradingConfig,
    domain::{
        AccountId, BrokerOrderId, ErrorCode, GatewayError, OrderGroupId, OrderSide,
        PreviewOrderType, ValidatedOrderGroup,
    },
    orders::{
        GroupSubmitReceipt, IdempotencyKey, IdempotencyStore, LiveGroupSubmitRequest,
        LiveOrderGroupWriter, LocalCandidateLiveGroupWriter, LocalCandidatePaperGroupWriter,
        PaperGroupSubmitRequest, PaperOrderGroupWriter, submit_live_group_order,
        submit_paper_group_order,
    },
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn group(account_id: AccountId) -> Result<ValidatedOrderGroup, GatewayError> {
    let parent = live::validated_order(account_id.clone())?;
    let mut take_profit = live::validated_order(account_id.clone())?;
    take_profit.side = OrderSide::Sell;
    if let Some(price) = &mut take_profit.limit_price {
        price.amount += rust_decimal::Decimal::ONE;
    }
    let mut stop_loss = live::validated_order(account_id.clone())?;
    stop_loss.side = OrderSide::Sell;
    stop_loss.order_type = PreviewOrderType::Stop;
    stop_loss.stop_price = stop_loss.limit_price.take();
    if let Some(price) = &mut stop_loss.stop_price {
        price.amount -= rust_decimal::Decimal::ONE;
    }
    Ok(ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id,
        parent,
        take_profit,
        stop_loss,
    })
}

fn requests() -> Result<(LiveGroupSubmitRequest, PaperGroupSubmitRequest), GatewayError> {
    let submit = live::live_submit_request()?;
    let mut policy = live::live_limit_policy()?;
    policy.max_notional = None;
    if let Some(limit) = &mut policy.session_limit {
        limit.max_session_notional = None;
    }
    let live = LiveGroupSubmitRequest {
        group: group(submit.order.account_id)?,
        idempotency_key: IdempotencyKey::new("live")?,
        live_config: submit.live_config,
        live_scope_granted: true,
        kill_switch: submit.kill_switch,
        audit_available: true,
        live_limit_policy: policy,
        live_limit_contexts: vec![submit.live_limit_context; 3],
        migration_checklist: submit.migration_checklist,
    };
    let paper = AccountId::from_static("DU1234567");
    Ok((
        live,
        PaperGroupSubmitRequest {
            group: group(paper.clone())?,
            idempotency_key: IdempotencyKey::new("paper")?,
            paper_config: PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![paper],
            },
        },
    ))
}

struct Writer(GroupSubmitReceipt);

#[async_trait]
impl LiveOrderGroupWriter for Writer {
    async fn submit_live_group(
        &self,
        _: &ValidatedOrderGroup,
        _: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError> {
        Ok(self.0.clone())
    }
}

#[async_trait]
impl PaperOrderGroupWriter for Writer {
    async fn submit_paper_group(
        &self,
        _: &ValidatedOrderGroup,
        _: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn incomplete_or_duplicate_group_ids_remain_unresolved() -> TestResult {
    for ids in [vec!["1"], vec!["1", "2", "2"], vec!["1", "2", "3", "4"]] {
        let writer = Writer(GroupSubmitReceipt {
            broker_order_ids: ids.into_iter().map(BrokerOrderId::from_static).collect(),
        });
        let (live, paper) = requests()?;
        let mut store = IdempotencyStore::default();
        for response in [
            submit_live_group_order(live.clone(), &writer, &mut store).await,
            submit_paper_group_order(paper.clone(), &writer, &mut store).await,
        ] {
            assert_eq!(
                response.err().map(|error| error.code),
                Some(ErrorCode::BrokerResponseInvalid)
            );
        }
        assert!(
            submit_live_group_order(live, &LocalCandidateLiveGroupWriter, &mut store)
                .await
                .is_err()
        );
        assert!(
            submit_paper_group_order(paper, &LocalCandidatePaperGroupWriter, &mut store)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn valid_group_receipts_replay_without_touching_a_replacement_writer() -> TestResult {
    let (live, paper) = requests()?;
    let mut store = IdempotencyStore::default();
    let writer = Writer(GroupSubmitReceipt {
        broker_order_ids: Vec::new(),
    });
    assert!(LocalCandidateLiveGroupWriter.is_simulation());
    assert!(!writer.is_simulation());
    let first =
        submit_live_group_order(live.clone(), &LocalCandidateLiveGroupWriter, &mut store).await?;
    assert_eq!(
        first,
        submit_live_group_order(live, &writer, &mut store).await?
    );
    let first =
        submit_paper_group_order(paper.clone(), &LocalCandidatePaperGroupWriter, &mut store)
            .await?;
    assert_eq!(
        first,
        submit_paper_group_order(paper, &writer, &mut store).await?
    );
    Ok(())
}

#[tokio::test]
async fn bracket_limits_count_prior_legs_exactly_once() -> TestResult {
    for case in ["frequency", "session", "notional"] {
        let (mut live, _) = requests()?;
        let session = live
            .live_limit_policy
            .session_limit
            .as_mut()
            .ok_or("session")?;
        match case {
            "frequency" => {
                live.live_limit_policy
                    .frequency_limit
                    .as_mut()
                    .ok_or("frequency")?
                    .max_orders = 2
            }
            "session" => session.max_orders_per_session = 2,
            _ => {
                let mut cap = live.group.parent.limit_price.clone().ok_or("price")?;
                cap.amount = rust_decimal::Decimal::from(200);
                session.max_session_notional = Some(cap);
            }
        }
        let mut store = IdempotencyStore::default();
        let error = submit_live_group_order(live, &LocalCandidateLiveGroupWriter, &mut store)
            .await
            .err()
            .ok_or("accepted an over-budget bracket")?;
        assert_eq!(error.code, ErrorCode::LiveLimitRefused);
        assert!(
            error.message.contains(match case {
                "frequency" => "LIVE_FREQUENCY_LIMIT_REFUSED",
                "session" => "LIVE_SESSION_ORDER_LIMIT_REFUSED",
                _ => "LIVE_SESSION_NOTIONAL_LIMIT_REFUSED",
            }),
            "{case}"
        );
        assert!(store.is_empty());
    }
    let (mut live, _) = requests()?;
    live.live_limit_policy
        .session_limit
        .as_mut()
        .ok_or("session")?
        .max_orders_per_session = 3;
    for (count, context) in (0..3).zip(&mut live.live_limit_contexts) {
        context.submitted_in_session = count;
    }
    let mut store = IdempotencyStore::default();
    submit_live_group_order(live, &LocalCandidateLiveGroupWriter, &mut store).await?;
    Ok(())
}

#[tokio::test]
async fn stored_brackets_bind_each_candidate_and_keep_the_original_group() -> TestResult {
    use ibkr_agent_gateway::testing::{
        audit::{AuditHmacKey, SqliteAuditWriter},
        domain::{AccountMode, OrderPreviewId, ValidatedOrderId},
        orders::create_bracket_order_preview,
    };
    let db = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let group = group(live::account_id())?;
    let preview = create_bracket_order_preview(&group)?;
    let lookup = || {
        db.load_order_group_for_previews(
            &group.parent.preview_id,
            &group.take_profit.preview_id,
            &group.stop_loss.preview_id,
        )
    };
    for leg in 0..3 {
        let mut wrong_preview = preview.clone();
        [
            &mut wrong_preview.parent,
            &mut wrong_preview.take_profit,
            &mut wrong_preview.stop_loss,
        ][leg]
            .validated_order_id = ValidatedOrderId::new();
        assert!(
            matches!(db.append_order_group(&wrong_preview,&group).await,Err(e) if e.code==ErrorCode::OrderValidationFailed)
        );
        let mut wrong_account = group.clone();
        [
            &mut wrong_account.parent,
            &mut wrong_account.take_profit,
            &mut wrong_account.stop_loss,
        ][leg]
            .account_id = AccountId::from_static("U9876543");
        assert!(
            matches!(db.append_order_group(&preview,&wrong_account).await,Err(e) if e.code==ErrorCode::OrderValidationFailed)
        );
    }
    assert!(lookup().await?.is_none());
    db.append_order_group(&preview, &group).await?;
    let mut substitute = group.clone();
    substitute.stop_loss.preview_id = OrderPreviewId::new();
    assert!(
        db.append_order_group(&create_bracket_order_preview(&substitute)?, &substitute)
            .await
            .is_err()
    );
    assert_eq!(
        lookup().await?.ok_or("lost original")?.validated_group,
        group
    );
    assert!(
        db.append_order_preview_for_mode(&preview.parent, &group.parent, AccountMode::Unknown)
            .await
            .is_err()
    );
    db.append_order_preview(&preview.parent, &group.parent)
        .await?;
    assert_eq!(
        db.load_order_preview(&group.parent.preview_id)
            .await?
            .ok_or("missing leg")?
            .account_mode,
        Some(AccountMode::Paper)
    );
    Ok(())
}
