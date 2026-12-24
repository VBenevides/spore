// Live delegation smoke: two agents own separate sections of this test file.

mod agent_a {
    // BEGIN_AGENT_A
    #[test]
    fn agent_a_writes_its_own_section() {
        let source = include_str!("delegation_shared_file_smoke.rs");
        assert!(source.contains("// BEGIN_AGENT_A"));
        assert!(source.contains("// END_AGENT_A"));
        assert!(source.contains("// BEGIN_AGENT_B"));
        assert!(source.contains("// END_AGENT_B"));
        assert_eq!(2 + 3, 5);
    }
    // END_AGENT_A
}

mod agent_b {
    // BEGIN_AGENT_B
    #[test]
    fn agent_b_writes_its_own_section() {
        let source = include_str!("delegation_shared_file_smoke.rs");
        assert!(source.contains("// BEGIN_AGENT_A"));
        assert!(source.contains("// END_AGENT_A"));
        assert!(source.contains("// BEGIN_AGENT_B"));
        assert!(source.contains("// END_AGENT_B"));
        assert_eq!(3 * 4, 12);
    }
    // END_AGENT_B
}
