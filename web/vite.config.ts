import { defineConfig } from 'vite';

// 构建产物输出到 web/dist，由 Rust 侧 axum 静态服务（/api、/ws 同源）。
// 开发时可用 `npm run dev`，代理到监控器默认端口 47810。
export default defineConfig({
  base: './',
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    chunkSizeWarningLimit: 3000,
  },
  server: {
    port: 5173,
    proxy: {
      '/api': 'http://127.0.0.1:47810',
      '/ws': { target: 'ws://127.0.0.1:47810', ws: true },
    },
  },
});