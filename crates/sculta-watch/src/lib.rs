//! sculta-watch：Sculta 调用与建模过程监控核心库。
//!
//! 数据流：
//!   进程轮询 (procmon) ─┐
//!   文件监控 (fsmon)  ──┼─▶ Engine ─▶ Store（JSONL 事件日志 + 内存索引）─▶ broadcast ─▶ 多个 WS 监控端
//!   MCP journal       ──┤                └─▶ artifacts（GLB / PNG / SVG / 脚本快照）
//!   网关 / MCP 代理    ──┘

pub mod analyze;
pub mod caller;
pub mod config;
pub mod engine;
pub mod fsmon;
pub mod gateway;
pub mod glb;
pub mod mcpjournal;
pub mod model;
pub mod procmon;
pub mod report;
pub mod server;
pub mod store;

pub use config::Config;
pub use engine::{Engine, NewCall, PendingOutput, VERSION};
pub use model::*;
pub use store::Store;