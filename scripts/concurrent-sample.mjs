// 多调用者并发压测脚本：多个调用者同时经网关（run）/ MCP 代理建模（各自独立版本链），
// 外加若干直接调用 sculta.exe 的被动发现样本；结束后自动校验归因（不串扰、版本链连续）。
//
// 用法:
//   node concurrent-sample.mjs [baseUrl=http://127.0.0.1:47810] [monitorExe=target/debug/sculta-monitor.exe] [--passive=N]
// 需先启动监控服务（sculta-monitor.exe 桌面端 或 sculta-monitor.exe daemon）。
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const self = fileURLToPath(import.meta.url);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const callerIdOf = (name) => 'env:' + createHash('sha256').update(name).digest('hex').slice(0, 6);
// 版本之间的间隔（毫秒），可用 CONC_STEP_MS 调大便于观察实时界面
const stepMs = (def) => Number(process.env.CONC_STEP_MS || def);

// ───────────────────────────── worker 模式 ─────────────────────────────

async function workerNode(tag, idx, outDir, mon) {
  const run = process.env.CONC_RUN || 'r';
  const caller = `conc-${run}-${tag}`;
  const env = { ...process.env, SCULTA_MONITOR_CALLER: caller };
  const k = 3;
  const base = 2 + idx * 1.3;
  const codes = [
    `part = box(${base.toFixed(2)}, 1, 0.6)`,
    `part = box(${base.toFixed(2)}, 1, 0.6) | bevel(all, 0.08)`,
    `part = box(${base.toFixed(2)}, 1, 0.6) | bevel(all, 0.08) | cut(cyl(0.15, 1), at=(0.5, 0, 0))`,
  ];
  for (let i = 0; i < k; i++) {
    const stem = `c_${run}_${tag}_v${i + 1}`;
    fs.writeFileSync(path.join(outDir, stem + '.sculta'), codes[i] + '\n');
    const t0 = Date.now();
    const r = await new Promise((resolve) => {
      const c = spawn(mon, ['run', '--', 'eval', '--json', '--out', stem + '.glb', '--render', stem + '.png', '--draw', stem + '.svg', stem + '.sculta'], {
        cwd: outDir,
        env,
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      });
      let so = '';
      c.stdout.on('data', (d) => (so += d));
      c.on('close', (code) => resolve({ code, so }));
    });
    console.log(`RESULT ${JSON.stringify({ kind: 'node', tag, v: i + 1, exit: r.code, ms: Date.now() - t0, ok: r.so.includes('"ok":true') })}`);
    await sleep(stepMs(120));
  }
}

async function workerMcp(tag, idx, outDir, mon) {
  const run = process.env.CONC_RUN || 'r';
  const caller = `conc-mcp-${run}-${tag}`;
  const env = { ...process.env, SCULTA_MONITOR_CALLER: caller };
  const c = spawn(mon, ['mcp', '--'], { cwd: outDir, env, stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true });
  let acc = '';
  const waiters = new Map();
  c.stdout.on('data', (d) => {
    acc += d.toString();
    let pos;
    while ((pos = acc.indexOf('\n')) >= 0) {
      const line = acc.slice(0, pos).trim();
      acc = acc.slice(pos + 1);
      if (!line) continue;
      try {
        const o = JSON.parse(line);
        if (o.id !== undefined && waiters.has(o.id)) {
          waiters.get(o.id)(o);
          waiters.delete(o.id);
        }
      } catch {}
    }
  });
  const call = (id, obj) =>
    new Promise((resolve) => {
      const timer = setTimeout(() => resolve({ timeout: true }), 15000);
      waiters.set(id, (o) => {
        clearTimeout(timer);
        resolve(o);
      });
      c.stdin.write(JSON.stringify(obj) + '\n');
    });
  const send = (id, method, params) => call(id, { jsonrpc: '2.0', id, method, params });
  await send(1, 'initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: `concurrent-${tag}`, version: '1.0' } });
  c.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized', params: {} }) + '\n');
  await sleep(60);
  const k = 2;
  const base = 6 + idx * 1.7;
  const codes = [
    `part = box(${base.toFixed(2)}, 2, 1) | bevel(all, 0.08)`,
    `part = box(${base.toFixed(2)}, 2, 1) | bevel(all, 0.08) | cut(cyl(0.3, 2), at=(0.4, 0, 0))`,
  ];
  for (let i = 0; i < k; i++) {
    const stem = `c_${run}_${tag}_v${i + 1}`;
    const t0 = Date.now();
    const o = await send(10 + i, 'tools/call', { name: 'eval', arguments: { code: codes[i], out: stem + '.glb', view: 'iso' } });
    console.log(`RESULT ${JSON.stringify({ kind: 'mcp', tag, v: i + 1, ok: !o.timeout && !o.error, ms: Date.now() - t0 })}`);
    await sleep(stepMs(150));
  }
  c.kill();
}

async function workerPassive(tag, count, outDir) {
  const run = process.env.CONC_RUN || 'r';
  const exe = process.env.SCULTA_EXE || 'D:\\Sculta\\sculta.exe';
  for (let i = 0; i < count; i++) {
    const stem = `c_${run}_${tag}_v${i + 1}`;
    const scultaFile = path.join(outDir, stem + '.sculta');
    fs.writeFileSync(scultaFile, `part = box(${(1 + i * 0.37).toFixed(2)}, 1, 1)\n`);
    const t0 = Date.now();
    const code = await new Promise((resolve) => {
      const c = spawn(exe, ['eval', '--json', '--out', stem + '.glb', '--render', stem + '.png', scultaFile], { cwd: outDir, stdio: 'ignore', windowsHide: true });
      c.on('close', resolve);
    });
    console.log(`RESULT ${JSON.stringify({ kind: 'passive', tag, v: i + 1, exit: code, ms: Date.now() - t0 })}`);
    await sleep(25);
  }
}

const mode = process.argv[2];
if (mode === '--worker-node') {
  await workerNode(process.argv[3], Number(process.argv[4]), process.argv[5], process.argv[6]);
  process.exit(0);
} else if (mode === '--worker-mcp') {
  await workerMcp(process.argv[3], Number(process.argv[4]), process.argv[5], process.argv[6]);
  process.exit(0);
} else if (mode === '--worker-passive') {
  await workerPassive(process.argv[3], Number(process.argv[4]), process.argv[5]);
  process.exit(0);
}

// ───────────────────────────── 驱动模式 ─────────────────────────────

const args = process.argv.slice(2);
const passiveArg = args.find((a) => a.startsWith('--passive='));
const passiveCount = passiveArg ? Number(passiveArg.split('=')[1]) : 0;
const pos = args.filter((a) => !a.startsWith('--'));
const base = (pos[0] || 'http://127.0.0.1:47810').replace(/\/$/, '');
const mon = pos[1] || path.resolve(here, '..', 'target', 'debug', 'sculta-monitor.exe');
const outDir = path.join(here, 'out-concurrent');
const run = Date.now().toString(36).slice(-6);
process.env.CONC_RUN = run;
fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });

const health = await fetch(base + '/api/health').then((r) => r.json()).catch(() => null);
if (!health || !health.ok) {
  console.error(`监控服务不可达: ${base}`);
  process.exit(2);
}
console.log(`run=${run} · 监控 ${base} (pid ${health.pid}) · out=${outDir}`);

const nodeTags = ['alpha', 'beta', 'gamma'];
const mcpTags = ['ma', 'mb'];
const expected = new Map();
const workers = [];
function launch(label, a) {
  const c = spawn(process.execPath, [self, ...a], { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
  let buf = '';
  c.stdout.on('data', (d) => (buf += d));
  c.stderr.on('data', (d) => (buf += d));
  workers.push({ label, c, out: () => buf });
}
nodeTags.forEach((t, i) => {
  expected.set(t, { kind: 'node', callerName: `conc-${run}-${t}`, callerId: callerIdOf(`conc-${run}-${t}`), count: 3 });
  launch(`node:${t}`, ['--worker-node', t, String(i), outDir, mon]);
});
mcpTags.forEach((t, i) => {
  expected.set(t, { kind: 'mcp', callerName: `conc-mcp-${run}-${t}`, callerId: callerIdOf(`conc-mcp-${run}-${t}`), count: 2 });
  launch(`mcp:${t}`, ['--worker-mcp', t, String(i), outDir, mon]);
});
if (passiveCount > 0) launch('passive', ['--worker-passive', 'pass', String(passiveCount), outDir]);

const t0 = Date.now();
const results = await Promise.all(
  workers.map(
    (w) =>
      new Promise((resolve) => {
        w.c.on('close', (code) => {
          for (const line of w.out().split(/\r?\n/)) {
            if (line.startsWith('RESULT ')) console.log('  ' + line);
            else if (line.trim()) console.log(`  [${w.label}] ${line.trim()}`);
          }
          resolve({ label: w.label, code });
        });
      })
  )
);
console.log(`所有 worker 结束 · ${((Date.now() - t0) / 1000).toFixed(1)}s`);

// 等待监控器落完事件（模型数达到预期或超时；被动发现样本可能稍晚才落盘）
const hardExpected = [...expected.values()].reduce((a, e) => a + e.count, 0);
const totalExpected = hardExpected + passiveCount;
const deadline = Date.now() + 15000;
let models = [];
for (;;) {
  models = (await fetch(base + '/api/models').then((r) => r.json())).models;
  const mine = models.filter((m) => path.basename(m.path).startsWith(`c_${run}_`));
  if (mine.length >= totalExpected || Date.now() > deadline) break;
  await sleep(250);
}
await sleep(900);

const state = await fetch(base + '/api/state').then((r) => r.json());
const callers = (await fetch(base + '/api/callers').then((r) => r.json())).callers;
const mine = models.filter((m) => path.basename(m.path).startsWith(`c_${run}_`));

let fail = 0;
const bad = (msg) => {
  fail++;
  console.log(`  ✗ ${msg}`);
};
const table = [];
for (const [tag, exp] of expected) {
  const list = mine
    .filter((m) => new RegExp(`^c_${run}_${tag}_v(\\d+)\\.glb$`).test(path.basename(m.path)))
    .sort((a, b) => {
      const n = (x) => Number(path.basename(x.path).match(/_v(\d+)\.glb$/)[1]);
      return n(a) - n(b);
    });
  const steps = list.map((m) => m.step);
  const wrongCaller = list.filter((m) => m.caller_id !== exp.callerId);
  const chainOk = list.every((m, i) => (i === 0 ? !m.prev_id : m.prev_id === list[i - 1].id));
  const stepOk = list.every((m, i) => m.step === i + 1);
  const countOk = list.length === exp.count;
  if (!countOk) bad(`${tag}: 期望 ${exp.count} 个模型版本，实际 ${list.length}`);
  if (wrongCaller.length) bad(`${tag}: ${wrongCaller.length} 个模型归因错误（期望 ${exp.callerId}，得到 ${[...new Set(wrongCaller.map((m) => m.caller_id))].join(',')}）`);
  if (!chainOk) bad(`${tag}: 版本链 prev_id 不连续`);
  if (!stepOk) bad(`${tag}: step 序列异常 [${steps.join(',')}]`);
  const callerRec = callers.find((c) => c.id === exp.callerId);
  if (!callerRec) bad(`${tag}: 调用者 ${exp.callerName} 未登记`);
  table.push({ tag, kind: exp.kind, caller: exp.callerName, versions: list.length, steps: steps.join('→'), chain: chainOk ? 'OK' : 'BAD', callerOk: wrongCaller.length === 0 && !!callerRec ? 'OK' : 'BAD' });
}
// 串扰检测：本次 run 的所有模型，文件名里的 tag 必须与 caller_id 对应
for (const m of mine) {
  const bn = path.basename(m.path);
  const mt = bn.match(new RegExp(`^c_${run}_([a-z]+)_v(\\d+)\\.glb$`));
  if (!mt) continue;
  const tag = mt[1];
  if (tag === 'pass') continue;
  const exp = expected.get(tag);
  if (exp && m.caller_id !== exp.callerId) bad(`串扰: ${bn} 归因到 ${m.caller_id}，应为 ${exp.callerId}`);
  if (!exp) bad(`未知 tag: ${bn}`);
}

console.table(table);
const passModels = mine.filter((m) => path.basename(m.path).includes('_pass_'));
if (passiveCount > 0) {
  console.log(`被动发现样本: 直接调用 sculta.exe ${passiveCount} 次，捕获到 ${passModels.length} 次（归因: ${[...new Set(passModels.map((m) => m.caller_label))].join(' / ') || '—'}）`);
}
if (state.active_calls.length > 0) bad(`仍有 ${state.active_calls.length} 个进行中的调用未结束`);
console.log(`new_models=${mine.length} · active_calls=${state.active_calls.length} · ws_clients=${state.monitor.ws_clients} · 结果: ${fail === 0 ? 'PASS' : 'FAIL(' + fail + ')'}`);
process.exit(fail === 0 ? 0 : 1);