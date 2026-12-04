use super::*;
use crate::{
    plugin::{catalog::PluginEntry, worker::PluginWorker},
    store::Store,
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "requires deno"]
async fn collector_uses_the_same_plugin_working_directory_as_worker() {
    let directory = tempfile::tempdir().unwrap();
    let entry = directory.path().join("main.ts");
    std::fs::write(directory.path().join("name.txt"), "Relative model name").unwrap();
    std::fs::write(&entry, "import { defineProviderPlugin } from 'cursor-byok:plugin'; defineProviderPlugin({providers:[{id:'test',displayName:Deno.readTextFileSync('./name.txt'),providerType:'test',invoke:()=>Promise.resolve({status:'completed'})}]});").unwrap();
    let loader = PluginDefinitionLoader::for_test(directory.path()).unwrap();
    let definition = loader
        .load(Path::new("deno"), directory.path(), &entry)
        .await
        .unwrap();
    assert_eq!(definition.providers[0].display_name, "Relative model name");
}

// Run the same read probe during collect and a real worker invocation. The SDK
// is a sibling, not a child of the plugin; neither grant may include the root.
async fn assert_collector_and_worker_paths(directory: &Path, sdk: &Path, secret: &Path) {
    let loader = PluginDefinitionLoader::at(sdk.to_owned()).unwrap();
    let entry_path = directory.join("main.ts");
    std::fs::write(directory.join("name.txt"), "Relative model name").unwrap();
    let source = format!(
        r#"
import {{ defineProviderPlugin }} from 'cursor-byok:plugin';
function denied(path) {{
  try {{ Deno.readTextFileSync(path); return false; }}
  catch (error) {{ if (error.name !== 'NotCapable') throw error; return true; }}
}}
function probe() {{
  return {{ cwd: Deno.cwd(), name: Deno.readTextFileSync('./name.txt'),
    sdk: Deno.readTextFileSync({sdk_file}).length > 0,
    outsideDenied: denied({secret}), parentDenied: denied('../secret.txt') }};
}}
defineProviderPlugin({{ providers: [{{ id: 'test', providerType: 'test',
  displayName: JSON.stringify(probe()), models: {{ list: async () => probe() }},
  invoke: async () => ({{ status: 'completed' }}) }}] }});
"#,
        sdk_file = serde_json::to_string(&loader.sdk_dir().join("plugin.ts")).unwrap(),
        secret = serde_json::to_string(secret).unwrap(),
    );
    std::fs::write(&entry_path, source).unwrap();
    let paths = read_paths(directory, sdk).unwrap();
    assert_eq!(paths.directory, directory.canonicalize().unwrap());
    assert_eq!(
        paths.permission,
        format!(
            "--allow-read={},{}",
            directory.canonicalize().unwrap().display(),
            sdk.canonicalize().unwrap().display()
        )
    );
    let definition = loader
        .load(Path::new("deno"), directory, &entry_path)
        .await
        .unwrap();
    let collected: serde_json::Value =
        serde_json::from_str(definition.providers[0].display_name.as_str().unwrap()).unwrap();
    let expected = serde_json::json!({
        "cwd": directory.canonicalize().unwrap(), "name": "Relative model name",
        "sdk": true, "outsideDenied": true, "parentDenied": true,
    });
    assert_eq!(
        collected, expected,
        "collector must keep exact directory grants"
    );
    let entry = PluginEntry {
        directory: directory.to_owned(),
        entry: entry_path,
        definition,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1, "id": "dev.cwd", "name": "Paths", "version": "1.0.0",
            "icon": "unused.svg", "entry": "main.ts",
        }))
        .unwrap(),
        icon: String::new(),
    };
    let worker = PluginWorker::new(
        &entry,
        PathBuf::from("deno"),
        loader,
        Store::connect("sqlite::memory:").await.unwrap(),
    );
    let result = worker
        .invoke(
            "models.list",
            serde_json::json!({"providerId":"test"}),
            CancellationToken::new(),
        )
        .await;
    let _ = worker.stop().await;
    assert_eq!(
        result.unwrap(),
        expected,
        "worker must match collector cwd and grants"
    );
}

#[tokio::test]
#[ignore = "requires deno"]
async fn collector_and_worker_read_paths_with_spaces_without_parent_access() {
    let root = tempfile::Builder::new()
        .prefix("plugin read paths ")
        .tempdir()
        .unwrap();
    let directory = root.path().join("plugin with spaces");
    std::fs::create_dir(&directory).unwrap();
    let secret = root.path().join("secret.txt");
    std::fs::write(&secret, "outside plugin and SDK").unwrap();
    assert_collector_and_worker_paths(&directory, &root.path().join("SDK with spaces"), &secret)
        .await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires deno"]
async fn collector_and_worker_resolve_plugin_and_sdk_symlinks() {
    let root = tempfile::Builder::new()
        .prefix("plugin symlinks ")
        .tempdir()
        .unwrap();
    let directory = root.path().join("real plugin");
    let sdk = root.path().join("real SDK");
    std::fs::create_dir(&directory).unwrap();
    std::fs::create_dir(&sdk).unwrap();
    let plugin_alias = root.path().join("plugin alias");
    let sdk_alias = root.path().join("SDK alias");
    std::os::unix::fs::symlink(&directory, &plugin_alias).unwrap();
    std::os::unix::fs::symlink(&sdk, &sdk_alias).unwrap();
    let secret = root.path().join("secret.txt");
    std::fs::write(&secret, "outside plugin and SDK").unwrap();
    assert_collector_and_worker_paths(&plugin_alias, &sdk_alias, &secret).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires deno on macOS"]
async fn collector_and_worker_share_var_and_private_var_identity() {
    let root = tempfile::Builder::new()
        .prefix("plugin var alias ")
        .tempdir_in("/var/tmp")
        .unwrap();
    let real = root.path().canonicalize().unwrap();
    let alias = Path::new("/var").join(real.strip_prefix("/private/var").unwrap());
    assert_ne!(alias, real);
    let directory = alias.join("plugin");
    std::fs::create_dir(&directory).unwrap();
    let secret = alias.join("secret.txt");
    std::fs::write(&secret, "outside plugin and SDK").unwrap();
    assert_collector_and_worker_paths(&directory, &alias.join("SDK"), &secret).await;
    assert_collector_and_worker_paths(
        &real.join("plugin"),
        &real.join("SDK"),
        &real.join("secret.txt"),
    )
    .await;
}

#[test]
fn read_paths_reject_missing_files_and_permission_separators() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "not a directory").unwrap();
    let missing = root.path().join("missing");
    let comma = root.path().join("invalid,permission");
    std::fs::create_dir(&comma).unwrap();
    for invalid in [&missing, &file, &comma] {
        assert!(read_paths(invalid, root.path()).is_err());
        assert!(read_paths(root.path(), invalid).is_err());
    }
    assert!(file_url(&missing).is_err());
}

#[cfg(unix)]
#[test]
fn read_paths_reject_dangling_links_and_non_utf8_paths() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let root = tempfile::tempdir().unwrap();
    let dangling = root.path().join("dangling");
    std::os::unix::fs::symlink(root.path().join("missing"), &dangling).unwrap();
    let non_utf8 = root.path().join(OsStr::from_bytes(b"bad-\xff"));
    // macOS rejects non-UTF-8 names at the filesystem boundary; other Unix
    // filesystems can create one and exercise the explicit UTF-8 validation.
    #[cfg(not(target_os = "macos"))]
    std::fs::create_dir(&non_utf8).unwrap();
    for invalid in [&dangling, &non_utf8] {
        assert!(read_paths(invalid, root.path()).is_err());
        assert!(read_paths(root.path(), invalid).is_err());
    }
}

#[test]
fn parses_descriptor_marker() {
    let output = br#"CURSOR_BYOK_PLUGIN_DEFINITION:{"providers":[{"id":"codex","displayName":"OpenAI Codex","description":null,"providerType":"openai","resourceType":"chatgpt-account","hasModels":true,"hasNotes":false}],"resources":[{"type":"chatgpt-account","displayName":"ChatGPT accounts","add":[{"type":"oauth2.0","id":"chatgpt-device","displayName":"Sign in","description":null}],"import":{"displayName":"Import","description":null,"accept":[".json"],"multiple":true},"canRefresh":true,"canRemove":false}]}"#;
    let descriptor = parse_definition_output(output).unwrap();
    assert_eq!(descriptor.providers[0].id, "codex");
    assert_eq!(
        descriptor.providers[0].resource_type.as_deref(),
        Some("chatgpt-account")
    );
    assert_eq!(descriptor.resources[0].add[0].method_type, "oauth2.0");
    assert!(descriptor.resources[0].import.is_some());
}
