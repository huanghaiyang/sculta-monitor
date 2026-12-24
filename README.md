# sculta-monitor

独立的 **Rust + CPUI + Three.js + Vite** 桌面监控软件，用于监控 `D:\Sculta`（`sculta.exe` 0.4.7 / `sculta-mcp.exe`）的**软件调用与建模过程**：
实时采集调用与模型版本、落结构化日志，并在桌面窗口（CPUI 原生面板 + 内嵌 WebView2 的 Three.js 3D 控制台）或任意浏览器中**实时显示建模过程**；HTTP/WebSocket 服务支持**多个调用者同时被监控、多个监控端同时订阅**。

> 本项目是全新独立工程（`D:\sgames\sculta-monitor`），没有修改或二次开发 `D:\sgames\sculta-plugin`。
> 桌面窗口层使用 **CPUI 0.4.2**（CPU 渲染的即时模式 UI，crates.io 原版，无需 vendor 补丁）；界面截图见 [`docs/screenshot-cpui.png`](docs/screenshot-cpui.png)（CPUI 桌面端：原生事件流 + 内嵌 Three.js 控制台实时建模视图）、[`docs/screenshot-live.png`](docs/screenshot-live.png)（“运行中”调用 + 3D 实时刷新 + 多监控端）、[`docs/screenshot-detail.png`](docs/screenshot-detail.png)（事件详情 + 归档预览 PNG）、[`docs/screenshot-concurrent.png`](docs/screenshot-concurrent.png)（多调用者并发 + 多监控端实时监控），样例报告见 [`docs/sample-report.md`](docs/sample-report.md)。

---

## 1. 功能总览

| 能力 | 说明 |
|---|---|
| 三类调用者采集 | **网关**（`sculta-monitor run -- …` 完整捕获 stdout/stderr/stdin/退出码/耗时）、**MCP 代理**（`sculta-monitor mcp -- …` 转发 stdio 并读取 `sculta-mcp` journal）、**被动进程发现**（默认 40 ms 轮询：Windows 下用 Toolhelp32 快照轻量筛进程名，只有发现新候选才用 sysinfo 拉取命令行/cwd/环境变量，捕获存活 150 ms 级的 `sculta.exe` 也基本不漏） |
| 并发鲁棒性 | pending 输出归属按路径 **FIFO 队列**（多个调用者同时写同一目录/同一输出路径时不会互相覆盖归属）；文件监控对「目录被删除后重建」自愈（目录身份戳检测 → 自动重挂 + 回扫最近 20 s 文件补录）；`SCULTA_MONITOR_CALLER=<名字>` 可显式指定调用者身份（网关 `run` 与 `mcp` 代理都生效） |
| 调用者识别 | 按父进程链（祖父进程兜底）解析调用者并稳定分桶：node 脚本调用者（`node.exe · xxx.mjs`）、CLI 调用者（`pwsh.exe · …`）、MCP 会话（`sculta-mcp · <clientInfo.name>`）、网关调用者 |
| 建模过程 & 版本链 | 监控输出目录（`watch_roots` + 命令行输出目录自动追加 watch），GLB/GLTF/STL 落盘即解析：顶点/三角面/包围盒/尺寸/水密/体积，并挂接 `eval --json` 的 `parts` 指标（体积、表面积、水密、non-manifold、连通体…） |
| 版本链 | 同一调用者内自动串链：`step`、`prev_id`、`delta`（Δ顶点/Δ三角面/Δ体积）、脚本快照（`.sculta` 源码）、预览图（`--render` PNG）、蓝图（`--draw` SVG） |
| 实时 | 所有状态变化即事件：`caller_seen / call_started / call_finished / script_snapshot / model_version / artifact / mcp_instance / mcp_call / file_changed / monitor_started / monitor_stopped`，经 WebSocket 推送 |
| 多监控端 | `GET /ws`：每个连接收到 `hello`（完整状态）+ 后续 `event` 帧（广播滞后时发 `resync` 全量快照）；`/api/state` 的 `monitor.ws_clients` 实时显示当前监控端数量。可同时开任意多个浏览器标签页 / 窗口 / 自写 WS 客户端 / 桌面窗口 |
| 桌面窗口 | CPUI 原生窗口（CPU 渲染即时模式 UI，窗口层非 Web）：左侧 580 px 原生面板——事件流 + 详情面板（点击事件看指标/命令行/输出/MCP 调用/脚本，选中 `model_version` 时显示归档的 4 视角预览 PNG），顶栏显示端口/监控端数/调用/模型计数与「暂停/恢复」「导出报告」「浏览器」按钮；右侧内嵌 WebView2 显示 Three.js 控制台（OrbitControls、版本回放、自动旋转、截图、预览图/蓝图/脚本）。`request_repaint_after(250 ms)` 实现 4 Hz 轮询实时刷新（空闲不重绘），WebView2 不可用时右侧降级为提示 + 浏览器打开按钮 |
| 应用图标 | 统一的「青色线框立方体 + 脉冲波形」图标（`assets/icon.ico` 多尺寸 16–256 + `assets/icon.png` 512 透明圆角）：① exe 内嵌图标与版本信息（`assets/app.rc`，`crates/sculta-monitor/build.rs` 用 Windows SDK `rc.exe` 编译成 `.res` 后链接进 `sculta-monitor.exe`，资源管理器/任务栏/固定到开始屏幕都显示）；② 运行时窗口图标 `Options::icon(Bitmap::from_png(icon.png))`（标题栏 + 任务栏）；③ Web 控制台 favicon（`web/public/favicon.ico|png`，浏览器标签页） |
| 日志与归档 | 结构化 JSONL 事件日志（按天）、产物归档（GLB/PNG/SVG/脚本/TXT）、MCP journal、`monitor.log`、Markdown 报告导出（CLI `export`、HTTP `/api/report.md`、桌面端/控制台按钮） |
| 控制 | `POST /api/control {"action":"pause|resume|toggle"}` 暂停/恢复采集 |

---

## 2. 快速开始

环境要求：Windows 10/11（右侧内嵌 3D 控制台依赖 Microsoft Edge WebView2 Runtime，Win11 自带；缺失时仍可用 CPUI 原生面板并点「浏览器」打开）、Rust stable（实测 1.99.1）、Node.js ≥ 20（实测 v22）、`D:\Sculta\sculta.exe` 与 `sculta-mcp.exe`。CPUI 是 CPU 渲染的即时模式 UI，不依赖 GPU/图形驱动。

```powershell
cd D:\sgames\sculta-monitor
$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path

# 1) 构建后端（workspace：sculta-watch 库 + sculta-monitor 二进制）
cargo build            # 产物 target\debug\sculta-monitor.exe

# 2) 构建前端（Vite + TypeScript + Three.js）→ web\dist
cd web; npm install; npm run build; cd ..

# 3) 启动
.\target\debug\sculta-monitor.exe            # 桌面窗口模式（CPUI 原生面板 + 内嵌 WebView2，默认 http://127.0.0.1:47810/）
.\target\debug\sculta-monitor.exe daemon     # 纯后台守护进程（无窗口），浏览器打开 http://127.0.0.1:47810/
.\target\debug\sculta-monitor.exe daemon --open   # 守护进程 + 打开默认浏览器
```

- 端口默认 `47810`，被占用时自动顺延（最多 +19），实际端口见 `status` / 窗口顶栏 / `logs/monitor.log`。
- 桌面窗口关闭即整体退出（同时关闭内置 HTTP/WS 服务）；守护进程用 `sculta-monitor.exe status` 查看。
- `.cargo/config.toml` 配了 rsproxy 镜像（crates.io 直连很慢时使用）；`web/` 使用 npmmirror 安装依赖。
- 开发调试前端可 `cd web; npm run dev`（Vite 代理 `/api`、`/ws` 到 `127.0.0.1:47810`）。

### 命令行

```
sculta-monitor [ui]                      桌面窗口（默认）
sculta-monitor daemon [--open]           后台守护进程
sculta-monitor run -- <sculta 参数…>     网关：透传执行 sculta.exe 并完整记录本次调用
sculta-monitor mcp -- [sculta-mcp 参数…] MCP stdio 代理：转发 JSON-RPC，写 journal/meta 供监控
sculta-monitor export [--out FILE] [--json]  把当前/历史日志导出为 Markdown 报告或 JSON 状态快照
sculta-monitor status                    查询运行中的监控器（扫描 47810..47829）
sculta-monitor open                      用默认浏览器打开控制台
```

示例（详见 `scripts/caller-sample.mjs`、`scripts/concurrent-sample.mjs`、`scripts/ws-client.mjs`）：

```powershell
# 经网关调用（等价于直接调用 sculta.exe，但 stdout/stderr/stdin/耗时全部被记录，模型归属到调用者）
.\target\debug\sculta-monitor.exe run -- eval --json --out part.glb --render part.png --draw part.svg part.sculta
# 通过 stdin 传脚本
'part = box(1, 1, 1) | bevel(all, 0.05)' | .\target\debug\sculta-monitor.exe run -- eval --json --out part.glb --render part.png
# MCP 代理（换行分隔 JSON-RPC，和 sculta-plugin 的用法一致）
.\target\debug\sculta-monitor.exe mcp --
```

> 直接运行 `D:\Sculta\sculta.exe`（不经网关）也会被被动进程发现并记录（见「已知限制」）；装了网关可以拿到完整命令行输出、stdin、退出码与耗时。

---

## 3. 目录结构

```
D:\sgames\sculta-monitor
├─ Cargo.toml                  workspace（members: sculta-watch / sculta-monitor；无 vendor、无 patch）
├─ config.json                 运行配置（见 §6）
├─ crates\
│  ├─ sculta-watch\            核心库（无 UI 依赖）
│  │  └─ src\
│  │     ├─ model.rs           数据模型（Event / CallRecord / CallerInfo / ModelVersion / SessionInfo / McpCallRecord / ArtifactMeta…）
│  │     ├─ config.rs          配置加载（config.json，缺省值 + 相对项目根解析，查找 web\ 目录定位项目根）
│  │     ├─ glb.rs             GLB 二进制解析（节点/网格/材质/顶点/三角面/包围盒/法线/UV/颜色/扩展）
│  │     ├─ analyze.rs         命令行解析（子命令/输入/输出/角色）、eval --json 指标解析、路径归一化（path_key）
│  │     ├─ caller.rs          调用者识别与稳定分桶（父/祖父进程链、node 脚本、MCP clientInfo）
│  │     ├─ store.rs           内存状态机 + JSONL 日志（追加+重放幂等）+ 产物归档 + 广播（tokio broadcast）
│  │     ├─ engine.rs          编排：begin/finish 调用、pending 输出归属、模型版本链/Δ/预览/脚本挂载、MCP 记录、状态快照
│  │     ├─ procmon.rs         进程监控（默认 40 ms）：Toolhelp32 快照轻量筛名 → 新候选才用 sysinfo 拉详情；被动发现 sculta.exe / sculta-mcp.exe
│  │     ├─ fsmon.rs           notify 递归 watch + 120 ms 防抖 + 动态添加目录 + 等待 pending 归属（1.5 s）+ 目录重建自愈与回扫补录
│  │     ├─ mcpjournal.rs      tail logs\mcp\*.jsonl（代理会话）与 SCULTA_MCP_LOG 指向的 journal
│  │     ├─ gateway.rs         网关 run / MCP 代理 mcp / 服务不可达时 pending-gateway.jsonl 暂存与补传
│  │     ├─ report.rs          Markdown 报告渲染
│  │     ├─ server.rs          axum：HTTP API + /ws + 静态 web\dist
│  │     └─ lib.rs
│  └─ sculta-monitor\          二进制（CLI + CPUI 桌面窗口）
│     ├─ Cargo.toml            依赖 cpui = "=0.4.2"；Windows 目标依赖 wry = "0.58"（WebView2 内嵌）
│     ├─ build.rs              Windows(MSVC) 构建脚本：用 rc.exe 编译 assets\app.rc → 链接进 exe（图标 + 版本信息）
│     └─ src\{main.rs, ui.rs, embed.rs}
│        ├─ main.rs            CLI（ui / daemon / run / mcp / export / status / open）+ cpui::run 入口（Options::icon 设置窗口图标）
│        ├─ ui.rs              MonitorApp（impl cpui::App）：左侧 580 px 原生面板（顶栏/事件列表/详情/预览图）+ 4 Hz 重绘
│        └─ embed.rs           WebEmbed：以 CPUI 窗口（HasWindowHandle）为父窗口挂载 wry WebView2 并同步 bounds
├─ assets\                     应用图标与 Windows 资源
│  ├─ icon.ico                 多尺寸图标（16/24/32/48/64/128/256），exe 内嵌 + 窗口/任务栏 + favicon 共用
│  ├─ icon.png                 512×512 透明圆角 PNG（CPUI 窗口图标 Options::icon 用）
│  └─ app.rc                   Windows 资源脚本：1 ICON "icon.ico" + VERSIONINFO（ProductName=Sculta Monitor，0.1.0）
├─ web\                        Vite + TypeScript + Three.js 控制台
│  ├─ public\{favicon.ico, favicon.png}   浏览器标签页图标（Vite 构建时复制到 web\dist）
│  ├─ index.html              三栏骨架（顶栏 / 调用者侧栏 / 3D 视口 / 建模步骤·事件流·详情）+ favicon link
│  └─ src\{api.ts, viewer.ts, main.ts, style.css}
├─ scripts\{caller-sample.mjs, concurrent-sample.mjs, ws-client.mjs}   端到端示例 / 并发压测校验 / WS 监控端脚本
├─ docs\{screenshot-cpui.png, screenshot-live.png, screenshot-detail.png, screenshot-pause.png, screenshot-icon.png, screenshot-concurrent.png, sample-report.md}
├─ logs\                       运行数据目录（见 §5）
└─ config.json
```

---

## 4. 数据流与归属逻辑

```
 调用者 (node / pwsh / 任何程序)
   │  ├─ sculta-monitor run -- …   → gateway.rs：POST /api/gateway(begin) → spawn sculta.exe → 捕获输出 → POST /api/gateway(finish)
   │  ├─ sculta-monitor mcp -- …   → 设置 SCULTA_MCP_LOG=logs\mcp\mcp-<pid>-<ts>.jsonl，spawn sculta-mcp.exe，stdin/stdout 逐行转发，
   │  │                              并从 initialize 的 clientInfo.name 更新调用者标签
   │  └─ 直接 sculta.exe / sculta-mcp.exe → procmon.rs 轮询发现 → begin/finish（无 stdout）
   ▼
 engine.rs   ── 调用开始时把 outputs（--out/--render/--draw/位置参数…）登记为 pending 输出（同路径按登记顺序排队，FIFO 消费）
   ▲
 fsmon.rs    ── watch 目录内文件稳定落盘（.glb/.gltf/.stl/.png/.svg/.sculta…）→ engine.handle_output_file
                 · 模型文件：在 1.5 s 内等待 pending 归属（MCP journal 轮询有 ~100 ms 滞后），超时回退到"该目录最近一次调用"
                 · 同一 (路径, sha, 8 s) 去重；同一调用者内串版本链：step / prev_id / delta
                 · 预览 PNG / 蓝图 SVG 先落盘时，会先把同一调用声明的 GLB 处理掉再挂载
 mcpjournal.rs ── tail journal 行 → mcp_call 事件；eval/export 的 out/path 也登记 pending 归属到该 MCP 会话
   ▼
 store.rs    ── apply(事件) → 更新内存 → 追加 logs\events-YYYYMMDD.jsonl → tokio broadcast → WS 各监控端
 server.rs   ── axum：/api/* + /ws + web\dist 静态文件
   ├─ 桌面窗口 ui.rs（CPUI 原生面板，250 ms 轮询 store 即时刷新）+ embed.rs（WebView2 子窗口嵌入 /ws 控制台）
   └─ 浏览器（可多个）／任意 WS 客户端
```

调用者身份规则（`caller.rs`）：优先用 `sculta.exe` 的祖父/父进程链；父进程是 `node.exe` → 取 node 命令行里的脚本文件名（`node.exe · foo.mjs`，同一脚本稳定同 id）；父进程是 shell → `pwsh.exe · <脚本名/…>`；父进程是本监控器的 `run`/`mcp` 时分别由网关（原调用者）或 MCP 会话接手（procmon 会跳过这两类自己拉起的子进程，避免重复记录）。MCP 会话的调用者 id 为 `mcp:<instance>`。若进程环境变量里设置了 `SCULTA_MONITOR_CALLER=<名字>`（多调用者压测脚本、CI、批处理常用），网关 `run` 与 MCP 代理都会以该名字作为稳定调用者（id `env:<sha6>`，标签即该名字，kind 分别为 `cli` / `mcp`），不依赖父进程链。

---

## 5. 日志与数据结构（`logs\`）

```
logs\
├─ events-YYYYMMDD.jsonl     事件日志：每行一个 Event（见下），按天滚动；重启时自动重放（幂等）恢复状态与会话
├─ artifacts\<sha16>.<ext>   归档产物：模型 GLB/STL、预览 PNG、蓝图 SVG、脚本 TXT、调用 stdout/stderr/输入脚本 TXT
├─ mcp\mcp-<pid>-<ts>.jsonl  由 sculta-monitor mcp 代理写出的 MCP 会话 journal（每行一次工具调用：tool/ok/ms/args/summary/text…）
├─ mcp\mcp-<pid>-<ts>.meta.json   会话元信息：instance/pid/cwd/caller_id/client_name/journal
├─ monitor.log               监控器自身运行日志（文本，带时间戳）
├─ pending-gateway.jsonl     服务不可达时网关暂存的调用记录（下次启动补齐）
└─ report-YYYYMMDD-HHMMSS.md 桌面端/控制台"导出报告"写出的 Markdown 报告
```

**Event 结构**（`events-*.jsonl` 每行）：`{seq, ts_ms, ts, kind, caller_id?, call_id?, summary, data}`。
`data` 形状：`call_started` `{call, session_id}`；`call_finished` `{call}`；`model_version` 扁平的 `ModelVersion`；`caller_seen` 扁平的 `CallerInfo`；`artifact` `{artifact, role, attach_model}`；`script_snapshot` `{script}`；`mcp_call` 扁平的 `McpCallRecord`；`mcp_instance` `{instance, pid, …}`。

**ModelVersion 关键字段**：`id(mv_NNNN) step ts_ms caller_id caller_label call_id source tool path artifact sha256 bytes format stats{vertices,triangles,meshes,nodes,bbox_min,bbox_max,size,has_normals,has_uv,has_colors,generator} metrics{eval --json 的 parts…} script{path,artifact,sha256,lines,bytes,preview} prev_id delta{vertices,triangles,volume,size,watertight_changed} preview blueprint session_id`。

**会话（SessionInfo）**：同一调用者按 `config.session_gap_ms`（默认 180000 ms）内连续活动聚为一个会话，含 `calls[] / models[] / mcp_calls / active`。重放日志后按调用/模型/MCP 事件时间重建。

**HTTP API**（默认 `http://127.0.0.1:47810`，CORS 全开，body 上限 32 MB）：

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/health` | 健康检查 + 计数 + 端口/数据目录 |
| GET | `/api/state` | 完整状态快照：`monitor`（含 `ws_clients`）、`counters`、`callers`、`active_calls`、`calls`(最近200倒序, 去 stdout/stderr/stdin)、`models`、`sessions`、`recent_events`(200) |
| GET | `/api/events?after_seq=&limit=&kinds=&caller=` | 事件分页 |
| GET | `/api/calls` / `/api/calls/{id}` | 调用列表 / 调用详情（含 `stdout_tail`/`stderr_tail`/`stdin_text`/`metrics`） |
| GET | `/api/callers` | 调用者列表（calls/errors/models/last_seen…） |
| GET | `/api/models` / `/api/models/{id}` | 模型版本列表 / 详情 `{model, glb_url}` |
| GET | `/api/models/{id}/glb` | 下载/加载该版本模型文件（`model/gltf-binary` 等） |
| GET | `/api/artifacts/{id}` | 获取归档产物（预览 PNG / 蓝图 SVG / 脚本 TXT / 模型 GLB） |
| GET | `/api/sessions` / `/api/sessions/{id}` | 会话列表 / 详情 |
| GET | `/api/logs` / `/api/logs/{name}?lines=` | 日志文件列表 / 尾部内容 |
| GET | `/api/report.md` | 实时渲染 Markdown 报告 |
| POST | `/api/gateway` | 网关上报（begin / finish / mcp_instance / mcp_call） |
| POST | `/api/control` | `{"action":"pause"|"resume"|"toggle"}` |
| GET | `/ws` | WebSocket：`{t:"hello", state}` → 持续 `{t:"event", ev}`；订阅者滞后时 `{t:"resync", state}`；支持文本 `ping`→`pong` |

---

## 6. 配置 `config.json`

```json
{
  "sculta_dir": "D:\\Sculta",
  "watch_roots": ["D:\\sgames\\sculta-plugin\\workspace", "workspace"],
  "host": "127.0.0.1",
  "port": 47810,
  "data_dir": "logs",
  "web_dir": "web/dist",
  "mcp_journal_dirs": ["logs/mcp"],
  "file_stable_ms": 120,
  "auto_watch_output_dirs": true
}
```

其余可选项（有默认值，可省略）：`exe_names`（默认 `["sculta.exe","sculta-mcp.exe"]`）、`poll_interval_ms`（40，范围 20–5000）、`session_gap_ms`（120000）、`max_events_memory`（30000）、`max_artifact_bytes`（64 MiB）。相对路径按 `config.json` 所在目录解析；程序会从当前目录向上查找 `web\` 定位项目根（也可用环境变量 `SCULTA_MONITOR_CONFIG` 指定配置）。

- 想让被动模式覆盖你的建模工作目录：把目录加入 `watch_roots`（或留在命令行 `--out` 里，输出目录会被自动追加 watch）。
- 窗口内嵌 WebView 的调试：设置环境变量 `SCULTA_MONITOR_DEVTOOLS=1` 打开 WebView2 devtools。

---

## 7. 关于 CPUI 桌面窗口层（`ui.rs` / `embed.rs`）

桌面窗口层已从 GPUI 换成 **CPUI 0.4.2**（crates.io 原版，`cpui = "=0.4.2"`，无 vendor、无 `[patch.crates-io]`）：

- **为什么换**：`gpui 0.3.0`（crates.io）在 Rust stable 上无法直接编译，需要把 `gpui` / `gpui-macros` 复制到 `vendor/` 打两处 stable 兼容补丁（`str::trim_prefix`、`std::mem::DropGuard`）；换用 CPUI 后依赖回到 crates.io 原版，仓库里不再有 vendor 目录。
- **CPUI 是什么**：CPU 渲染的即时模式 UI 库。应用实现 `cpui::App` 的 `fn ui(&mut self, ui: &mut cpui::Ui<'_>)`，入口是 `cpui::run(Options, app)`（窗口 1600×940、最小 1100×620、深色 Slate 主题 + `#6fd3ff` 强调色、`centered()`；标题 `Sculta Monitor — 实时建模监控`）。不依赖 GPU，Win32 窗口 + 软件光栅化；CJK 文字走系统字体回退，无需额外字体配置。
- **界面结构**（`crates/sculta-monitor/src/ui.rs`，`MonitorApp`）：左侧 580 px 原生面板 = 顶栏（`SCULTA MONITOR` + 监控中/已暂停徽标 + 端口/监控端/调用/模型计数 + 暂停·恢复 / 导出报告 / 浏览器按钮）+ 事件列表（`ui.list` + `ui.canvas` 自绘行：时间、彩色事件徽标、标题、副标题，`fit_text` 用 `Painter::measure` 二分截断加省略号；`active_calls()` 的“运行中”行绿色徽标置顶，其后为 `recent_events(160)` 倒序；行 `clicked()` 选中）+ 底部详情面板（`detail_lines()` 渲染指标 / 命令行 / 输出 / MCP 调用 / 脚本；选中 `model_version` 且归档里有预览 PNG 时，用 `Bitmap::from_png` 解码后 `ui.image` 显示 4 视角预览图并附文件名）+ 底部状态行。
- **实时刷新**：`MonitorApp` 每帧末尾 `ui.request_repaint_after(Duration::from_millis(250))`，即 4 Hz 轮询内存中的 `Engine`/`Store`（`engine.shutdown` 置位时 `ui.quit()`）；空闲不重绘，CPU 占用低。发现新事件后刷新列表/计数/详情预览缓存（`previews: HashMap<String, Option<Bitmap>>`）。
- **WebView2 嵌入**（`embed.rs`）：`cpui::Ui` 实现了 `cpui::raw_window_handle::HasWindowHandle`（与 wry 用的 `raw-window-handle 0.6` 同版本），所以 `wry 0.58` 的 `WebViewBuilder::new().with_url(url).with_devtools(debug).build_as_child(&*ui)` 可直接以 CPUI 窗口为父窗口创建 `WRY_WEBVIEW` 子窗口；`embed::sync(&mut self.web, &*ui, 580, 0, w-580, h, url, debug)` 每帧把 WebView2 的 bounds 同步到右侧区域（首次创建、后续 `set_bounds`）。创建失败时 `WebEmbed.failed/error` 记录原因，右侧改用 CPUI 原生绘制降级提示：「内嵌 3D 控制台不可用」+ 错误信息 + URL + 「在浏览器中打开控制台」按钮。非 Windows 目标不依赖 wry，直接走该降级分支。
- **调试**：`SCULTA_MONITOR_DEVTOOLS=1` 打开内嵌 WebView2 的 devtools。
- **CPUI 下保留的旧功能**：点击行查看详情、模型版本详情 + 归档 PNG 预览、暂停/恢复（`POST /api/control` 并写 `monitor_stopped` 事件）、导出报告（写 `logs\report-YYYYMMDD-HHMMSS.md` + `monitor.log` 记录 `报告已导出: …`）、浏览器打开、WM_CLOSE 关闭窗口即优雅退出（`monitor.log` 记录 `界面关闭，监控器退出`，内置 HTTP/WS 服务一起退出）。
- **DPI**：窗口尺寸与鼠标坐标为逻辑像素（CPUI 内部处理缩放）。已在 150% DPI（3840×2160 屏，1600×940 窗口物理 2422×1466，最大化 3862×2110）实测布局与中文渲染正常。
- **应用图标**：`Options::icon(Bitmap::from_png(include_bytes!("../../../assets/icon.png")))` 设置标题栏与任务栏图标（cpui 内部转成 `winit::window::Icon` 传给 `with_window_icon`）；exe 文件本身的图标与版本信息由 `build.rs` 调用 Windows SDK 的 `rc.exe`（先查环境变量 `RC`，再查 PATH，再查 `Windows Kits\10\bin\<版本>\x64\rc.exe` 取最高版本）把 `assets/app.rc` 编译为 `app.res` 后用 `cargo:rustc-link-arg-bins` 链接；找不到 `rc.exe` 或非 MSVC 目标时只打印 `cargo:warning` 并跳过，不影响编译（窗口图标仍生效）。Web 控制台在 `web/index.html` 引入 `/favicon.ico`、`/favicon.png` 与 `apple-touch-icon`（源文件在 `web/public/`，Vite 构建时复制进 `web/dist/`，`server.rs` 静态服务已能返回 `image/x-icon` / `image/png`）。

---

## 8. 验证记录（实测）

- `cargo build`（0 warning）与 `npm run build` 通过；三端（daemon / 桌面窗口 / 网关 / MCP 代理）实测：
- **多监控端**：同时连 2 个 WS 客户端，`hello` 中 `ws_clients` 分别为 1、2，两者收到完全一致的事件流（`call_started 4 · call_finished 4 · model_version 6 · artifact 14 · mcp_call 2 …`）。
- **多调用者**：`scripts/caller-sample.mjs` 分别以 node 调用者（网关 3 个版本 + stdin 脚本）、`sculta-mcp · caller-sample`（MCP 代理 2 个版本）产生调用；直接运行 `sculta.exe` 的 pwsh 调用者被被动发现；三者模型版本链分别独立（`#1→#2→#3→#4`，prev/delta/预览/脚本/蓝图齐全）。
- **实时桌面窗口**：桌面窗口层已从 GPUI 迁移到 CPUI 0.4.2（见 §7 与 §8.2）。当前版本启动 `sculta-monitor.exe` 后弹出 CPUI 原生窗口：左侧原生事件流、点击事件详情面板与归档预览、暂停/恢复/导出报告按钮全部可用；右侧内嵌 WebView2 的 Three.js 视图实时加载模型。早期 GPUI 版本已同步完成同一轮实测（多调用者并发实时入列、3D 视图实时切换、`WM_CLOSE` 优雅退出），CPUI 版复测数据见 §8.2。
- **CLI**：`status`、`export --out`（Markdown 报告含调用者表 / 调用表 / 模型版本链表 / 脚本）、`open` 均可用。
- **产物**：`logs\events-20261223.jsonl` 与 `logs\artifacts\` 为本次实测留下的样例数据（打开即可看到历史模型）。

### 8.1 优化轮复测（并发压测脚本 `scripts/concurrent-sample.mjs`）

```
node scripts\concurrent-sample.mjs http://127.0.0.1:47810 --passive=6
```

同一时刻并发：3 个 node 网关调用者（`SCULTA_MONITOR_CALLER=conc-<run>-alpha/beta/gamma`，各 3 版）、2 个 MCP 代理调用者（`conc-mcp-<run>-ma/mb`，各 2 版）、6 次直连 `sculta.exe`（被动发现样本）；脚本结束后自动拉取 `/api/models` 与 `/api/callers` 校验归因。

| 轮次 | 结果 | 说明 |
|---|---|---|
| 第 1 轮 | **PASS** | 13 个受控版本链各自独立（node 侧 step `1→2→3`，MCP 侧 `1→2`，`prev_id` 连续，`caller_id` 零串扰）；被动样本 6/6 捕获；结束后 `active_calls=0` |
| 第 2 轮（清空重建 `out-concurrent` 目录） | **PASS** | 触发 fsmon 自愈：`monitor.log` 记录「watch 目录失效（被删除或重建）→（重新）挂载 watch … · 回扫最近 20s 文件」；无重复模型，新一轮 13 个受控版本 + 6/6 被动样本准确落账 |
| 第 3 轮（桌面窗口 + 2 个 WS 客户端并发观测，`CONC_STEP_MS=700` 放慢节奏抓图） | **PASS** | `ws_clients` 实时显示 1→3（UI 内嵌 WebView + ws-A + ws-B）；两 WS 客户端均收到 `hello`；窗口实时显示多个并发调用者各自版本链入列、右侧 3D 视图实时切换（该轮为 GPUI 版截图，`docs/screenshot-concurrent.png` 现为 CPUI 版并发截图，见 §8.2） |

- **被动发现**：`poll_interval_ms=40` + Toolhelp32 快照后，存活 155–261 ms 的直连 `sculta.exe` 连续两轮共 **12/12** 捕获（优化前 150 ms 全量 refresh 为 5/8）。
- **目录重建回归**：优化过程中发现并修复了一个真实缺陷——watch 目录被整体删除后重建时，旧 watch 句柄失效且缓存了目录 key 导致后续文件全部漏记（第二轮 MCP/被动样本曾 0 落账）；现由 500 ms 目录健康检查（卷序列号+文件索引身份戳）+ 自动重挂 + 20 s 回扫兜底，第二轮起恢复 100%。
- **MCP 调用者去重**：`on_mcp_instance` 改为使用网关上报的 `caller_id`（`SCULTA_MONITOR_CALLER` 显式命名时为 `env:<sha6>`），修复了「同一 MCP 代理会话被拆成 `mcp:<instance>` + `env:<sha6>` 两个调用者（前者 0 模型）」的问题；干净日志重跑 `caller-sample` + 两轮 `concurrent-sample` 后：13 个调用者 / 34 次调用 / 44 个模型版本（6+26+12），MCP 调用者 0 模型行数为 0，样例报告 `docs/sample-report.md` 已用新数据重新导出。

### 8.2 CPUI 迁移验收（GPUI → CPUI 0.4.2）

- **编译**：`cargo build -p sculta-monitor` 0 warning（切换依赖后首次全量约 4 分 11 秒，含 winit / softbuffer / harfrust / cpui / wry；之后增量约 16 秒）。`crates/sculta-monitor/Cargo.toml` 只依赖 `cpui = "=0.4.2"` 与 Windows 目标 `wry = "0.58"`；根 `Cargo.toml` 已无 `[patch.crates-io]`，`vendor/gpui`、`vendor/gpui-macros` 已删除。
- **启动与内嵌**：`sculta-monitor.exe` 弹出 CPUI 窗口（标题 `Sculta Monitor — 实时建模监控`，1600×940 逻辑像素，150% DPI 下物理 2422×1466），HTTP 47810 正常监听，`ws_clients=1`（内嵌 WebView2 已连上 WS）；`EnumChildWindows` 可见 `WRY_WEBVIEW` / `Chrome_WidgetWin_0` / `Chrome_RenderWidgetHostWin…` / `Intermediate D3D Window` 子窗口，bounds 与右侧区域一致（逻辑 580,0,1020,940）。主截图 `docs/screenshot-cpui.png`（3840×2160 屏最大化 3862×2110）。
- **实时刷新（4 Hz）**：窗口开启时跑 `CONC_STEP_MS=450/500/600 node scripts\concurrent-sample.mjs http://127.0.0.1:47810 --passive=6`，脚本输出 `new_models=19 · active_calls=0 · 结果: PASS`；期间列表、顶栏计数（调用 34→49→64→79、模型 44→63→82→101）、监控端数与右侧 Web 控制台 3D 视图全部自动更新，无需任何手动刷新。
- **“运行中”调用**：提交 324 次布尔切割的 `heavy_plate.sculta`（`sculta.exe eval --json --out heavy_plate.glb --render heavy_plate.png heavy_plate.sculta`，耗时约 9.5 秒，28 394 tris / 27 528 verts）；列表顶部固定显示绿色「运行中」行（`eval · node.exe · _slow.mjs`，副标题 `→ heavy_plate.glb, heavy_plate.png`），Web 控制台顶栏显示「进行中 1」并在 3D 视口实时渲染出穿孔板；截图 `docs/screenshot-live.png`（监控端 2：内嵌 WebView + 1 个 WS 查看端）。
- **事件详情 + 归档预览**：点击 `model_version` 行 → 该行高亮，底部详情显示 `#12 c_0amnh0_pass_v6.glb · glb · mv_0044 · 1.4 KB · V 24 · T 12 · 尺寸 2.85×1×1 · 水密 — · 三角面/网格 12/1 · 材质 0`、Δ 指标（Δ顶点 0 / Δ三角面 +0 / Δ体积 — / Δ尺寸 0.37 × 0 × 0）与脚本预览（`part = box(2.85, 1, 1)`），右侧显示 4 视角归档预览 PNG 与文件名 `4c536c6764ac56e3.png`；截图 `docs/screenshot-detail.png`（1600×940 窗口）。
- **暂停 / 恢复 / 导出**：点顶栏「暂停」→ `GET /api/health` `paused=true`、徽标变橙色「已暂停」、按钮变「恢复」、列表出现 `monitor_stopped 监控已暂停`（截图 `docs/screenshot-pause.png`）；点「恢复」→ `paused=false`；点「导出报告」→ 写出 `logs\report-20261224-101158.md`（11 861 B），`monitor.log` 记录 `报告已导出: …`。
- **多监控端**：内嵌 WebView2 控制台 + 2 个 `node scripts\ws-client.mjs ws://127.0.0.1:47810/ws 45 cpui-viewer-A/B` 并发 = 顶栏「监控端 3」、`/api/state` `ws_clients=3`（并发期间另一轮观察到 5，见 `docs/screenshot-concurrent.png`）；每个 WS 连接都收到 `hello` + 事件流。
- **优雅退出**：向主窗口 `PostMessage(WM_CLOSE)` → `cpui::run` 返回 → `monitor.log` 写入 `界面关闭，监控器退出`，进程退出、47810 端口释放、stdout/stderr 0 字节（无 panic）。
- **应用图标**：`cargo build -p sculta-monitor` 0 warning（build.rs 找到 `Windows Kits\10\bin\10.0.22621.0\x64\rc.exe` 编译 `app.rc` → `target\debug\build\sculta-monitor-*\out\app.res` 112 956 B 并链接进 exe）；`[System.Drawing.Icon]::ExtractAssociatedIcon(exe)` 提取到自定义图标，`FileVersionInfo` 读出 `ProductName=Sculta Monitor`、`FileDescription=Sculta Monitor - Realtime Modeling Monitor`、`FileVersion=0.1.0`；CPUI 窗口标题栏显示新图标（截图 `docs/screenshot-icon.png`），WebView2 控制台仍正常连接（顶栏「监控端 1」）；`GET /favicon.ico` → 200 `image/x-icon` 111 924 B、`GET /favicon.png` → 200 `image/png` 36 954 B，`web/dist/index.html` 含三条 favicon link；`WM_CLOSE` 优雅退出正常。

---

## 9. 已知限制

1. **被动进程发现依赖 40 ms 轮询**（Toolhelp32 快照筛名，仅新候选才拉详情）：实测 155–260 ms 的 `sculta.exe` 12/12 捕获，但存活极短（<40 ms 或恰跨两次快照）仍可能漏；被动模式也拿不到 stdout/stderr/stdin/退出码。要 100% 完整记录请让调用方走 `sculta-monitor run -- …`（或 `mcp --` 代理）。按 `cfg.exe_names` 匹配进程名，位于其它目录且改了 exe 名的 Sculta 变体需把它加入 `exe_names`。
2. 网关 `run` 对非终端 stdin 最多等 1.2 s 首个数据块；从终端交互运行时 stdin 直接继承、不读取。
3. MCP 代理的调用归属依赖 `logs\mcp\*.jsonl` journal 轮询（120 ms）：产出文件落盘后最多等 1.5 s 等待归属，超时回退到目录最近调用。
4. **同名同刻并发输出**：文件系统层只能看到「某路径落盘了」，pending 归属按登记先后 FIFO 消费；若两个调用者同一瞬间写同一输出路径，可能先到先得地归属到先登记者（各自不同输出路径/前缀时无此问题，见并发压测）。
5. fsmon 的目录重建检测粒度 500 ms：重建后若立刻有文件写入且 20 s 回扫未覆盖（极端情况），可能漏 1 个版本；建议输出目录用独立子目录而不是整目录清空重建。
6. 内嵌 WebView2 仅 Windows：其它平台不编译 wry，右侧由 CPUI 绘制降级提示（「内嵌 3D 控制台不可用」+ 错误 + URL +「在浏览器中打开控制台」按钮，可用浏览器打开同一 URL）。WebView2 依赖 Microsoft Edge WebView2 Runtime。
7. 模型文件大小上限默认 64 MiB（`max_artifact_bytes`）；非 GLB/GLTF/STL 格式只归档模型文件、不做几何解析。
8. 重新运行 `export` 或重启后从 `events-*.jsonl` 重放历史：会话重建按调用/模型/MCP 事件的时间分组（与当时在内存中的会话编号可能不同，但分组一致）。
9. **CPUI 为 CPU 软渲染**（无 GPU 加速）：左侧原生面板全部由 CPU 光栅化，采用 4 Hz `request_repaint_after` 轮询 + 空闲不重绘；正常桌面尺寸开销低，超大窗口或把刷新调得更频繁时会占用更多 CPU。CPUI 版本锁定 `=0.4.2`（API 尚未稳定，升级需适配）。
10. CPUI 本身跨平台，但目前只在 Windows 10/11 + 150% DPI（3840×2160 屏）实测过窗口、中文渲染、内嵌 WebView2 与鼠标点击；其它 DPI/平台的像素级布局未逐一验证。