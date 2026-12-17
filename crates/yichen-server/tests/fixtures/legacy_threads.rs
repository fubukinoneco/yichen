use serde_json::Value;

pub fn assert_session_upgrade(before: &str, after: &str) {
    // Migration 36 preserves existing direct pairs as the default conversation.
    let mut expected: Vec<Value> = serde_json::from_str(before).unwrap();
    assert!(!expected.is_empty());
    for thread in &mut expected {
        let old = thread
            .as_object_mut()
            .unwrap()
            .insert("is_default_direct_pair".into(), Value::Bool(true));
        assert!(old.is_none(), "expected a pre-session thread");
    }
    assert_eq!(serde_json::from_str::<Vec<Value>>(after).unwrap(), expected);
}
