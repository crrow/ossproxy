use std::time::{Duration, SystemTime};

use ossproxy_core::SigningCredentials;

#[test]
fn temporary_credentials_enforce_a_request_validity_guard() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let credentials = SigningCredentials::temporary(
        "temporary-access-key",
        "temporary-secret",
        "temporary-session-token",
        now + Duration::from_mins(1),
        "generation-42",
    )
    .expect("valid temporary credentials");

    assert!(credentials.is_usable_at(now, Duration::from_secs(59)));
    assert!(!credentials.is_usable_at(now, Duration::from_mins(1)));
    assert_eq!(credentials.generation(), "generation-42");

    let debug = format!("{credentials:?}");
    assert!(!debug.contains("temporary-access-key"));
    assert!(!debug.contains("temporary-secret"));
    assert!(!debug.contains("temporary-session-token"));
}
