// 与 Rust 侧 sculta-watch 数据模型对应的类型 + REST/WS 客户端

export interface Ev {
  seq: number;
  ts_ms: number;
  ts: string;
  kind: string;
  caller_id?: string;
  call_id?: string;
  summary: string;
  data: any;
}

export interface CallerInfo {
  id: string;
  label: string;
  kind: string;
  first_seen_ms: number;
  last_seen_ms: number;
  calls: number;
  errors: number;
  models: number;
  exe?: string;
  last_pid?: number;
}

export interface ProcInfo {
  pid: number;
  ppid?: number;
  name: string;
  exe: string;
  cmdline: string[];
  cwd?: string;
}

export interface PartStat {
  verts?: number;
  faces?: number;
  tris?: number;
  genus?: number;
  watertight?: boolean;
  volume?: number;
  surface_area?: number;
  size?: number[];
  bbox_min?: number[];
  bbox_max?: number[];
  components?: number;
  non_manifold_edges?: number;
  [k: string]: any;
}

export interface EvalMetrics {
  ok?: boolean;
  elapsed_ms?: number;
  parts?: Record<string, PartStat>;
  diff?: string;
  warnings?: string[];
  text?: string;
  error?: string;
}

export interface CallRecord {
  id: string;
  ts_ms: number;
  ts: string;
  source: string;
  proc?: ProcInfo | null;
  caller_id: string;
  caller_label: string;
  subcommand: string;
  role: string;
  inputs: string[];
  outputs: string[];
  cwd?: string | null;
  status: string;
  started_ms: number;
  finished_ms?: number | null;
  duration_ms?: number | null;
  exit_code?: number | null;
  ok?: boolean | null;
  captured: boolean;
  stdout_tail?: string | null;
  stderr_tail?: string | null;
  stdin_text?: string | null;
  metrics?: EvalMetrics | null;
  error?: string | null;
  artifacts: string[];
  models: string[];
  mcp_instance?: string | null;
}

export interface GlbStats {
  generator?: string;
  nodes: number;
  meshes: number;
  materials: number;
  primitives: number;
  vertices: number;
  triangles: number;
  bbox_min?: [number, number, number];
  bbox_max?: [number, number, number];
  size?: [number, number, number];
  has_normals: boolean;
  has_uv: boolean;
  has_colors: boolean;
  extensions?: string[];
  node_names?: string[];
}

export interface ScriptRef {
  path?: string | null;
  artifact: string;
  sha256: string;
  lines: number;
  bytes: number;
  preview: string;
}

export interface ModelDelta {
  vertices: number;
  triangles: number;
  volume?: number;
  size?: [number, number, number];
  watertight_changed: boolean;
}

export interface ModelVersion {
  id: string;
  ts_ms: number;
  ts: string;
  seq: number;
  caller_id: string;
  caller_label: string;
  call_id?: string | null;
  source: string;
  tool: string;
  path: string;
  artifact: string;
  sha256: string;
  bytes: number;
  format: string;
  stats: GlbStats;
  metrics?: EvalMetrics | null;
  script?: ScriptRef | null;
  prev_id?: string | null;
  delta?: ModelDelta | null;
  preview?: string | null;
  blueprint?: string | null;
  step: number;
  session_id?: string | null;
}

export interface ArtifactMeta {
  id: string;
  kind: string;
  bytes: number;
  sha256: string;
  created_ms: number;
  name: string;
  mime: string;
}

export interface SessionInfo {
  id: string;
  caller_id: string;
  caller_label: string;
  started_ms: number;
  last_ms: number;
  calls: string[];
  models: string[];
  mcp_calls: number;
  active: boolean;
}

export interface MonitorInfo {
  version: string;
  started_ms: number;
  now_ms: number;
  paused: boolean;
  port: number;
  host: string;
  ws_clients: number;
  data_dir: string;
  log_file: string;
  sculta_dir: string;
  sculta_exe: string;
  watch_roots: string[];
  poll_interval_ms: number;
  session_gap_ms: number;
}

export interface MonitorState {
  monitor: MonitorInfo;
  counters: Record<string, number>;
  callers: CallerInfo[];
  active_calls: CallRecord[];
  calls: CallRecord[];
  models: ModelVersion[];
  sessions: SessionInfo[];
  recent_events: Ev[];
}

export async function apiGet<T>(path: string): Promise<T> {
  const r = await fetch(path, { cache: 'no-store' });
  if (!r.ok) throw new Error(`${r.status} ${r.statusText}`);
  return (await r.json()) as T;
}

export async function apiPost<T>(path: string, body: unknown): Promise<T> {
  const r = await fetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`${r.status} ${r.statusText}`);
  return (await r.json()) as T;
}

export interface WsHandlers {
  onHello(state: MonitorState): void;
  onEvent(ev: Ev): void;
  onResync(state: MonitorState): void;
  onStatus(ok: boolean): void;
}

export interface WsConn {
  close(): void;
}

/** 自动重连的 WebSocket 客户端：多个页面/窗口可同时订阅同一个监控服务 */
export function connectWS(handlers: WsHandlers): WsConn {
  let ws: WebSocket | null = null;
  let closed = false;
  let retry = 0;

  const open = () => {
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    ws = new WebSocket(`${proto}://${location.host}/ws`);
    ws.onopen = () => {
      retry = 0;
      handlers.onStatus(true);
    };
    ws.onmessage = (m) => {
      let d: any;
      try {
        d = JSON.parse(m.data);
      } catch {
        return;
      }
      if (d.t === 'hello') handlers.onHello(d.state as MonitorState);
      else if (d.t === 'event') handlers.onEvent(d.ev as Ev);
      else if (d.t === 'resync') handlers.onResync(d.state as MonitorState);
    };
    ws.onclose = () => {
      handlers.onStatus(false);
      if (!closed) {
        retry += 1;
        setTimeout(open, Math.min(4000, 300 * retry));
      }
    };
    ws.onerror = () => {
      try {
        ws?.close();
      } catch {
        /* ignore */
      }
    };
  };
  open();
  return {
    close() {
      closed = true;
      try {
        ws?.close();
      } catch {
        /* ignore */
      }
    },
  };
}

export function fmtTime(ms: number): string {
  if (!ms) return '—';
  const d = new Date(ms);
  const p = (n: number, w = 2) => String(n).padStart(w, '0');
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
}

export function fmtDateTime(ms: number): string {
  if (!ms) return '—';
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${fmtTime(ms)}`;
}

export function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(2)} MB`;
}

export function baseName(p: string | null | undefined): string {
  if (!p) return '';
  const s = p.replace(/[\\/]+$/, '');
  const i = Math.max(s.lastIndexOf('\\'), s.lastIndexOf('/'));
  return i >= 0 ? s.slice(i + 1) : s;
}

export function fmtNum(n: number | null | undefined, digits = 3): string {
  if (n === null || n === undefined || Number.isNaN(n)) return '—';
  if (Math.abs(n) >= 1000) return n.toFixed(0);
  return Number(n.toFixed(digits)).toString();
}

export function fmtSize(sz: number[] | null | undefined): string {
  if (!sz || sz.length < 3) return '—';
  return `${fmtNum(sz[0])} × ${fmtNum(sz[1])} × ${fmtNum(sz[2])}`;
}

export function fmtSigned(n: number): string {
  return n > 0 ? `+${n}` : `${n}`;
}