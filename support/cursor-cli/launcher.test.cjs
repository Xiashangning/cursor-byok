const { test } = require('node:test');
const assert = require('node:assert/strict');
const { once } = require('node:events');
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { dataDirectory, endpointFromRuntime, initializeConfig, cliEnvironment } = require('./launcher.cjs');

const RUNTIME_FILE = 'service.runtime.json';

function writeRuntime(data, record) {
  const file = path.join(data, RUNTIME_FILE);
  fs.writeFileSync(file, JSON.stringify(record));
  return file;
}

function temporaryData(t) {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), 'cursor-byok-cli-test-'));
  t.after(() => {
    assert.equal(path.dirname(path.resolve(data)), path.resolve(os.tmpdir()));
    assert.ok(path.basename(data).startsWith('cursor-byok-cli-test-'));
    fs.rmSync(data, { recursive: true, force: true });
  });
  return data;
}

test('shares the server data directory selection', () => {
  assert.equal(dataDirectory({}, '/home/tester'), path.join('/home/tester', '.cursor-byok'));
  assert.equal(dataDirectory({ CURSOR_BYOK_DATA_DIR: '/tmp/byok-data' }, '/home/tester'), '/tmp/byok-data');
  assert.throws(
    () => dataDirectory({ CURSOR_BYOK_DATA_DIR: 'relative/byok' }, '/home/tester'),
    /CURSOR_BYOK_DATA_DIR must be an absolute path/,
  );
});

test('discovers the live service port from runtime discovery without modifying it', t => {
  const data = temporaryData(t);
  const record = { pid: process.pid, port: 23456, started_at_ms: Date.now() };
  const file = writeRuntime(data, record);
  const filesBefore = fs.readdirSync(data).sort();
  const bytesBefore = fs.readFileSync(file);

  assert.equal(endpointFromRuntime(data), 'http://127.0.0.1:23456');

  assert.deepEqual(fs.readdirSync(data).sort(), filesBefore, 'discovery must not add or remove data-directory files');
  assert.equal(fs.readFileSync(file, 'utf8'), bytesBefore.toString(), 'discovery must not rewrite the runtime file');
  assert.deepEqual(JSON.parse(fs.readFileSync(file, 'utf8')), record, 'discovery must preserve pid, port, and started_at_ms');
});

test('rejects missing, malformed, invalid, and stale runtime discovery', async t => {
  const data = temporaryData(t);
  const file = path.join(data, RUNTIME_FILE);
  assert.throws(() => endpointFromRuntime(data), /Start Cursor BYOK/);

  fs.writeFileSync(file, '{not json');
  assert.throws(() => endpointFromRuntime(data), /Start Cursor BYOK/);

  for (const record of [
    { pid: process.pid, port: 0 },
    { pid: 0, port: 12345 },
    { pid: process.pid, port: 70000 },
  ]) {
    writeRuntime(data, record);
    assert.throws(() => endpointFromRuntime(data), /invalid|Start Cursor BYOK/i);
  }

  const child = spawn(process.execPath, ['-e', 'process.exit(0)']);
  await once(child, 'exit');
  writeRuntime(data, { pid: child.pid, port: 12345, started_at_ms: Date.now() });
  assert.throws(() => endpointFromRuntime(data), /stale/);
});

test('creates isolated allowlist configuration and preserves existing settings byte for byte', t => {
  const data = temporaryData(t);
  initializeConfig(data);
  const file = path.join(data, 'cli', 'cli-config.json');
  const config = JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.equal(config.approvalMode, 'allowlist');
  assert.deepEqual(config.permissions, { allow: [], deny: [] });
  assert.equal(config.network.useHttp1ForAgent, true);
  assert.equal(config.sandbox, undefined);
  config.model = { modelId: 'user-selected-model' };
  config.permissions.deny = ['Shell(*)'];
  fs.writeFileSync(file, JSON.stringify(config));
  const before = fs.readFileSync(file);
  initializeConfig(data);
  assert.deepEqual(fs.readFileSync(file), before);
});

test('isolates credentials and proxies to the CLI child environment', () => {
  const inherited = { CURSOR_AUTH_TOKEN: 'test-account', CURSOR_API_KEY: 'test-key', HTTPS_PROXY: 'http://example.invalid', NO_PROXY: 'example.test', no_proxy: 'other.test' };
  const env = cliEnvironment('data', 'http://127.0.0.1:12345', { integration: 'enabled', proxy_url: 'http://127.0.0.1:23456' }, inherited);
  assert.equal(env.AGENT_CLI_CREDENTIAL_STORE, 'memory');
  assert.equal(env.CURSOR_API_KEY, undefined);
  assert.notEqual(env.CURSOR_AUTH_TOKEN, inherited.CURSOR_AUTH_TOKEN);
  assert.equal(env.CURSOR_API_ENDPOINT, 'http://127.0.0.1:12345');
  assert.equal(env.HTTPS_PROXY, 'http://127.0.0.1:23456/');
  assert.equal(env.NO_PROXY, 'example.test,other.test,localhost,127.0.0.1');
  assert.equal(inherited.HTTPS_PROXY, 'http://example.invalid');
  assert.equal(inherited.CURSOR_AUTH_TOKEN, 'test-account');
});

test('states the final macOS-only support without pointing at the removed Windows launcher', t => {
  const data = temporaryData(t);
  const shim = path.join(data, 'uname');
  fs.writeFileSync(shim, '#!/bin/sh\necho Linux\n');
  fs.chmodSync(shim, 0o755);
  const script = path.join(__dirname, 'cursor-byok');
  const result = spawnSync('bash', [script], {
    encoding: 'utf8',
    env: { ...process.env, PATH: `${data}${path.delimiter}${process.env.PATH}` },
  });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /supports macOS only/);
  assert.doesNotMatch(result.stderr, /cursor-byok\.ps1/);
  assert.doesNotMatch(fs.readFileSync(script, 'utf8'), /cursor-byok\.ps1/);
});

test('rejects disabled integration and a remote proxy', () => {
  assert.throws(() => cliEnvironment('data', 'http://127.0.0.1:1', { integration: 'disabled' }), /Enable Cursor/);
  assert.throws(() => cliEnvironment('data', 'http://127.0.0.1:1', { integration: 'enabled', proxy_url: 'http://example.invalid:1234' }), /local HTTP proxy/);
});
