//! sculta-watch 数据模型：事件、调用记录、模型版本、调用者、会话、产物。
//! 所有落盘日志（events-*.jsonl）里的每一行都是一个 `Event`，`data` 里携带重放所需的完整结构。

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

/// "2026-12-23 22:05:31.123"（本地时间）
pub fn fmt_ts(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%Y-%m-%d %H:%M:%S%.3f").to_string())
        .unwrap_or_default()
}

/// "22:05:31.123"
pub fn fmt_hms(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%H:%M:%S%.3f").to_string())
        .unwrap_or_default()
}

// ───────────────────────────── 事件 ─────────────────────────────

/// 事件类型常量（字符串，方便日志 grep 与前端过滤）
pub mod kind {
    pub const MONITOR_STARTED: &str = "monitor_started";
    pub const MONITOR_STOPPED: &str = "monitor_stopped";
    pub const CALLER_SEEN: &str = "caller_seen";
    pub const CALL_STARTED: &str = "call_started";
    pub const CALL_FINISHED: &str = "call_finished";
    pub const MODEL_VERSION: &str = "model_version";
    pub const SCRIPT_SNAPSHOT: &str = "script_snapshot";
    pub const ARTIFACT: &str = "artifact";
    pub const FILE_CHANGED: &str = "file_changed";
    pub const MCP_CALL: &str = "mcp_call";
    pub const MCP_INSTANCE: &str = "mcp_instance";
    pub const ENGINE_FILE: &str = "engine_file";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub ts_ms: i64,
    pub ts: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub data: Value,
}

// ───────────────────────────── 调用者 ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CallerInfo {
    pub id: String,
    pub label: String,
    /// plugin | mcp | node | cli | gateway | fs | unknown
    pub kind: String,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub calls: u64,
    pub errors: u64,
    pub models: u64,
    pub exe: Option<String>,
    pub last_pid: Option<u32>,
}

// ───────────────────────────── 进程 / 调用 ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub exe: String,
    pub cmdline: Vec<String>,
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct PartStat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faces: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tris: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genus: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watertight: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_area: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_min: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_max: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_manifold_edges: Option<u64>,
    #[serde(flatten)]
    pub rest: BTreeMap<String, Value>,
}

/// `sculta eval --json` / `sculta inspect --json` 的结构化结果（精简保留关键指标）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct EvalMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parts: BTreeMap<String, PartStat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 一次 sculta.exe / sculta-mcp.exe 的调用（被动进程发现 或 网关全量捕获）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CallRecord {
    pub id: String,
    pub ts_ms: i64,
    pub ts: String,
    /// process（被动轮询）| gateway（sculta-monitor run 包装）| mcp-proxy
    pub source: String,
    pub proc: Option<ProcessInfo>,
    pub caller_id: String,
    pub caller_label: String,
    /// eval / lint / render / draw / inspect / spec / version / help / export ...
    pub subcommand: String,
    /// cli | mcp-server
    pub role: String,
    /// 命令行里的位置参数（脚本、glb 输入等）
    pub inputs: Vec<String>,
    /// 命令行声明的输出（已按 cwd 解析为绝对路径）
    pub outputs: Vec<String>,
    pub cwd: Option<String>,
    /// running | finished | failed
    pub status: String,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub ok: Option<bool>,
    /// 是否由网关捕获了 stdout/stderr/stdin（被动模式为 false）
    pub captured: bool,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
    /// 网关捕获的 stdin 脚本文本（截断）
    pub stdin_text: Option<String>,
    pub metrics: Option<EvalMetrics>,
    pub error: Option<String>,
    /// 实际落盘到的产物路径（artifact id 列表）
    pub artifacts: Vec<String>,
    /// 关联的模型版本 id
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_seq: Option<u64>,
}

// ───────────────────────────── 模型版本 ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct GlbStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<String>,
    #[serde(default)]
    pub nodes: usize,
    #[serde(default)]
    pub meshes: usize,
    #[serde(default)]
    pub materials: usize,
    #[serde(default)]
    pub primitives: usize,
    #[serde(default)]
    pub vertices: u64,
    #[serde(default)]
    pub triangles: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_min: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_max: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<[f64; 3]>,
    #[serde(default)]
    pub has_normals: bool,
    #[serde(default)]
    pub has_uv: bool,
    #[serde(default)]
    pub has_colors: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_names: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ScriptRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 脚本全文的 artifact id
    pub artifact: String,
    pub sha256: String,
    pub lines: usize,
    pub bytes: u64,
    /// 前 ~800 字符，便于列表直接显示
    pub preview: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ModelDelta {
    pub vertices: i64,
    pub triangles: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<[f64; 3]>,
    pub watertight_changed: bool,
}

/// 一个模型版本 = 某个调用者建模链上的一次产出（GLB/STL/OBJ…）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ModelVersion {
    pub id: String,
    pub ts_ms: i64,
    pub ts: String,
    pub seq: u64,
    pub caller_id: String,
    pub caller_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// cli | gateway | mcp | fs
    pub source: String,
    /// eval | export | render | file ...
    pub tool: String,
    pub path: String,
    pub artifact: String,
    pub sha256: String,
    pub bytes: u64,
    pub format: String,
    pub stats: GlbStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<EvalMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<ScriptRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<ModelDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blueprint: Option<String>,
    /// 该调用者建模链上的第几步（从 1 开始）
    #[serde(default)]
    pub step: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

// ───────────────────────────── 会话 ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SessionInfo {
    pub id: String,
    pub caller_id: String,
    pub caller_label: String,
    pub started_ms: i64,
    pub last_ms: i64,
    pub calls: Vec<String>,
    pub models: Vec<String>,
    pub mcp_calls: u64,
    pub active: bool,
}

// ───────────────────────────── 产物 ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ArtifactMeta {
    /// "<sha16>.<ext>"，直接作为文件名
    pub id: String,
    /// glb | model | png | svg | script | text
    pub kind: String,
    pub bytes: u64,
    pub sha256: String,
    pub created_ms: i64,
    pub name: String,
    pub mime: String,
}

// ───────────────────────────── MCP ─────────────────────────────

/// sculta-mcp 的 journal 行（SCULTA_MCP_LOG 指向的 jsonl）
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct McpCallRecord {
    pub instance: String,
    pub caller_id: String,
    pub caller_label: String,
    pub tool: String,
    pub ok: bool,
    pub ms: f64,
    #[serde(default)]
    pub rec: String,
    #[serde(default)]
    pub rev: i64,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub text_tail: String,
    #[serde(default)]
    pub stale_export: bool,
    #[serde(default)]
    pub stale_render: bool,
}

/// 网关（sculta-monitor run）POST 给监控服务的记录
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct GatewayPayload {
    pub gw_id: String,
    /// start | finish | mcp_instance
    pub phase: String,
    pub ts_ms: i64,
    pub caller_id: Option<String>,
    pub caller_label: String,
    pub caller_kind: String,
    pub exe: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub ppid: Option<u32>,
    #[serde(default)]
    pub cmdline: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub subcommand: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub stdin_text: Option<String>,
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stderr: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    /// mcp_instance 事件用
    #[serde(default)]
    pub instance: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub journal: Option<String>,
}

// ───────────────────────────── 统计 ─────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Counters {
    pub events: u64,
    pub calls_started: u64,
    pub calls_finished: u64,
    pub calls_failed: u64,
    pub models: u64,
    pub mcp_calls: u64,
    pub scripts: u64,
    pub files: u64,
    pub callers: u64,
    pub artifacts: u64,
}