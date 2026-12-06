/// Parse the single byte range used by the managed native media protocol.
/// No range means a normal request; multiple and unsatisfiable ranges fail.
pub fn parse_range(value: Option<&str>, total: u64) -> Result<Option<(u64, Option<u64>)>, ()> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes = value.strip_prefix("bytes=").ok_or(())?;
    if bytes.contains(',') {
        return Err(());
    }
    let (start, end) = bytes.split_once('-').ok_or(())?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 || total == 0 {
            return Err(());
        }
        return Ok(Some((
            total.saturating_sub(suffix.min(total)),
            Some(total - 1),
        )));
    }
    if !start.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    let start = start.parse::<u64>().map_err(|_| ())?;
    if start >= total {
        return Err(());
    }
    let end = if end.is_empty() {
        None
    } else if end.bytes().all(|byte| byte.is_ascii_digit()) {
        let end = end.parse::<u64>().map_err(|_| ())?;
        if end < start {
            return Err(());
        }
        Some(end.min(total - 1))
    } else {
        return Err(());
    };
    Ok(Some((start, end)))
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn preserves_managed_media_single_range_contract() {
        assert_eq!(parse_range(None, 20), Ok(None));
        assert_eq!(parse_range(Some("bytes=2-8"), 20), Ok(Some((2, Some(8)))));
        assert_eq!(parse_range(Some("bytes=9-"), 20), Ok(Some((9, None))));
        assert_eq!(parse_range(Some("bytes=-4"), 20), Ok(Some((16, Some(19)))));
        assert_eq!(parse_range(Some("bytes=-30"), 20), Ok(Some((0, Some(19)))));
        assert_eq!(parse_range(Some("bytes=4-30"), 20), Ok(Some((4, Some(19)))));
        for value in ["bytes=20-", "bytes=8-2", "bytes=1-2,4-5", "bytes=-0",
            "bytes=x-4", "bytes=4-x", "items=1-2", "bytes=18446744073709551616-"] {
            assert!(parse_range(Some(value), 20).is_err(), "{value}");
        }
        assert!(parse_range(Some("bytes=0-"), 0).is_err());
        assert!(parse_range(Some("bytes=-1"), 0).is_err());
    }
}
