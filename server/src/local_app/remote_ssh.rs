//! Syncs user skills into Cursor Remote SSH sessions.
mod skills;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, Result};

use super::settings;

pub(super) use skills::SkillSyncServer;

pub(super) const DIRECTORY_NAME: &str = "remote-ssh";
const CONFIG_FILE_NAME: &str = "ssh-config";
const BACKUP_FILE_NAME: &str = "cursor-settings-backup.json";
const CONFIG_KEY: &str = "remote.SSH.configFile";
const REMOTE_PLATFORM_KEY: &str = "remote.SSH.remotePlatform";
const SKILL_HELPER_UNIX: &str = "push-skills.sh";
const SKILL_LOG: &str = "sync.log";
const CONTROL_SOCKET_NAME: &str = "cm-%C";

#[derive(Debug, Deserialize, Serialize)]
struct SettingsBackup {
    config_file: ManagedSetting,
    http_settings: BTreeMap<String, ManagedSetting>,
}

#[derive(Debug, Deserialize, Serialize)]
struct ManagedSetting {
    original: SettingValue,
    applied: SettingValue,
}

// Missing is distinct from an explicit JSON null; both fields are required.
#[derive(Debug, Deserialize, Serialize)]
enum SettingValue {
    Missing,
    Value(Value),
}

impl From<Option<&Value>> for SettingValue {
    fn from(value: Option<&Value>) -> Self {
        match value {
            Some(value) => Self::Value(value.clone()),
            None => Self::Missing,
        }
    }
}

impl SettingValue {
    fn as_ref(&self) -> Option<&Value> {
        match self {
            Self::Missing => None,
            Self::Value(value) => Some(value),
        }
    }
}

pub fn enable(
    settings_path: &Path,
    directory: &Path,
    proxy_url: &str,
    proxy_port: u16,
    skill_sync: &SkillSyncServer,
) -> Result<()> {
    fs::create_dir_all(directory)?;
    let config_path = directory.join(CONFIG_FILE_NAME);
    let backup_path = directory.join(BACKUP_FILE_NAME);
    let mut cursor_settings = settings::read_at(settings_path)?;
    let backup = load_or_create_backup(&cursor_settings, &backup_path, proxy_url, &config_path)?;
    let source_config = source_config(&backup, &config_path)?;
    let windows_hosts = windows_hosts(&cursor_settings)?;
    write_skill_helper(directory, &source_config, proxy_port, skill_sync)?;
    let config = render_config(&source_config, directory, &windows_hosts);
    write_atomic(&config_path, config.as_bytes())?;

    settings::set_managed_integration(&mut cursor_settings, proxy_url, &config_path);
    settings::write_at(settings_path, &cursor_settings)
}

pub(super) fn disable(settings_path: &Path, directory: &Path) -> Result<()> {
    let backup_path = directory.join(BACKUP_FILE_NAME);
    let Some(backup) = read_backup(&backup_path)? else {
        let values = settings::read_at(settings_path)?;
        if settings::managed_proxy_values(&values) || settings_managed(&values, directory) {
            return Err(Error::Config(
                "missing integration backup; manually repair Cursor settings and the backup, original settings are unknown"
                    .into(),
            ));
        }
        return Ok(());
    };
    settings::update_at(settings_path, |values| {
        for (key, saved) in backup
            .http_settings
            .iter()
            .map(|(key, saved)| (key.as_str(), saved))
            .chain([(CONFIG_KEY, &backup.config_file)])
        {
            if values.get(key) == saved.applied.as_ref() {
                restore_value(values, key, saved.original.as_ref().cloned());
            }
        }
    })?;
    remove_if_exists(&directory.join(CONFIG_FILE_NAME))
        .map_err(|error| Error::Store(format!("remove managed SSH config: {error}")))?;
    if let Err(error) = remove_if_exists(&directory.join(SKILL_HELPER_UNIX)) {
        tracing::warn!(file = SKILL_HELPER_UNIX, %error, "failed to remove managed SSH helper");
    }
    remove_if_exists(&backup_path)
}

pub(super) fn settings_managed(
    cursor_settings: &BTreeMap<String, Value>,
    directory: &Path,
) -> bool {
    cursor_settings.get(CONFIG_KEY) == Some(&path_value(&directory.join(CONFIG_FILE_NAME)))
}

pub(super) fn proxy_settings_match(
    cursor_settings: &BTreeMap<String, Value>,
    directory: &Path,
    proxy_url: &str,
) -> bool {
    settings_managed(cursor_settings, directory)
        && settings::proxy_configuration_matches(cursor_settings, proxy_url)
        && directory.join(CONFIG_FILE_NAME).is_file()
}

fn load_or_create_backup(
    cursor_settings: &BTreeMap<String, Value>,
    path: &std::path::Path,
    proxy_url: &str,
    config_path: &Path,
) -> Result<SettingsBackup> {
    let existing = read_backup(path)?;
    if existing.is_none()
        && (settings::managed_proxy_values(cursor_settings)
            || cursor_settings.get(CONFIG_KEY) == Some(&path_value(config_path)))
    {
        return Err(Error::Config(
            "integration settings have no backup; manually repair Cursor settings and the backup before enabling".into(),
        ));
    }
    let mut backup = existing.unwrap_or_else(|| SettingsBackup {
        config_file: ManagedSetting {
            original: cursor_settings.get(CONFIG_KEY).into(),
            applied: cursor_settings.get(CONFIG_KEY).into(),
        },
        http_settings: BTreeMap::new(),
    });
    let mut applied = cursor_settings.clone();
    settings::set_managed_integration(&mut applied, proxy_url, config_path);
    for key in settings::MANAGED_HTTP_KEYS {
        let saved = backup
            .http_settings
            .entry(key.into())
            .or_insert_with(|| ManagedSetting {
                original: cursor_settings.get(key).into(),
                applied: cursor_settings.get(key).into(),
            });
        if cursor_settings.get(key) != saved.applied.as_ref() {
            saved.original = cursor_settings.get(key).into();
        }
        saved.applied = applied.get(key).into();
    }
    {
        let (key, saved) = (CONFIG_KEY, &mut backup.config_file);
        if cursor_settings.get(key) != saved.applied.as_ref() {
            saved.original = cursor_settings.get(key).into();
        }
        saved.applied = applied.get(key).into();
    }
    write_atomic(path, &serde_json::to_vec_pretty(&backup)?)?;
    Ok(backup)
}

/// Record the user's transport edits before enforcing the active integration's
/// transport. Disable restores those edits, rather than losing them at a tick.
pub(super) fn maintain_transport(settings_path: &Path, directory: &Path) -> Result<bool> {
    let backup_path = directory.join(BACKUP_FILE_NAME);
    let Some(mut backup) = read_backup(&backup_path)? else {
        return Err(Error::Config(
            "missing integration backup; manually repair Cursor settings and the backup before transport maintenance"
                .into(),
        ));
    };
    {
        let values = settings::read_at(settings_path)?;
        for key in [
            "cursor.general.disableHttp2",
            "cursor.general.disableHttp1SSE",
        ] {
            if let Some(saved) = backup.http_settings.get_mut(key) {
                if values.get(key) != saved.applied.as_ref() {
                    saved.original = values.get(key).into();
                }
            }
        }
        write_atomic(&backup_path, &serde_json::to_vec_pretty(&backup)?)?;
    }
    settings::restore_http_transport_at(settings_path)
}

pub(super) fn has_backup(directory: &Path) -> bool {
    directory.join(BACKUP_FILE_NAME).exists()
}

pub(super) fn backup_error(directory: &Path) -> Option<String> {
    read_backup(&directory.join(BACKUP_FILE_NAME))
        .err()
        .map(|error| error.to_string())
}

fn read_backup(path: &std::path::Path) -> Result<Option<SettingsBackup>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot read integration backup {}; manually repair Cursor settings and the backup: {error}",
                path.display()
            )))
        }
    };
    let backup: SettingsBackup = serde_json::from_slice(&data).map_err(|error| {
        Error::Config(format!(
            "invalid integration backup; manually repair Cursor settings and the backup: {error}"
        ))
    })?;
    if backup.http_settings.len() != settings::MANAGED_HTTP_KEYS.len()
        || settings::MANAGED_HTTP_KEYS
            .iter()
            .any(|key| !backup.http_settings.contains_key(*key))
    {
        return Err(Error::Config(
            "incomplete integration backup; manually repair Cursor settings and the backup".into(),
        ));
    }
    Ok(Some(backup))
}

fn source_config(backup: &SettingsBackup, managed_config: &std::path::Path) -> Result<PathBuf> {
    if let Some(value) = backup.config_file.original.as_ref() {
        let path = value.as_str().ok_or_else(|| {
            Error::Config(
                "original SSH configFile must be a path string; manually repair Cursor settings and the backup".into(),
            )
        })?;
        let path = PathBuf::from(path);
        if path != managed_config {
            return Ok(path);
        }
        return Err(Error::Config(
            "original SSH configFile still points to managed config; manually repair Cursor settings and the backup".into(),
        ));
    }
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    Ok(home.join(".ssh/config"))
}

fn windows_hosts(settings: &BTreeMap<String, Value>) -> Result<Vec<String>> {
    let Some(platforms) = settings.get(REMOTE_PLATFORM_KEY) else {
        return Ok(Vec::new());
    };
    let platforms = platforms
        .as_object()
        .ok_or_else(|| Error::Config("remote.SSH.remotePlatform must be a hostname map".into()))?;
    let mut hosts = platforms
        .iter()
        .filter(|(_, platform)| {
            platform
                .as_str()
                .is_some_and(|platform| platform.eq_ignore_ascii_case("windows"))
        })
        .map(|(host, _)| host.clone())
        .collect::<Vec<_>>();
    for host in &hosts {
        if host.is_empty()
            || !host.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'-' | b'_' | b':' | b'*' | b'?' | b'!')
            })
        {
            return Err(Error::Config(format!(
                "invalid Windows host pattern in remote.SSH.remotePlatform: {host}"
            )));
        }
    }
    hosts.sort();
    Ok(hosts)
}

fn render_config(
    source_config: &std::path::Path,
    directory: &std::path::Path,
    windows_hosts: &[String],
) -> String {
    let mut output = String::from(
        "# Generated by Cursor BYOK. Changes are replaced while integration is enabled.\n",
    );
    if !windows_hosts.is_empty() {
        output.push_str(&format!(
            "Host {}\n    PermitLocalCommand yes\n    LocalCommand {}\n\n",
            windows_hosts.join(" "),
            local_command(directory, "windows")
        ));
    }
    output.push_str(&format!(
        "Host *\n    PermitLocalCommand yes\n    LocalCommand {}\n{}{}Include \"{}\"\n",
        local_command(directory, "unix"),
        control_master_config(directory),
        "\n",
        escape_ssh_quoted(source_config)
    ));
    output
}

/// A password-authenticated session cannot authenticate a second SSH
/// connection, so skill sync reuses the interactive connection's multiplex
/// master.
fn control_master_config(directory: &std::path::Path) -> String {
    format!(
        "    ControlMaster auto\n    ControlPath \"{}\"\n    ControlPersist 60\n",
        escape_ssh_quoted(&directory.join(CONTROL_SOCKET_NAME))
    )
}

/// Runs locally after authentication. The synchronous fast path must not reuse
/// a ControlMaster from the session executing this command: that master is
/// blocked until LocalCommand returns. The helper's detached worker retries
/// through the master only after this command has returned.
fn local_command(directory: &std::path::Path, remote_platform: &str) -> String {
    format!(
        "sh \"{}\" %n %p %r {remote_platform}",
        escape_ssh_quoted(&directory.join(SKILL_HELPER_UNIX))
    )
}

fn write_skill_helper(
    directory: &std::path::Path,
    source_config: &std::path::Path,
    proxy_port: u16,
    skill_sync: &SkillSyncServer,
) -> Result<()> {
    let unix_url = skill_sync.unix_url(proxy_port);
    let windows_url = skill_sync.windows_url(proxy_port);
    let windows_command = windows_remote_command();
    let config = directory.join(CONFIG_FILE_NAME);
    let log = directory.join(SKILL_LOG);
    let script = unix_skill_helper(
        directory,
        &config,
        source_config,
        &unix_url,
        &windows_url,
        &windows_command,
        &log,
    );
    write_atomic(&directory.join(SKILL_HELPER_UNIX), script.as_bytes())
}

/// Stages the pushed script on disk before running it. Reading stdin into a
/// file keeps multi-line scripts out of `-Command -`, whose parsing of piped
/// input varies between Windows PowerShell versions.
fn windows_remote_command() -> String {
    let script = r#"$d = Join-Path $HOME '.cursor-byok/remote-ssh'
New-Item -ItemType Directory -Force -Path $d | Out-Null
$f = Join-Path $d 'sync.ps1'
$i = [Console]::OpenStandardInput()
$o = [IO.File]::Create($f)
try { $i.CopyTo($o) } finally { $o.Dispose() }
try { & powershell -NoProfile -ExecutionPolicy Bypass -File $f } finally { Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $f }
"#;
    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    format!("powershell -NoProfile -EncodedCommand {encoded}")
}

fn unix_skill_helper(
    directory: &std::path::Path,
    config: &std::path::Path,
    source_config: &std::path::Path,
    unix_url: &str,
    windows_url: &str,
    windows_command: &str,
    log: &std::path::Path,
) -> String {
    format!(
        r#"#!/bin/sh
# Generated by Cursor BYOK. Changes are replaced while integration is enabled.
set +e
case "$1" in
--worker)
  shift
  alias="$1"
  port="$2"
  user="$3"
  platform="$4"
  script="$5"
  dir='{dir}'
  log='{log}'
  config='{config}'
  source='{source}'
  if [ "$platform" = windows ]; then
    remote_command='{windows_command}'
  else
    remote_command='bash -s'
  fi
  socket=$(ssh -G -F "$config" -p "$port" -l "$user" -- "$alias" 2>>"$log" | sed -n 's/^controlpath //p' | head -n 1)
  if [ -z "$socket" ] || [ "$socket" = none ]; then
    printf '%s\n' 'Cursor BYOK: skill sync skipped; no SSH control socket is available.' >>"$log"
    rm -f "$script"
    exit 0
  fi
  n=0
  while [ "$n" -lt 50 ]; do
    if ssh -S "$socket" -F "$source" -O check -p "$port" -l "$user" -- "$alias" >/dev/null 2>&1; then
      break
    fi
    sleep 0.2
    n=$((n + 1))
  done
  ssh -S "$socket" -F "$source" -T -p "$port" -l "$user" -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -o LogLevel=ERROR -o RemoteCommand=none -- "$alias" "$remote_command" < "$script" >>"$log" 2>&1
  if [ $? -ne 0 ]; then
    printf '%s\n' 'Cursor BYOK: user skill sync failed; continuing the Remote SSH connection.' >>"$log"
  fi
  rm -f "$script"
  exit 0
  ;;
esac
alias="$1"
port="$2"
user="$3"
platform="$4"
dir='{dir}'
log='{log}'
script="$dir/sync-skills.$$"
mkdir -p "$dir"
if [ "$platform" = windows ]; then
  url='{windows_url}'
  remote_command='{windows_command}'
else
  url='{unix_url}'
  remote_command='bash -s'
fi
if ! curl -fsS --max-time 15 --noproxy '*' "$url" -o "$script" 2>>"$log"; then
  printf '%s\n' 'Cursor BYOK: user skill sync download failed; continuing the Remote SSH connection.' >>"$log"
  rm -f "$script"
  exit 0
fi
ssh -F '{source}' -T -p "$port" -l "$user" -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -o LogLevel=ERROR -o ControlMaster=no -o ControlPath=none -o RemoteCommand=none -- "$alias" "$remote_command" < "$script" >>"$log" 2>&1
if [ $? -eq 0 ]; then
  rm -f "$script"
  exit 0
fi
# The fast path needs a key or agent. A password-authenticated connection
# cannot authenticate a second session, so retry through the multiplex master
# that the interactive connection creates; it is blocked until this
# LocalCommand returns, hence the detached worker.
nohup sh "$0" --worker "$alias" "$port" "$user" "$platform" "$script" >>"$log" 2>&1 &
exit 0
"#,
        dir = sh_quote(directory),
        log = sh_quote(log),
        config = sh_quote(config),
        source = sh_quote(source_config),
        unix_url = unix_url,
        windows_url = windows_url,
        windows_command = windows_command,
    )
}

fn sh_quote(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\'', "'\\''")
}

fn escape_ssh_quoted(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn path_value(path: &std::path::Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

fn restore_value(settings: &mut BTreeMap<String, Value>, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            settings.insert(key.into(), value);
        }
        None => {
            settings.remove(key);
        }
    }
}

fn write_atomic(path: &std::path::Path, data: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(temporary, path)?;
    Ok(())
}

fn remove_if_exists(path: &std::path::Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Offline RemoteGit over independent OpenSSH processes. Connection identity
/// comes from persisted Remote rows; credentials and aliases come from the
/// existing managed SSH configuration, never from a local-loop child.
pub(crate) struct DirectSshRemoteGit {
    config: PathBuf,
    channels: BTreeMap<String, DirectRemoteChannel>,
}

struct DirectRemoteChannel {
    target: crate::worktree::RemoteSshTarget,
    repo_root: PathBuf,
}

impl DirectSshRemoteGit {
    pub(crate) fn from_worktrees(
        data_dir: &Path,
        rows: &[crate::store::WorktreeRecord],
    ) -> Result<Self> {
        let mut channels = BTreeMap::new();
        for row in rows.iter().filter(|row| row.remote) {
            let target = crate::worktree::RemoteSshTarget::parse(&row.repo_root)?;
            channels.insert(
                row.conversation_id.clone(),
                DirectRemoteChannel {
                    repo_root: target.path.clone(),
                    target,
                },
            );
        }
        let config = data_dir.join(DIRECTORY_NAME).join(CONFIG_FILE_NAME);
        if !channels.is_empty() {
            let metadata = fs::symlink_metadata(&config).map_err(|error| {
                Error::Config(format!(
                    "Remote SSH reset has no direct SSH channel config {}: {error}",
                    config.display()
                ))
            })?;
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(Error::Config(format!(
                    "Remote SSH reset requires a regular managed SSH config {}",
                    config.display()
                )));
            }
        }
        Ok(Self { config, channels })
    }
}

impl crate::worktree::RemoteGit for DirectSshRemoteGit {
    fn bind(
        &self,
        conversation_id: &str,
        _repo_root: &Path,
        _handle: Option<Arc<crate::cursor::transport::TransportHandle>>,
    ) -> Result<()> {
        Err(Error::Config(format!(
            "direct SSH channel for {conversation_id} is fixed by its persisted Remote row"
        )))
    }

    fn unbind(&self, _conversation_id: &str) {}

    fn run<'a>(
        &'a self,
        conversation_id: &'a str,
        cwd: &'a Path,
        args: &'a [String],
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<crate::worktree::GitOutput>> + Send + 'a>,
    > {
        Box::pin(async move {
            let channel = self.channels.get(conversation_id).ok_or_else(|| {
                Error::Config(format!(
                    "Remote SSH worktree {conversation_id} has no direct SSH channel"
                ))
            })?;
            if cwd != channel.repo_root && !cwd.starts_with(&channel.repo_root) {
                return Err(Error::Config(format!(
                    "remote Git directory {} escapes the registered repository {}",
                    cwd.display(),
                    channel.repo_root.display()
                )));
            }
            let remote_command = std::iter::once("LC_ALL=C git -C".to_owned())
                .chain(std::iter::once(crate::worktree::posix_argument(
                    &cwd.to_string_lossy(),
                )))
                .chain(args.iter().map(|arg| crate::worktree::posix_argument(arg)))
                .collect::<Vec<_>>()
                .join(" ");
            let mut command = tokio::process::Command::new("ssh");
            command.arg("-F").arg(&self.config).arg("-T").args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "LogLevel=ERROR",
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-o",
                "RemoteCommand=none",
                "-o",
                "PermitLocalCommand=no",
            ]);
            if let Some(user) = channel.target.user.as_deref() {
                command.arg("-l").arg(user);
            }
            if let Some(port) = channel.target.port {
                command.arg("-p").arg(port.to_string());
            }
            command
                .arg("--")
                .arg(channel.target.ssh_host())
                .arg(remote_command)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(60), command.output())
                .await
                .map_err(|_| {
                    Error::Config(format!(
                        "direct SSH Git timed out for Remote worktree {conversation_id}"
                    ))
                })?
                .map_err(|error| {
                    Error::Config(format!(
                        "cannot start direct SSH Git for Remote worktree {conversation_id}: {error}"
                    ))
                })?;
            Ok(crate::worktree::GitOutput {
                success: output.status.success(),
                code: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

#[cfg(test)]
#[path = "../tests/unit/local_app/remote_ssh_settings.rs"]
mod remote_ssh_settings_tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/remote_ssh.rs"]
mod tests;
