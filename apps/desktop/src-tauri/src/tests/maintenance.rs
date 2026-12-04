use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
};
use cursor_server::store::{StorageResetResult, StorageResetStatus};
use tower::ServiceExt;

use super::*;

fn api(
    calls: Arc<AtomicUsize>,
    result: Arc<Mutex<Option<StorageResetResult>>>,
    fail: bool,
) -> StorageResetApi {
    StorageResetApi::new(
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            let failed = fail;
            Box::pin(async move {
                if failed {
                    Err("scripted reset failure".to_owned())
                } else {
                    Ok(())
                }
            })
        },
        move || result.lock().unwrap().take(),
    )
}

fn post_reset(body: &str, peer: &str, host: &str, origin: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/__byok-api__/api/desktop/storage-reset")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin);
    }
    let mut request = builder.body(Body::from(body.to_owned())).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
    request
}

fn get_result(peer: &str, host: &str) -> Request<Body> {
    let mut request = Request::builder()
        .method("GET")
        .uri("/__byok-api__/api/desktop/storage-reset/result")
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
    request
}

async fn json(response: axum::response::Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

#[test]
fn maintenance_arguments_select_reset_and_preserve_relaunch_arguments() {
    let command = parse_command([
        OsString::from("cursor-byok"),
        OsString::from("--storage-reset"),
        OsString::from("/data/cursor-byok.db"),
        OsString::from("--autostart"),
    ])
    .unwrap()
    .expect("maintenance mode");
    assert_eq!(command.database, PathBuf::from("/data/cursor-byok.db"));
    assert_eq!(command.relaunch_args, vec![OsString::from("--autostart")]);

    assert!(parse_command([
        OsString::from("cursor-byok"),
        OsString::from("--storage-reset"),
    ])
    .unwrap_err()
    .contains("requires a database path"));
    assert!(parse_command([OsString::from("cursor-byok")])
        .unwrap()
        .is_none());
    assert!(parse_command([
        OsString::from("cursor-byok"),
        OsString::from("--autostart"),
        OsString::from("--storage-reset"),
        OsString::from("/data/cursor-byok.db"),
    ])
    .unwrap()
    .is_none());
}

#[test]
fn maintenance_database_must_be_an_existing_direct_child_of_the_instance_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let database = root.join("cursor-byok.db");
    std::fs::write(&database, b"db").unwrap();
    assert_eq!(
        validate_database_in_root(&database, &root).unwrap(),
        database
    );

    let nested = root.join("nested/cursor-byok.db");
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::write(&nested, b"db").unwrap();
    let error = validate_database_in_root(&nested, &root).unwrap_err();
    assert!(error.contains("direct child"), "{error}");

    let outside = tempfile::tempdir().unwrap();
    let outside_database = outside.path().join("cursor-byok.db");
    std::fs::write(&outside_database, b"db").unwrap();
    let error = validate_database_in_root(&outside_database, &root).unwrap_err();
    assert!(error.contains("direct child"), "{error}");

    let link = root.join("linked.db");
    std::os::unix::fs::symlink(&database, &link).unwrap();
    let error = validate_database_in_root(&link, &root).unwrap_err();
    assert!(error.contains("symbolic link"), "{error}");

    let error = validate_database_in_root(Path::new(":memory:"), &root).unwrap_err();
    assert!(error.contains("in-memory"), "{error}");
}

#[tokio::test]
async fn storage_reset_requires_confirmation_and_rejects_a_duplicate_request() {
    let calls = Arc::new(AtomicUsize::new(0));
    let result = Arc::new(Mutex::new(None));
    let router = storage_reset_router(api(calls.clone(), result, false));

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":false}"#,
            "127.0.0.1:5000",
            "127.0.0.1:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "127.0.0.1:5000",
            "127.0.0.1:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "127.0.0.1:5000",
            "127.0.0.1:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_request_releases_the_duplicate_gate() {
    let calls = Arc::new(AtomicUsize::new(0));
    let result = Arc::new(Mutex::new(None));
    let router = storage_reset_router(api(calls.clone(), result, true));

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "127.0.0.1:5000",
            "127.0.0.1:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "127.0.0.1:5000",
            "127.0.0.1:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn remote_peers_and_untrusted_authorities_are_rejected_before_the_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let result = Arc::new(Mutex::new(None));
    let router = storage_reset_router(api(calls.clone(), result, false));

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "203.0.113.9:5000",
            "203.0.113.9:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = router
        .clone()
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "127.0.0.1:5000",
            "evil.example:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = router
        .oneshot(post_reset(
            r#"{"confirm":true}"#,
            "127.0.0.1:5000",
            "127.0.0.1:4000",
            Some("http://evil.example"),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_result_endpoint_consumes_the_value_once_and_returns_null_afterwards() {
    let value = StorageResetResult {
        status: StorageResetStatus::Succeeded,
        message: None,
        freed_bytes: 42,
    };
    let result = Arc::new(Mutex::new(Some(value)));
    let router = storage_reset_router(api(Arc::new(AtomicUsize::new(0)), result, false));

    let response = router
        .clone()
        .oneshot(get_result("127.0.0.1:5000", "127.0.0.1:4000"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json(response).await;
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["freed_bytes"], 42);

    let response = router
        .oneshot(get_result("127.0.0.1:5000", "127.0.0.1:4000"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json(response).await, serde_json::Value::Null);
}

#[test]
fn the_child_waits_for_the_parent_before_running_the_reset() {
    let order = RefCell::new(Vec::new());
    let run = run_child_steps(
        ParentOutcome::ExitedSuccessfully,
        || {
            order.borrow_mut().push("reset");
            Ok(())
        },
        || {
            order.borrow_mut().push("relaunch");
            Ok(())
        },
    );
    assert_eq!(*order.borrow(), vec!["reset", "relaunch"]);
    assert_eq!(run.reset.unwrap(), Ok(()));
    assert_eq!(run.relaunch.unwrap(), Ok(()));
}

#[test]
fn a_failed_parent_shutdown_never_runs_the_reset_but_restarts_the_app() {
    let order = RefCell::new(Vec::new());
    let run = run_child_steps(
        ParentOutcome::ExitedWithFailure,
        || {
            order.borrow_mut().push("reset");
            Ok(())
        },
        || {
            order.borrow_mut().push("relaunch");
            Ok(())
        },
    );
    assert_eq!(*order.borrow(), vec!["relaunch"]);
    assert!(run.reset.is_none());
    assert_eq!(run.relaunch.unwrap(), Ok(()));
}

#[test]
fn a_still_running_parent_neither_deletes_nor_relaunches() {
    let order = RefCell::new(Vec::new());
    let run = run_child_steps(
        ParentOutcome::StillRunning,
        || {
            order.borrow_mut().push("reset");
            Ok(())
        },
        || {
            order.borrow_mut().push("relaunch");
            Ok(())
        },
    );
    assert!(order.borrow().is_empty());
    assert!(run.reset.is_none());
    assert!(run.relaunch.is_none());
}

#[test]
fn a_failed_cleanup_still_relaunches_and_reports_failure() {
    let order = RefCell::new(Vec::new());
    let run = run_child_steps(
        ParentOutcome::ExitedSuccessfully,
        || {
            order.borrow_mut().push("reset");
            Err("database reset failed".into())
        },
        || {
            order.borrow_mut().push("relaunch");
            Ok(())
        },
    );
    assert_eq!(*order.borrow(), vec!["reset", "relaunch"]);
    assert!(run.reset.unwrap().unwrap_err().contains("database reset"));
    assert_eq!(run.relaunch.unwrap(), Ok(()));
}

#[test]
fn parent_wait_reports_running_failure_and_success_with_bounded_polling() {
    let directory = tempfile::tempdir().unwrap();
    let marker_path = directory.path().join("handoff.ok");
    let running = wait_for_parent_with(
        &ParentHandoff {
            pid: 7,
            marker: marker_path.clone(),
        },
        Duration::from_millis(10),
        |_| true,
    );
    assert_eq!(running, ParentOutcome::StillRunning);

    let failed = wait_for_parent_with(
        &ParentHandoff {
            pid: 7,
            marker: marker_path.clone(),
        },
        Duration::from_millis(50),
        |_| false,
    );
    assert_eq!(failed, ParentOutcome::ExitedWithFailure);

    std::fs::write(&marker_path, b"ok").unwrap();
    let succeeded = wait_for_parent_with(
        &ParentHandoff {
            pid: 7,
            marker: marker_path,
        },
        Duration::from_millis(50),
        |_| false,
    );
    assert_eq!(succeeded, ParentOutcome::ExitedSuccessfully);
}

#[test]
fn a_successful_parent_shutdown_writes_the_handoff_and_failure_removes_it() {
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("handoff.ok");
    finish_handoff(&marker, false).unwrap();
    assert!(!marker.exists());
    finish_handoff(&marker, true).unwrap();
    assert!(marker.is_file());
    finish_handoff(&marker, false).unwrap();
    assert!(!marker.exists());
}

#[test]
fn the_result_slot_is_consumed_exactly_once() {
    let slot = ResultSlot::default();
    assert!(slot.take().is_none());
    slot.set(StorageResetResult {
        status: StorageResetStatus::Failed,
        message: Some("failed".into()),
        freed_bytes: 0,
    });
    let result = slot.take().unwrap();
    assert_eq!(result.status, StorageResetStatus::Failed);
    assert_eq!(result.message.as_deref(), Some("failed"));
    assert!(slot.take().is_none());
}
