// Sculta Monitor 控制台主逻辑：WS 实时事件 + 调用者/步骤/事件/详情面板 + Three.js 预览。

import './style.css';
import {
  apiGet,
  apiPost,
  baseName,
  connectWS,
  fmtBytes,
  fmtDateTime,
  fmtNum,
  fmtSigned,
  fmtSize,
  fmtTime,
  type CallRecord,
  type CallerInfo,
  type Ev,
  type ModelVersion,
  type MonitorState,
} from './api';
import { Viewer, modelUrl } from './viewer';

// ───────────────────────────── 小型 DOM 工具 ─────────────────────────────

function h(tag: string, attrs: Record<string, any> = {}, ...children: any[]): HTMLElement {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'style' && typeof v === 'object') Object.assign(el.style, v);
    else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2).toLowerCase(), v);
    else if (k === 'html') el.innerHTML = v;
    else if (k === 'value' && el instanceof HTMLInputElement) el.value = String(v);
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  appendChildren(el, children);
  return el;
}

function appendChildren(el: HTMLElement, children: any[]) {
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    if (Array.isArray(c)) appendChildren(el, c);
    else if (c instanceof Node) el.appendChild(c);
    else el.appendChild(document.createTextNode(String(c)));
  }
}

function $(id: string): HTMLElement {
  const el = document.getElementById(id);
  if (!el) throw new Error(`missing #${id}`);
  return el;
}

// ───────────────────────────── 应用状态 ─────────────────────────────

type DetailTarget = { type: 'model' | 'call'; id: string } | null;

const S = {
  monitor: null as MonitorState['monitor'] | null,
  callers: new Map<string, CallerInfo>(),
  calls: new Map<string, CallRecord>(),
  models: [] as ModelVersion[],
  events: [] as Ev[],
  maxSeq: 0,
  totalEvents: 0,
  connected: false,
  wsClients: 0,
  callerFilter: '',
  selectedModelId: '',
  detailTarget: null as DetailTarget,
  tab: 'steps' as 'steps' | 'events' | 'detail',
  follow: true,
  playing: false,
  playTimer: 0,
};

let viewer: Viewer;
let viewerToken = 0;
let lastDetailSig = '';
let lastModelSelectSig = '';
const textCache = new Map<string, string>();
const callCache = new Map<string, CallRecord>();

function findModel(id: string): ModelVersion | undefined {
  return S.models.find((m) => m.id === id);
}
function findCall(id: string): CallRecord | undefined {
  return S.calls.get(id);
}
function callerLabel(id: string | undefined | null): string {
  if (!id) return '';
  return S.callers.get(id)?.label ?? id;
}

function filteredModels(): ModelVersion[] {
  return S.callerFilter ? S.models.filter((m) => m.caller_id === S.callerFilter) : S.models;
}

function activeCalls(): CallRecord[] {
  const out: CallRecord[] = [];
  for (const c of S.calls.values()) if (c.status === 'running') out.push(c);
  return out.filter((c) => !S.callerFilter || c.caller_id === S.callerFilter);
}

// ───────────────────────────── 几何指标汇总 ─────────────────────────────

interface Agg {
  parts: string[];
  volume?: number;
  watertight?: boolean;
  nonManifold: number;
  components?: number;
}

function aggregateParts(m: ModelVersion): Agg | null {
  const parts = m.metrics?.parts;
  if (!parts) return null;
  const names = Object.keys(parts);
  if (names.length === 0) return null;
  let volume: number | undefined;
  let watertight: boolean | undefined = undefined;
  let anyWt = false;
  let allWt = true;
  let nonManifold = 0;
  let components: number | undefined;
  for (const n of names) {
    const p = parts[n];
    if (p.volume !== undefined && p.volume !== null) volume = (volume ?? 0) + p.volume;
    if (p.watertight !== undefined && p.watertight !== null) {
      anyWt = true;
      if (!p.watertight) allWt = false;
    }
    if (p.non_manifold_edges) nonManifold += p.non_manifold_edges;
    if (p.components !== undefined && p.components !== null) components = (components ?? 0) + p.components;
  }
  if (anyWt) watertight = allWt;
  return { parts: names, volume, watertight, nonManifold, components };
}

function modelVolume(m: ModelVersion): number | undefined {
  return aggregateParts(m)?.volume;
}

// ───────────────────────────── 状态更新 ─────────────────────────────

function applyState(st: MonitorState, initial: boolean) {
  S.monitor = st.monitor;
  S.wsClients = st.monitor.ws_clients;
  S.callers = new Map((st.callers ?? []).map((c) => [c.id, c]));
  const calls = new Map<string, CallRecord>();
  for (const c of st.calls ?? []) calls.set(c.id, c);
  for (const c of st.active_calls ?? []) calls.set(c.id, c);
  S.calls = calls;
  S.models = st.models ?? [];
  S.events = st.recent_events ?? [];
  S.maxSeq = S.events.reduce((a, e) => Math.max(a, e.seq), 0);
  S.totalEvents = Math.max(S.totalEvents, st.counters?.events ?? 0);
  S.maxSeq = Math.max(S.maxSeq, 0);

  if (initial) {
    const chain = filteredModels();
    if (chain.length > 0) {
      selectModel(chain[chain.length - 1].id, false, false);
    }
  } else if (S.selectedModelId && !findModel(S.selectedModelId)) {
    const chain = filteredModels();
    if (chain.length > 0) selectModel(chain[chain.length - 1].id, false, false);
    else S.selectedModelId = '';
  }
  if (S.detailTarget?.type === 'model' && !findModel(S.detailTarget.id)) {
    S.detailTarget = S.selectedModelId ? { type: 'model', id: S.selectedModelId } : null;
  }
  if (S.detailTarget?.type === 'call' && !findCall(S.detailTarget.id)) {
    S.detailTarget = null;
  }
  lastModelSelectSig = '';
  lastDetailSig = '';
  scheduleRender();
}

function upsertCallerFromCall(c: CallRecord) {
  const cur = S.callers.get(c.caller_id);
  const now = c.ts_ms;
  if (cur) {
    cur.last_seen_ms = Math.max(cur.last_seen_ms, now);
  } else {
    S.callers.set(c.caller_id, {
      id: c.caller_id,
      label: c.caller_label,
      kind: c.source === 'gateway' ? 'gateway' : 'cli',
      first_seen_ms: c.ts_ms,
      last_seen_ms: c.ts_ms,
      calls: 0,
      errors: 0,
      models: 0,
      exe: c.proc?.exe,
      last_pid: c.proc?.pid,
    });
  }
}

function applyEvent(ev: Ev) {
  if (ev.seq <= S.maxSeq) return;
  S.maxSeq = ev.seq;
  S.totalEvents += 1;
  S.events.push(ev);
  if (S.events.length > 1500) S.events.splice(0, S.events.length - 1500);
  const d = ev.data || {};

  switch (ev.kind) {
    case 'call_started': {
      const c = d.call as CallRecord | undefined;
      if (c) {
        S.calls.set(c.id, c);
        upsertCallerFromCall(c);
      }
      break;
    }
    case 'call_finished': {
      const c = d.call as CallRecord | undefined;
      if (c) {
        S.calls.set(c.id, c);
        upsertCallerFromCall(c);
      }
      break;
    }
    case 'caller_seen': {
      // 服务端事件 data 为扁平的 CallerInfo（兼容 {caller: ...} 包装）
      const c = (d.caller ?? d) as CallerInfo | undefined;
      if (c && c.id) S.callers.set(c.id, c);
      break;
    }
    case 'model_version': {
      // 服务端事件 data 为扁平的 ModelVersion（兼容 {model: ...} 包装）
      const m = (d.model ?? d) as ModelVersion | undefined;
      if (m && m.id) {
        const i = S.models.findIndex((x) => x.id === m.id);
        if (i >= 0) S.models[i] = m;
        else S.models.push(m);
        upsertCallerFromCall({
          ...(S.calls.get(m.call_id ?? '') ?? ({} as any)),
          id: '',
          ts_ms: m.ts_ms,
          caller_id: m.caller_id,
          caller_label: m.caller_label,
        } as CallRecord);
        if (S.follow && (!S.callerFilter || S.callerFilter === m.caller_id)) {
          selectModel(m.id, false, false);
        }
      }
      break;
    }
    case 'artifact': {
      const a = d.artifact as { id: string } | undefined;
      const attach = d.attach_model as string | undefined | null;
      if (a && attach) {
        const m = findModel(attach);
        if (m) {
          if (d.role === 'preview') m.preview = a.id;
          else if (d.role === 'blueprint') m.blueprint = a.id;
        }
      }
      break;
    }
    case 'script_snapshot': {
      break;
    }
    default:
      break;
  }
  scheduleRender();
}

// ───────────────────────────── 选择 / 回放 ─────────────────────────────

function selectModel(id: string, user: boolean, switchTarget = true) {
  const m = findModel(id);
  if (!m) return;
  S.selectedModelId = id;
  if (user) {
    S.follow = false;
    ($('follow-chk') as HTMLInputElement).checked = false;
  }
  if (switchTarget) S.detailTarget = { type: 'model', id };
  else if (!S.detailTarget) S.detailTarget = { type: 'model', id };
  scheduleRender();
}

function selectCallDetail(id: string) {
  if (!id) return;
  S.detailTarget = { type: 'call', id };
  if (S.tab !== 'detail') setTab('detail');
  scheduleRender();
}

function setTab(tab: 'steps' | 'events' | 'detail') {
  S.tab = tab;
  document.querySelectorAll('.tabs button').forEach((b) => {
    b.classList.toggle('active', (b as HTMLElement).dataset.tab === tab);
  });
  const map: Record<string, string> = { steps: 'tab-steps', events: 'tab-events', detail: 'tab-detail' };
  for (const [k, id] of Object.entries(map)) $(id).classList.toggle('hidden', k !== tab);
  lastDetailSig = '';
  scheduleRender();
}

function stopPlayback() {
  if (S.playTimer) {
    clearTimeout(S.playTimer);
    S.playTimer = 0;
  }
  S.playing = false;
  const btn = $('play-btn');
  btn.textContent = '▶ 回放';
  btn.classList.remove('on');
}

function startPlayback() {
  const chain = filteredModels();
  if (chain.length === 0) return;
  if (S.playing) {
    stopPlayback();
    return;
  }
  S.playing = true;
  S.follow = false;
  ($('follow-chk') as HTMLInputElement).checked = false;
  const btn = $('play-btn');
  btn.textContent = '■ 停止';
  btn.classList.add('on');
  let idx = 0;
  const startIdx = chain.findIndex((m) => m.id === S.selectedModelId);
  if (startIdx >= 0 && startIdx < chain.length - 1) idx = startIdx + 1;
  const stepFn = () => {
    if (!S.playing) return;
    const cur = filteredModels();
    if (cur.length === 0) {
      stopPlayback();
      return;
    }
    const m = cur[Math.min(idx, cur.length - 1)];
    selectModel(m.id, false, true);
    idx += 1;
    if (idx >= cur.length) {
      S.playTimer = window.setTimeout(() => stopPlayback(), 900);
    } else {
      S.playTimer = window.setTimeout(stepFn, 680);
    }
  };
  stepFn();
}

function stepModel(delta: number) {
  const chain = filteredModels();
  if (chain.length === 0) return;
  let idx = chain.findIndex((m) => m.id === S.selectedModelId);
  if (idx < 0) idx = chain.length - 1;
  idx = Math.max(0, Math.min(chain.length - 1, idx + delta));
  selectModel(chain[idx].id, true, true);
}

// ───────────────────────────── 渲染：头部 ─────────────────────────────

function renderHeader() {
  const dot = $('conn-dot');
  dot.className = `dot ${S.connected ? 'on' : 'off'}`;
  $('conn-text').textContent = S.connected ? '实时已连接' : '重连中…';

  const mon = $('mon-status');
  const paused = !!S.monitor?.paused;
  mon.textContent = paused ? '已暂停' : '监控中';
  mon.classList.toggle('warn', paused);
  $('pause-btn').textContent = paused ? '恢复' : '暂停';

  $('cnt-calls').textContent = String(S.calls.size);
  $('cnt-active').textContent = String(activeCalls().length);
  $('cnt-models').textContent = String(S.models.length);
  $('cnt-callers').textContent = String(S.callers.size);
  $('cnt-events').textContent = String(S.totalEvents);
  $('cnt-ws').textContent = String(S.wsClients);
  $('callers-count').textContent = String(S.callers.size);

  const logPath = S.monitor?.log_file ?? '';
  $('st-log').textContent = logPath ? `日志 ${logPath}` : '';
  const port = S.monitor?.port ?? 0;
  const started = S.monitor?.started_ms ?? 0;
  $('st-right').textContent = `${S.monitor?.host ?? ''}:${port} · 启动于 ${fmtDateTime(started)} · v${S.monitor?.version ?? '?'}`;
}

// ───────────────────────────── 渲染：调用者列表 ─────────────────────────────

function renderCallers() {
  const box = $('callers-list');
  box.textContent = '';
  const runningCallers = new Set(activeCalls().map((c) => c.caller_id));

  const all = h(
    'div',
    {
      class: `caller ${S.callerFilter === '' ? 'sel' : ''}`,
      onclick: () => setCallerFilter(''),
    },
    h('div', { class: 'row1' }, h('span', { class: 'label' }, '全部调用者'), h('span', { class: 'badge' }, `${S.callers.size}`)),
    h('div', { class: 'meta' }, h('span', {}, `模型 ${S.models.length}`), h('span', {}, `调用 ${S.calls.size}`)),
  );
  box.appendChild(all);

  const list = Array.from(S.callers.values()).sort((a, b) => b.last_seen_ms - a.last_seen_ms);
  for (const cl of list) {
    const running = runningCallers.has(cl.id);
    // 本地按事件补一下调用/模型计数（服务端快照会定期刷新）
    const localCalls = Array.from(S.calls.values()).filter((c) => c.caller_id === cl.id).length;
    const localModels = S.models.filter((m) => m.caller_id === cl.id).length;
    const callsN = Math.max(cl.calls ?? 0, localCalls);
    const modelsN = Math.max(cl.models ?? 0, localModels);
    const row = h(
      'div',
      {
        class: `caller ${S.callerFilter === cl.id ? 'sel' : ''}`,
        title: `${cl.label}\n${cl.id}${cl.exe ? '\n' + cl.exe : ''}`,
        onclick: () => setCallerFilter(S.callerFilter === cl.id ? '' : cl.id),
      },
      h(
        'div',
        { class: 'row1' },
        h('span', { class: `dot ${running ? 'on' : ''}` }),
        h('span', { class: 'label' }, cl.label),
        h('span', { class: `badge ${cl.kind}` }, cl.kind),
      ),
      h(
        'div',
        { class: 'meta' },
        h('span', {}, `模型 ${modelsN}`),
        h('span', {}, `调用 ${callsN}`),
        cl.errors > 0 ? h('span', { style: { color: '#ff6b6b' } }, `失败 ${cl.errors}`) : null,
        h('span', {}, fmtTime(cl.last_seen_ms)),
      ),
    );
    box.appendChild(row);
  }
  if (list.length === 0) {
    box.appendChild(h('div', { class: 'empty' }, '等待 Sculta 调用…'));
  }
}

function setCallerFilter(id: string) {
  stopPlayback();
  S.callerFilter = id;
  const chain = filteredModels();
  if (chain.length > 0) {
    // 切到该调用者最新版本
    S.follow = true;
    ($('follow-chk') as HTMLInputElement).checked = true;
    selectModel(chain[chain.length - 1].id, false, true);
  } else if (id === '') {
    S.selectedModelId = '';
    scheduleRender();
  } else {
    scheduleRender();
  }
}

// ───────────────────────────── 渲染：建模步骤 ─────────────────────────────

function deltaChips(m: ModelVersion): HTMLElement[] {
  const out: HTMLElement[] = [];
  if (!m.delta) {
    out.push(h('span', { class: 'kv accent' }, '首版'));
    return out;
  }
  const d = m.delta;
  out.push(h('span', { class: `kv ${d.vertices > 0 ? 'up' : d.vertices < 0 ? 'down' : ''}` }, `ΔV ${fmtSigned(d.vertices)}`));
  out.push(h('span', { class: `kv ${d.triangles > 0 ? 'up' : d.triangles < 0 ? 'down' : ''}` }, `ΔT ${fmtSigned(d.triangles)}`));
  if (d.volume !== undefined && d.volume !== null) {
    out.push(h('span', { class: `kv ${d.volume > 0 ? 'up' : d.volume < 0 ? 'down' : ''}` }, `Δ体积 ${d.volume >= 0 ? '+' : ''}${fmtNum(d.volume, 3)}`));
  }
  if (d.watertight_changed) out.push(h('span', { class: 'kv bad' }, '水密性变化'));
  return out;
}

function renderSteps() {
  const box = $('tab-steps');
  box.textContent = '';
  const running = activeCalls().sort((a, b) => b.ts_ms - a.ts_ms);
  for (const c of running) {
    const outs = c.outputs.map(baseName).join(', ');
    box.appendChild(
      h(
        'div',
        {
          class: 'entry running',
          onclick: () => selectCallDetail(c.id),
          title: '点击查看调用详情',
        },
        h(
          'div',
          { class: 'e-top' },
          h('span', { class: 'e-time' }, fmtTime(c.ts_ms)),
          h('span', { class: 'badge running' }, '运行中'),
          h('span', { class: 'e-title' }, `${c.subcommand || 'sculta'} · ${c.caller_label}`),
        ),
        h('div', { class: 'e-sub' }, outs ? `→ ${outs}` : c.proc?.cmdline?.join(' ') ?? ''),
        h(
          'div',
          { class: 'e-kv' },
          h('span', { class: 'kv accent' }, c.source === 'gateway' ? '网关捕获' : '进程发现'),
          c.proc ? h('span', { class: 'kv' }, `pid ${c.proc.pid}`) : null,
        ),
      ),
    );
  }

  const chain = filteredModels().slice().reverse();
  if (chain.length === 0 && running.length === 0) {
    box.appendChild(
      h(
        'div',
        { class: 'empty' },
        '暂无建模版本。',
        h('br'),
        '运行 sculta 生成 .glb 后，这里会按调用者逐步出现模型版本链。',
      ),
    );
    return;
  }
  for (const m of chain) {
    const agg = aggregateParts(m);
    const hasPreview = !!(m.preview || m.blueprint);
    const el = h(
      'div',
      {
        class: `entry ${S.selectedModelId === m.id ? 'sel' : ''}`,
        onclick: () => selectModel(m.id, true, true),
        title: `${m.path}\n${m.caller_id}`,
      },
      h(
        'div',
        { class: 'e-top' },
        h('span', { class: 'e-time' }, fmtTime(m.ts_ms)),
        h('span', { class: 'badge' }, `#${m.step}`),
        h('span', { class: 'e-title' }, `${baseName(m.path)}`),
        h('span', { class: 'kv accent' }, m.format.toUpperCase()),
        hasPreview ? h('span', { class: 'kv' }, '预览') : null,
      ),
      h('div', { class: 'e-sub' }, `${m.caller_label} · ${m.tool || m.source} · ${m.id}`),
      h(
        'div',
        { class: 'e-kv' },
        h('span', { class: 'kv' }, `V ${m.stats.vertices}`),
        h('span', { class: 'kv' }, `T ${m.stats.triangles}`),
        agg?.volume !== undefined ? h('span', { class: 'kv' }, `体积 ${fmtNum(agg.volume, 3)}`) : null,
        m.stats.size ? h('span', { class: 'kv' }, `尺寸 ${fmtSize(m.stats.size)}`) : null,
        agg?.watertight === true ? h('span', { class: 'kv up' }, '水密 ✓') : agg?.watertight === false ? h('span', { class: 'kv bad' }, '非水密') : null,
        ...deltaChips(m),
      ),
    );
    box.appendChild(el);
  }
}

// ───────────────────────────── 渲染：事件流 ─────────────────────────────

function renderEvents() {
  const box = $('tab-events');
  box.textContent = '';
  const evs = S.events.slice(-300).reverse();
  if (evs.length === 0) {
    box.appendChild(h('div', { class: 'empty' }, '暂无事件'));
    return;
  }
  for (const ev of evs) {
    const who = ev.caller_id ? callerLabel(ev.caller_id) : '';
    const clickable = ev.kind === 'model_version' || !!ev.call_id;
    const el = h(
      'div',
      {
        class: 'entry',
        style: clickable ? {} : { cursor: 'default' },
        onclick: () => {
          if (ev.kind === 'model_version') {
            const mid = ev.data?.model?.id;
            if (mid) {
              selectModel(mid, true, true);
              setTab('detail');
            }
          } else if (ev.call_id) {
            selectCallDetail(ev.call_id);
          }
        },
      },
      h(
        'div',
        { class: 'e-top' },
        h('span', { class: 'e-time' }, fmtTime(ev.ts_ms)),
        h('span', { class: `kind k-${ev.kind}` }, ev.kind),
        h('span', { class: 'e-title' }, ev.summary),
      ),
      who ? h('div', { class: 'e-sub' }, who) : null,
    );
    box.appendChild(el);
  }
}

// ───────────────────────────── 渲染：3D HUD 与视图 ─────────────────────────────

function renderHud() {
  const hud = $('hud');
  const stats = $('hud-stats');
  const deltaBox = $('hud-delta');
  const overlay = $('overlay');
  const overlayBox = $('overlay-box');
  hud.textContent = '';
  stats.textContent = '';
  deltaBox.textContent = '';

  const m = S.selectedModelId ? findModel(S.selectedModelId) : undefined;
  const pauseNote = S.monitor?.paused ? '（监控已暂停）' : '';
  if (!m) {
    if (S.models.length === 0) {
      overlay.classList.add('show');
      overlayBox.innerHTML =
        '<b>等待建模输出…</b><br/>当 Sculta（sculta.exe / sculta-mcp.exe / sculta-plugin）生成 .glb 等模型文件后，<br/>这里会实时显示建模过程与版本链。' +
        pauseNote;
    } else {
      overlay.classList.remove('show');
    }
    $('glb-link').setAttribute('href', '#');
    return;
  }

  const agg = aggregateParts(m);
  const glb = m.stats;
  hud.appendChild(h('div', { class: 'h-title' }, `#${m.step} · ${baseName(m.path)}`));
  hud.appendChild(
    h(
      'div',
      { class: 'h-sub' },
      `${m.caller_label} · ${fmtTime(m.ts_ms)} · ${m.tool || m.source} · `,
      h('span', { class: 'mono' }, m.id),
    ),
  );

  const chip = (k: string, v: string, cls = '') => h('span', { class: `chip ${cls}` }, h('i', {}, k), h('b', {}, v));
  stats.appendChild(chip('顶点', String(glb.vertices)));
  stats.appendChild(chip('三角面', String(glb.triangles)));
  if (agg?.volume !== undefined) stats.appendChild(chip('体积', fmtNum(agg.volume, 3)));
  if (glb.size) stats.appendChild(chip('尺寸', fmtSize(glb.size)));
  if (agg?.watertight === true) stats.appendChild(chip('水密', '✓', 'up'));
  else if (agg?.watertight === false) stats.appendChild(chip('水密', '✗', 'bad'));
  if (agg) stats.appendChild(chip('部件', agg.parts.join(' + ')));
  if (agg && agg.nonManifold > 0) stats.appendChild(chip('非流形边', String(agg.nonManifold), 'bad'));
  if (agg?.components !== undefined) stats.appendChild(chip('连通体', String(agg.components)));
  if (m.metrics?.elapsed_ms !== undefined && m.metrics?.elapsed_ms !== null) {
    stats.appendChild(chip('求值', `${fmtNum(m.metrics.elapsed_ms, 2)} ms`));
  }
  if (glb.meshes || glb.materials) stats.appendChild(chip('网格/材质', `${glb.meshes}/${glb.materials}`));
  stats.appendChild(chip('文件', fmtBytes(m.bytes)));

  if (m.delta) {
    for (const c of deltaChips(m)) deltaBox.appendChild(c);
  }
  if (m.prev_id) {
    deltaBox.appendChild(h('span', { class: 'kv' }, `← ${m.prev_id}`));
  }

  // 3D 视图加载
  const sig = `${m.id}|${m.format}|${m.artifact}`;
  if (sig !== lastModelSelectSig) {
    lastModelSelectSig = sig;
    const token = ++viewerToken;
    const sel = $('model-select') as HTMLSelectElement;
    sel.dataset.loading = m.id;
    overlay.classList.remove('show');
    viewer.show(m.format, m.id, modelUrl(m)).then((err) => {
      if (token !== viewerToken) return;
      if (err) {
        overlay.classList.add('show');
        overlayBox.innerHTML = `<b>${baseName(m.path)}</b><br/>${escapeHtml(err)}`;
      } else {
        overlay.classList.remove('show');
      }
    });
  }

  const link = $('glb-link');
  link.setAttribute('href', modelUrl(m));
  link.setAttribute('download', baseName(m.path) || `${m.id}.${m.format}`);
}

function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string);
}

function renderModelSelect() {
  const sel = $('model-select') as HTMLSelectElement;
  const chain = filteredModels();
  const sig = `${S.callerFilter}|${chain.map((m) => m.id).join(',')}|${S.selectedModelId}`;
  if (sel.dataset.sig === sig) return;
  sel.dataset.sig = sig;
  sel.textContent = '';
  if (chain.length === 0) {
    const o = document.createElement('option');
    o.value = '';
    o.textContent = '（暂无模型版本）';
    sel.appendChild(o);
    return;
  }
  for (const m of chain.slice().reverse()) {
    const o = document.createElement('option');
    o.value = m.id;
    o.textContent = `#${m.step} · ${baseName(m.path)} · ${m.id} · ${fmtTime(m.ts_ms)}`;
    if (m.id === S.selectedModelId) o.selected = true;
    sel.appendChild(o);
  }
}

// ───────────────────────────── 渲染：详情面板 ─────────────────────────────

function detailSignature(): string {
  const t = S.detailTarget;
  if (!t) return 'none';
  if (t.type === 'model') {
    const m = findModel(t.id);
    if (!m) return `missing-model:${t.id}`;
    return `model:${m.id}:${m.script?.sha256 ?? ''}:${m.preview ?? ''}:${m.blueprint ?? ''}:${m.step}`;
  }
  const c = findCall(t.id);
  return `call:${t.id}:${c?.status ?? ''}:${c?.finished_ms ?? ''}:${c?.models?.length ?? 0}`;
}

function renderDetail() {
  const box = $('tab-detail');
  const sig = detailSignature();
  if (sig === lastDetailSig) return;
  lastDetailSig = sig;
  box.textContent = '';
  const t = S.detailTarget;
  if (!t) {
    box.appendChild(h('div', { class: 'empty' }, '点击「建模步骤」中的模型版本，或一次调用/事件，查看详情。'));
    return;
  }
  const root = h('div', { class: 'detail' });
  box.appendChild(root);
  if (t.type === 'model') renderModelDetail(root, t.id);
  else renderCallDetail(root, t.id);
}

function kv(k: string, v: any): HTMLElement[] {
  return [h('div', { class: 'k' }, k), h('div', { class: 'v' }, v === null || v === undefined || v === '' ? '—' : String(v))];
}

function renderModelDetail(root: HTMLElement, id: string) {
  const m = findModel(id);
  if (!m) {
    root.appendChild(h('div', { class: 'empty' }, '模型版本已不在内存中'));
    return;
  }
  const agg = aggregateParts(m);
  root.appendChild(h('h3', {}, `模型版本 #${m.step} · ${baseName(m.path)}`));
  const grid = h('div', { class: 'kvgrid' }, ...kv('版本 ID', m.id), ...kv('文件', m.path), ...kv('调用者', m.caller_label), ...kv('时间', fmtDateTime(m.ts_ms)), ...kv('工具', m.tool), ...kv('来源', m.source), ...kv('格式', m.format), ...kv('字节', `${fmtBytes(m.bytes)} (${m.bytes})`), ...kv('SHA-256', m.sha256.slice(0, 24) + '…'));
  if (m.call_id) {
    grid.appendChild(h('div', { class: 'k' }, '所属调用'));
    grid.appendChild(
      h(
        'div',
        { class: 'v' },
        h('a', { href: '#', style: { color: '#6fd3ff' }, onclick: (e: Event) => { e.preventDefault(); selectCallDetail(m.call_id!); } }, m.call_id),
      ),
    );
  }
  root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '基本信息'), grid));

  // 几何指标
  const st = m.stats;
  const geo = h(
    'div',
    { class: 'kvgrid' },
    ...kv('顶点', st.vertices),
    ...kv('三角面', st.triangles),
    ...kv('节点/网格/材质', `${st.nodes} / ${st.meshes} / ${st.materials}`),
    ...kv('尺寸', fmtSize(st.size)),
    ...kv('包围盒', st.bbox_min && st.bbox_max ? `[${st.bbox_min.map((x) => fmtNum(x)).join(', ')}] → [${st.bbox_max.map((x) => fmtNum(x)).join(', ')}]` : '—'),
    ...kv('法线/UV/顶点色', `${st.has_normals ? '✓' : '✗'} / ${st.has_uv ? '✓' : '✗'} / ${st.has_colors ? '✓' : '✗'}`),
    ...kv('生成器', st.generator),
    ...kv('扩展', (st.extensions ?? []).join(', ')),
    ...kv('节点名', (st.node_names ?? []).slice(0, 12).join(', ')),
  );
  root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, 'GLB 几何指标'), geo));

  // 求值指标 / 部件表
  if (m.metrics) {
    const mm = m.metrics;
    if (mm.diff || mm.error || mm.warnings?.length) {
      root.appendChild(
        h(
          'div',
          { class: 'sec' },
          h('div', { class: 'sec-t' }, 'Eval 求值'),
          mm.diff ? h('div', { style: { marginBottom: '4px' } }, h('span', { class: 'kv accent' }, mm.diff)) : null,
          mm.error ? h('pre', { class: 'code err' }, mm.error) : null,
          ...(mm.warnings ?? []).map((w) => h('div', { class: 'muted' }, `⚠ ${w}`)),
        ),
      );
    }
    if (mm.parts && Object.keys(mm.parts).length > 0) {
      const sec = h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '部件指标'));
      for (const [name, p] of Object.entries(mm.parts)) {
        sec.appendChild(
          h(
            'div',
            { class: 'entry', style: { cursor: 'default', padding: '6px 8px' } },
            h(
              'div',
              { class: 'e-top' },
              h('span', { class: 'part-name' }, name),
              p.watertight === true ? h('span', { class: 'badge ok' }, '水密') : p.watertight === false ? h('span', { class: 'badge fail' }, '非水密') : null,
              p.genus !== undefined ? h('span', { class: 'badge' }, `亏格 ${p.genus}`) : null,
            ),
            h(
              'div',
              { class: 'e-kv' },
              p.verts !== undefined ? h('span', { class: 'kv' }, `V ${p.verts}`) : null,
              p.faces !== undefined ? h('span', { class: 'kv' }, `F ${p.faces}`) : null,
              p.tris !== undefined ? h('span', { class: 'kv' }, `T ${p.tris}`) : null,
              p.volume !== undefined ? h('span', { class: 'kv' }, `体积 ${fmtNum(p.volume, 4)}`) : null,
              p.surface_area !== undefined ? h('span', { class: 'kv' }, `面积 ${fmtNum(p.surface_area, 3)}`) : null,
              p.size ? h('span', { class: 'kv' }, `尺寸 ${fmtSpace(p.size)}`) : null,
              p.components !== undefined ? h('span', { class: 'kv' }, `连通 ${p.components}`) : null,
              p.non_manifold_edges ? h('span', { class: 'kv bad' }, `非流形边 ${p.non_manifold_edges}`) : null,
            ),
          ),
        );
      }
      root.appendChild(sec);
    }
  }

  // 变化
  if (m.delta) {
    const sec = h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, `相对上一版本 ${m.prev_id ?? ''}`));
    sec.appendChild(
      h(
        'div',
        { class: 'e-kv' },
        h('span', { class: `kv ${m.delta.vertices > 0 ? 'up' : m.delta.vertices < 0 ? 'down' : ''}` }, `Δ顶点 ${fmtSigned(m.delta.vertices)}`),
        h('span', { class: `kv ${m.delta.triangles > 0 ? 'up' : m.delta.triangles < 0 ? 'down' : ''}` }, `Δ三角面 ${fmtSigned(m.delta.triangles)}`),
        m.delta.volume !== undefined ? h('span', { class: `kv ${m.delta.volume > 0 ? 'up' : m.delta.volume < 0 ? 'down' : ''}` }, `Δ体积 ${m.delta.volume >= 0 ? '+' : ''}${fmtNum(m.delta.volume, 4)}`) : null,
        m.delta.size ? h('span', { class: 'kv' }, `Δ尺寸 ${fmtSpace(m.delta.size)}`) : null,
        m.delta.watertight_changed ? h('span', { class: 'kv bad' }, '水密性变化') : null,
      ),
    );
    root.appendChild(sec);
  }

  // 脚本
  if (m.script) {
    const sc = m.script;
    const sec = h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, `建模脚本 · ${sc.path ? baseName(sc.path) : '<stdin>'} · ${sc.lines} 行`));
    const pre = h('pre', { class: 'code' }, sc.preview || '（空）');
    sec.appendChild(pre);
    root.appendChild(sec);
    const artId = sc.artifact;
    if (!textCache.has(artId)) {
      apiGetText(`/api/artifacts/${encodeURIComponent(artId)}`).then((t) => {
        textCache.set(artId, t);
        if (t && pre.isConnected) pre.textContent = t;
      });
    } else {
      pre.textContent = textCache.get(artId) ?? sc.preview;
    }
  }

  // 预览图 / 蓝图
  if (m.preview) {
    root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '渲染预览'), h('img', { class: 'thumb', src: `/api/artifacts/${encodeURIComponent(m.preview)}`, alt: 'preview', loading: 'lazy' })));
  }
  if (m.blueprint) {
    root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '工程蓝图 (SVG)'), h('img', { class: 'thumb', src: `/api/artifacts/${encodeURIComponent(m.blueprint)}`, alt: 'blueprint', loading: 'lazy' })));
  }

  root.appendChild(
    h(
      'div',
      { class: 'sec' },
      h('a', { href: modelUrl(m), target: '_blank', rel: 'noopener', style: { color: '#6fd3ff', marginRight: '12px' } }, '打开原始模型文件 ↗'),
      h('a', { href: `/api/artifacts/${encodeURIComponent(m.artifact)}`, target: '_blank', rel: 'noopener', style: { color: '#6fd3ff' } }, '查看归档产物 ↗'),
    ),
  );
}

function fmtSpace(sz: number[]): string {
  return sz.map((x) => fmtNum(x)).join(' / ');
}

async function apiGetText(path: string): Promise<string> {
  try {
    const r = await fetch(path);
    if (!r.ok) return '';
    return await r.text();
  } catch {
    return '';
  }
}

function renderCallDetail(root: HTMLElement, id: string) {
  const c = findCall(id);
  if (!c) {
    root.appendChild(h('div', { class: 'empty' }, '调用记录不存在'));
    return;
  }
  const statusBadge =
    c.status === 'running'
      ? h('span', { class: 'badge running' }, '运行中')
      : c.ok === false
        ? h('span', { class: 'badge fail' }, `失败${c.exit_code !== null && c.exit_code !== undefined ? ` · exit ${c.exit_code}` : ''}`)
        : h('span', { class: 'badge ok' }, `完成${c.exit_code !== null && c.exit_code !== undefined ? ` · exit ${c.exit_code}` : ''}`);

  root.appendChild(h('h3', {}, `调用 ${c.id} · ${c.subcommand || 'sculta'}`));
  root.appendChild(
    h(
      'div',
      { class: 'sec' },
      h('div', { class: 'sec-t' }, '调用信息'),
      h(
        'div',
        { class: 'kvgrid' },
        ...kv('状态', ''),
      ),
    ),
  );
  // 用单独的 kv 行替换（状态要放 badge）
  const grid = root.querySelector('.kvgrid') as HTMLElement;
  grid.lastElementChild!.replaceWith(h('div', { class: 'v' }, statusBadge));
  appendChildren(grid, [
    ...kv('调用者', c.caller_label),
    ...kv('调用者 ID', c.caller_id),
    ...kv('来源', c.source === 'gateway' ? '网关捕获（含 stdout/stderr）' : c.source === 'mcp' ? 'MCP journal' : '进程轮询（被动发现）'),
    ...kv('开始', fmtDateTime(c.ts_ms)),
    ...kv('耗时', c.duration_ms !== null && c.duration_ms !== undefined ? `${c.duration_ms} ms` : '—'),
    ...kv('PID', c.proc ? `${c.proc.pid}${c.proc.ppid ? ` (ppid ${c.proc.ppid})` : ''}` : '—'),
    ...kv('工作目录', c.cwd),
    ...kv('子命令', c.subcommand),
    ...kv('捕获', c.captured ? '是（stdout/stderr/stdin）' : '否（仅命令行）'),
  ]);

  if (c.proc?.cmdline?.length) {
    root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '命令行'), h('pre', { class: 'code' }, c.proc.cmdline.map(quoteArg).join(' '))));
  }
  if (c.error) {
    root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '错误'), h('pre', { class: 'code err' }, c.error)));
  }
  if (c.inputs.length || c.outputs.length) {
    const sec = h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '输入 / 输出'));
    for (const i of c.inputs) sec.appendChild(h('div', { class: 'v', style: { fontFamily: 'var(--mono)', fontSize: '11.5px', wordBreak: 'break-all' } }, `← ${i}`));
    for (const o of c.outputs) sec.appendChild(h('div', { class: 'v', style: { fontFamily: 'var(--mono)', fontSize: '11.5px', wordBreak: 'break-all' } }, `→ ${o}`));
    root.appendChild(sec);
  }
  if (c.models.length) {
    const sec = h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, '产出的模型版本'));
    for (const mid of c.models) {
      sec.appendChild(
        h(
          'div',
          { class: 'entry', style: { marginBottom: '4px', padding: '5px 8px' }, onclick: () => { selectModel(mid, true, true); setTab('detail'); } },
          h('span', { class: 'kv accent' }, mid),
          (() => {
            const mv = findModel(mid);
            return mv ? h('span', { style: { marginLeft: '8px' } }, `${baseName(mv.path)} · V ${mv.stats.vertices} · T ${mv.stats.triangles}`) : null;
          })(),
        ),
      );
    }
    root.appendChild(sec);
  }
  if (c.metrics?.diff) {
    root.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, 'Eval 摘要'), h('div', {}, h('span', { class: 'kv accent' }, c.metrics.diff))));
  }

  // 完整记录（stdout/stderr/stdin 只在 /api/calls/{id} 中返回）
  const cacheKey = `${c.id}:${c.status}:${c.finished_ms ?? 0}`;
  const full = callCache.get(cacheKey);
  const streams = h('div');
  root.appendChild(streams);
  const paintFull = (rec: CallRecord) => {
    streams.textContent = '';
    if (rec.stdin_text) {
      streams.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, 'stdin（脚本）'), h('pre', { class: 'code' }, rec.stdin_text)));
    }
    if (rec.stdout_tail) {
      streams.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, 'stdout'), h('pre', { class: 'code' }, rec.stdout_tail)));
    }
    if (rec.stderr_tail) {
      streams.appendChild(h('div', { class: 'sec' }, h('div', { class: 'sec-t' }, 'stderr'), h('pre', { class: 'code err' }, rec.stderr_tail)));
    }
    if (!rec.captured && rec.status !== 'running') {
      streams.appendChild(
        h(
          'div',
          { class: 'muted', style: { fontSize: '12px' } },
          '该调用由进程轮询被动发现，未捕获 stdout/stderr。若需要完整输出，请通过 `sculta-monitor run -- …` 或 `sculta-monitor mcp -- …` 启动。',
        ),
      );
    }
  };
  if (full) {
    paintFull(full);
  } else {
    apiGet<{ call: CallRecord }>(`/api/calls/${encodeURIComponent(c.id)}`)
      .then((r) => {
        callCache.set(cacheKey, r.call);
        if (streams.isConnected) paintFull(r.call);
      })
      .catch(() => {
        /* ignore */
      });
  }
}

function quoteArg(a: string): string {
  return /[\s"]/.test(a) ? `"${a.replace(/"/g, '\\"')}"` : a;
}

// ───────────────────────────── 主渲染循环 ─────────────────────────────

let renderQueued = false;
function scheduleRender() {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    renderAll();
  });
}

function renderAll() {
  renderHeader();
  renderCallers();
  renderModelSelect();
  renderSteps();
  renderEvents();
  renderDetail();
  renderHud();
}

// ───────────────────────────── 事件绑定 ─────────────────────────────

function bindControls() {
  document.querySelectorAll('.tabs button').forEach((b) => {
    b.addEventListener('click', () => setTab((b as HTMLElement).dataset.tab as any));
  });
  $('pause-btn').addEventListener('click', async () => {
    try {
      const r = await apiPost<{ paused: boolean }>('/api/control', { action: 'toggle' });
      if (S.monitor) S.monitor.paused = r.paused;
      scheduleRender();
    } catch {
      /* ignore */
    }
  });
  ($('model-select') as HTMLSelectElement).addEventListener('change', (e) => {
    const v = (e.target as HTMLSelectElement).value;
    if (v) selectModel(v, true, true);
  });
  $('follow-chk').addEventListener('change', (e) => {
    S.follow = (e.target as HTMLInputElement).checked;
    if (S.follow) {
      const chain = filteredModels();
      if (chain.length > 0) selectModel(chain[chain.length - 1].id, false, true);
    }
  });
  $('prev-btn').addEventListener('click', () => stepModel(-1));
  $('next-btn').addEventListener('click', () => stepModel(1));
  $('play-btn').addEventListener('click', () => startPlayback());
  $('reset-btn').addEventListener('click', () => viewer.resetView());
  $('rot-btn').addEventListener('click', (e) => {
    const btn = e.currentTarget as HTMLElement;
    const on = !btn.classList.contains('on');
    btn.classList.toggle('on', on);
    viewer.setAutoRotate(on);
  });
  $('shot-btn').addEventListener('click', () => {
    const m = S.selectedModelId ? findModel(S.selectedModelId) : undefined;
    const url = viewer.snapshot();
    const a = document.createElement('a');
    a.href = url;
    a.download = `${m ? m.id : 'sculta-monitor'}.png`;
    a.click();
  });
  window.addEventListener('keydown', (e) => {
    const tag = (e.target as HTMLElement)?.tagName;
    if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
    if (e.key === 'ArrowLeft') stepModel(-1);
    else if (e.key === 'ArrowRight') stepModel(1);
    else if (e.key === ' ') {
      e.preventDefault();
      startPlayback();
    }
  });
}

// ───────────────────────────── 启动 ─────────────────────────────

function boot() {
  viewer = new Viewer($('view') as HTMLCanvasElement, $('stage'));
  bindControls();
  scheduleRender();

  connectWS({
    onHello: (st) => {
      S.connected = true;
      applyState(st, true);
    },
    onEvent: (ev) => applyEvent(ev),
    onResync: (st) => {
      S.connected = true;
      applyState(st, false);
    },
    onStatus: (ok) => {
      S.connected = ok;
      scheduleRender();
    },
  });

  // 定期刷新调用者快照 / 监控端计数 / 暂停状态
  window.setInterval(async () => {
    try {
      const [health, callers] = await Promise.all([
        apiGet<any>('/api/health'),
        apiGet<{ callers: CallerInfo[] }>('/api/callers'),
      ]);
      S.wsClients = health.ws_clients;
      if (S.monitor) S.monitor.paused = health.paused;
      const m = new Map<string, CallerInfo>();
      for (const c of callers.callers) m.set(c.id, c);
      S.callers = m;
      for (const c of S.calls.values()) {
        const cl = S.callers.get(c.caller_id);
        if (cl && !cl.label) cl.label = c.caller_label;
      }
      scheduleRender();
    } catch {
      /* ignore */
    }
  }, 3500);
}

boot();