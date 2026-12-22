//! Test fixture for placing the pinned host Deno into a per-test runtime layout.

use std::{path::Path, time::Duration};

use cursor_server::plugin::{PluginRuntime, PluginRuntimeState};

/// Places the host Deno where the production installer would put it and lets
/// `PluginRuntime` validate it. The plugin data, runtime and SDK stay under the
/// test's temporary data directory.
///
/// On Unix the executable is linked rather than copied: while `std::fs::copy`
/// is running, a sibling test's `posix_spawn` child can inherit this thread's
/// writable destination descriptor, keeping the new executable's write count
/// alive after the copy closes it and causing `ETXTBSY` when this thread spawns
/// it. The host binary is immutable, so a symlink keeps each test's runtime
/// layout isolated without creating a writable executable inode. Non-Unix
/// hosts stage the copy as `<name>.part` and rename it into place.
pub async fn ready_plugin_runtime(data_root: &Path, host_deno: &Path) -> PluginRuntime {
    let asset = cursor_server::deno::RuntimeAsset::current()
        .expect("integration tests run on a supported platform");
    let runtime_root = data_root.join("plugins/runtime");
    let executable = runtime_root
        .join("deno")
        .join(format!("v{}", cursor_server::deno::version()))
        .join(asset.target)
        .join(asset.executable_name());
    std::fs::create_dir_all(
        executable
            .parent()
            .expect("runtime executable has a parent directory"),
    )
    .unwrap();
    let host = host_deno
        .canonicalize()
        .expect("resolve the host Deno executable");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&host, &executable)
        .expect("link the host Deno into the runtime layout");
    #[cfg(not(unix))]
    {
        let staging = executable.with_file_name(format!("{}.part", asset.executable_name()));
        std::fs::copy(&host, &staging).expect("copy the host Deno into the runtime layout");
        std::fs::rename(&staging, &executable)
            .expect("publish the host Deno into the runtime layout");
    }
    let runtime = PluginRuntime::at(runtime_root).unwrap();
    for _ in 0..1200 {
        let status = runtime.status();
        match status.state {
            PluginRuntimeState::Ready => return runtime,
            PluginRuntimeState::Failed => panic!(
                "plugin runtime validation failed: {}",
                status.error.unwrap_or_default()
            ),
            _ => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    }
    panic!(
        "plugin runtime did not become ready: {:?}",
        runtime.status()
    );
}
