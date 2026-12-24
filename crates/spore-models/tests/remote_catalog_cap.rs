//! The addition limit fills the process-wide store, so this test runs alone in
//! its own test binary.
use serde_json::json;
use spore_models::{
    catalog::{self, CatalogModel},
    http::Kind,
    remote::{self, Source},
};

fn model(index: usize) -> CatalogModel {
    let source = Source {
        id: "openai",
        routes: &[Kind::OpenAi],
    };
    let body = json!([{
        "id": format!("cap-{index}"),
        "name": "Cap model",
        "type": "chat",
        "provider": "openai",
        "api": "openai-responses",
        "contextWindow": 8192,
        "maxTokens": 1024,
    }]);
    remote::parse(&source, &serde_json::to_vec(&body).unwrap())
        .unwrap()
        .remove(0)
}

#[test]
fn additions_stop_at_the_process_limit_and_the_bundle_stays_intact() {
    let bundled = catalog::models().len();
    let added = catalog::extend((0..catalog::MAX_EXTRA + 10).map(model));
    assert_eq!(added, catalog::MAX_EXTRA);
    assert_eq!(catalog::extra().len(), catalog::MAX_EXTRA);
    assert_eq!(catalog::extend([model(catalog::MAX_EXTRA + 100)]), 0);
    assert!(catalog::find(Kind::OpenAi, "cap-0").is_some());
    assert!(catalog::find(Kind::OpenAi, &format!("cap-{}", catalog::MAX_EXTRA)).is_none());
    assert_eq!(catalog::models().len(), bundled);
    assert_eq!(catalog::all().len(), bundled + catalog::MAX_EXTRA);
}
