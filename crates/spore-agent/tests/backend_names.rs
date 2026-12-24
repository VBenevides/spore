use serde_json::json;
use spore_agent::native::{Composition, PARTS, Source};

#[test]
fn backend_names_and_legacy_aliases_serialize_canonically() {
    for (name, source, canonical) in [
        ("spore-regular", Source::Spore, "spore-regular"),
        ("spore-native", Source::Spore, "spore-regular"),
        ("spore-slim", Source::Pi, "spore-slim"),
        ("pi-rewrite", Source::Pi, "spore-slim"),
        ("pi-native", Source::Pi, "spore-slim"),
    ] {
        assert_eq!(Source::parse(name).unwrap(), source);
        let mut input = json!({"preset":name});
        for part in PARTS {
            input[part] = json!(name);
        }
        let composition: Composition = serde_json::from_value(input).unwrap();
        let saved = serde_json::to_value(&composition).unwrap();
        let resolved = composition.resolved();
        assert_eq!(saved["preset"], canonical);
        assert_eq!(resolved["preset"], canonical);
        for part in PARTS {
            assert_eq!(composition.source(part), source);
            assert_eq!(saved[part], canonical);
            assert_eq!(resolved[part], canonical);
        }
    }
    assert_eq!(
        serde_json::to_value(Source::default()).unwrap(),
        "spore-regular"
    );
    for invalid in ["", "pi", "Spore-slim", "spore-slim ", "spore-regular "] {
        assert!(Source::parse(invalid).is_err());
        assert!(serde_json::from_value::<Source>(json!(invalid)).is_err());
    }
}
