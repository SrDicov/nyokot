use nyokot::umf::{create_envelope, validate_envelope, EnvelopeParams};

fn params(platform: &str, channel: &str) -> EnvelopeParams {
    EnvelopeParams {
        platform: platform.into(),
        channel_id: channel.into(),
        user_id: "u1".into(),
        username: "nick".into(),
        avatar: None,
        kind: "pr".into(),
        title: Some("T".into()),
        text: "hello".into(),
        url: None,
        color: None,
    }
}

#[test]
fn envelope_defaults_mirror_chatry() {
    let e = create_envelope(params("Discord", "chan1")).unwrap();
    // platform lowercased, trace starts with origin
    assert_eq!(e.head.source.platform, "discord");
    assert_eq!(e.head.trace_path, vec!["discord".to_string()]);
    assert!(!e.head.id.is_empty());
    assert!(validate_envelope(&e));
}

#[test]
fn envelope_rejects_empty_platform_or_channel() {
    assert!(create_envelope(params("", "c")).is_err());
    assert!(create_envelope(params("discord", "")).is_err());
}

#[test]
fn envelope_timestamp_is_current_ms() {
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let e = create_envelope(params("discord", "chan1")).unwrap();
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(e.head.timestamp >= before && e.head.timestamp <= after);
    assert_eq!(e.head.timestamp, e.head.source.timestamp);
    assert_eq!(e.head.id, e.head.correlation_id);
    assert_eq!(e.head.source.id, e.head.id);
}

#[test]
fn envelope_ids_are_unique() {
    let a = create_envelope(params("discord", "chan1")).unwrap();
    let b = create_envelope(params("discord", "chan1")).unwrap();
    assert_ne!(a.head.id, b.head.id);
    assert!(!a.head.id.is_empty());
}

#[test]
fn validate_envelope_rejects_each_empty_field() {
    let base = create_envelope(params("discord", "chan1")).unwrap();
    let mut e = base.clone();
    e.head.id.clear();
    assert!(!validate_envelope(&e));
    let mut e = base.clone();
    e.head.source.platform.clear();
    assert!(!validate_envelope(&e));
    let mut e = base.clone();
    e.head.source.channel_id.clear();
    assert!(!validate_envelope(&e));
    let mut e = base;
    e.head.trace_path.clear();
    assert!(!validate_envelope(&e));
}
