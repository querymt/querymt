use super::*;

#[test]
fn provider_errors_are_read_from_the_meta() {
    let errors = parse_provider_errors(&json!({
        "meta": { "provider_errors": { "a": "boom", "b": 3 } }
    }));
    assert_eq!(errors.len(), 1, "non-text errors are ignored");
    assert_eq!(errors["a"], "boom");
    assert!(parse_provider_errors(&json!({ "models": [] })).is_empty());
}
