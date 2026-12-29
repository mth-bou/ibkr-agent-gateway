//! Maps Client Portal Gateway models into domain models.

use super::models::{
    CpapiAccount, CpapiContractCandidate, CpapiSessionResponse, CpapiTickleResponse,
};
use crate::internal::audit::AuditHmacKey;
use crate::internal::domain::{
    AccountId, AccountMode, AssetClass, BrokerAccount, BrokerBackendKind, BrokerSessionStatus,
    BrokerSessionVisibility, ContractCandidate, ContractId, CurrencyCode, ErrorCode, GatewayError,
};
use time::OffsetDateTime;

/// Maps a CPAPI session response into a safe domain status.
#[must_use]
pub fn map_session_response(response: CpapiSessionResponse) -> BrokerSessionStatus {
    let (status, error_code, user_action) = if response.authenticated
        && response.competing != Some(true)
        && response.connected != Some(false)
    {
        (BrokerSessionVisibility::Usable, None, None)
    } else {
        (
            BrokerSessionVisibility::ManualActionRequired,
            Some(ErrorCode::BrokerSessionRequired),
            Some("Complete broker login manually".to_string()),
        )
    };

    BrokerSessionStatus {
        status,
        backend: BrokerBackendKind::ClientPortalGateway,
        checked_at: OffsetDateTime::now_utc(),
        last_keepalive_at: None,
        user_action,
        error_code,
    }
}

/// Maps a CPAPI keepalive response into a safe domain status.
#[must_use]
pub fn map_tickle_response(response: CpapiTickleResponse) -> BrokerSessionStatus {
    let now = OffsetDateTime::now_utc();
    if response.ok {
        BrokerSessionStatus {
            status: BrokerSessionVisibility::Usable,
            backend: BrokerBackendKind::ClientPortalGateway,
            checked_at: now,
            last_keepalive_at: Some(now),
            user_action: None,
            error_code: None,
        }
    } else {
        BrokerSessionStatus {
            status: BrokerSessionVisibility::ManualActionRequired,
            backend: BrokerBackendKind::ClientPortalGateway,
            checked_at: now,
            last_keepalive_at: None,
            user_action: response
                .message
                .or_else(|| Some("Reauthenticate broker session".to_string())),
            error_code: Some(ErrorCode::BrokerSessionExpired),
        }
    }
}

/// Maps one CPAPI account into safe metadata.
///
/// The `hmac_key` is required to derive the audit-safe `account_id_hash` so the
/// raw broker account identifier never reaches persistent storage in clear form.
pub fn map_account(
    account: CpapiAccount,
    hmac_key: &AuditHmacKey,
) -> Result<BrokerAccount, GatewayError> {
    let account_id = AccountId::new(account.account_id).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::BrokerResponseInvalid,
            "Broker account id was missing",
            true,
            Some("Retry account discovery".to_string()),
        )
    })?;
    let account_id_hash = hmac_key.compute_account_id_hash(account_id.as_str())?;
    let account_mode = match account.account_mode.as_deref() {
        Some("paper") => AccountMode::Paper,
        Some("live") => AccountMode::Live,
        _ => AccountMode::Unknown,
    };
    let base_currency = account.base_currency.and_then(CurrencyCode::new);

    Ok(BrokerAccount {
        account_id,
        account_id_hash,
        account_label: account.account_label,
        account_mode,
        base_currency,
        metadata_redacted: true,
    })
}

/// Maps one CPAPI contract candidate.
pub fn map_contract_candidate(
    candidate: CpapiContractCandidate,
) -> Result<ContractCandidate, GatewayError> {
    let asset_class = match candidate.asset_class.as_str() {
        "stock" => AssetClass::Stock,
        "etf" => AssetClass::Etf,
        _ => {
            return Err(GatewayError::new(
                ErrorCode::InputUnsupportedAssetClass,
                "Unsupported asset class",
                false,
                Some("Use stock or ETF".to_string()),
            ));
        }
    };
    let contract_id = ContractId::new(candidate.contract_id).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::InputInvalidContract,
            "Contract id was missing",
            false,
            Some("Use a resolved contract id".to_string()),
        )
    })?;
    let currency = CurrencyCode::new(candidate.currency).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::MarketDataIncomplete,
            "Contract currency was missing or invalid",
            true,
            Some("Retry contract lookup with currency".to_string()),
        )
    })?;

    Ok(ContractCandidate {
        contract_id,
        symbol: candidate.symbol,
        description: candidate.description,
        asset_class,
        exchange: candidate.exchange,
        currency,
        is_unique_match: candidate.is_unique_match,
    })
}

/// Maps IBKR's numbered snapshot fields; broker time is never replaced by receive time.
pub(crate) fn map_market_snapshot(
    value: &serde_json::Value,
    contract_id: &str,
    currency: CurrencyCode,
) -> Result<crate::internal::domain::MarketSnapshot, GatewayError> {
    use crate::internal::domain::MarketSnapshot;
    let rows = value.as_array().ok_or_else(invalid_wire_response)?;
    let row = rows
        .iter()
        .find(|row| wire_id(&row["conid"]).as_deref() == Some(contract_id))
        .ok_or_else(invalid_wire_response)?;
    let timestamp = row["_updated"].as_i64().ok_or_else(|| {
        GatewayError::new(
            ErrorCode::MarketDataIncomplete,
            "Broker market snapshot has no source timestamp",
            true,
            Some("Retry after the broker snapshot pre-flight completes".to_string()),
        )
    })?;
    let source_timestamp = wire_timestamp(timestamp)?;
    let received_at = OffsetDateTime::now_utc();
    let age = (received_at - source_timestamp).whole_seconds();
    // A materially future source time is not a fresh quote.
    if age < -60 {
        return Err(invalid_wire_response());
    }
    let data_status = wire_market_status(row)?;
    let money = |key: &str| -> Result<_, GatewayError> {
        let Some(value) = row.get(key).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        Ok(Some(crate::internal::domain::Money {
            amount: wire_decimal(value)?,
            currency: currency.clone(),
        }))
    };
    let bid = money("84")?;
    let ask = money("86")?;
    // C/H prefixed last prices are historical/ halted, not an executable quote.
    let (last, prefixed_last) = match row["31"].as_str() {
        Some(text) if text.starts_with(['C', 'H']) => (None, true),
        _ => (money("31")?, false),
    };
    if bid.is_none() && ask.is_none() && last.is_none() {
        return Err(invalid_wire_response());
    }
    Ok(MarketSnapshot {
        contract_id: ContractId::new(contract_id).ok_or_else(invalid_wire_response)?,
        bid,
        ask,
        last,
        currency,
        source_timestamp,
        received_at,
        data_status,
        staleness_seconds: u64::try_from(age.max(0)).map_err(|_| invalid_wire_response())?,
        warnings: if prefixed_last {
            vec![
                "Broker last price is a previous close or halted price and was omitted".to_string(),
            ]
        } else {
            Vec::new()
        },
    })
}

/// Converts IBKR OHLCV bars, applying only the documented volume multiplier.
pub(crate) fn map_historical_bars(
    value: &serde_json::Value,
    currency: CurrencyCode,
) -> Result<Vec<crate::internal::domain::HistoricalBar>, GatewayError> {
    use crate::internal::domain::{HistoricalBar, Money, Quantity};
    let rows = value["data"].as_array().ok_or_else(invalid_wire_response)?;
    let volume_factor = wire_decimal(
        value
            .get("volumeFactor")
            .ok_or_else(invalid_wire_response)?,
    )?;
    if volume_factor <= rust_decimal::Decimal::ZERO {
        return Err(invalid_wire_response());
    }
    rows.iter()
        .map(|row| {
            let money = |key: &str| -> Result<Money, GatewayError> {
                Ok(Money {
                    amount: wire_decimal(&row[key])?,
                    currency: currency.clone(),
                })
            };
            let volume = wire_decimal(&row["v"])?
                .checked_mul(volume_factor)
                .ok_or_else(invalid_wire_response)?;
            Ok(HistoricalBar {
                timestamp: wire_timestamp(row["t"].as_i64().ok_or_else(invalid_wire_response)?)?,
                open: money("o")?,
                high: money("h")?,
                low: money("l")?,
                close: money("c")?,
                volume: Quantity::new(volume),
                currency: currency.clone(),
            })
        })
        .collect()
}

pub(crate) fn wire_id(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) if !value.is_empty() => Some(value.clone()),
        serde_json::Value::Number(value) if value.is_u64() => Some(value.to_string()),
        _ => None,
    }
}

pub(crate) fn wire_decimal(
    value: &serde_json::Value,
) -> Result<rust_decimal::Decimal, GatewayError> {
    let text = match value {
        serde_json::Value::String(value) => value.clone(),
        serde_json::Value::Number(value) => value.to_string(),
        _ => return Err(invalid_wire_response()),
    };
    text.parse().map_err(|_| invalid_wire_response())
}

pub(crate) fn wire_timestamp(milliseconds: i64) -> Result<OffsetDateTime, GatewayError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(milliseconds) * 1_000_000)
        .map_err(|_| invalid_wire_response())
}

pub(crate) fn invalid_wire_response() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response is incomplete or invalid",
        true,
        Some("Retry or inspect broker response safely".to_string()),
    )
}

pub(crate) fn map_order(
    row: &serde_json::Value,
    account_id: &str,
) -> Result<crate::internal::domain::ReadOnlyOrderRecord, GatewayError> {
    use crate::internal::domain::{
        BrokerOrderId, OrderSide, Quantity, ReadOnlyOrderRecord, ReadOnlyOrderStatus,
    };
    let quantity = |key: &str| {
        row.get(key)
            .filter(|v| !v.is_null())
            .map(wire_decimal)
            .transpose()
            .map(|amount| amount.map(Quantity::new))
    };
    let status = match row["status"].as_str().ok_or_else(invalid_wire_response)? {
        "Submitted" | "PreSubmitted" | "PendingSubmit" | "PendingCancel" => {
            ReadOnlyOrderStatus::Open
        }
        "Filled" => ReadOnlyOrderStatus::Filled,
        "Cancelled" | "Canceled" | "ApiCancelled" => ReadOnlyOrderStatus::Cancelled,
        _ => ReadOnlyOrderStatus::Unknown,
    };
    let side = match row["side"].as_str() {
        Some("BUY" | "B") => Some(OrderSide::Buy),
        Some("SELL" | "S") => Some(OrderSide::Sell),
        _ => None,
    };
    let updated_at = row
        .get("lastExecutionTime_r")
        .filter(|value| !value.is_null())
        .map(|value| wire_timestamp(value.as_i64().ok_or_else(invalid_wire_response)?))
        .transpose()?;
    Ok(ReadOnlyOrderRecord {
        account_id: AccountId::new(account_id).ok_or_else(invalid_wire_response)?,
        broker_order_id: BrokerOrderId::new(
            wire_id(&row["orderId"]).ok_or_else(invalid_wire_response)?,
        )
        .ok_or_else(invalid_wire_response)?,
        client_order_id: row["order_ref"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        status,
        side,
        quantity: quantity("totalSize")?,
        filled_quantity: quantity("filledQuantity")?,
        contract_id: row
            .get("conid")
            .filter(|value| !value.is_null())
            .map(|value| {
                ContractId::new(wire_id(value).ok_or_else(invalid_wire_response)?)
                    .ok_or_else(invalid_wire_response)
            })
            .transpose()?,
        // Do not infer a limit price from avgPrice or orderDesc.
        limit_price: None,
        currency: row["cashCcy"].as_str().and_then(CurrencyCode::new),
        created_at: None,
        updated_at,
    })
}

fn wire_market_status(
    row: &serde_json::Value,
) -> Result<crate::internal::domain::MarketDataStatus, GatewayError> {
    use crate::internal::domain::MarketDataStatus;
    match row["6509"].as_str().and_then(|s| s.chars().next()) {
        Some('R') => Ok(MarketDataStatus::Live),
        Some('D' | 'Y') => Ok(MarketDataStatus::Delayed),
        Some('Z') => Ok(MarketDataStatus::Stale),
        _ => Err(GatewayError::new(
            ErrorCode::MarketDataIncomplete,
            "Broker market data availability is unknown or unavailable",
            true,
            Some("Check market data subscriptions and retry".to_string()),
        )),
    }
}

pub(crate) fn map_option_greeks(
    value: &serde_json::Value,
    contract_id: &str,
) -> Result<crate::internal::domain::OptionGreeks, GatewayError> {
    use crate::internal::domain::OptionGreeks;
    let rows = value.as_array().ok_or_else(invalid_wire_response)?;
    let row = rows
        .iter()
        .find(|row| wire_id(&row["conid"]).as_deref() == Some(contract_id))
        .ok_or_else(invalid_wire_response)?;
    let timestamp = wire_timestamp(row["_updated"].as_i64().ok_or_else(|| {
        GatewayError::new(
            ErrorCode::MarketDataIncomplete,
            "Broker greek snapshot has no source timestamp",
            true,
            Some("Retry after the broker snapshot pre-flight completes".to_string()),
        )
    })?)?;
    if timestamp > OffsetDateTime::now_utc() + time::Duration::seconds(60) {
        return Err(invalid_wire_response());
    }
    let decimal = |field: &str| {
        row.get(field)
            .filter(|value| !value.is_null())
            .map(wire_decimal)
            .transpose()
    };
    let delta = decimal("7308")?;
    let gamma = decimal("7309")?;
    let theta = decimal("7310")?;
    let vega = decimal("7311")?;
    // IBKR field 7633 is a percentage; the domain uses a unit ratio.
    let implied_volatility = decimal("7633")?.map(|value| value / rust_decimal::Decimal::from(100));
    if delta.is_none()
        && gamma.is_none()
        && theta.is_none()
        && vega.is_none()
        && implied_volatility.is_none()
    {
        return Err(invalid_wire_response());
    }
    Ok(OptionGreeks {
        contract_id: ContractId::new(contract_id).ok_or_else(invalid_wire_response)?,
        underlying_contract_id: None,
        delta,
        gamma,
        theta,
        vega,
        implied_volatility,
        model_source: Some("IBKR market snapshot".to_string()),
        data_status: wire_market_status(row)?,
        timestamp,
    })
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quote_requires_source_timestamp_and_known_availability()
    -> Result<(), Box<dyn std::error::Error>> {
        let currency = CurrencyCode::new("USD").ok_or("currency")?;
        let mut row = json!({"conid":265598,"31":"100","6509":"RpB"});
        assert_eq!(
            map_market_snapshot(&json!([row.clone()]), "265598", currency.clone())
                .err()
                .ok_or("missing timestamp accepted")?
                .code,
            ErrorCode::MarketDataIncomplete
        );
        row["_updated"] = json!(1712596911593i64);
        row["6509"] = json!("NB");
        assert_eq!(
            map_market_snapshot(&json!([row.clone()]), "265598", currency.clone())
                .err()
                .ok_or("unknown availability accepted")?
                .code,
            ErrorCode::MarketDataIncomplete
        );
        row["6509"] = json!("DpB");
        let snapshot = map_market_snapshot(&json!([row.clone()]), "265598", currency.clone())?;
        assert_eq!(
            snapshot.data_status,
            crate::internal::domain::MarketDataStatus::Delayed
        );
        assert!(snapshot.staleness_seconds > 0);
        row["_updated"] = json!((OffsetDateTime::now_utc().unix_timestamp() + 3600) * 1000);
        assert!(map_market_snapshot(&json!([row]), "265598", currency).is_err());
        Ok(())
    }

    #[test]
    fn session_competition_or_disconnect_cannot_be_usable() -> Result<(), Box<dyn std::error::Error>>
    {
        for (competing, connected) in [(true, true), (false, false)] {
            let response: CpapiSessionResponse = serde_json::from_value(
                json!({"authenticated":true,"competing":competing,"connected":connected,"message":"private broker text"}),
            )?;
            let mapped = map_session_response(response);
            assert_eq!(mapped.status, BrokerSessionVisibility::ManualActionRequired);
            assert!(!serde_json::to_string(&mapped)?.contains("private broker text"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod mapping_boundaries {
    use super::*;
    use serde_json::json;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    fn usd() -> Result<CurrencyCode, Box<dyn std::error::Error>> {
        CurrencyCode::new("USD").ok_or_else(|| "currency".into())
    }

    #[test]
    fn account_mode_and_missing_currency_mapping_preserve_unknown_state() -> TestResult {
        let key = AuditHmacKey::ephemeral()?;
        for (mode, expected) in [
            (Some("paper"), AccountMode::Paper),
            (Some("live"), AccountMode::Live),
            (None, AccountMode::Unknown),
        ] {
            let mapped = map_account(
                CpapiAccount {
                    account_id: "DU123".to_string(),
                    account_label: Some("fixture".to_string()),
                    account_mode: mode.map(str::to_string),
                    base_currency: Some("invalid".to_string()),
                },
                &key,
            )?;
            assert_eq!(mapped.account_mode, expected);
            assert!(mapped.base_currency.is_none());
            assert_eq!(mapped.account_label.as_deref(), Some("fixture"));
            assert!(mapped.metadata_redacted);
        }
        assert_eq!(
            map_account(
                CpapiAccount {
                    account_id: " ".to_string(),
                    account_label: None,
                    account_mode: None,
                    base_currency: None
                },
                &key
            )
            .err()
            .ok_or("blank account accepted")?
            .code,
            ErrorCode::BrokerResponseInvalid
        );
        for message in [Some("reconnect".to_string()), None] {
            let response = map_tickle_response(CpapiTickleResponse { ok: false, message });
            assert_eq!(response.error_code, Some(ErrorCode::BrokerSessionExpired));
            assert!(response.last_keepalive_at.is_none());
            assert!(response.user_action.is_some());
        }
        Ok(())
    }
    #[test]
    fn contract_mapping_rejects_missing_identifier_and_currency_but_accepts_etfs() -> TestResult {
        let valid = CpapiContractCandidate {
            contract_id: "123".to_string(),
            symbol: "SPY".to_string(),
            description: None,
            asset_class: "etf".to_string(),
            exchange: None,
            currency: "USD".to_string(),
            is_unique_match: true,
        };
        assert_eq!(
            map_contract_candidate(valid.clone())?.asset_class,
            AssetClass::Etf
        );
        let mut missing = valid.clone();
        missing.contract_id.clear();
        assert_eq!(
            map_contract_candidate(missing)
                .err()
                .ok_or("missing conid accepted")?
                .code,
            ErrorCode::InputInvalidContract
        );
        let mut currency = valid;
        currency.currency = "US dollars".to_string();
        assert_eq!(
            map_contract_candidate(currency)
                .err()
                .ok_or("missing currency accepted")?
                .code,
            ErrorCode::MarketDataIncomplete
        );
        Ok(())
    }
    #[test]
    fn snapshot_mapping_distinguishes_frozen_prefixed_and_structurally_invalid_quotes() -> TestResult
    {
        let row =
            json!({"conid":123,"_updated":1712596911593i64,"6509":"ZpB","84":"99","31":"C100"});
        let quote = map_market_snapshot(&json!([row.clone()]), "123", usd()?)?;
        assert_eq!(
            quote.data_status,
            crate::internal::domain::MarketDataStatus::Stale
        );
        assert!(quote.last.is_none());
        assert_eq!(quote.warnings.len(), 1);
        for value in [
            json!({}),
            json!([]),
            json!([{"conid":456}]),
            json!([{"conid":123,"_updated":i64::MAX,"6509":"RpB","31":"100"}]),
            json!([{"conid":123,"_updated":1712596911593i64,"6509":"RpB"}]),
            json!([{"conid":123,"_updated":1712596911593i64,"6509":"RpB","31":true}]),
        ] {
            assert!(map_market_snapshot(&value, "123", usd()?).is_err());
        }
        assert_eq!(wire_id(&json!(true)), None);
        assert_eq!(wire_id(&json!(-1)), None);
        assert!(wire_decimal(&json!({})).is_err());
        assert!(wire_timestamp(i64::MAX).is_err());
        Ok(())
    }
    #[test]
    fn historical_volume_scaling_rejects_invalid_and_overflowing_bars() -> TestResult {
        for value in [
            json!({"volumeFactor":1,"data":{}}),
            json!({"volumeFactor":0,"data":[]}),
            json!({"volumeFactor":2,"data":[{"v":rust_decimal::Decimal::MAX.to_string()}]}),
            json!({"volumeFactor":1,"data":[{"v":1,"t":i64::MAX}]}),
            json!({"volumeFactor":1,"data":[{"v":1,"t":1712596911593i64,"o":true}]}),
        ] {
            assert!(map_historical_bars(&value, usd()?).is_err());
        }
        Ok(())
    }
    #[test]
    fn order_mapping_preserves_terminal_states_and_unknown_fields_without_guessing() -> TestResult {
        for (broker, status, side) in [
            (
                "Filled",
                crate::internal::domain::ReadOnlyOrderStatus::Filled,
                "S",
            ),
            (
                "Cancelled",
                crate::internal::domain::ReadOnlyOrderStatus::Cancelled,
                "SELL",
            ),
            (
                "ApiCancelled",
                crate::internal::domain::ReadOnlyOrderStatus::Cancelled,
                "?",
            ),
            (
                "novel-status",
                crate::internal::domain::ReadOnlyOrderStatus::Unknown,
                "?",
            ),
        ] {
            let order = map_order(
                &json!({"orderId":"123","status":broker,"side":side,"totalSize":"2","filledQuantity":"1","conid":"265598","lastExecutionTime_r":1712596911593i64}),
                "DU123",
            )?;
            assert_eq!(order.status, status);
            assert!(order.created_at.is_none());
        }
        for value in [
            json!({}),
            json!({"orderId":true,"status":"Filled"}),
            json!({"orderId":123,"status":"Filled","totalSize":true}),
            json!({"orderId":123,"status":"Filled","lastExecutionTime_r":"invalid"}),
        ] {
            assert!(map_order(&value, "DU123").is_err());
        }
        Ok(())
    }
    #[test]
    fn greek_mapping_requires_source_time_values_and_known_availability() -> TestResult {
        let now = OffsetDateTime::now_utc().unix_timestamp() * 1000;
        for value in [
            json!({}),
            json!([]),
            json!([{"conid":123}]),
            json!([{"conid":123,"_updated":now+3600000,"7308":"0.5","6509":"RpB"}]),
            json!([{"conid":123,"_updated":now,"6509":"RpB"}]),
            json!([{"conid":123,"_updated":now,"7308":"invalid","6509":"RpB"}]),
        ] {
            assert!(map_option_greeks(&value, "123").is_err());
        }
        let greeks = map_option_greeks(
            &json!([{"conid":123,"_updated":now,"7309":"0.1","6509":"ZpB"}]),
            "123",
        )?;
        assert!(greeks.delta.is_none());
        assert_eq!(greeks.gamma.ok_or("gamma")?.to_string(), "0.1");
        assert!(greeks.implied_volatility.is_none());
        Ok(())
    }
}
