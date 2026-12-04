use std::sync::{Arc, Mutex};

use crate::store::Store;

use super::super::test_support::{create_test_model, CancellationProvider, TestProvider};
use super::super::{AccessToken, AccessTokenSource, ControlService};

#[tokio::test]
async fn connectivity_test_uses_the_configured_llm_provider() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("control.db").display()
    ))
    .await
    .unwrap();
    let invocation = Arc::new(Mutex::new(None));
    let model = create_test_model(&store).await;
    let plugin_runtime =
        crate::plugin::PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = crate::plugin::PluginRegistry::at(
        store.clone(),
        plugin_runtime.clone(),
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let clients = crate::network::NetworkClients::new(store.clone());
    let service = ControlService::at(
        store,
        Arc::new(TestProvider {
            invocation: invocation.clone(),
        }),
        plugin_runtime,
        plugins,
        clients,
        AccessToken::new("test".into(), AccessTokenSource::Generated),
        directory.path().to_path_buf(),
    );

    let result = service
        .test_model(&model.model_hash, "test-id")
        .await
        .unwrap();

    assert_eq!(result.output, "OK");
    assert!(result.first_valid_response_ms.is_some());
    assert_eq!(result.output_tokens, 2);
    assert!(!result.tokens_estimated);
    assert!(result.tokens_per_second > 0.0);
    let invocation = invocation.lock().unwrap().clone().unwrap();
    assert_eq!(invocation.request.model.model_id, model.model_hash);
    assert!(invocation.request.model.reasoning.enabled);
    assert_eq!(
        invocation.request.model.reasoning.effort.as_deref(),
        Some("medium")
    );
    assert!(invocation.request.prompt.tools.is_empty());
    assert_eq!(invocation.request.history.len(), 1);
    assert!(matches!(
        &invocation.request.history[0].content,
        crate::model::ProjectedContent::Parts(parts)
            if matches!(&parts[..], [crate::model::ContentPart::Text { text }] if text == "Output the numbers 1 through 120 separated by a single space. No commas, no newlines, no explanation.")
    ));
}

#[tokio::test]
async fn connectivity_test_can_be_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("cancel.db").display()
    ))
    .await
    .unwrap();
    let model = create_test_model(&store).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let plugin_runtime =
        crate::plugin::PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = crate::plugin::PluginRegistry::at(
        store.clone(),
        plugin_runtime.clone(),
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let clients = crate::network::NetworkClients::new(store.clone());
    let service = ControlService::at(
        store,
        Arc::new(CancellationProvider {
            started: started.clone(),
        }),
        plugin_runtime,
        plugins,
        clients,
        AccessToken::new("test".into(), AccessTokenSource::Generated),
        directory.path().to_path_buf(),
    );
    let running_service = service.clone();
    let model_hash = model.model_hash.clone();
    let task =
        tokio::spawn(async move { running_service.test_model(&model_hash, "cancel-test").await });

    started.notified().await;
    service.cancel_model_test("cancel-test");

    assert!(matches!(task.await.unwrap(), Err(crate::Error::Cancelled)));
    assert!(!service
        .model_tests
        .lock()
        .unwrap()
        .contains_key("cancel-test"));
}
