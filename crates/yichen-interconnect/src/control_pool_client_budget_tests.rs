use super::*;

#[test]
fn enclosing_deadline_only_shortens_original_pool_budget() {
    let now = Instant::now();
    let original = Duration::from_secs(15);
    assert_eq!(checkout_deadline(now, original, None).unwrap(), now + original);
    assert_eq!(checkout_deadline(now, original, Some(now + Duration::from_secs(30))).unwrap(), now + original);
    assert_eq!(checkout_deadline(now, original, Some(now + Duration::from_secs(2))).unwrap(), now + Duration::from_secs(2));
    assert!(matches!(checkout_deadline(now, original, Some(now)), Err(ControlPoolError::Connect(RemoteTransportErrorKind::ConnectTimedOut))));
}
