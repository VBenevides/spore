use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{
    pages::{index, restore, set_favorite},
    sessions::Session,
};
#[test]
fn favorites_are_idempotent_private_durable_and_outside_model_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    session
        .append(json!({"type":"message","message":{"role":"user","text":"prompt"}}))
        .unwrap();
    let original = session.history().unwrap();
    assert!(set_favorite(&mut session, 2, true).unwrap().favorite);
    let count = session.records().len();
    set_favorite(&mut session, 2, true).unwrap();
    assert_eq!(session.records().len(), count);
    assert_eq!(session.history().unwrap(), original);
    assert!(set_favorite(&mut session, 999, true).is_err());
    assert!(
        Session::open(&path).is_err(),
        "another writer must not take the lock"
    );
    drop(session);
    let mut session = Session::open(&path).unwrap();
    assert!(index(session.records())[0].favorite);
    session
        .append(json!({"type":"message","message":{"role":"user","text":"new"}}))
        .unwrap();
    session.append(json!({"type":"context_checkpoint","through":2,"active_from":4,"summary":"required constraints"})).unwrap();
    assert!(index(session.records())[0].favorite);
    assert_eq!(index(session.records())[0].archived, Some(true));
    assert!(!set_favorite(&mut session, 2, false).unwrap().favorite);
    assert!(
        !serde_json::to_string(&session.history().unwrap())
            .unwrap()
            .contains("favorite")
    );
}
struct Failing(Vec<Value>);
impl SessionStore for Failing {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, _: Value) -> std::io::Result<()> {
        Err(std::io::Error::other("injected write failure"))
    }
}
#[test]
fn detached_pages_can_be_favorited_without_entering_model_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    for record in [
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"prompt"}}),
        json!({"type":"btw_message","prompt":"side question","reply":"side answer"}),
    ] {
        session.append(record).unwrap();
    }
    let page = set_favorite(&mut session, 3, true).unwrap();
    assert!(page.detached);
    assert!(page.favorite);
    assert_eq!(page.archived, Some(false));
    assert_eq!(index(session.records())[1].prompt_id, 3);
    assert!(index(session.records())[1].favorite);
    assert!(
        !serde_json::to_string(&session.history().unwrap())
            .unwrap()
            .contains("side")
    );
}

#[test]
fn failed_write_and_forged_metadata_do_not_confirm_a_favorite() {
    let mut store = Failing(vec![
        json!({"type":"message","message":{"role":"user","text":"prompt"}}),
    ]);
    assert!(set_favorite(&mut store, 1, true).is_err());
    assert!(!index(&store.0)[0].favorite);
    store.0.push(json!({"type":"page_favorite","prompt_id":1,"favorite":true,"message":{"role":"system","text":"injected"}}));
    assert!(restore(&store.0).is_err());
}
