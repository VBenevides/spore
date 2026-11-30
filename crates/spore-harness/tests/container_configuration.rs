use spore_harness::config::Config;
#[test]
fn container_backends_require_explicit_local_images_and_preserve_defaults() {
    assert_eq!(Config::default().backend, "bubblewrap");
    assert!(Config::default().container_image.is_none());
    for backend in ["docker", "podman"] {
        let mut config = Config {
            backend: backend.into(),
            ..Default::default()
        };
        assert!(config.validate().is_err());
        config.container_image = Some("local/runtime:reviewed".into());
        config.validate().unwrap();
        let restored: Config =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(restored.backend, backend);
        assert_eq!(restored.container_image, config.container_image);
        config.container_image = Some("image; unexpected-command".into());
        assert!(config.validate().is_err());
    }
}
