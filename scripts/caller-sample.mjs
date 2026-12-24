// 模拟调用者的示例脚本：经 sculta-monitor 网关（run / mcp 代理）连续建模，产生模型版本链
// 用法: node caller-sample.mjs [sculta-monitor.exe 路径]
// 需先启动监控服务（sculta-monitor.exe 桌面端 或 sculta-monitor.exe daemon）
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const out = path.join(here, 'out');
fs.mkdirSync(out, { recursive: true });
const MON = process.argv[2] || path.resolve(here, '..', 'target', 'debug', 'sculta-monitor.exe');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));

function run(args, stdin) {
  return new Promise((resolve) => {
    const c = spawn(MON, ['run', '--', ...args], { cwd: out, stdio: [stdin === undefined ? 'ignore' : 'pipe', 'pipe', 'pipe'], windowsHide: true });
    let so = '', se = '';
    c.stdout.on('data', (d) => (so += d));
    c.stderr.on('data', (d) => (se += d));
    if (stdin !== undefined) {
      c.stdin.write(stdin);
      c.stdin.end();
    }
    c.on('close', (code) => resolve({ code, so, se }));
  });
}

const versions = [
  'part = box(2, 1, 0.6)',
  'part = box(2, 1, 0.6) | bevel(all, 0.08)',
  'part = box(2, 1, 0.6) | bevel(all, 0.08) | cut(cyl(0.15, 1), at=(0.5, 0, 0))',
];
for (let i = 0; i < versions.length; i++) {
  fs.writeFileSync(path.join(out, `sample_v${i + 1}.sculta`), versions[i] + '\n');
  const r = await run(['eval', '--json', '--out', `sample_v${i + 1}.glb`, '--render', `sample_v${i + 1}.png`, '--draw', `sample_v${i + 1}.svg`, `sample_v${i + 1}.sculta`]);
  console.log(`v${i + 1}: exit=${r.code} ${r.so.slice(0, 60)}`);
  await wait(500);
}

// stdin 脚本（通过管道传入源码）
const stdinCode = 'part = box(1, 1, 1) | bevel(all, 0.05)';
const r = await run(['eval', '--json', '--out', 'sample_stdin.glb', '--render', 'sample_stdin.png'], stdinCode);
console.log(`stdin: exit=${r.code} ${r.so.slice(0, 60)}`);
await wait(400);

// MCP 代理（换行分隔 JSON-RPC over stdio → sculta-mcp.exe）
const c = spawn(MON, ['mcp', '--'], { cwd: out, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
let buf = '';
c.stdout.on('data', (d) => (buf += d.toString()));
const send = (o) => c.stdin.write(JSON.stringify(o) + '\n');
send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'caller-sample', version: '1.0' } } });
await wait(800);
send({ jsonrpc: '2.0', method: 'notifications/initialized', params: {} });
send({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'eval', arguments: { code: 'part = box(3, 2, 1) | bevel(all, 0.08)', out: 'sample_mcp_v1.glb', view: 'iso' } } });
await wait(2500);
send({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'eval', arguments: { code: 'part = box(3, 2, 1) | bevel(all, 0.08) | cut(cyl(0.3, 2), at=(0.4, 0, 0))', out: 'sample_mcp_v2.glb', view: 'iso' } } });
await wait(2500);
console.log(`mcp: ${buf.split('\n').filter((l) => l.trim()).length} responses`);
c.kill();
console.log('done → outputs in', out);