use super::*;

#[test]
fn require_deno_uses_explicit_boolean_values() {
    for (input, expected) in [
        (None, false),
        (Some("false"), false),
        (Some("0"), false),
        (Some("NO"), false),
        (Some("true"), true),
        (Some("1"), true),
        (Some(" Yes "), true),
    ] {
        assert_eq!(parse_require(input).unwrap(), expected, "{input:?}");
    }
    for value in ["", "enabled", "2"] {
        assert!(parse_require(Some(value))
            .unwrap_err()
            .contains(REQUIRE_ENV));
    }
}
