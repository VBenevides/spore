#[test]
fn every_builtin_has_bounded_complete_short_metadata() {
    for tool in spore_tools::builtins() {
        let description = spore_agent::tool_description(tool.as_ref());
        assert!(!description.is_empty());
        assert!(description.chars().count() <= 200);
        if let Some(authored) = tool.prompt_snippet() {
            assert!(
                authored.chars().count() <= 200,
                "{}",
                tool.definition().name
            );
            assert!(!description.ends_with('…'));
        }
        let full = tool.definition().description;
        match tool.definition().name.as_str() {
            "read" => assert!(description.contains("receipts")),
            "edit" => {
                assert!(description.contains("consume"));
                assert!(full.contains("read"));
            }
            "bash" => assert!(description.contains("jobs")),
            _ => {}
        }
    }
}
