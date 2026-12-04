use super::*;

fn config(listen: &str, use_persisted_ports: bool) -> Config {
    Config {
        listen_addr: listen.parse().unwrap(),
        database_url: "sqlite::memory:".into(),
        provider_request_timeout: DEFAULT_PROVIDER_REQUEST_TIMEOUT,
        provider_stream_idle_timeout: DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
        console: None,
        use_persisted_ports,
        access_token: None,
        app_version: "test".into(),
    }
}

#[test]
fn explicit_listen_address_disables_persisted_service_ports() {
    let (address, persisted) = listen_configuration(Some(OsStr::new("0.0.0.0:4100"))).unwrap();
    assert_eq!(address, "0.0.0.0:4100".parse::<SocketAddr>().unwrap());
    assert!(!persisted);
}

#[test]
fn standalone_default_owns_the_saved_service_port() {
    let (address, persisted) = listen_configuration(None).unwrap();
    assert_eq!(address, DEFAULT_LISTEN_ADDR.parse::<SocketAddr>().unwrap());
    assert!(persisted);
}

#[test]
fn invalid_explicit_listen_address_is_a_configuration_error() {
    for value in ["not-an-address", "127.0.0.1"] {
        let error = listen_configuration(Some(OsStr::new(value))).unwrap_err();
        assert!(
            error.to_string().contains("invalid CURSOR_LISTEN_ADDR"),
            "{error}"
        );
    }
}

#[test]
fn explicit_zero_port_is_rejected_and_the_default_stays_fixed() {
    let error = listen_configuration(Some(OsStr::new("127.0.0.1:0"))).unwrap_err();
    assert!(error.to_string().contains("port 0"), "{error}");

    // No environment still uses the saved port with a real default; only a
    // config that explicitly asks for port 0 (the desktop) lets the OS choose.
    // There is no random-port fallback on bind.
    let (address, persisted) = listen_configuration(None).unwrap();
    assert_eq!(address.port(), 3000);
    assert!(persisted);
}

#[test]
fn fixed_service_port_is_only_reported_for_an_explicit_listen_address() {
    assert_eq!(
        config("127.0.0.1:4100", false).fixed_service_port(),
        Some(4100)
    );
    assert_eq!(config("127.0.0.1:3000", true).fixed_service_port(), None);
    assert_eq!(config("127.0.0.1:0", true).fixed_service_port(), None);
}

#[test]
fn persisted_service_port_replaces_the_default_only_when_owned_and_nonzero() {
    let mut desktop = config("127.0.0.1:0", true);
    assert_eq!(desktop.listen_addr, "127.0.0.1:0".parse().unwrap());

    desktop.apply_persisted_service_port(0);
    assert_eq!(desktop.listen_addr.port(), 0, "first run keeps its default");

    desktop.apply_persisted_service_port(4321);
    assert_eq!(desktop.listen_addr.port(), 4321);

    let mut explicit = config("127.0.0.1:4100", false);
    explicit.apply_persisted_service_port(4321);
    assert_eq!(explicit.listen_addr.port(), 4100);
}

#[test]
fn saved_port_bind_error_names_the_port_and_the_setting_to_change() {
    let message = config("127.0.0.1:4100", true)
        .service_bind_error("Address already in use")
        .to_string();
    assert!(message.contains("4100"), "{message}");
    assert!(message.contains("127.0.0.1:4100"), "{message}");
    assert!(message.contains("/settings/ports"), "{message}");
    assert!(message.contains("service_port"), "{message}");
    assert!(message.contains("CURSOR_LISTEN_ADDR"), "{message}");
    assert!(message.contains("does not fall back"), "{message}");
}

#[test]
fn fixed_port_bind_error_names_the_environment_only() {
    let message = config("127.0.0.1:4100", false)
        .service_bind_error("Address already in use")
        .to_string();
    assert!(message.contains("4100"), "{message}");
    assert!(message.contains("CURSOR_LISTEN_ADDR"), "{message}");
    assert!(!message.contains("/settings/ports"), "{message}");
    assert!(message.contains("does not fall back"), "{message}");
}

#[test]
fn os_assigned_port_bind_error_does_not_report_a_configured_conflict() {
    let message = config("127.0.0.1:0", true)
        .service_bind_error("Permission denied")
        .to_string();
    assert!(message.contains("127.0.0.1:0"), "{message}");
    assert!(!message.contains("service port"), "{message}");
    assert!(!message.contains("/settings/ports"), "{message}");
}
