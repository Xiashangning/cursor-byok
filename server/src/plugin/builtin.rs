//! Pre-installs bundled built-in plugins into the user's installed directory.
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::{Error, Result};

const COMPLETE_FILE: &str = ".complete";

/// 随二进制打包的内置插件文件;发布构建没有源码目录,靠这里预装。
const CODEX_AUTH: &[(&str, &str)] = &[
    (
        "plugin.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/plugin.json"
        )),
    ),
    (
        "main.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/main.ts"
        )),
    ),
    (
        "provider.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/provider.ts"
        )),
    ),
    (
        "models.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/models.ts"
        )),
    ),
    (
        "oauth.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/oauth.ts"
        )),
    ),
    (
        "resources.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/resources.ts"
        )),
    ),
    (
        "assets/codex.svg",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/codex-auth/assets/codex.svg"
        )),
    ),
];

const GROK_AUTH: &[(&str, &str)] = &[
    (
        "plugin.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/plugin.json"
        )),
    ),
    (
        "main.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/main.ts"
        )),
    ),
    (
        "provider.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/provider.ts"
        )),
    ),
    (
        "models.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/models.ts"
        )),
    ),
    (
        "oauth.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/oauth.ts"
        )),
    ),
    (
        "resources.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/resources.ts"
        )),
    ),
    (
        "assets/grok.svg",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/grok-auth/assets/grok.svg"
        )),
    ),
];

const KIMI_AUTH: &[(&str, &str)] = &[
    (
        "plugin.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/plugin.json"
        )),
    ),
    (
        "main.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/main.ts"
        )),
    ),
    (
        "provider.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/provider.ts"
        )),
    ),
    (
        "models.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/models.ts"
        )),
    ),
    (
        "oauth.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/oauth.ts"
        )),
    ),
    (
        "resources.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/resources.ts"
        )),
    ),
    (
        "assets/kimi.svg",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/kimi-auth/assets/kimi.svg"
        )),
    ),
];

const QODER_AUTH: &[(&str, &str)] = &[
    (
        "plugin.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/plugin.json"
        )),
    ),
    (
        "main.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/main.ts"
        )),
    ),
    (
        "provider.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/provider.ts"
        )),
    ),
    (
        "request.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/request.ts"
        )),
    ),
    (
        "stream.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/stream.ts"
        )),
    ),
    (
        "models.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/models.ts"
        )),
    ),
    (
        "sign.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/sign.ts"
        )),
    ),
    (
        "oauth.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/oauth.ts"
        )),
    ),
    (
        "resources.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/resources.ts"
        )),
    ),
    (
        "assets/qoder.svg",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/qoder-auth/assets/qoder.svg"
        )),
    ),
];

const TRAE_AUTH: &[(&str, &str)] = &[
    (
        "plugin.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/plugin.json"
        )),
    ),
    (
        "main.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/main.ts"
        )),
    ),
    (
        "provider.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/provider.ts"
        )),
    ),
    (
        "models.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/models.ts"
        )),
    ),
    (
        "request.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/request.ts"
        )),
    ),
    (
        "stream.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/stream.ts"
        )),
    ),
    (
        "oauth.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/oauth.ts"
        )),
    ),
    (
        "resources.ts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/resources.ts"
        )),
    ),
    (
        "assets/trae.svg",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/build-in/trae-auth/assets/trae.svg"
        )),
    ),
];

const PLUGINS: &[(&str, &[(&str, &str)])] = &[
    ("codex-auth", CODEX_AUTH),
    ("grok-auth", GROK_AUTH),
    ("kimi-auth", KIMI_AUTH),
    ("qoder-auth", QODER_AUTH),
    ("trae-auth", TRAE_AUTH),
];

/// 内置插件的 id 和目录名都不能被用户安装覆盖。
pub(super) fn is_reserved_plugin(plugin_id: &str) -> bool {
    PLUGINS.iter().any(|(directory, files)| {
        *directory == plugin_id || plugin_id_of(files).as_deref() == Some(plugin_id)
    })
}

fn plugin_id_of(files: &[(&str, &str)]) -> Option<String> {
    let manifest = files.iter().find(|(name, _)| *name == "plugin.json")?.1;
    let value: serde_json::Value = serde_json::from_str(manifest).ok()?;
    value.get("id")?.as_str().map(str::to_owned)
}

/// Installs each built-in through a complete staging directory. A bundle is
/// accepted only when every embedded file and the completion fingerprint match.
pub(super) fn install(installed: &Path) -> Result<()> {
    std::fs::create_dir_all(installed)?;
    // 安装目标是所有进程共享的数据目录:并行测试和同时运行的应用会并发走到
    // staging/publish 的目录改名,在 exists/rename 的间隙互相踩踏(NotFound)。
    // 用文件锁把整个安装串行化;锁随句柄关闭自动释放。
    let lock = std::fs::File::create(installed.join(".install.lock"))?;
    lock.lock()?;
    for (name, files) in PLUGINS {
        install_one(installed, name, files)?;
    }
    Ok(())
}

fn install_one(installed: &Path, name: &str, files: &[(&str, &str)]) -> Result<()> {
    let target = installed.join(name);
    let staging = installed.join(format!(".{name}.staging"));
    let backup = installed.join(format!(".{name}.backup"));
    let fingerprint = bundle_fingerprint(files)?;

    if complete(&target, files, &fingerprint) {
        remove_dir_if_exists(&staging)?;
        remove_dir_if_exists(&backup)?;
        return Ok(());
    }

    if !target.exists() {
        if complete(&staging, files, &fingerprint) {
            publish(&staging, &target, &backup)?;
            return Ok(());
        }
        if backup.exists() {
            std::fs::rename(&backup, &target)?;
            if complete(&target, files, &fingerprint) {
                remove_dir_if_exists(&staging)?;
                return Ok(());
            }
        }
    }

    remove_dir_if_exists(&staging)?;
    write_bundle(&staging, files, &fingerprint)?;
    if !complete(&staging, files, &fingerprint) {
        return Err(Error::Config(format!(
            "built-in plugin staging validation failed: {name}"
        )));
    }
    publish(&staging, &target, &backup)
}

fn bundle_fingerprint(files: &[(&str, &str)]) -> Result<String> {
    let manifest = files
        .iter()
        .find(|(name, _)| *name == "plugin.json")
        .map(|(_, content)| *content)
        .expect("built-in plugin bundles plugin.json");
    let value: serde_json::Value = serde_json::from_str(manifest)?;
    if value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .is_none()
    {
        return Err(Error::Config(
            "built-in plugin manifest requires version".into(),
        ));
    }
    let mut digest = Sha256::new();
    for (relative, content) in files {
        digest.update(relative.as_bytes());
        digest.update([0]);
        digest.update(content.as_bytes());
        digest.update([0]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn complete(directory: &Path, files: &[(&str, &str)], fingerprint: &str) -> bool {
    if std::fs::read_to_string(directory.join(COMPLETE_FILE))
        .ok()
        .as_deref()
        != Some(fingerprint)
    {
        return false;
    }
    for (relative, content) in files {
        if std::fs::read_to_string(directory.join(relative))
            .ok()
            .as_deref()
            != Some(*content)
        {
            return false;
        }
    }
    let expected = files.len() + 1;
    walkdir::WalkDir::new(directory)
        .min_depth(1)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .count()
        == expected
}

fn write_bundle(directory: &Path, files: &[(&str, &str)], fingerprint: &str) -> Result<()> {
    for (relative, content) in files {
        let path = directory.join(relative);
        let parent = path.parent().expect("plugin file path has a parent");
        std::fs::create_dir_all(parent)?;
        set_directory_permissions(parent)?;
        std::fs::write(&path, content)?;
        set_file_permissions(&path)?;
    }
    let marker = directory.join(COMPLETE_FILE);
    std::fs::write(&marker, fingerprint)?;
    set_file_permissions(&marker)
}

fn publish(staging: &Path, target: &Path, backup: &Path) -> Result<()> {
    if !target.exists() {
        std::fs::rename(staging, target)?;
        remove_dir_if_exists(backup)?;
        return Ok(());
    }
    remove_dir_if_exists(backup)?;
    std::fs::rename(target, backup)?;
    if let Err(error) = std::fs::rename(staging, target) {
        if backup.exists() {
            let _ = std::fs::rename(backup, target);
        }
        return Err(error.into());
    }
    remove_dir_if_exists(backup)
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn set_directory_permissions(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn set_file_permissions(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/plugin/builtin.rs"]
mod tests;
