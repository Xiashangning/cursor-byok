use super::*;
use std::time::Duration;

#[test]
fn absolute_header_deadline_survives_request_rebuild_without_budget_reset() {
    let started = tokio::time::Instant::now() - Duration::from_millis(400);
    let mut request = Request::post("/official")
        .header("connect-timeout-ms", "500")
        .body(Body::empty())
        .unwrap();
    let deadline = request_deadline(request.headers(), started).unwrap();
    request
        .extensions_mut()
        .insert(HeaderDeadline(Ok(deadline)));
    let (parts, _) = request.into_parts();
    let rebuilt = Request::from_parts(parts, Body::from("buffered"));
    assert_eq!(
        header_deadline(&rebuilt.into_parts().0).unwrap(),
        started + Duration::from_millis(500)
    );
}

#[test]
fn header_budget_reuses_idle_bound_and_clamps_larger_connect_budget() {
    let started = tokio::time::Instant::now();
    let request = Request::new(Body::empty());
    let bound = std::time::Duration::from_secs(30);
    assert_eq!(
        request_deadline(request.headers(), started).unwrap(),
        started + bound
    );
    let request = Request::post("/official")
        .header("connect-timeout-ms", "9999999999")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        request_deadline(request.headers(), started).unwrap(),
        started + bound
    );
}

#[test]
fn invalid_connect_deadlines_are_explicit_errors() {
    for value in ["", "0", "-1", "1.0", "10000000000", " 2", "oops"] {
        let mut request = Request::post("/official")
            .header("connect-timeout-ms", value)
            .body(Body::empty())
            .unwrap();
        capture_request_deadline(&mut request);
        assert!(
            matches!(
                header_deadline(&request.into_parts().0),
                Err(crate::Error::Protocol(_))
            ),
            "{value}"
        );
    }
}
