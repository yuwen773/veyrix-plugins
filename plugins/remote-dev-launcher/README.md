# Remote Dev Launcher

official.remote-dev-launcher 是 Veyrix 的第二个官方插件。Windows 用户可在主窗口查看 UU远程与 T3 Code 的身份和运行状态、保存或清除计划、手动启动已验证的应用。受监管配置可在用户显式启用后按计划自动执行，关闭主窗口后仍由宿主的用户级监管进程调度。插件不登录账号、不建立远控会话、不修改网络设置；登录项由宿主创建和删除，插件自身不写注册表。

## 接入与权限

- 插件在独立 Cargo workspace 中构建，使用 rust/vendor 下的 SDK 0.1.0 和 wire 1。静态页面无需 Node 依赖，测试使用 Node 内置模块。
- 签名清单 v2 有两种受支持配置。受监管配置使用 background、startAtLogin 为 true，申请 storage_private、apps_launch_known、background_run；前台配置使用 on_demand、startAtLogin 为 false，仅申请前两项。两种配置的 knownApps 都固定为 uu-remote、t3-code，均无 Collector。新增 background_run 属于权限扩展，安装后必须由用户重新启用，不能继承升级前的启用状态。
- 宿主根据有签名的清单和插件启停状态建立路由。页面只传业务字段，宿主在命名管道请求内附加状态。未启用只读，暂停时可编辑计划，已启用才可手动启动。
- Worker 接受宿主提供的 --data-root、--ipc-plugin、--ipc-nonce 和 --host-image。保留只读诊断命令 veyrix-remote-dev-worker snapshot --root <目录>。旧的 run、写入、恢复和启动 CLI 不再作为产品入口。
- 页面使用 remotedev.snapshot、remotedev.schedule.set、remotedev.schedule.clear 和 remotedev.launch.now。收到响应后校验 pluginId 与 command 并读取 result。
- 生命周期由宿主写入 data/state/lifecycle.json，Worker 把它作为准入票据：enabled 才能调度，paused 只允许快照和编辑，updating、uninstalling、incompatible 一律拒绝。宿主传入的状态必须与文件一致，否则按生命周期已变更拒绝。
- 受监管配置由 `veyrix-desktop.exe --plugin-supervisor` 驱动。监管进程每 2 秒刷新本次实例专属的 data/runtime/supervisor-heartbeat-<实例>.json，每个用户通过命名互斥量只保留一个调度 Worker；租约超过 15 秒未更新、租约文件消失或生命周期离开 enabled 时 Worker 自行退出。新监管接管时回收旧租约，孤儿 Worker 不会继续调度。监管进程崩溃后 Worker 在 30 秒内停止，重启监管后自动恢复。
- 调度 Worker 使用 `--supervise --data-root <目录> --ipc-plugin <id> --host-image <路径> --heartbeat <文件>`，不提供界面通道。前台请求仍走命名管道的按需 Worker。配置、执行历史与日志保存在宿主传入的数据根目录。备份恢复与重置水位入口仍待后续阶段。

## 身份校验

- 注册表只用于发现，不作为最终身份依据。
- 最终路径必须位于已知安装根、文件名匹配、路径组件不是重解析点。
- 启动前重新核对规范化路径、卷序列号、文件 ID、大小、最后写入时间和 Authenticode 签名。
- UU远程固定校验签名者 subject 和 SHA-1 证书指纹。
- T3 Code 按 DN 组件精确匹配签名者 subject `CN=T3 Tools Inc`，并固定校验当前 SHA-1 证书指纹 `83CE931E1E8C4C6FCFE1DDBC20D6FC5BE010FB96`；证书轮换后必须同步更新适配器清单。
- 任一校验失败返回 `identity_unverified`，禁止自动启动。

## 构建与测试

```powershell
cd plugins/remote-dev-launcher
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo build --release --target x86_64-pc-windows-msvc --locked --target-dir target/release-a -p veyrix-remote-dev-worker
cargo build --release --target x86_64-pc-windows-msvc --locked --target-dir target/release-b -p veyrix-remote-dev-worker
$hashA = (Get-FileHash .\target\release-a\x86_64-pc-windows-msvc\release\veyrix-remote-dev-worker.exe -Algorithm SHA256).Hash.ToLowerInvariant()
$hashB = (Get-FileHash .\target\release-b\x86_64-pc-windows-msvc\release\veyrix-remote-dev-worker.exe -Algorithm SHA256).Hash.ToLowerInvariant()
if ($hashA -ne $hashB) { throw "Worker builds are not byte-identical." }
```

Worker 的 `build.rs` 为 MSVC 链接器传入 `/Brepro`，双构建必须得到相同 SHA-256。

## 打包

```powershell
pwsh.exe -NoLogo -NoProfile -File .\build-vxp.ps1 `
  -Worker .\target\release-a\x86_64-pc-windows-msvc\release\veyrix-remote-dev-worker.exe `
  -WorkerSha256 $hashA `
  -SigningKey C:\secure\plugin-signing-key.pem `
  -KeyId official-2026 `
  -MinHost 0.4.0
```

`-LaunchProfile` 可选 `supervised`（默认）或 `foreground`。前台包用于不含监管能力的宿主预览，不能获得登录恢复或后台调度。

本地演练用外部临时 P-256 密钥和隔离目录。正式支持的最低宿主版本尚未确定。当前包仅供支持 v2 的测试宿主验收，不可写入 v1 目录。

## 复验

在插件目录执行 node --test tests/bridge.test.cjs 和 ../../tools/verify-vendor-snapshot.ps1 -PluginRoot . 。使用临时签名包安装后，从已安装列表打开页面。核对应用状态、保存和清除时间、运行中应用不重复启动、暂停后禁止立即启动，以及卸载后导航消失。
