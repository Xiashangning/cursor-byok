use super::*;
use prost::Message;

#[test]
fn literal_unpadded_wire_detail_decodes_without_synthesizing_the_payload() {
    // Protobuf ErrorDetails: error=BadModelName(5), details.title="X".
    // Synthetic literal bytes 08 05 12 03 0a 01 58; not an external capture.
    let payload = br#"{"error":{"code":"not_found","message":"Error","details":[{"type":"aiserver.v1.ErrorDetails","value":"CAUSAwoBWA"}]}}"#;
    let error = extract_end_stream(payload).unwrap();
    let detail = error.details[0]
        .decoded
        .as_ref()
        .expect("unpadded detail decodes");
    assert_eq!(detail.error, 5);
    assert!(is_model_not_found(&error));
    assert_eq!(detail.title.as_deref(), Some("X"));
}

fn end_stream(code: &str, details: Vec<(String, String)>) -> Vec<u8> {
    serde_json::json!({
        "error": {
            "code": code,
            "message": "msg",
            "details": details
                .into_iter()
                .map(|(type_name, value)| serde_json::json!({
                    "type": type_name,
                    "value": value,
                }))
                .collect::<Vec<_>>(),
        }
    })
    .to_string()
    .into_bytes()
}

fn error_details_value(error: i32, title: &str, detail: &str) -> String {
    let details = ai::ErrorDetails {
        error,
        details: Some(ai::CustomErrorDetails {
            title: title.into(),
            detail: detail.into(),
            is_retryable: Some(false),
            ..Default::default()
        }),
        is_expected: Some(true),
    };
    Base64Standard.encode(details.encode_to_vec())
}

#[test]
fn original_authentication_capture_decodes_through_production_error_parser() {
    // Existing capture: tests/integration/transport/connect_wire.rs,
    // cursor_error_details_subset_decodes_captured_wire_value. No re-encoding.
    let payload = br#"{"error":{"code":"unauthenticated","message":"Error","details":[{"type":"aiserver.v1.ErrorDetails","value":"CAISVQoUQXV0aGVudGljYXRpb24gZXJyb3ISMklmIHlvdSBhcmUgbG9nZ2VkIGluLCB0cnkgbG9nZ2luZyBvdXQgYW5kIGJhY2sgaW4uIABSBwoFbG9naW4YAQ"}]}}"#;
    let error = extract_end_stream(payload).unwrap();
    let detail = error.details[0].decoded.as_ref().unwrap();
    assert_eq!(detail.error, 2);
    assert_eq!(detail.title.as_deref(), Some("Authentication error"));
    assert_eq!(
        detail.detail.as_deref(),
        Some("If you are logged in, try logging out and back in.")
    );
    assert_eq!(detail.is_retryable, Some(false));
    assert_eq!(detail.is_expected, Some(true));
    assert!(!is_model_not_found(&error));
}

#[test]
fn authentication_error_is_extracted_and_not_model_not_found() {
    let payload = end_stream(
        "unauthenticated",
        vec![(
            "aiserver.v1.ErrorDetails".into(),
            error_details_value(
                2,
                "Authentication error",
                "If you are logged in, try logging out and back in.",
            ),
        )],
    );
    let error = extract_end_stream(&payload).unwrap();
    assert_eq!(error.code.as_deref(), Some("unauthenticated"));
    assert_eq!(error.message, "msg");
    assert_eq!(error.details.len(), 1);
    let decoded = error.details[0].decoded.as_ref().unwrap();
    assert_eq!(decoded.error, 2);
    assert_eq!(decoded.title.as_deref(), Some("Authentication error"));
    assert!(!is_model_not_found(&error));
}

#[test]
fn unknown_detail_types_are_kept_without_decoding() {
    let payload = end_stream(
        "not_found",
        vec![("other.v1.Something".into(), "AAAA".into())],
    );
    let error = extract_end_stream(&payload).unwrap();
    assert_eq!(error.details.len(), 1);
    assert!(error.details[0].decoded.is_none());
    // Connect `not_found` 单独不构成模型不存在证据。
    assert!(!is_model_not_found(&error));
}

#[test]
fn non_json_payloads_and_missing_errors_are_ignored() {
    assert!(extract_end_stream(b"not json").is_none());
    assert!(extract_end_stream(b"{}").is_none());
    assert!(extract_end_stream(br#"{"error":null}"#).is_none());
}

fn captured_model_not_found() -> UpstreamError {
    extract_end_stream(&captured_model_not_found_payload()).unwrap()
}

#[test]
fn real_account_capture_identifies_bad_model_name() {
    let error = captured_model_not_found();
    assert_eq!(error.code.as_deref(), Some(CAPTURED_CODE));
    assert_eq!(error.message, CAPTURED_MESSAGE);
    let details = error.details[0].decoded.as_ref().unwrap();
    assert_eq!(details.error, ai::error_details::Error::BadModelName as i32);
    assert_eq!(details.title.as_deref(), Some(CAPTURED_TITLE));
    assert_eq!(details.detail.as_deref(), Some(CAPTURED_DETAIL));
    assert_eq!(details.is_retryable, Some(false));
    assert_eq!(details.is_expected, Some(true));
    assert!(is_model_not_found(&error));
}

#[test]
fn model_not_found_requires_verified_structured_combination() {
    let original = captured_model_not_found();
    for code in [
        "unauthenticated",
        "permission_denied",
        "resource_exhausted",
        "unavailable",
    ] {
        let mut error = original.clone();
        error.code = Some(code.into());
        assert!(!is_model_not_found(&error));
    }
    // 即使文案相同，其他结构化错误也不应被重新分类。
    for value in [0, 1, 2, 4, 7, 8, 9, 10, 39, 41] {
        let mut error = original.clone();
        error.details[0].decoded.as_mut().unwrap().error = value;
        assert!(!is_model_not_found(&error));
    }
    let mut error = original;
    error.details.clear();
    error.message = "AI Model Not Found: Unknown model ID: example".into();
    assert!(!is_model_not_found(&error));
}

#[test]
fn connect_error_decoding_is_independent_of_http_chunk_boundaries() {
    use crate::cursor::protocol::connect::{FrameDecoder, END_STREAM_FLAG};
    let payload = captured_model_not_found_payload();
    let mut wire = vec![0, 0, 0, 0, 3, 1, 2, 3];
    wire.push(END_STREAM_FLAG);
    wire.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    wire.extend_from_slice(&payload);
    for split in 0..=wire.len() {
        let mut decoder = FrameDecoder::default();
        let mut frames = decoder.push(&wire[..split]).unwrap();
        frames.extend(decoder.push(&wire[split..]).unwrap());
        decoder.finish().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].1.as_ref(), &[1, 2, 3]);
        assert!(is_model_not_found(
            &extract_end_stream(&frames[1].1).unwrap()
        ));
    }
    let mut decoder = FrameDecoder::default();
    let mut frames = Vec::new();
    for byte in &wire {
        frames.extend(decoder.push(&[*byte]).unwrap());
    }
    assert_eq!(frames.len(), 2);
    decoder.finish().unwrap();
    let mut decoder = FrameDecoder::default();
    decoder.push(&wire[..wire.len() - 1]).unwrap();
    assert!(decoder.finish().is_err());
}

#[test]
fn http_errors_and_stream_errors_have_the_same_classification() {
    let payload = captured_model_not_found_payload();
    let fixture: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    let http = serde_json::to_vec(&fixture["error"]).unwrap();
    assert_eq!(extract_http(&http).unwrap(), captured_model_not_found());
    assert!(extract_http(b"<html>502 Bad Gateway</html>").is_none());
    assert!(!is_model_not_found(
        &extract_http(br#"{"code":"resource_exhausted","message":"quota exceeded"}"#).unwrap()
    ));
}
