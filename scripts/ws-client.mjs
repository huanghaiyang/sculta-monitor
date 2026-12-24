// 通用 WS 监控端示例：可同时开多个实例（多个监控端并发订阅同一监控服务）
// 用法: node ws-client.mjs [ws://127.0.0.1:47810/ws] [秒数=10] [label=ws]
const url = process.argv[2] || 'ws://127.0.0.1:47810/ws';
const secs = Number(process.argv[3] || 10);
const label = process.argv[4] || 'ws';
const ws = new WebSocket(url);
const counts = {};
ws.onopen = () => console.log(`[${label}] open ${url}`);
ws.onmessage = (m) => {
  const d = JSON.parse(m.data);
  if (d.t === 'hello') {
    const s = d.state;
    console.log(
      `[${label}] hello: calls=${s.calls.length} active=${s.active_calls.length} models=${s.models.length} callers=${s.callers.length} events=${s.counters.events} ws_clients=${s.monitor.ws_clients}`
    );
  } else if (d.t === 'event') {
    counts[d.ev.kind] = (counts[d.ev.kind] || 0) + 1;
  } else {
    console.log(`[${label}] msg ${d.t}`);
  }
};
ws.onerror = (e) => console.log(`[${label}] error`, e.message || e);
setTimeout(() => {
  console.log(`[${label}] counts ${JSON.stringify(counts)}`);
  ws.close();
  process.exit(0);
}, secs * 1000);