use super::*;

#[test]
fn plugin_and_provider_ids_keep_the_existing_strict_contract() {
    for id in [
        "",
        " ",
        " first",
        "first ",
        "first/second",
        "first:second",
        "first\nsecond",
        "first--second",
        "First",
    ] {
        assert!(validate_id(id, "plugin id").is_err(), "{id:?}");
        let definition: PluginModuleDefinition = serde_json::from_value(serde_json::json!({
            "providers":[{"id":id,"displayName":"Provider","providerType":"test","hasModels":true,"hasNotes":false}]
        })).unwrap();
        assert!(
            validate_definition("dev.example", &definition).is_err(),
            "{id:?}"
        );
    }
    for id in ["first", "second-a.b_c"] {
        assert!(validate_id(id, "plugin id").is_ok());
        let definition: PluginModuleDefinition = serde_json::from_value(serde_json::json!({
            "providers":[{"id":id,"displayName":"Provider","providerType":"test","hasModels":true,"hasNotes":false}]
        })).unwrap();
        validate_definition("dev.example", &definition).unwrap();
    }
}
