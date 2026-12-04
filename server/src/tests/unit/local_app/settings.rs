//! Managed transport settings use temporary files; no test resolves Cursor's real settings path.
use super::settings;
use super::settings::*;
use std::{collections::BTreeMap, fs as std_fs, path::Path};

use serde_json::{json, Value};

fn clear_http_transport_at(path: &Path) -> crate::Result<bool> {
    settings::update_at(path, |values| {
        for key in [HTTP2, SSE] {
            values.remove(key);
        }
    })
}

#[test]
fn enabling_removes_proxy_bypass_without_losing_remote_ssh_settings() {
    let mut values = BTreeMap::from([
        ("http.noProxy".into(), serde_json::json!(["api2.cursor.sh"])),
        ("editor.fontSize".into(), serde_json::json!(14)),
    ]);
    let proxy = "http://127.0.0.1:31245";
    let ssh = Path::new("/fixture/ssh-config");
    set_managed_integration(&mut values, proxy, ssh);
    assert!(proxy_values_match(&values, proxy));
    assert!(!values.contains_key("http.noProxy"));
    assert_eq!(values["editor.fontSize"], 14);
    assert_eq!(values["remote.SSH.configFile"], "/fixture/ssh-config");
    assert!(!values.contains_key("remote.SSH.enableRemoteCommand"));
    values.insert("http.noProxy".into(), serde_json::json!(["*"]));
    assert!(!proxy_values_match(&values, proxy));
}

const HTTP2: &str = "cursor.general.disableHttp2";
const SSE: &str = "cursor.general.disableHttp1SSE";
const REMOTE_INFERENCE_ROUTE: &str = "cursorAgentHost.remoteInferenceRoute";
const DESKTOP_BRIDGE: &str = "cursor.desktopBridge.enabled";

#[test]
fn takeover_sets_both_transport_values_and_checks_the_complete_signature() {
    let proxy = "http://127.0.0.1:31245";
    let mut values = BTreeMap::from([
        (HTTP2.into(), json!(false)),
        (SSE.into(), json!(true)),
        ("editor.fontSize".into(), json!(14)),
    ]);
    settings::set_managed_integration(&mut values, proxy, Path::new("/fixture/ssh"));
    assert_eq!(values[HTTP2], true);
    assert_eq!(values[SSE], false);
    assert_eq!(values[REMOTE_INFERENCE_ROUTE], "always");
    assert_eq!(values[DESKTOP_BRIDGE], true);
    assert_eq!(values["editor.fontSize"], 14);
    assert!(settings::http_transport_matches(&values));
    assert!(settings::proxy_values_match(&values, proxy));
    assert!(settings::managed_proxy_values(&values));

    for key in [HTTP2, SSE] {
        let mut changed = values.clone();
        changed.insert(key.into(), json!(!values[key].as_bool().unwrap()));
        assert!(!settings::http_transport_matches(&changed));
        assert!(!settings::proxy_values_match(&changed, proxy));
        assert!(settings::managed_proxy_values(&changed));
        changed.remove(key);
        assert!(!settings::http_transport_matches(&changed));
        assert!(settings::managed_proxy_values(&changed));
    }
    for value in [json!(false), json!("true"), Value::Null] {
        let mut changed = values.clone();
        changed.insert(DESKTOP_BRIDGE.into(), value);
        assert!(!settings::proxy_values_match(&changed, proxy));
        assert!(settings::managed_proxy_values(&changed));
    }
    let mut changed = values.clone();
    changed.remove(DESKTOP_BRIDGE);
    assert!(!settings::proxy_values_match(&changed, proxy));

    let mut changed = values.clone();
    changed.insert(REMOTE_INFERENCE_ROUTE.into(), json!("never"));
    assert!(!settings::proxy_values_match(&changed, proxy));
    assert!(settings::managed_proxy_values(&changed));

    values.insert("http.proxy".into(), json!("http://example.com:8080"));
    assert!(!settings::managed_proxy_values(&values));
}

#[test]
fn drift_missing_keys_and_wrong_types_restore_only_transport_values() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let other = BTreeMap::from([
        ("editor.fontSize".into(), json!(16)),
        ("http.proxy".into(), json!("http://user-proxy:8080")),
        ("http.noProxy".into(), json!(["*.example.com"])),
        ("remote.SSH.configFile".into(), json!("user-ssh")),
        ("remote.SSH.remotePlatform".into(), json!({"host": "linux"})),
    ]);
    for http2 in [
        None,
        Some(json!(false)),
        Some(json!("true")),
        Some(json!(true)),
    ] {
        for sse in [
            None,
            Some(json!(true)),
            Some(Value::Null),
            Some(json!(false)),
        ] {
            let mut before = other.clone();
            if let Some(value) = &http2 {
                before.insert(HTTP2.into(), value.clone());
            }
            if let Some(value) = &sse {
                before.insert(SSE.into(), value.clone());
            }
            settings::write_at(&path, &before).unwrap();
            let matched = settings::http_transport_matches(&before);
            assert_eq!(
                settings::restore_http_transport_at(&path).unwrap(),
                !matched
            );
            let mut after = settings::read_at(&path).unwrap();
            assert!(settings::http_transport_matches(&after));
            for key in [HTTP2, SSE] {
                after.remove(key);
            }
            assert_eq!(after, other);
        }
    }
    assert_eq!(std_fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn matching_jsonc_is_not_rewritten_and_preserves_comments_and_formatting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let text = "{\n // keep this comment\n \"editor.fontSize\": 14,\n \"cursor.general.disableHttp2\": true,\n \"cursor.general.disableHttp1SSE\": false,\n}\n";
    std_fs::write(&path, text).unwrap();
    let metadata = std_fs::metadata(&path).unwrap();
    for _ in 0..3 {
        assert!(!settings::restore_http_transport_at(&path).unwrap());
    }
    assert_eq!(std_fs::read_to_string(&path).unwrap(), text);
    assert_eq!(
        std_fs::metadata(&path).unwrap().modified().unwrap(),
        metadata.modified().unwrap()
    );
    assert!(!path.with_extension("json.tmp").exists());
}

#[test]
fn changed_jsonc_preserves_unmanaged_values() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std_fs::write(&path, "{ // JSONC input\n \"editor.fontSize\": 18, \"cursor.general.disableHttp1SSE\": true, \"custom\": { \"nested\": [1, 2,], }, }\n").unwrap();
    assert!(settings::restore_http_transport_at(&path).unwrap());
    let after = settings::read_at(&path).unwrap();
    assert!(settings::http_transport_matches(&after));
    assert_eq!(after["editor.fontSize"], 18);
    assert_eq!(after["custom"], json!({"nested": [1, 2]}));
}

#[test]
fn disable_deletes_transport_keys_even_if_edited_and_never_restores_originals() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let before = BTreeMap::from([
        (HTTP2.into(), json!(false)),
        (SSE.into(), json!(true)),
        ("http.proxy".into(), json!("http://user-proxy:8080")),
        ("remote.SSH.configFile".into(), json!("user-ssh")),
    ]);
    settings::write_at(&path, &before).unwrap();
    assert!(clear_http_transport_at(&path).unwrap());
    let mut expected = before;
    expected.remove(HTTP2);
    expected.remove(SSE);
    assert_eq!(settings::read_at(&path).unwrap(), expected);
    let text = std_fs::read_to_string(&path).unwrap();
    assert!(!clear_http_transport_at(&path).unwrap());
    assert_eq!(std_fs::read_to_string(&path).unwrap(), text);
    assert_eq!(std_fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn managed_proxy_signature_is_only_residue_detection_not_restoration_authority() {
    let mut values = BTreeMap::new();
    assert!(!settings::managed_proxy_values(&values));
    settings::set_managed_integration(
        &mut values,
        "http://127.0.0.1:31245",
        Path::new("/fixture/ssh"),
    );
    assert!(settings::managed_proxy_values(&values));
    values.insert("http.proxy".into(), json!("http://user-proxy:8080"));
    assert!(!settings::managed_proxy_values(&values));
}

#[test]
fn missing_settings_are_created_only_on_restore_and_invalid_jsonc_is_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("nested/settings.json");
    assert!(!clear_http_transport_at(&path).unwrap());
    assert!(!path.exists());
    assert!(settings::restore_http_transport_at(&path).unwrap());
    assert!(settings::http_transport_matches(
        &settings::read_at(&path).unwrap()
    ));
    let invalid = "{ unfinished JSONC";
    std_fs::write(&path, invalid).unwrap();
    assert!(settings::restore_http_transport_at(&path).is_err());
    assert!(clear_http_transport_at(&path).is_err());
    assert_eq!(std_fs::read_to_string(&path).unwrap(), invalid);
    assert!(!path.with_extension("json.tmp").exists());
}

#[test]
fn changed_values_preserve_exact_unrelated_text_crlf_tabs_comments_and_escapes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let text = concat!(
        "// document header\r\n{\r\n",
        "\t\"editor.fontSize\"  : 14, // user font comment\r\n",
        "\t\"custom\" : { \"cursor.general.disableHttp2\": false, \"text\": \"quoted \\\"key\\\" and 中文\", },\r\n",
        "\t\"cursor.general.disableHttp2\" : /* before value */ false, // h2\r\n",
        "\t\"cursor.general.disableHttp1SSE\" : true /* after value */,\r\n",
        "}\r\n// footer\r\n",
    );
    std_fs::write(&path, text).unwrap();
    assert!(settings::restore_http_transport_at(&path).unwrap());
    let expected = text
        .replace("/* before value */ false", "/* before value */ true")
        .replace(": true /* after value */", ": false /* after value */");
    assert_eq!(std_fs::read_to_string(&path).unwrap(), expected);
    assert!(!settings::restore_http_transport_at(&path).unwrap());
}

#[test]
fn duplicate_and_escaped_transport_keys_are_all_updated_and_deleted_at_root_only() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let text = r#"{
  "cursor.general.disableHttp2": false,
  "cursor.general.disable\u0048ttp2": true,
  "cursor.general.disableHttp1SSE": true,
  "cursor.general.disableHttp1SSE": false,
  // unrelated duplicate and nested settings stay exactly as written
  "duplicate": 1,
  "duplicate": 2,
  "custom": {"cursor.general.disableHttp2": false},
}"#;
    std_fs::write(&path, text).unwrap();
    assert!(settings::restore_http_transport_at(&path).unwrap());
    let after = std_fs::read_to_string(&path).unwrap();
    assert!(after.contains("\"cursor.general.disable\\u0048ttp2\": true"));
    assert!(after.contains("\"duplicate\": 1,\n  \"duplicate\": 2,"));
    assert!(after.contains("\"custom\": {\"cursor.general.disableHttp2\": false}"));
    let root = jsonc_parser::cst::CstRootNode::parse(&after, &Default::default()).unwrap();
    let mut count = 0;
    for property in root.object_value().unwrap().properties() {
        let key = property.name().unwrap().decoded_value().unwrap();
        if key == HTTP2 || key == SSE {
            assert_eq!(
                property.value().unwrap().to_serde_value().unwrap(),
                json!(key == HTTP2)
            );
            count += 1;
        }
    }
    assert_eq!(count, 4);
    assert!(!settings::restore_http_transport_at(&path).unwrap());
    assert!(clear_http_transport_at(&path).unwrap());
    let after = std_fs::read_to_string(&path).unwrap();
    assert!(after.contains("// unrelated duplicate and nested settings stay exactly as written"));
    assert!(after.contains("\"duplicate\": 1,\n  \"duplicate\": 2,"));
    let values = settings::read_at(&path).unwrap();
    assert!(!values.contains_key(HTTP2));
    assert!(!values.contains_key(SSE));
    assert_eq!(values["custom"][HTTP2], false);
}

#[test]
fn inserting_and_deleting_managed_keys_preserves_unrelated_inline_text_and_comments() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let text =
        "{ /* header */ \"editor.fontSize\"  : 14 ,  /* gap */ \"custom\": {\"nested\": [1, 2]} }";
    std_fs::write(&path, text).unwrap();
    settings::restore_http_transport_at(&path).unwrap();
    assert!(std_fs::read_to_string(&path)
        .unwrap()
        .contains("\"editor.fontSize\"  : 14 ,  /* gap */ \"custom\": {\"nested\": [1, 2]}"));
    let text = "{ /* keep header */ \"cursor.general.disableHttp2\": true, /* keep between members */ \"editor.fontSize\": 14, \"cursor.general.disableHttp1SSE\": false /* keep footer */ }";
    std_fs::write(&path, text).unwrap();
    clear_http_transport_at(&path).unwrap();
    let after = std_fs::read_to_string(&path).unwrap();
    for comment in [
        "/* keep header */",
        "/* keep between members */",
        "/* keep footer */",
    ] {
        assert!(after.contains(comment), "missing {comment}: {after}");
    }
    assert_eq!(settings::read_at(&path).unwrap()["editor.fontSize"], 14);
}

#[test]
fn jsonc_insertion_and_deletion_keep_commas_valid() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let fixtures = [
        "{}",
        "// only a comment\n",
        "{\"editor.fontSize\":14}",
        "{\"cursor.general.disableHttp2\":true, \"editor.fontSize\":14}",
        "{\"editor.fontSize\":14, \"cursor.general.disableHttp1SSE\":false,}",
        "{\"cursor.general.disableHttp2\":true, \"cursor.general.disableHttp1SSE\":false}",
        "{\n // unrelated header\n \"editor.fontSize\":14, // font\n \"cursor.general.disableHttp2\":false,\n}",
    ];
    for text in fixtures {
        std_fs::write(&path, text).unwrap();
        let mut expected = settings::read_at(&path).unwrap();
        expected.remove(HTTP2);
        expected.remove(SSE);
        settings::restore_http_transport_at(&path).unwrap();
        assert!(settings::http_transport_matches(
            &settings::read_at(&path).unwrap()
        ));
        clear_http_transport_at(&path).unwrap();
        assert_eq!(settings::read_at(&path).unwrap(), expected, "{text}");
        let output = std_fs::read_to_string(&path).unwrap();
        if text.contains("// unrelated header") {
            assert!(output.contains("// unrelated header"));
        }
        if text.contains("// font") {
            assert!(output.contains("// font"));
        }
        if text.contains("// only a comment") {
            assert!(output.contains("// only a comment"));
        }
    }
}

#[test]
fn deletion_handles_all_root_member_orders_without_consuming_comments_or_nested_commas() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let members = [
        "\"cursor.general.disableHttp2\": true",
        "\"cursor.general.disableHttp1SSE\": false",
        "\"custom\": {\"array\": [1, 2, 3], \"text\": \"\\uD83D\\uDE00\"}",
    ];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        for trailing in [false, true] {
            let text = format!("{{ /* header */ {} /* first */, /* middle */ {} /* second */, {} /* third */{} /* footer */ }}",
                members[order[0]], members[order[1]], members[order[2]], if trailing { "," } else { "" });
            std_fs::write(&path, &text).unwrap();
            assert!(clear_http_transport_at(&path).unwrap());
            let after = std_fs::read_to_string(&path).unwrap();
            for label in ["header", "first", "middle", "second", "third", "footer"] {
                assert!(after.contains(&format!("/* {label} */")), "{after}");
            }
            assert!(after.contains(members[2]));
            assert_eq!(settings::read_at(&path).unwrap()["custom"]["text"], "😀");
        }
    }
}

#[test]
fn json5_extensions_invalid_roots_and_invalid_jsonc_are_never_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    for text in [
        "{'single': true}",
        "{unquoted: true}",
        "{\"hex\": 0xff}",
        "{\"number\": +1}",
        "{\"number\": .5}",
        "{\"number\": NaN}",
        "{\"one\": 1 \"two\": 2}",
        "{\"text\": \"\\x41\"}",
        "[]",
        "true",
        "null",
        "{\"unfinished\":",
    ] {
        std_fs::write(&path, text).unwrap();
        assert!(
            settings::restore_http_transport_at(&path).is_err(),
            "{text}"
        );
        assert!(clear_http_transport_at(&path).is_err(), "{text}");
        assert_eq!(std_fs::read_to_string(&path).unwrap(), text);
        assert_eq!(std_fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}

#[cfg(unix)]
#[test]
fn changed_jsonc_retains_existing_file_permissions_and_has_no_temp_residue() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let text = "{\n // owner-only settings\n \"editor.fontSize\": 14,\n}\n";
    std_fs::write(&path, text).unwrap();
    std_fs::set_permissions(&path, std_fs::Permissions::from_mode(0o600)).unwrap();
    assert!(settings::restore_http_transport_at(&path).unwrap());
    assert_eq!(
        std_fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(std_fs::read_to_string(&path)
        .unwrap()
        .contains("// owner-only settings"));
    assert!(clear_http_transport_at(&path).unwrap());
    assert_eq!(
        std_fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(std_fs::read_dir(directory.path()).unwrap().count(), 1);
}
