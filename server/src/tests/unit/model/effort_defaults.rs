//! Default variant parts must always bake a slug their own axis can read back.

use super::*;

#[test]
fn out_of_axis_defaults_normalize_to_readable_parts() {
    // 非轴的命名默认(context "2m"/effort "max")回退轴首项,避免生成
    // parse_slug 自己拒绝的 slug。
    let axis = ModelVariantAxis {
        context_options: vec!["272k".into(), "200k".into()],
        effort_options: vec!["low".into(), "high".into()],
        default_context: Some("2m".into()),
        default_effort: Some("max".into()),
    };
    let parts = axis.default_parts().expect("a context default is present");
    assert_eq!(parts.context, "272k");
    assert_eq!(parts.effort.as_deref(), Some("low"));

    let slug = axis.bake_slug("abcd1234", &parts);
    assert_eq!(axis.parse_slug("abcd1234", &slug), Some(parts.clone()));
    let bracket = format!(
        "abcd1234[context={},reasoning={}]",
        parts.context,
        parts.effort.as_deref().unwrap_or_default()
    );
    assert_eq!(axis.parse_slug("abcd1234", &bracket), Some(parts));

    // 无法解析的 context 默认回退轴首项,而不是产出不可回读的 slug。
    let unreadable = ModelVariantAxis {
        default_context: Some("huge".into()),
        ..axis
    };
    let parts = unreadable.default_parts().expect("the axis has options");
    assert_eq!(parts.context, "272k");
    let slug = unreadable.bake_slug("abcd1234", &parts);
    assert_eq!(unreadable.parse_slug("abcd1234", &slug), Some(parts));
}

#[test]
fn empty_axis_clears_the_effort_default() {
    let axis = ModelVariantAxis {
        context_options: vec!["272k".into()],
        effort_options: Vec::new(),
        default_context: Some("272k".into()),
        default_effort: Some("high".into()),
    };
    let parts = axis.default_parts().expect("context axis is present");
    assert_eq!(parts.effort, None);
    assert_eq!(axis.default_parts().unwrap().effort, None);
}

#[test]
fn in_axis_defaults_are_adopted_verbatim() {
    let axis = ModelVariantAxis {
        context_options: vec!["272k".into(), "1m".into()],
        effort_options: vec!["low".into(), "high".into()],
        default_context: Some("1m".into()),
        default_effort: Some("high".into()),
    };
    let parts = axis.default_parts().expect("a context axis is present");
    assert_eq!(parts.context, "1m");
    assert_eq!(parts.effort.as_deref(), Some("high"));
    let slug = axis.bake_slug("abcd1234", &parts);
    assert_eq!(axis.parse_slug("abcd1234", &slug), Some(parts));
}

#[test]
fn an_explicit_disabled_default_effort_is_a_readable_slug() {
    let axis = ModelVariantAxis {
        context_options: vec!["272k".into()],
        effort_options: vec!["low".into(), "high".into()],
        default_context: None,
        default_effort: Some("none".into()),
    };
    let parts = axis.default_parts().expect("a context axis is present");
    assert_eq!(parts.effort.as_deref(), Some("none"));
    let slug = axis.bake_slug("abcd1234", &parts);
    assert_eq!(slug, "abcd1234-272k-none");
    assert_eq!(axis.parse_slug("abcd1234", &slug), Some(parts));
}
