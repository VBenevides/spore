use spore_agent::{FeatureModule, Tool};
use spore_models::{Message, ModelInfo, Provider};
use spore_policy::{ExecutionBackend, ExecutionEnvironment, ExecutionProfile};

#[test]
fn public_contracts_are_object_safe_and_thread_safe() {
    fn shared<T: Send + Sync + ?Sized>() {}
    shared::<dyn Provider>();
    shared::<dyn Tool>();
    shared::<dyn FeatureModule>();
    shared::<dyn ExecutionBackend>();
    shared::<dyn ExecutionEnvironment>();
    let message = Message::user("inspect the project");
    assert_eq!(message.role, "user");
    assert_eq!(message.text, "inspect the project");
    let model = ModelInfo::default();
    assert!(model.context_tokens > model.output_tokens);
    let profile = ExecutionProfile::default();
    assert!(!profile.network);
}
