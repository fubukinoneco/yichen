use chrono::{DateTime, NaiveDate};
use chrono_tz::Tz;
use iso_currency::Currency;
use yichen_contracts::PlanningMoney;

use crate::{PlanningError, PlanningErrorKind};

pub(crate) fn currency_exponent(code: &str) -> Result<u32, PlanningError> {
    Currency::from_code(code)
        .and_then(Currency::exponent)
        .map(u32::from)
        .filter(|value| *value <= 4)
        .ok_or_else(|| PlanningError::invalid("currency"))
}

pub(crate) fn scaled_amount(
    amount: &str,
    exponent: u32,
    positive: bool,
) -> Result<i128, PlanningError> {
    let (negative, amount) = amount
        .strip_prefix('-')
        .map_or((false, amount), |value| (true, value));
    let (whole, fraction) = amount.split_once('.').map_or((amount, ""), |value| value);
    if whole.is_empty()
        || !whole.bytes().all(|value| value.is_ascii_digit())
        || !fraction.bytes().all(|value| value.is_ascii_digit())
        || fraction.len() > 4
        || (amount.contains('.') && fraction.is_empty())
    {
        return Err(PlanningError::invalid("amount"));
    }
    let significant_fraction = fraction.trim_end_matches('0');
    if significant_fraction.len() > exponent as usize {
        return Err(PlanningError::invalid("amount"));
    }
    let whole: i128 = whole
        .parse()
        .map_err(|_| PlanningError::invalid("amount"))?;
    let fraction: i128 = if significant_fraction.is_empty() {
        0
    } else {
        significant_fraction
            .parse()
            .map_err(|_| PlanningError::invalid("amount"))?
    };
    let scaled = whole
        .checked_mul(10_i128.pow(exponent))
        .and_then(|value| {
            value.checked_add(fraction * 10_i128.pow(exponent - significant_fraction.len() as u32))
        })
        .ok_or_else(|| PlanningError::invalid("amount"))?;
    let scaled = if negative { -scaled } else { scaled };
    if positive && scaled <= 0 {
        return Err(PlanningError::invalid("amount"));
    }
    Ok(scaled)
}

pub(crate) fn formatted_amount(value: i128, exponent: u32) -> String {
    let negative = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    if exponent == 0 {
        return format!("{negative}{magnitude}");
    }
    let factor = 10_u128.pow(exponent);
    format!(
        "{negative}{}.{:0width$}",
        magnitude / factor,
        magnitude % factor,
        width = exponent as usize
    )
}

pub(crate) fn money(value: &PlanningMoney) -> Result<PlanningMoney, PlanningError> {
    value.validate()?;
    let exponent = currency_exponent(&value.currency)?;
    let scaled = scaled_amount(&value.amount, exponent, true)?;
    Ok(PlanningMoney {
        currency: value.currency.clone(),
        amount: formatted_amount(scaled, exponent),
    })
}

pub(crate) fn manual_conversion(
    value: &Option<PlanningMoney>,
) -> Result<Option<PlanningMoney>, PlanningError> {
    value.as_ref().map(money).transpose()
}

pub(crate) fn effective_money<'a>(
    original: &'a PlanningMoney,
    conversion: &'a Option<PlanningMoney>,
) -> &'a PlanningMoney {
    conversion.as_ref().unwrap_or(original)
}

pub(crate) fn valid_date(field: &'static str, value: &str) -> Result<String, PlanningError> {
    let parsed =
        NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| PlanningError::invalid(field))?;
    if parsed.format("%Y-%m-%d").to_string() != value {
        return Err(PlanningError::invalid(field));
    }
    Ok(value.into())
}

pub(crate) fn record_date(
    now: u64,
    provided: Option<&str>,
    zone: &str,
) -> Result<String, PlanningError> {
    let zone: Tz = zone
        .parse()
        .map_err(|_| PlanningError::invalid("time_zone"))?;
    if let Some(provided) = provided {
        return valid_date("date", provided);
    }
    DateTime::from_timestamp_millis(
        i64::try_from(now).map_err(|_| PlanningError::invalid("now_unix_ms"))?,
    )
    .map(|value| {
        value
            .with_timezone(&zone)
            .date_naive()
            .format("%Y-%m-%d")
            .to_string()
    })
    .ok_or_else(|| PlanningError::new(PlanningErrorKind::InvalidRequest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currencies_preserve_iso_precision_and_reject_silent_rounding() {
        for (code, raw, canonical) in [
            ("CNY", "1.2", "1.20"),
            ("JPY", "10.0000", "10"),
            ("BHD", "1.001", "1.001"),
            ("CLF", "2.0001", "2.0001"),
        ] {
            assert_eq!(
                money(&PlanningMoney {
                    currency: code.into(),
                    amount: raw.into()
                })
                .expect("money")
                .amount,
                canonical
            );
        }
        for (code, raw) in [
            ("JPY", "1.1"),
            ("CNY", "0.001"),
            ("BHD", "1.0001"),
            ("XXX", "1"),
        ] {
            assert!(
                money(&PlanningMoney {
                    currency: code.into(),
                    amount: raw.into()
                })
                .is_err()
            );
        }
        assert_eq!(
            scaled_amount("9007199254740993.01", 2, true).expect("exact"),
            900719925474099301
        );
    }

    #[test]
    fn only_explicit_manual_conversion_changes_effective_money() {
        let original = money(&PlanningMoney {
            currency: "USD".into(),
            amount: "2".into(),
        })
        .expect("original");
        assert_eq!(effective_money(&original, &None), &original);
        let converted = Some(
            money(&PlanningMoney {
                currency: "CNY".into(),
                amount: "14.33".into(),
            })
            .expect("explicit"),
        );
        assert_eq!(effective_money(&original, &converted).amount, "14.33");
        assert_eq!(original.currency, "USD");
        assert_eq!(formatted_amount(-123, 2), "-1.23");
    }

    #[test]
    fn today_uses_runtime_zone_not_utc_and_bad_dates_fail() {
        let now = DateTime::parse_from_rfc3339("2026-10-01T23:00:00Z")
            .expect("time")
            .timestamp_millis() as u64;
        assert_eq!(
            record_date(now, None, "Asia/Hong_Kong").expect("local"),
            "2026-10-02"
        );
        assert!(record_date(now, Some("2026-02-30"), "UTC").is_err());
        assert!(record_date(now, None, "Not/AZone").is_err());
    }
}
