# Cursor 协议提取器

> 唯一协议基线是 `protocols/cursor/{agent_v1,aiserver_v1}.proto`（Cursor `3.27.22`）。
> 内部 wire 基线是 `server/proto/{localmock_agent,localmock_aiserver,local_loop_inference}.proto`。
> 本文只描述当前 worktree 的实际行为，不把提取或测试通过当作客户端行为验证。

## 1. 用途与边界

`cursor-protocol-extractor` 从 Cursor 桌面客户端的 JavaScript bundle 中提取 protobuf
声明，裁剪成 tracked 快照，并为服务端生成 Rust/Go 绑定。

- 只读客户端安装目录；输入先复制到 `$TMPDIR` 再解析。
- 完整提取只写临时目录；`protocols/cursor` 只由 `prune.sh` 从完整提取结果生成。
- 不校验 bundle hash，也不能证明覆盖客户端全部协议声明；限制见 §8。
- `gen/` 是 gitignored 的 Go 绑定，由 `scripts/generate.sh` 从 tracked 快照生成。

| 依赖 | 何时需要 |
| --- | --- |
| Go 1.25.8+ | 总是 |
| `jq` | 默认输入版本校验、`generate.sh` 读取 manifest |
| `protoc` + `protoc-gen-go` | `scripts/generate.sh` |
| `prettier` / `npx` | 仅直接运行 `go run ./extractor` 且未传 `-skip-format` |

## 2. 目录与职责

```text
support/cursor-protocol-extractor/
├── extractor/                  # 3.27 bundle 解析、strict 诊断、扁平 .proto 渲染
├── prune/                      # descriptor 依赖图裁剪(闭包 + allowlist + import 过滤)
├── route-manifest.json         # tracked 快照: rewrite 根 + 路由 allowlist
├── scripts/
│   ├── extract.sh              # 默认输入守卫、完整提取到临时目录或显式非 tracked 输出
│   ├── prune.sh                # 按 manifest 裁剪完整提取结果
│   ├── internal_wire.sh        # 用 wire-manifest 生成 server/proto 三个内部文件
│   ├── generate.sh             # 按 manifest 生成 Go 绑定;--proto-dir 可审计完整提取
│   ├── verify_snapshot.sh      # tracked 快照、manifest、fixture provenance 只读校验
│   ├── extract_test.sh         # extract.sh 的 shell 回归
│   └── verify_snapshot_test.sh # verify_snapshot.sh 的负例回归
└── gen/                        # gitignored;Go 绑定,不是协议来源
```

## 3. 输入布局与 3.27.22 守卫

默认输入是系统安装的 Cursor：macOS `/Applications/Cursor.app`，Ubuntu
`/usr/share/cursor`。显式 input 可指向 AppImage 解包根。支持三种 JS 根布局：

| 布局 | JS 根 |
| --- | --- |
| macOS `.app` | `<root>/Contents/Resources/app` |
| 解包安装目录 | `<root>/Resources/app` 或 `<root>/resources/app` |
| AppImage 解包根 | `<root>/usr/share/cursor/resources/app` |

只有默认输入执行守卫：未显式传 input 时，默认从系统安装的 Cursor 提取——macOS
`/Applications/Cursor.app`，Ubuntu `/usr/share/cursor`。`package.json` 的字符串
`version` 必须等于 `EXPECTED_CURSOR_VERSION="3.27.22"`，且必须存在
`extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs`。
显式传入的 input 跳过版本与 daemon 校验，也不会回退到默认目录。

未显式传 output 时，`extract.sh` 创建新的临时目录并在结束时打印路径；显式
output 等于或位于 `protocols/cursor`、`server/proto` 内（含相对路径、`..`
和 symlink 解析后的物理路径）会直接失败。tracked 快照只能由 `prune.sh` /
`internal_wire.sh` 生成。

输入 bundle 的选择：固定主工作台、glass 工作台、extension host、
`cursor-always-local`、`cursor-agent-host` 入口，再用
`makeMessageType(|setEnumType(|makeEnum(|newFieldList(|static $()` 扫描其余
`*.js/*.mjs/*.cjs`（排除 `node_modules`），排序去重。

`molten/` 与 `cursor-resolver/dist/browser/` 是复制了不同协议版本的变体宿主，
不属于 local-loop 客户端基线，扫描时跳过。服务声明（service/rpc）不进入基线：
路由由 Rust 传输层拥有，不同宿主 bundle 的方法集合不一致。

## 4. 提取、裁剪与生成

```text
Cursor.app / 显式 bundle
  │ scripts/extract.sh            # 只写临时目录,strict 诊断失败即删除
  ▼
full extraction (六包或更多)
  │ scripts/prune.sh              # route-manifest.json
  ▼
protocols/cursor/{agent_v1,aiserver_v1}.proto
  │ server/build.rs               # 独立 OUT_DIR 子树 + descriptor
  ▼
Rust modules: proto::{agent, aiserver}

full extraction
  │ scripts/internal_wire.sh      # server/proto/wire-manifest.json
  ▼
server/proto/{localmock_agent,localmock_aiserver,local_loop_inference}.proto

protocols/cursor
  │ scripts/generate.sh
  ▼
support/cursor-protocol-extractor/gen/{agent,aiserver}/v1
support/cursor-protocol-extractor/gen/capture/{agent,aiserver}/v1  # capture 外围类型
```

### 4.1 `route-manifest.json`

每个 output 声明 `package`、`file`、`rewriteRoots`、`allowlist`：

- `rewriteRoots` 必须存在；从根消息出发沿字段类型求完整传递闭包。
- `allowlist` 追加路由/下行类型（例如 `AgentServerMessage`、`BidiPoll*`）。
  缺失的 allowlist 条目直接失败，不静默跳过。
- 快照只保留消息/枚举；service/rpc 声明不进入基线。
- 嵌套类型会保留其顶层容器并遍历容器字段；`map` 值类型同样进入闭包。
- 输出只保留全部被引用文件的 import；未使用 import 被删除。

### 4.2 `server/proto/wire-manifest.json`

同一格式，但输出内部 wire：`localmock_agent.proto`、`localmock_aiserver.proto`、
`local_loop_inference.proto`。`internal_wire.sh` 只替换这三个生成文件，保留 manifest。

### 4.3 Rust 生成隔离

`server/build.rs` 分别生成到 `OUT_DIR/cursor/`、`OUT_DIR/localmock/`、
`OUT_DIR/inference/`，各自带 `cursor_protocol_descriptors.bin`。同名 package
（`agent.v1`、`aiserver.v1`）因此不会互相覆盖；`build_wire` 断言 descriptor
来源文件和生成文件互不相同。

跨包类型通常复制到目标包；如果目标包已有同名但不同全限定名的类型，提取器保留原始包前缀和 import，禁止按短名合并。`localmock_agent.proto` 额外拥有四个此类 agent 类型及其依赖闭包，`localmock_aiserver.proto` 引用该内部文件；inference 则通过 `extern_path` 复用客户端 `agent.v1.CursorRule`。裁剪器保留这些直接跨包 import，并由 `build_wire` 验证全部五个字段的目标类型。

## 5. 门禁命令

```bash
cd support/cursor-protocol-extractor
gofmt -l extractor prune
go vet ./extractor/
go test ./...
bash scripts/extract_test.sh
bash scripts/verify_snapshot_test.sh
```

真实提取与两次哈希一致：

```bash
bash support/cursor-protocol-extractor/scripts/extract.sh \
  /path/to/Cursor /tmp/cursor-protocol-3.27
bash support/cursor-protocol-extractor/scripts/prune.sh \
  /tmp/cursor-protocol-3.27 /tmp/cursor-protocol-pruned
diff -r /tmp/cursor-protocol-pruned protocols/cursor

bash support/cursor-protocol-extractor/scripts/internal_wire.sh /tmp/cursor-protocol-3.27
bash support/cursor-protocol-extractor/scripts/generate.sh
```

## 6. 变更协议快照

1. 用默认或显式输入完整提取到**临时目录**，确认 strict 诊断全绿。
2. 审计 `prune` 差异后原子替换 `protocols/cursor`；禁止逐字段手改生成物。
3. 同一次变更内同步 `EXPECTED_CURSOR_VERSION`、`route-manifest.json`、
   `server/proto/wire-manifest.json`、内部 wire 文件、fixture provenance 与文档。
4. 重跑 §5 全部门禁；`verify_snapshot.sh` 失败即回滚。

## 7. 已知行为边界

- 默认输入只按 `package.json.version` 与 daemon 文件存在性判定，不校验 bundle hash；
  显式输入完全跳过守卫。
- 3.27 的 schema 类使用 esbuild 模块包装（`__esm`、`__commonjs` 或压缩别名 `W`），
  包前缀变量按模块作用域解析；跨模块同名基类仍可能是未解析声明并在 strict 下失败。
- `makeMessageType`/`makeEnum`、`enumType`/QT 工厂、schema 字符串类都支持；
  `1e3` 形式字段编号、JS 字符串折行、`((()=>[...]))` 包装箭头函数和
  `T:getEnumType(...)`（含 map 值）已归一化。
- 3.27 的包前缀可能是前向 `const`、逗号表达式或变量别名链
  （`const Bn=class...; Bn.typeName=...; let qn=Bn`），都在模块作用域内解析；
  `"..."` 这类非包字符串不会被当成 package。
- service 声明不进入 tracked/内部 proto，也不参与重复声明校验。
- `empty_messages` 是合法行为，不能作为“没有丢字段”的证据。
- `gen/` 不属于基线；需要 Go 绑定时始终从 tracked 快照运行 `generate.sh`。
- `server/proto/wire-manifest.json` 的输入是完整提取目录，不在产品运行时读取。