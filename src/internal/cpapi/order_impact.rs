//! Broker-side cost and margin estimates. Only the preview endpoint is reachable.
use super::{ClientPortalClient, invalid_broker_response};
use crate::internal::{
    cpapi::live_writer::build_order_body,
    domain::{CurrencyCode, ErrorCode, GatewayError, ValidatedOrder},
};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

impl ClientPortalClient {
    /// Called after the backend has obtained a snapshot for this exact contract.
    pub(crate) async fn order_impact(&self, order: &ValidatedOrder) -> Result<Value, GatewayError> {
        self.require_selected_account(order.account_id.as_str())
            .await?;
        if order.expires_at <= OffsetDateTime::now_utc() {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Order preview expired during market data preflight",
                false,
                Some("Create a fresh preview with ibkr_order_preview".into()),
            ));
        }
        let ticket = build_order_body(order, None)?;
        let path = [
            "iserver",
            "account",
            order.account_id.as_str(),
            "orders",
            "whatif",
        ];
        let response: Value = self.post_json(&path, &ticket).await?;
        parse_impact(&response)
    }
}

#[derive(Serialize)]
struct Estimate {
    amount: Decimal,
    // Margin changes often have no currency. Never assume the contract currency.
    currency: Option<CurrencyCode>,
}

fn estimate(field: &Value) -> Result<Option<Estimate>, GatewayError> {
    if field.is_null() {
        return Ok(None);
    }
    let raw = field
        .as_str()
        .filter(|s| s.len() <= 80)
        .ok_or_else(invalid_broker_response)?;
    let mut parts = raw.split_ascii_whitespace();
    let number = parts.next().ok_or_else(invalid_broker_response)?;
    let currency = parts
        .next()
        .map(|s| CurrencyCode::new(s).ok_or_else(invalid_broker_response))
        .transpose()?;
    let unsigned = number.trim_start_matches(['-', '+']);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let mut groups = whole.split(',');
    let lead = groups.next().unwrap_or_default();
    if parts.next().is_some()
        || lead.is_empty()
        || !lead.bytes().all(|n| n.is_ascii_digit())
        || (whole.contains(',') && lead.len() > 3)
        || groups.any(|s| s.len() != 3 || !s.bytes().all(|n| n.is_ascii_digit()))
        || fraction.is_empty()
        || !fraction.bytes().all(|n| n.is_ascii_digit())
    {
        return Err(invalid_broker_response());
    }
    let amount =
        Decimal::from_str_exact(&number.replace(',', "")).map_err(|_| invalid_broker_response())?;
    Ok(Some(Estimate { amount, currency }))
}

fn parse_impact(reply: &Value) -> Result<Value, GatewayError> {
    // Whitelist only typed financial values. Broker prompts and warnings may contain private data.
    if !reply["error"].is_null() {
        return Err(GatewayError::new(
            ErrorCode::BrokerCapabilityUnavailable,
            "The broker refused to estimate this order",
            false,
            Some("Review the order and market data permissions in Client Portal".into()),
        ));
    }
    let commission = estimate(&reply["amount"]["commission"])?;
    let initial = estimate(&reply["initial"]["change"])?;
    let maintenance = estimate(&reply["maintenance"]["change"])?;
    if commission.is_none() && initial.is_none() && maintenance.is_none() {
        return Err(invalid_broker_response());
    }
    Ok(json!({
        "estimated_commission": commission,
        "initial_margin_change": initial,
        "maintenance_margin_change": maintenance,
        "warning_present": !reply["warn"].is_null(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_typed_estimates_are_returned() -> Result<(), GatewayError> {
        let reply = json!({
            "amount":{"commission":"1.00 USD","total":"private"},
            "initial":{"change":"-1,002.03"},
            "maintenance":{"change":"+200 EUR"},
            "warn":"private session material", "error":null,
        });
        let result = parse_impact(&reply)?;
        assert_eq!(
            result["estimated_commission"],
            json!({"amount":"1.00","currency":"USD"})
        );
        assert_eq!(
            result["initial_margin_change"],
            json!({"amount":"-1002.03","currency":null})
        );
        assert_eq!(
            result["maintenance_margin_change"],
            json!({"amount":"200","currency":"EUR"})
        );
        assert_eq!(result["warning_present"], true);
        assert!(!result.to_string().contains("private"));
        let partial = parse_impact(&json!({"initial":{"change":"0"}}))?;
        assert!(partial["estimated_commission"].is_null());
        Ok(())
    }

    #[test]
    fn malformed_prices_errors_and_confirmation_prompts_cannot_be_estimates() {
        for value in [
            "1,2 USD",
            "1,222,22.0",
            "-1USD",
            "1_000",
            "1.2,3",
            "1.0 SECRET",
            "1 USD extra",
            "1e4",
            "1.",
        ] {
            assert!(parse_impact(&json!({"amount":{"commission":value}})).is_err());
        }
        for value in [
            json!({"error":"private","initial":{"change":"10"}}),
            json!([{"id":"private","message":"confirm"}]),
            json!({}),
        ] {
            assert!(parse_impact(&value).is_err());
        }
    }

    #[tokio::test]
    async fn expired_after_account_preflight_never_posts_a_ticket()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let mut order = crate::internal::orders::fixtures::limit_order()?;
        order.expires_at = OffsetDateTime::UNIX_EPOCH;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/iserver/accounts"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"selectedAccount":order.account_id})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let client = ClientPortalClient::new(url::Url::parse(&server.uri())?, false)?;
        assert_eq!(
            client
                .order_impact(&order)
                .await
                .err()
                .map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed)
        );
        Ok(())
    }
}
