use super::*;

#[test]
fn require_flag_off_keeps_missing_deno_a_first_use_error() {
    preflight_with(false, Err("Deno is not available".into()))
        .expect("BYOK_REQUIRE_DENO=false must not fail startup");
    // The default (unset) is also off.
    assert!(!parse_require(None).unwrap());
}

#[test]
fn require_flag_on_fails_startup_with_the_reason() {
    let error = preflight_with(true, Err("Deno is not available".into())).unwrap_err();
    assert!(error.contains(REQUIRE_ENV), "{error}");
    assert!(error.contains("Deno is not available"), "{error}");
}
