import { createServer } from 'node:http';
import { chromium } from 'playwright-core';
import react from '@vitejs/plugin-react';
import { build } from 'vite';

export async function browserPage(t, entry, api) {
  const id = 'component:entry.jsx';
  const result = await build({
    configFile: false, logLevel: 'silent', define: { 'process.env.NODE_ENV': '"production"' },
    plugins: [react(), {
      name: 'component-test',
      resolveId: source => source === id ? `\0${id}` : null,
      load: source => source === `\0${id}` ? entry : null,
    }],
    build: { write: false, minify: false, rollupOptions: { input: id, output: { format: 'iife' } } },
  });
  const bundle = result.output.find(item => item.type === 'chunk').code;
  const server = createServer(async (req, res) => {
    if (req.url === '/') {
      res.setHeader('content-type', 'text/html; charset=utf-8');
      res.end('<!doctype html><div id="app"></div><script src="/bundle.js"></script>');
    } else if (req.url === '/bundle.js') {
      res.setHeader('content-type', 'text/javascript');
      res.end(bundle);
    } else if (api && req.url.startsWith('/__byok-api__/api/')) {
      try {
        let body = '';
        for await (const chunk of req) body += chunk;
        const data = await api(req.method, req.url, body ? JSON.parse(body) : undefined);
        res.setHeader('content-type', 'application/json');
        res.end(JSON.stringify(data));
      } catch (error) {
        res.writeHead(500).end(String(error));
      }
    } else res.writeHead(404).end();
  });
  await new Promise((resolve, reject) => server.once('error', reject).listen(0, '127.0.0.1', resolve));
  let browser;
  t.after(async () => {
    try { await browser?.close(); } finally {
      await new Promise(resolve => { server.close(resolve); server.closeAllConnections(); });
    }
  });
  browser = await chromium.launch({ channel: 'chrome', headless: true });
  const page = await browser.newPage();
  page.on('pageerror', error => t.diagnostic(String(error.stack ?? error)));
  page.setDefaultTimeout(5000);
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  return page;
}
