# Server and desktop verification

本文只记录当前最终代码的验证入口。自动化通过不证明真实 Cursor UI、Official
账号、付费 provider、Remote SSH、Tauri WebView、其他构建目标或发布已完成。

## 全量门禁

从仓库根执行。local-loop 集成测试使用真实提取的 Node runtime；Node 门禁只要求
26.x。`apps/desktop/src-tauri/resources/node/cursor-byok-node` 已暂存且 major 匹配时
优先使用它；否则直接使用 PATH 中 major 匹配的 `node`，不会触发本地下载。打包入口
仍会暂存固定的 26.14.0 运行时。

```bash
make check
```

`check-node-runtime` 要求已解析运行时输出 `v26.x`，否则立即失败。Makefile 用该
绝对路径执行 Node 测试，并在 `target/product-node/node` 建立链接供 npm 脚本使用；
同时自动把同一路径传给 Rust 测试。`make check` 不下载运行时；首次仍需按下文提取
local-loop 资产。

`make check` 依次执行：

- Node 26.x 运行时门禁（暂存的产品运行时优先，否则系统运行时）；
- `cargo fmt --all -- --check`；
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`；
- `cargo test --workspace --all-targets --all-features`；
- extractor 的 Go/vet 与两个 shell suite；
- `build_wire`；
- local-loop 的提取检查、完整 Node suite 和逐文件 bridge suite；
- 五个 packaging 测试文件；
- Desktop 的三类 typecheck、测试 runner 与 Vite build。

Makefile 默认导出 `RUST_MIN_STACK=16777216`。真实 Node 链路的 integration target
需要显式 feature；`--workspace --all-features` 已包含它。

## 精确 target

```bash
cargo test -p cursor-server --test build_wire -- --test-threads=1
cargo test -p cursor-server --test provider --features test-support
cargo test -p cursor-server --test application --features test-support
cargo test -p cursor-server --test remote_request_map --features test-support
make check-local-loop-rust
cargo test -p cursor-server --test local_loop --features test-support reset_offline -- --test-threads=1
cargo test -p cursor-server --lib maintenance -- --test-threads=1
cargo test -p cursor-server --lib remote_ -- --test-threads=1
cargo test --package cursor-byok-desktop
```

`reset_offline` 包含生产 CLI → maintenance → 独立 SSH executable → 真实 Git fixture
的全链反例，覆盖 Remote 成功、无 managed config、IPv6 字面量/user/port、zoned IPv6
原始 URI 持久化与 `%25zone` → `%zone` OpenSSH host 投影、submodule 整批阻断与检测
失败重试、branch 删除失败后的 branch-only 重试，以及 SSH 进程运行期间双 lease 仍由
reset 持有。首包单元测试直接经过 `best_of_n_child`，确认 zoned URI 在进入通用 URL
解析前交由唯一 `RemoteSshTarget` 解析器处理，并保留 user/port/路径和持久化身份。
混合 Local+Remote 批次会证明 Remote submodule 在首个本地删除前阻断。fixture 只替代
SSH 网络边界；它不是实际 SSH host 验收，也不证明真实 Remote SSH 凭据或远端副作用
已经验证。

`server/Cargo.toml` 使用 `autotests=false`，最终只有 `build_wire`、`provider`、
`application`、`remote_request_map` 与 `local_loop` 五个 server integration
target。单元测试由所属模块通过 `#[cfg(test)]` 和显式路径挂载。

| Target | 行为边界 |
| --- | --- |
| `build_wire` | 3.27.22 descriptor/OUT_DIR 隔离、完整 rewrite closure、Connect 长度 |
| `provider` | 内置/插件路由、完整流事件、provider-only Calls、并发与取消 |
| `application` | 管理 API、Calls、cache-only、Commit 与外围服务 |
| `remote_request_map` | HTTP/1.1 路由、ServerConfig、Run=501 与 capture 映射 |
| `local_loop` | 真实 Node 的文本、工具、storage、锁、worktree、路由、切换与离线 reset |

`local_loop` 只把外部 provider、Official upstream 和客户端网络边界替换为本地
可控端点；Node runtime、`serveRun`、hosted session、Rust transport、SQLite 和
ProviderRouter 都是产品实现。该证据不是 Cursor Desktop UI 或真实账号验证。

## Node 与真实提取

```bash
NODE="$(command -v node)"
test "$("$NODE" --version | cut -d. -f1)" = "v26"
"$NODE" support/cursor-local-loop/extract.mjs --check
"$NODE" support/cursor-local-loop/verify.cjs
"$NODE" support/cursor-local-loop/scripts/check-test-files.mjs
"$NODE" --test support/cursor-local-loop/extract.test.mjs \
  support/cursor-local-loop/bridge/tests/*.test.mjs
for test in support/cursor-local-loop/bridge/tests/*.test.mjs; do
  "$NODE" --test "$test" || exit $?
done
```

这些命令只要求 Node 26.x；`make check-local-loop` 会优先使用已暂存的产品运行时，
否则使用同一系统运行时。逐文件执行用于防止通配符或空文件产生误导性的文件级成功，
每个 bridge 文件必须有真实用例。

从本机 Cursor 3.27.22 重新提取到独立临时目录，避免覆盖当前生成资产。默认输入为
macOS `/Applications/Cursor.app`、Ubuntu `/usr/share/cursor`；`--app` 或
`CURSOR_APP` 可覆盖：

```bash
"$NODE" support/cursor-local-loop/extract.mjs \
  --out "$(mktemp -d)/generated"
```

Extractor 的独立门禁：

```bash
(cd support/cursor-protocol-extractor && go vet ./extractor/ && go test ./...)
bash support/cursor-protocol-extractor/scripts/extract_test.sh
bash support/cursor-protocol-extractor/scripts/verify_snapshot_test.sh
bash support/cursor-protocol-extractor/scripts/verify_snapshot.sh
```

真实协议复现需要把完整提取、裁剪结果与 tracked 快照比较：

```bash
# 默认输入: macOS /Applications/Cursor.app, Ubuntu /usr/share/cursor。
bash support/cursor-protocol-extractor/scripts/extract.sh
# 或显式指定输入与输出。
bash support/cursor-protocol-extractor/scripts/extract.sh \
  /path/to/Cursor /tmp/cursor-protocol-3.27-full
bash support/cursor-protocol-extractor/scripts/prune.sh \
  /tmp/cursor-protocol-3.27-full /tmp/cursor-protocol-3.27-pruned
diff -r /tmp/cursor-protocol-3.27-pruned protocols/cursor
```

完整提取只写临时目录；不要用 tracked 目录作为 `extract.sh` 输出。协议 fixture
的当前来源与 SHA-256 见 `server/src/tests/fixtures/protocol/README.md`。

## Deno 与插件

Deno 2.9.8 仍属于插件 worker 和 SDK 的支持面。需要显式运行 ignored Rust 用例，
并分别验证 Deno suite 有实际执行用例：

```bash
BYOK_REQUIRE_DENO=1 cargo test -p cursor-server --lib -- --ignored
deno test --junit-path=/tmp/deno-sdk-tests.xml --config server/src/plugin/sdk/deno.json server/src/tests/plugin/sdk
deno test --allow-sys=hostname,osRelease --allow-run=deno --allow-read=server --junit-path=/tmp/deno-builtin-tests.xml \
  --config server/src/plugin/sdk/deno.json server/plugins/tests
```

CI 从 JUnit 的 `tests - disabled` 计算实际执行数，并要求 SDK 的
`raw_arguments_test.ts`、`stream_state_test.ts` 与内置插件的合并 Qoder suite
`plugins/tests/qoder_test.ts` 均有非零执行。Deno 自身在空 suite 上也可能退出 0，
因此不能只检查进程状态。

## Desktop

```bash
(cd apps/desktop && npm run check)
npm --prefix apps/desktop run tauri:build -- --debug --no-bundle
cargo test --package cursor-byok-desktop
```

`npm run check` 使用编译后的生产组件与 mock 边界，不是真实 WebView。raw Tauri
命令只做编译检查，不 staging，也不生成 release artifact。真实 Calls/Settings、
中英文、滚动与外部详情页仍须在可用桌面环境中单独验收。

## 资产与发布验证

```bash
make check-assets
make build-local-loop
"$PWD/apps/desktop/src-tauri/resources/node/cursor-byok-node" \
  apps/desktop/scripts/fetch-local-loop-assets.mjs --verify
node apps/desktop/scripts/package-desktop.mjs
```

打包入口始终使用当前 host：triple 从 `rustc -vV` 读取，不接受目标架构参数；默认从
系统 Cursor 提取 local loop，`--app` 或 `CURSOR_APP` 可指定其他安装。macOS 生成
包含 unsigned `.app` 的 `.app.zip`，Linux 生成 `.deb`。staging、packaging 记录、
release verifier 与 packaged supervisor 各自有明确边界，详见
`apps/desktop/PACKAGING.md`。

不得把固定 zip/deb fixture 当作其他 target 的真实构建证据，也不得把 artifact
内部 hash 自洽当作独立上游重提取证明。release workflow 的 tag/publish 是外部写
操作，只能由发布 owner 在另行批准后执行。
