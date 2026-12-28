//! Serves user-level Cursor skills and remote settings to Remote SSH bootstrap sessions.
use std::{collections::BTreeMap, fs, path::PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::{Error, Result};

const ENDPOINT_PREFIX: &str = "/.cursor-byok/remote-ssh/sync";
const REMOTE_SETTINGS_DIR: &str = ".cursor-server/data/Machine";
const MANAGED_DIRECTORY: &str = "cursor-byok-synced";
const MANAGED_MARKER: &str = ".cursor-byok-managed";
const MANAGED_MARKER_CONTENT: &str = "Cursor BYOK managed user skills v1";

#[derive(Clone)]
pub(in crate::local_app) struct RemoteSyncServer {
    token: String,
    sources: Vec<PathBuf>,
}

impl RemoteSyncServer {
    pub(in crate::local_app) fn new() -> Result<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
        Ok(Self {
            token: Uuid::new_v4().simple().to_string(),
            sources: vec![home.join(".cursor/skills"), home.join(".agents/skills")],
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::local_app) fn at(source: PathBuf, token: &str) -> Self {
        Self {
            token: token.into(),
            sources: vec![source],
        }
    }

    pub(in crate::local_app) fn unix_url(&self, port: u16) -> String {
        format!(
            "http://127.0.0.1:{port}{ENDPOINT_PREFIX}/{}/unix",
            self.token
        )
    }

    pub(in crate::local_app) fn windows_url(&self, port: u16) -> String {
        format!(
            "http://127.0.0.1:{port}{ENDPOINT_PREFIX}/{}/windows",
            self.token
        )
    }

    pub(in crate::local_app) fn script_for_path(&self, path: &str) -> Option<String> {
        let platform = path.strip_prefix(&format!("{ENDPOINT_PREFIX}/{}/", self.token))?;
        let unix = match platform {
            "unix" => true,
            "windows" => false,
            _ => return None,
        };
        let skills = match load_user_skills(&self.sources) {
            Ok(skills) => skills,
            Err(error) => {
                tracing::warn!(%error, "failed to load user skills; syncing required Remote SSH settings only");
                return Some(if unix {
                    render_unix_settings()
                } else {
                    render_windows_settings()
                });
            }
        };
        Some(if unix {
            render_unix(&skills)
        } else {
            render_windows(&skills)
        })
    }
}

const REMOTE_SETTINGS_PY: &str = r#"import json, re, sys

path = sys.argv[1]
required = json.loads(sys.argv[2])
try:
    with open(path, 'r', encoding='utf-8') as file:
        text = file.read()
except FileNotFoundError:
    text = ''

TOKEN = re.compile(r'''
    (?P<space>\s+)
  | (?P<comment>//[^\r\n]*|/\*.*?\*/)
  | (?P<string>"(?:\\.|[^"\\])*")
  | (?P<punct>[{}\[\]:,])
  | (?P<literal>[^\s{}\[\]:,"/]+)
  | (?P<invalid>.)
''', re.DOTALL | re.VERBOSE)


def tokens_of(source):
    tokens = []
    for match in TOKEN.finditer(source):
        kind = match.lastgroup
        if kind == 'invalid':
            raise ValueError('invalid remote settings token')
        if kind not in ('space', 'comment'):
            tokens.append((kind, match.start(), match.end(), match.group()))
    return tokens


def root_properties(tokens):
    if not tokens or tokens[0][3] != '{':
        raise ValueError('remote settings root is not an object')
    properties = []
    index = 1
    while index < len(tokens) and tokens[index][3] != '}':
        if tokens[index][3] == ',':
            index += 1
            continue
        if tokens[index][0] != 'string' or index + 2 >= len(tokens) or tokens[index + 1][3] != ':':
            raise ValueError('invalid remote settings object')
        start = index + 2
        end = start
        depth = 0
        while end < len(tokens):
            token = tokens[end][3]
            if depth == 0 and token in (',', '}'):
                break
            if token in ('{', '['):
                depth += 1
            elif token in ('}', ']'):
                if depth == 0:
                    raise ValueError('unbalanced remote settings value')
                depth -= 1
            end += 1
        if end == start or end >= len(tokens):
            raise ValueError('invalid remote settings value')
        properties.append((json.loads(tokens[index][3]), start, end - 1))
        index = end
    if index >= len(tokens):
        raise ValueError('unterminated remote settings object')
    return index, properties


def parse_jsonc(tokens):
    parts = []
    for index, token in enumerate(tokens):
        if token[3] == ',' and index + 1 < len(tokens) and tokens[index + 1][3] in ('}', ']'):
            continue
        parts.append(token[3])
    return json.loads(' '.join(parts))


def same_value(actual, expected):
    return type(actual) is type(expected) and actual == expected


if not text.strip():
    output = json.dumps(required, indent=2) + '\n'
else:
    tokens = tokens_of(text)
    close_index, properties = root_properties(tokens)
    edits = []
    missing = []
    for key, value in required.items():
        expected = json.dumps(value, separators=(',', ':'))
        matches = [entry for entry in properties if entry[0] == key]
        if matches and all(tokens[start][1] == tokens[end][2] and tokens[start][3] == expected
                           for _, start, end in matches):
            continue
        if matches:
            edits.extend((tokens[start][1], tokens[end][2], expected) for _, start, end in matches)
        else:
            missing.append((key, expected))
    if missing:
        body = ',\n  '.join(f'{json.dumps(key)}: {value}' for key, value in missing)
        if properties:
            last = tokens[close_index - 1]
            separator = '\n  ' if last[3] == ',' else ',\n  '
            edits.append((last[2], last[2], separator + body))
        else:
            edits.append((tokens[0][2], tokens[0][2], '\n  ' + body + '\n'))
    if not edits:
        sys.exit(0)
    parts = []
    position = 0
    for start, end, replacement in sorted(edits):
        if start < position:
            raise ValueError('overlapping remote settings edits')
        parts.extend((text[position:start], replacement))
        position = end
    parts.append(text[position:])
    output = ''.join(parts)

parsed = parse_jsonc(tokens_of(output))
if not isinstance(parsed, dict) or any(
    key not in parsed or not same_value(parsed[key], value) for key, value in required.items()
):
    raise ValueError('remote settings update failed validation')
sys.stdout.write(output)
"#;

fn remote_settings_json() -> String {
    let mut text = serde_json::to_string_pretty(&serde_json::json!({
        "http.useLocalProxyConfiguration": false,
        "cursorAgentHost.remoteInferenceRoute": "always",
    }))
    .expect("static remote settings serialize");
    text.push('\n');
    text
}

struct Skill {
    name: String,
    files: Vec<SkillFile>,
}

struct SkillFile {
    relative_path: String,
    contents: Vec<u8>,
    executable: bool,
}

fn load_user_skills(sources: &[PathBuf]) -> Result<Vec<Skill>> {
    let mut seen = BTreeMap::<String, PathBuf>::new();
    let mut skills = Vec::new();
    for source in sources {
        for skill in load_skills(source)? {
            if let Some(first) = seen.get(&skill.name) {
                tracing::warn!(skill = %skill.name, first = %first.display(), duplicate_root = %source.display(), "skipping lower-priority duplicate user-level Cursor skill name");
                continue;
            }
            seen.insert(skill.name.clone(), source.clone());
            skills.push(skill);
        }
    }
    Ok(skills)
}

fn load_skills(source: &std::path::Path) -> Result<Vec<Skill>> {
    if !source.is_dir() {
        return Ok(Vec::new());
    }

    let mut roots = BTreeMap::<PathBuf, String>::new();
    for entry in WalkDir::new(source).follow_links(false).sort_by_file_name() {
        let entry = entry.map_err(walk_error)?;
        if !entry.file_type().is_file() || entry.file_name() != "SKILL.md" {
            continue;
        }
        let root = entry
            .path()
            .parent()
            .expect("SKILL.md discovered beneath its source root");
        let Some(name) = root.file_name().and_then(|name| name.to_str()) else {
            tracing::warn!(path = %root.display(), "skipping Cursor skill with a non-UTF-8 name");
            continue;
        };
        if !valid_skill_name(name) {
            tracing::warn!(path = %root.display(), "skipping Cursor skill whose directory name is not a valid skill name");
            continue;
        }
        roots.insert(root.to_path_buf(), name.into());
    }

    let root_paths = roots.keys().cloned().collect::<Vec<_>>();
    let mut names = BTreeMap::<String, PathBuf>::new();
    let mut skills = Vec::new();
    for (root, name) in roots {
        if let Some(first) = names.get(&name) {
            tracing::warn!(skill = %name, first = %first.display(), duplicate = %root.display(), "skipping duplicate user-level Cursor skill name");
            continue;
        }
        names.insert(name.clone(), root.clone());

        let mut files = Vec::new();
        let mut walker = WalkDir::new(&root)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(entry) = walker.next() {
            let entry = entry.map_err(walk_error)?;
            if entry.depth() > 0
                && entry.file_type().is_dir()
                && root_paths
                    .iter()
                    .any(|candidate| candidate != &root && candidate == entry.path())
            {
                walker.skip_current_dir();
                continue;
            }
            if entry.file_type().is_symlink() {
                tracing::warn!(path = %entry.path().display(), "skipping symlink in user-level Cursor skill");
                continue;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(source)
                .map_err(|error| Error::Config(format!("resolve Cursor skill path: {error}")))?;
            let Some(relative_path) = relative.to_str() else {
                tracing::warn!(path = %entry.path().display(), "skipping Cursor skill file with a non-UTF-8 path");
                continue;
            };
            let metadata = entry.metadata().map_err(|error| {
                Error::Config(format!(
                    "read Cursor skill metadata for {}: {error}",
                    entry.path().display()
                ))
            })?;
            let contents = fs::read(entry.path())?;
            files.push(SkillFile {
                relative_path: relative_path.replace('\\', "/"),
                executable: executable(&metadata, &contents),
                contents,
            });
        }
        skills.push(Skill { name, files });
    }
    Ok(skills)
}

fn walk_error(error: walkdir::Error) -> Error {
    Error::Config(format!("scan user-level Cursor skills: {error}"))
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(unix)]
fn executable(metadata: &fs::Metadata, _contents: &[u8]) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_metadata: &fs::Metadata, contents: &[u8]) -> bool {
    contents.starts_with(b"#!")
}

fn render_unix(skills: &[Skill]) -> String {
    let mut script = format!(
        r#"#!/usr/bin/env bash
set +e
if ! (
  set -e
  umask 077
  skills_root="$HOME/.cursor/skills"
  agents_skills_root="$HOME/.agents/skills"
  managed="$skills_root/{MANAGED_DIRECTORY}"
  marker="$managed/{MANAGED_MARKER}"
  marker_content='{MANAGED_MARKER_CONTENT}'
  stage="$HOME/.cursor-byok/remote-ssh/skills-stage.$$"
  trap 'rm -rf "$stage"' EXIT
  if [ -e "$managed" ] && {{ [ ! -f "$marker" ] || [ "$(cat "$marker")" != "$marker_content" ]; }}; then
    printf '%s\n' 'Cursor BYOK: refusing to replace an unowned remote skills directory.' >&2
    exit 1
  fi
  rm -rf "$stage"
  if [ ! -d "$skills_root" ]; then
    mkdir -p "$skills_root"
    chmod 700 "$skills_root"
  fi
  mkdir -p "$stage"
  chmod 700 "$stage"
  has_remote_skill() {{
    for remote_root in "$skills_root" "$agents_skills_root"; do
      [ -d "$remote_root" ] || continue
      while IFS= read -r -d '' skill_file; do
        if [ "$(basename "$(dirname "$skill_file")")" = "$1" ]; then
          return 0
        fi
      done < <(find "$remote_root" -path "$managed" -prune -o -type f -name SKILL.md -print0)
    done
    return 1
  }}
"#
    );

    for skill in skills {
        script.push_str(&format!(
            "  if has_remote_skill '{}'; then\n    printf '%s\\n' 'Cursor BYOK: kept remote skill {}; skipped the local skill with the same name.' >&2\n  else\n",
            skill.name, skill.name
        ));
        for file in &skill.files {
            let path = STANDARD.encode(file.relative_path.as_bytes());
            let contents = STANDARD.encode(&file.contents);
            let mode = if file.executable { "700" } else { "600" };
            script.push_str(&format!(
                "    relative=$(printf %s {path} | base64 --decode 2>/dev/null || printf %s {path} | base64 -D)\n    destination=\"$stage/$relative\"\n    mkdir -p \"$(dirname \"$destination\")\"\n    (printf %s {contents} | base64 --decode 2>/dev/null || printf %s {contents} | base64 -D) > \"$destination\"\n    chmod {mode} \"$destination\"\n"
            ));
        }
        script.push_str("  fi\n");
    }

    script.push_str(&format!(
        r#"  printf '%s\n' "$marker_content" > "$stage/{MANAGED_MARKER}"
  chmod 600 "$stage/{MANAGED_MARKER}"
  if [ -e "$managed" ]; then
    rm -rf "$managed"
  fi
  mv "$stage" "$managed"
); then
  printf '%s\n' 'Cursor BYOK: user skill sync failed; continuing the Remote SSH connection.' >&2
fi
"#
    ));
    script.push_str(&render_unix_settings());
    script
}

fn render_unix_settings() -> String {
    format!(
        r#"set +e
(
  set -e
  umask 077
  settings_dir="$HOME/{settings_dir}"
  settings_file="$settings_dir/settings.json"
  settings='{settings}'
  mkdir -p "$settings_dir"
  temp=$(mktemp "$settings_dir/.settings.XXXXXX")
  trap 'rm -f "$temp"' EXIT
  if [ -e "$settings_file" ]; then
    command -v python3 >/dev/null 2>&1
    python3 - "$settings_file" "$settings" > "$temp" <<'CURSOR_BYOK_REMOTE_SETTINGS'
{python}
CURSOR_BYOK_REMOTE_SETTINGS
  else
    printf '%s' "$settings" > "$temp"
  fi
  if [ ! -s "$temp" ]; then
    exit 0
  fi
  if [ -e "$settings_file" ]; then
    chmod "$(stat -c %a "$settings_file" 2>/dev/null || stat -f %Lp "$settings_file")" "$temp"
  fi
  mv -f "$temp" "$settings_file"
  trap - EXIT
)
status=$?
if [ "$status" -ne 0 ]; then
  printf '%s\n' 'Cursor BYOK: remote settings sync failed.' >&2
  exit "$status"
fi
exit 0
"#,
        python = REMOTE_SETTINGS_PY,
        settings = remote_settings_json(),
        settings_dir = REMOTE_SETTINGS_DIR,
    )
}

fn render_windows(skills: &[Skill]) -> String {
    let mut script = format!(
        r#"$previousErrorActionPreference = $ErrorActionPreference
try {{
  $ErrorActionPreference = 'Stop'
  $skillsRoot = Join-Path $HOME '.cursor/skills'
  $agentsSkillsRoot = Join-Path $HOME '.agents/skills'
  $managed = Join-Path $skillsRoot '{MANAGED_DIRECTORY}'
  $marker = Join-Path $managed '{MANAGED_MARKER}'
  $markerContent = '{MANAGED_MARKER_CONTENT}'
  $stage = Join-Path $HOME ".cursor-byok/remote-ssh/skills-stage-$PID"
  if ((Test-Path -LiteralPath $managed) -and ((-not (Test-Path -LiteralPath $marker -PathType Leaf)) -or ((Get-Content -LiteralPath $marker -Raw) -ne $markerContent))) {{
    throw 'refusing to replace an unowned remote skills directory'
  }}
  Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force -Path $skillsRoot, $stage | Out-Null
  $existing = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  @($skillsRoot, $agentsSkillsRoot) | ForEach-Object {{
    $remoteRoot = $_
    if (Test-Path -LiteralPath $remoteRoot -PathType Container) {{
      Get-ChildItem -LiteralPath $remoteRoot -Filter 'SKILL.md' -File -Recurse -Force | ForEach-Object {{
        if (-not $_.FullName.StartsWith($managed + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {{
          [void]$existing.Add($_.Directory.Name)
        }}
      }}
    }}
  }}
"#
    );

    for skill in skills {
        script.push_str(&format!(
            "  if ($existing.Contains('{}')) {{\n    [Console]::Error.WriteLine('Cursor BYOK: kept remote skill {}; skipped the local skill with the same name.')\n  }} else {{\n",
            skill.name, skill.name
        ));
        for file in &skill.files {
            let path = STANDARD.encode(file.relative_path.as_bytes());
            let contents = STANDARD.encode(&file.contents);
            script.push_str(&format!(
                "    $relative = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{path}')).Replace('/', [IO.Path]::DirectorySeparatorChar)\n    $destination = Join-Path $stage $relative\n    New-Item -ItemType Directory -Force -Path ([IO.Path]::GetDirectoryName($destination)) | Out-Null\n    [IO.File]::WriteAllBytes($destination, [Convert]::FromBase64String('{contents}'))\n"
            ));
        }
        script.push_str("  }\n");
    }

    script.push_str(&format!(
        r#"  [IO.File]::WriteAllText((Join-Path $stage '{MANAGED_MARKER}'), $markerContent)
  if (Test-Path -LiteralPath $managed) {{
    Remove-Item -LiteralPath $managed -Recurse -Force
  }}
  Move-Item -LiteralPath $stage -Destination $managed
}} catch {{
  [Console]::Error.WriteLine("Cursor BYOK: user skill sync failed; continuing the Remote SSH connection. $($_.Exception.Message)")
}} finally {{
  if ($stage) {{ Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }}
  $ErrorActionPreference = $previousErrorActionPreference
}}
"#
    ));
    script.push_str(&render_windows_settings());
    script
}

fn render_windows_settings() -> String {
    format!(
        r#"$previousErrorActionPreference = $ErrorActionPreference
try {{
  $ErrorActionPreference = 'Stop'
  $settingsDir = Join-Path $HOME '{settings_dir}'
  $settingsFile = Join-Path $settingsDir 'settings.json'
  $settingsJson = @'
{settings}'@
  $required = $settingsJson | ConvertFrom-Json
  $jsoncPattern = '(?s)("(\\.|[^"\\])*")|//[^\r\n]*|/\*.*?\*/|,(?=\s*[\x7D\x5D])'
  New-Item -ItemType Directory -Force -Path $settingsDir | Out-Null
  $data = [pscustomobject]@{{}}
  if (Test-Path -LiteralPath $settingsFile -PathType Leaf) {{
    $raw = Get-Content -LiteralPath $settingsFile -Raw -Encoding UTF8
    if ($raw -and $raw.Trim().Length -gt 0) {{
      $json = [regex]::Replace($raw, $jsoncPattern, '$1')
      $data = $json | ConvertFrom-Json
      if ($null -eq $data -or $data -isnot [System.Management.Automation.PSCustomObject]) {{
        throw 'remote settings root is not an object'
      }}
    }}
  }}
  $configured = $true
  foreach ($property in $required.PSObject.Properties) {{
    if ($data.PSObject.Properties.Name -notcontains $property.Name -or $data.($property.Name) -ne $property.Value) {{
      $data | Add-Member -NotePropertyName $property.Name -NotePropertyValue $property.Value -Force
      $configured = $false
    }}
  }}
  if (-not $configured) {{
    $temp = "$settingsFile.$PID.tmp"
    try {{
      [IO.File]::WriteAllText($temp, ($data | ConvertTo-Json -Depth 100), (New-Object System.Text.UTF8Encoding($false)))
      if (Test-Path -LiteralPath $settingsFile -PathType Leaf) {{
        [IO.File]::Replace($temp, $settingsFile, $null)
      }} else {{
        [IO.File]::Move($temp, $settingsFile)
      }}
    }} finally {{
      if (Test-Path -LiteralPath $temp) {{ Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue }}
    }}
  }}
}} catch {{
  [Console]::Error.WriteLine("Cursor BYOK: remote settings sync failed. $($_.Exception.Message)")
  exit 1
}} finally {{
  $ErrorActionPreference = $previousErrorActionPreference
}}
"#,
        settings = remote_settings_json(),
        settings_dir = REMOTE_SETTINGS_DIR,
    )
}

#[cfg(test)]
#[path = "../../tests/unit/local_app/remote_ssh/sync.rs"]
mod tests;
