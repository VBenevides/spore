use serde_json::json;
use spore_models::Usage;

#[test]
fn legacy_usage_without_cache_fields_defaults_to_zero() {
    let usage: Usage =
        serde_json::from_value(json!({"input_tokens": 12, "output_tokens": 3})).unwrap();
    assert_eq!(usage.input_tokens, 12);
    assert_eq!(usage.output_tokens, 3);
    assert_eq!(usage.cache_read_tokens, 0);
    assert_eq!(usage.cache_write_tokens, 0);
}

#[test]
fn usage_round_trips_cache_read_and_write_tokens() {
    let usage = Usage {
        input_tokens: 10,
        output_tokens: 2,
        cache_read_tokens: 7,
        cache_write_tokens: 5,
    };
    let encoded = serde_json::to_value(&usage).unwrap();
    assert_eq!(
        encoded,
        json!({
            "input_tokens": 10,
            "output_tokens": 2,
            "cache_read_tokens": 7,
            "cache_write_tokens": 5
        })
    );
    assert_eq!(
        serde_json::from_value::<Usage>(encoded)
            .unwrap()
            .output_tokens,
        2
    );
}
