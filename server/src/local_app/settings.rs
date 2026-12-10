//! Integrates local application settings with text-preserving JSONC edits.
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use jsonc_parser::{
    common::{Range, Ranged},
    cst::{CstNewlineKind, CstRootNode},
    tokens::Token,
    CollectOptions, ParseOptions,
};
use serde_json::Value;

use crate::{Error, Result};

pub(super) const MANAGED_HTTP_KEYS: [&str; 9] = [
    "http.proxy",
    "http.proxyKerberosServicePrincipal",
    "http.proxySupport",
    "http.experimental.systemCertificatesV2",
    "http.noProxy",
    "cursor.general.disableHttp2",
    "cursor.general.disableHttp1SSE",
    "cursorAgentHost.remoteInferenceRoute",
    "cursor.desktopBridge.enabled",
];
const PROXY_KEYS: [&str; 4] = [
    "http.proxy",
    "http.proxyKerberosServicePrincipal",
    "http.proxySupport",
    "http.experimental.systemCertificatesV2",
];
const HTTP_TRANSPORT_VALUES: [(&str, bool); 2] = [
    ("cursor.general.disableHttp2", true),
    ("cursor.general.disableHttp1SSE", false),
];

pub(super) fn path() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    match std::env::consts::OS {
        "macos" => Ok(home.join("Library/Application Support/Cursor/User/settings.json")),
        "windows" => Ok(std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User/settings.json")),
        "linux" => Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User/settings.json")),
        platform => Err(Error::Config(format!(
            "Cursor settings are unsupported on {platform}"
        ))),
    }
}

fn parse_options() -> ParseOptions {
    ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    }
}

fn read_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(data) => Ok(data),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

fn parse(text: &str) -> Result<(CstRootNode, BTreeMap<String, Value>)> {
    let options = parse_options();
    let root = CstRootNode::parse(text, &options)
        .map_err(|error| Error::Config(format!("parse Cursor settings JSONC: {error}")))?;
    let values = if root.value().is_none() {
        BTreeMap::new()
    } else {
        jsonc_parser::parse_to_serde_value(text, &options).map_err(|error| {
            Error::Config(format!("parse Cursor settings JSONC object: {error}"))
        })?
    };
    Ok((root, values))
}

pub(super) fn read_at(path: &Path) -> Result<BTreeMap<String, Value>> {
    parse(&read_text(path)?).map(|(_, values)| values)
}

/// A root member that stands alone on its line is removed together with the
/// line's indentation and newline. Comments around the member stay untouched;
/// when only the member itself can be removed safely, `None` is returned.
fn line_removal(text: &str, member: Range, comma: Option<Range>) -> Option<Range> {
    let bytes = text.as_bytes();
    let line_start = bytes[..member.start]
        .iter()
        .rposition(|byte| matches!(byte, b'\n' | b'\r'))
        .map_or(0, |index| index + 1);
    if !bytes[line_start..member.start]
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\t'))
    {
        return None;
    }
    let end = match comma {
        Some(comma) => {
            if comma.start < member.end
                || !bytes[member.end..comma.start]
                    .iter()
                    .all(|byte| matches!(byte, b' ' | b'\t'))
            {
                return None;
            }
            comma.end
        }
        None => member.end,
    };
    let mut line_end = end;
    while matches!(bytes.get(line_end), Some(b' ' | b'\t')) {
        line_end += 1;
    }
    line_end = match bytes.get(line_end) {
        Some(b'\r') if bytes.get(line_end + 1) == Some(&b'\n') => line_end + 2,
        Some(b'\r' | b'\n') => line_end + 1,
        _ => return None,
    };
    Some(Range::new(line_start, line_end))
}

// CST insert/remove helpers reformat compact objects and consume adjacent comments.
// Use the library's decoded root members and token ranges instead; never scan key text.
fn edit_text(
    text: &str,
    root: &CstRootNode,
    before: &BTreeMap<String, Value>,
    after: &BTreeMap<String, Value>,
) -> Result<String> {
    let ast = jsonc_parser::parse_to_ast(
        text,
        &CollectOptions {
            tokens: true,
            ..Default::default()
        },
        &parse_options(),
    )
    .map_err(|error| Error::Config(format!("parse Cursor settings JSONC: {error}")))?;
    let Some(object) = ast.value.as_ref().and_then(|value| value.as_object()) else {
        return if after.is_empty() {
            Ok(text.into())
        } else {
            let text = if text.trim().is_empty() { "" } else { text };
            let separator = if text.is_empty() || text.ends_with('\n') || text.ends_with('\r') {
                ""
            } else {
                "\n"
            };
            Ok(format!(
                "{text}{separator}{}\n",
                serde_json::to_string_pretty(after)?
            ))
        };
    };
    let tokens = ast.tokens.as_deref().unwrap(); // CollectOptions.tokens is true.
    let mut edits = Vec::new();
    let mut last_kept = None;
    let mut last_kept_comma = None;
    for (index, property) in object.properties.iter().enumerate() {
        let key = property.name.as_str();
        let next = object
            .properties
            .get(index + 1)
            .map_or(object.end() - 1, |next| next.start());
        // This interval is outside the value, so no nested comma can be selected.
        let comma = tokens.iter().find(|token| {
            matches!(token.token, Token::Comma)
                && token.start() >= property.value.end()
                && token.start() < next
        });
        match after.get(key) {
            None => {
                // A member alone on its line is removed with that whole line;
                // deleting only the member would leave a whitespace-only line
                // that accumulates across enable/disable cycles.
                match line_removal(text, property.range, comma.map(|token| token.range)) {
                    Some(range) => edits.push((range, String::new())),
                    None => {
                        edits.push((property.range, String::new()));
                        if let Some(comma) = comma {
                            edits.push((comma.range, String::new()));
                        }
                    }
                }
            }
            Some(value) => {
                last_kept = Some(property);
                last_kept_comma = comma;
                let transport = HTTP_TRANSPORT_VALUES.iter().any(|(name, _)| *name == key);
                // Preserve unrelated duplicate properties. Fix every occurrence of managed keys.
                if (before.get(key) != Some(value) || transport)
                    && Value::from(property.value.clone()) != *value
                {
                    edits.push((property.value.range(), serde_json::to_string(value)?));
                }
            }
        }
    }
    let missing: Vec<_> = after
        .iter()
        .filter(|(key, _)| !before.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        if let Some(property) = last_kept {
            if last_kept_comma.is_none() {
                edits.push((Range::from_byte_index(property.value.end()), ",".into()));
            }
        }
        let style = root.object_value().unwrap(); // parse() already validated an object.
        let newline = match root.newline_kind() {
            CstNewlineKind::LineFeed => "\n",
            CstNewlineKind::CarriageReturnLineFeed => "\r\n",
            CstNewlineKind::CarriageReturn => "\r",
        };
        let indent = style
            .properties()
            .first()
            .and_then(|property| property.indent_text())
            .unwrap_or_else(|| "  ".into());
        let mut insertion = String::new();
        for (index, (key, value)) in missing.iter().enumerate() {
            insertion.push_str(&format!(
                "{newline}{indent}{}: {}{}",
                serde_json::to_string(key)?,
                serde_json::to_string(value)?,
                if index + 1 < missing.len() || style.uses_trailing_commas() {
                    ","
                } else {
                    ""
                }
            ));
        }
        insertion.push_str(newline);
        // Replace the existing whitespace before `}` instead of inserting in
        // front of it; otherwise the closing brace gets a second blank line.
        let close = object.end() - 1;
        let mut anchor = close;
        while anchor > object.start() + 1
            && matches!(text.as_bytes()[anchor - 1], b' ' | b'\t' | b'\n' | b'\r')
        {
            anchor -= 1;
        }
        edits.push((Range::new(anchor, close), insertion));
    }
    // A kept member's existing final comma is valid JSONC, even after later members
    // are deleted. All trivia outside removed members remains byte-for-byte intact.
    edits.sort_by_key(|(range, _)| range.start);
    let mut output = text.to_owned();
    for (range, replacement) in edits.into_iter().rev() {
        output.replace_range(range.start..range.end, &replacement);
    }
    Ok(output)
}

pub(super) fn update_at(
    path: &Path,
    edit: impl FnOnce(&mut BTreeMap<String, Value>),
) -> Result<bool> {
    let text = read_text(path)?;
    let (root, before) = parse(&text)?;
    let mut after = before.clone();
    edit(&mut after);
    let output = edit_text(&text, &root, &before, &after)?;
    if output == text {
        return Ok(false);
    }
    // Reparse edited output before publishing. Errors never trigger a whole-file fallback.
    if parse(&output)?.1 != after {
        return Err(Error::Config(
            "JSONC edit changed unexpected Cursor settings".into(),
        ));
    }
    publish(path, &output)?;
    Ok(true)
}

pub(super) fn write_at(path: &Path, settings: &BTreeMap<String, Value>) -> Result<()> {
    update_at(path, |values| *values = settings.clone()).map(|_| ())
}

fn publish(path: &Path, text: &str) -> Result<()> {
    let permissions = match fs::metadata(path) {
        Ok(metadata) => Some(metadata.permissions()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.write_all(text.as_bytes())?;
        drop(file);
        crate::fs::replace_file(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(super) fn http_transport_matches(settings: &BTreeMap<String, Value>) -> bool {
    HTTP_TRANSPORT_VALUES
        .iter()
        .all(|(key, value)| settings.get(*key) == Some(&Value::Bool(*value)))
}

fn set_http_transport_values(settings: &mut BTreeMap<String, Value>) {
    for (key, value) in HTTP_TRANSPORT_VALUES {
        settings.insert(key.into(), Value::Bool(value));
    }
}

pub(super) fn restore_http_transport_at(path: &Path) -> Result<bool> {
    update_at(path, set_http_transport_values)
}

pub(super) fn set_managed_integration(
    settings: &mut BTreeMap<String, Value>,
    proxy_url: &str,
    remote_ssh_config: &Path,
) {
    settings.remove("http.noProxy");
    settings.insert(PROXY_KEYS[0].into(), Value::String(proxy_url.into()));
    settings.insert(PROXY_KEYS[1].into(), Value::String(proxy_url.into()));
    settings.insert(PROXY_KEYS[2].into(), Value::String("on".into()));
    settings.insert(PROXY_KEYS[3].into(), Value::Bool(true));
    settings.insert(
        "cursorAgentHost.remoteInferenceRoute".into(),
        Value::String("always".into()),
    );
    settings.insert("cursor.desktopBridge.enabled".into(), Value::Bool(true));
    set_http_transport_values(settings);
    settings.insert(
        "remote.SSH.configFile".into(),
        Value::String(remote_ssh_config.to_string_lossy().into_owned()),
    );
}

pub(super) fn proxy_configuration_matches(
    settings: &BTreeMap<String, Value>,
    proxy_url: &str,
) -> bool {
    !settings.contains_key("http.noProxy")
        && settings.get(PROXY_KEYS[0]) == Some(&Value::String(proxy_url.into()))
        && settings.get(PROXY_KEYS[1]) == Some(&Value::String(proxy_url.into()))
        && settings.get(PROXY_KEYS[2]) == Some(&Value::String("on".into()))
        && settings.get(PROXY_KEYS[3]) == Some(&Value::Bool(true))
        && settings.get("cursorAgentHost.remoteInferenceRoute")
            == Some(&Value::String("always".into()))
        && settings.get("cursor.desktopBridge.enabled") == Some(&Value::Bool(true))
}

pub(super) fn proxy_values_match(settings: &BTreeMap<String, Value>, proxy_url: &str) -> bool {
    proxy_configuration_matches(settings, proxy_url) && http_transport_matches(settings)
}

pub(super) fn managed_proxy_values(settings: &BTreeMap<String, Value>) -> bool {
    let managed_signature = settings.get(PROXY_KEYS[2]) == Some(&Value::String("on".into()))
        && settings.get(PROXY_KEYS[3]) == Some(&Value::Bool(true))
        && settings.get(PROXY_KEYS[0]) == settings.get(PROXY_KEYS[1]);
    let loopback = settings
        .get(PROXY_KEYS[0])
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<reqwest::Url>().ok())
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"));
    managed_signature && loopback
}
