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
