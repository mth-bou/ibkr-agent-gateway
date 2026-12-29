//! Use broker-reported cumulative returns. Deposits and withdrawals change NAV.
use super::{ReportSource, Result, currency, invalid, unavailable, wire_decimal};
use crate::internal::{
    backend::IbkrBackend,
    domain::{AccountId, ContractId, HistoricalBarsRequest},
};
use rust_decimal::{Decimal, MathematicalOps};
use serde_json::{Value, json};
use time::{Date, macros::format_description};

fn periods(risk: bool) -> impl Iterator<Item = &'static str> {
    ["1D", "7D", "MTD", "1M", "YTD", "1Y"]
        .into_iter()
        .filter(move |period| !risk || *period != "1D")
}

pub(super) fn schema(risk: bool) -> Value {
    let mut schema = crate::internal::mcp::schemas::object_schema(&["account_id"]);
    schema["properties"]["period"] =
        json!({"type":"string","enum":periods(risk).collect::<Vec<_>>(),"default":"1M"});
    if !risk {
        schema["properties"]["include_series"] = json!({"type":"boolean","default":false});
        schema["properties"]["benchmark_contract_id"] = super::contract_schema();
    }
    schema
}

struct Series {
    dates: Vec<Date>,
    returns: Vec<Decimal>,
    currency: String,
    measure: String,
    baseline: Option<(Date, Decimal)>,
    end_nav: Option<Decimal>,
}

fn date(v: &Value) -> Result<Date> {
    Date::parse(
        v.as_str().ok_or_else(invalid)?,
        format_description!("[year][month][day]"),
    )
    .map_err(|_| invalid())
}

fn row<'a>(block: &'a Value, account: &str) -> Result<&'a Value> {
    let [single] = block["data"].as_array().ok_or_else(invalid)?.as_slice() else {
        return Err(invalid());
    };
    if single["id"] != account {
        return Err(invalid());
    }
    Ok(single)
}

impl Series {
    fn parse(value: &Value, account: &str) -> Result<Self> {
        if value["rc"] != 0
            || value
                .get("included")
                .is_some_and(|ids| ids != &json!([account]))
        {
            return Err(invalid());
        }
        let measure = value["pm"]
            .as_str()
            .filter(|m| matches!(*m, "TWR" | "MWR"))
            .ok_or_else(invalid)?;
        let cps = &value["cps"];
        if cps["freq"] != "D" {
            return Err(unavailable());
        }
        let daily = row(cps, account)?;
        let cur = currency(&daily["baseCurrency"])?;
        let dates = cps["dates"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 370)
            .ok_or_else(invalid)?
            .iter()
            .map(date)
            .collect::<Result<Vec<_>>>()?;
        if dates.windows(2).any(|p| p[0] >= p[1]) {
            return Err(invalid());
        }
        let returns = daily["returns"]
            .as_array()
            .filter(|r| r.len() == dates.len())
            .ok_or_else(invalid)?
            .iter()
            .map(wire_decimal)
            .collect::<Result<Vec<_>>>()?;
        let (baseline, end_nav) = if let Some(nav) = value.get("nav").filter(|v| !v.is_null()) {
            let data = row(nav, account)?;
            if currency(&data["baseCurrency"])? != cur {
                return Err(invalid());
            }
            let start = data
                .get("startNAV")
                .filter(|v| !v.is_null())
                .map(|v| Ok((date(&v["date"])?, wire_decimal(&v["val"])?)))
                .transpose()?;
            if start.is_some_and(|(d, _)| d > dates[0]) {
                return Err(invalid());
            }
            let navs = data["navs"].as_array().ok_or_else(invalid)?;
            if nav["dates"] != cps["dates"] || navs.len() != dates.len() {
                return Err(invalid());
            }
            (start, Some(wire_decimal(navs.last().ok_or_else(invalid)?)?))
        } else {
            (None, None)
        };
        Ok(Self {
            dates,
            returns,
            currency: cur,
            measure: measure.into(),
            baseline,
            end_nav,
        })
    }

    fn summary(&self) -> Result<Value> {
        Ok(json!({
            "measure":self.measure,"currency":self.currency,"observations":self.dates.len(),
            "start":self.dates.first().ok_or_else(invalid)?.to_string(),
            "end":self.dates.last().ok_or_else(invalid)?.to_string(),
            "baseline_date":self.baseline.map(|(date,_)|date.to_string()),
            "start_nav":self.baseline.map(|(_,v)|v), "end_nav":self.end_nav,
            "return_pct":pct(*self.returns.last().ok_or_else(invalid)?)?
        }))
    }

    // Consecutive cumulative TWR factors give each observation's simple return.
    fn risk(&self) -> Result<Value> {
        let mut returns = self.returns.iter();
        // A cumulative series may include its starting value before the first full day.
        if self
            .baseline
            .is_some_and(|(day, _)| self.dates.first() == Some(&day))
        {
            let initial = returns.next().ok_or_else(invalid)?;
            if !initial.is_zero() {
                return Err(invalid());
            }
        }
        if self.measure != "TWR" || returns.len() < 2 {
            return Err(unavailable());
        }
        let mut previous = Decimal::ONE;
        let mut peak = previous;
        let mut drawdown = Decimal::ZERO;
        let mut changes = Vec::with_capacity(returns.len());
        for value in returns {
            let wealth = Decimal::ONE
                .checked_add(*value)
                .filter(|v| !v.is_sign_negative())
                .ok_or_else(invalid)?;
            peak = peak.max(wealth);
            let change = |denom| {
                wealth
                    .checked_div(denom)
                    .and_then(|v| v.checked_sub(Decimal::ONE))
                    .ok_or_else(invalid)
            };
            drawdown = drawdown.min(change(peak)?);
            changes.push(change(previous)?);
            previous = wealth;
        }
        let count = Decimal::from(changes.len() as u32);
        let mean = changes
            .iter()
            .try_fold(Decimal::ZERO, |acc, v| acc.checked_add(*v))
            .and_then(|sum| sum.checked_div(count))
            .ok_or_else(invalid)?;
        let variance = changes
            .iter()
            .try_fold(Decimal::ZERO, |acc, v| {
                let diff = v.checked_sub(mean)?;
                acc.checked_add(diff.checked_mul(diff)?)
            })
            .and_then(|sum| sum.checked_div(count - Decimal::ONE))
            .ok_or_else(invalid)?;
        Ok(json!({
            "daily_observations": changes.len(),
            "max_drawdown_pct": pct(drawdown)?,
            "daily_sample_volatility_pct": pct(variance.sqrt().ok_or_else(invalid)?)?,
            "worst_day_pct": pct(*changes.iter().min().ok_or_else(invalid)?)?,
        }))
    }

    async fn benchmark(
        &self,
        backend: &dyn IbkrBackend,
        contract: &str,
        period: &str,
    ) -> Result<Value> {
        let (start, _) = self.baseline.ok_or_else(unavailable)?;
        let end = *self.dates.last().ok_or_else(invalid)?;
        if self.measure != "TWR" || start >= end {
            return Err(unavailable());
        }
        let bars = backend
            .historical_bars(&HistoricalBarsRequest {
                contract_id: ContractId::new(contract).ok_or_else(invalid)?,
                // startNAV may be the previous trading day's close. Request
                // a longer daily history and still require both exact dates.
                duration: match period {
                    "1D" | "7D" => "1m",
                    "MTD" | "1M" => "3m",
                    "YTD" | "1Y" => "2y",
                    _ => return Err(invalid()),
                }
                .into(),
                bar_size: "1d".into(),
                outside_regular_trading_hours: false,
            })
            .await?;
        let close = |day| {
            let mut matching = bars.iter().filter(|b| b.timestamp.date() == day);
            let bar = matching.next().ok_or_else(unavailable)?;
            if matching.next().is_some()
                || bar.close.currency.as_str() != self.currency
                || bar.close.amount <= Decimal::ZERO
            {
                return Err(unavailable());
            }
            Ok(bar.close.amount)
        };
        let benchmark = close(end)?
            .checked_div(close(start)?)
            .and_then(|v| v.checked_sub(Decimal::ONE))
            .ok_or_else(invalid)?;
        let excess = self
            .returns
            .last()
            .ok_or_else(invalid)?
            .checked_sub(benchmark)
            .ok_or_else(invalid)?;
        Ok(
            json!({"contract_id":contract,"basis":"closing_price_only","return_pct":pct(benchmark)?,"difference_pp":pct(excess)?}),
        )
    }
}

fn pct(value: Decimal) -> Result<Decimal> {
    value
        .checked_mul(Decimal::ONE_HUNDRED)
        .map(|d| d.round_dp(8).normalize())
        .ok_or_else(invalid)
}

fn demo(account: &str, period: &str) -> Value {
    let (dates, returns, navs, baseline, initial) = if period == "1D" {
        (
            json!(["20260514"]),
            json!(["0.01010101"]),
            json!([100000]),
            "20260513",
            99000,
        )
    } else {
        (
            json!(["20260511", "20260512", "20260513", "20260514"]),
            json!(["0.01", "0.02", "-0.01", "0"]),
            json!([101000, 102000, 99000, 100000]),
            "20260508",
            100000,
        )
    };
    json!({"rc":0,"pm":"TWR","included":[account],
        "cps":{"freq":"D","dates":dates,"data":[{"id":account,"baseCurrency":"USD","returns":returns}]},
        "nav":{"dates":dates,"data":[{"id":account,"baseCurrency":"USD","startNAV":{"date":baseline,"val":initial},"navs":navs}]}})
}

pub(super) async fn report(
    backend: &dyn IbkrBackend,
    source: ReportSource<'_>,
    account: &AccountId,
    args: &Value,
    risk: bool,
) -> Result<Value> {
    let period = args["period"].as_str().unwrap_or("1M");
    if !periods(risk).any(|allowed| allowed == period) {
        return Err(unavailable());
    }
    let data = if let ReportSource::ClientPortal(client) = source {
        client
            .post_json(
                &["pa", "performance"],
                &json!({"acctIds":[account.as_str()],"period":period}),
            )
            .await?
    } else {
        demo(account.as_str(), period)
    };
    let series = Series::parse(&data, account.as_str())?;
    let mut report = series.summary()?;
    report["requested_period"] = json!(period);
    report["sample_window"] = json!(matches!(source, ReportSource::Demo));
    if risk {
        report["risk"] = series.risk()?;
    } else {
        if args["include_series"] == true {
            report["series"] = json!(
                series
                    .dates
                    .iter()
                    .zip(&series.returns)
                    .map(|(day, r)| Ok(json!({"date":day.to_string(),"return_pct":pct(*r)?})))
                    .collect::<Result<Vec<_>>>()?
            );
        }
        if let Some(contract) = args["benchmark_contract_id"].as_str() {
            report["benchmark"] = series.benchmark(backend, contract, period).await?;
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
