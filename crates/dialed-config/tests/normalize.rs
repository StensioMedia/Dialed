use dialed_config::{Config, Mode};

#[test]
fn normalizing_modes_preserves_order_and_reuses_the_existing_buffer() {
    let mut config = Config {
        enabled_modes: vec![Mode::Frame, Mode::Zoom, Mode::Frame],
        last_mode: Mode::Volume,
        ..Config::default()
    };
    let original = config.enabled_modes.as_ptr();
    config.sanitize();
    assert_eq!(config.enabled_modes, [Mode::Frame, Mode::Zoom]);
    assert_eq!(config.last_mode, Mode::Frame);
    assert_eq!(config.enabled_modes.as_ptr(), original);
}
