import assert from 'node:assert/strict';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { browserPage } from './component-browser.mjs';

function entry(component, path, activity = false) {
  const source = fileURLToPath(new URL(`../src/features/${path}.tsx`, import.meta.url));
  return `import React from 'react'; import { createRoot } from 'react-dom/client';
    import { TooltipProvider } from ${JSON.stringify(fileURLToPath(new URL('../src/shared/ui/Tooltip.tsx', import.meta.url)))};
    import { ${component} } from ${JSON.stringify(source)};
    globalThis.t = (text, vars) => vars ? text.replace(/\\{(\\w+)\\}/g, (_, key) => vars[key]) : text;
    function TestView() {
      const [visible, setVisible] = React.useState(true);
      return ${activity ? `<><button onClick={() => setVisible(!visible)}>{visible ? 'Leave settings' : 'Return to settings'}</button>
        <React.Activity mode={visible ? 'visible' : 'hidden'}><${component} /></React.Activity></>` : `<${component} />`};
    }
    createRoot(document.getElementById('app')).render(<TooltipProvider><TestView /></TooltipProvider>);`;
}

const cleanup = '/__byok-api__/api/cursor/cleanup';
const sessions = ['empty', 'history'].map(kind => ({
  id: `fixture-${kind}`, title: `${kind} title`, preview: `${kind} first message`, kind,
  created_at_ms: 1000, updated_at_ms: 2000, message_count: kind === 'empty' ? 0 : 2,
}));
const plan = {
  sessions: 1, conversations: 1, files: 3, bytes: 128, database_rows: 4,
  orphan_database_rows: 0, orphan_database_bytes: 0, orphan_layout_rows: 0, orphan_layout_bytes: 0,
  recent_workspace_entries: 0, cache_files: 0, cache_bytes: 0, project_files: 0, project_bytes: 0, browser_files: 0, browser_bytes: 0,
  history_files: 0, history_bytes: 0, ai_tracking_files: 0, ai_tracking_bytes: 0,
  stale_workspace_files: 0, stale_workspace_bytes: 0,
};

test('cleanup previews rendered session text and applies only the confirmed selection', async t => {
  const requests = [];
  let scans = 0;
  const page = await browserPage(t, entry('CursorCleanupCard', 'models/CursorCleanupCard'), (method, path, body) => {
    requests.push([method, path, body]);
    if (method === 'GET' && path === `${cleanup}/scan`) return {
      cursor_running: false, sessions: scans++ ? [] : sessions, cache_bytes: 1024,
      orphan_database_rows: 0, orphan_database_bytes: 0, orphan_layout_rows: 0, orphan_layout_bytes: 0,
      recent_workspace_entries: 0, browser_bytes: 0, history_bytes: 0, ai_tracking_bytes: 0,
      stale_workspace_files: 0, stale_workspace_bytes: 0,
    };
    if (method === 'POST' && path === `${cleanup}/plan`) return { ...plan, selection: body, conversation_ids: body.ids };
    if (method === 'POST' && path === `${cleanup}/apply`) return body;
    throw Error(`Unexpected ${method} ${path}`);
  });
  await page.getByText('empty first message', { exact: true }).waitFor();
  await page.getByRole('list').getByText('history title').click();
  await page.getByRole('heading', { name: 'history title' }).waitFor();
  await page.getByText('history first message', { exact: true }).waitFor();
  await page.getByText('fixture-history', { exact: true }).waitFor();
  const preview = page.getByRole('button', { name: '预览并清理' });
  const dialog = page.getByRole('alertdialog');
  const submit = dialog.getByRole('button', { name: '永久清理' });
  const phrase = dialog.getByRole('textbox');
  await preview.click();
  await phrase.fill('wrong');
  assert.equal(await submit.isDisabled(), true);
  await submit.evaluate(button => button.click()); // Native disabled buttons must not activate.
  await phrase.fill('DELETE');
  await dialog.getByRole('button', { name: '取消' }).click();
  await dialog.waitFor({ state: 'detached' });
  await page.getByRole('listitem').filter({ hasText: 'empty title' }).getByRole('checkbox').uncheck({ force: true });
  await page.getByRole('listitem').filter({ hasText: 'history title' }).getByRole('checkbox').check({ force: true });
  await page.getByRole('button', { name: '高级', exact: true }).click();
  await page.getByText(/可重建缓存与日志/).click();
  await preview.click();
  assert.equal(await phrase.inputValue(), '');
  assert.equal(await submit.isDisabled(), true);
  const reviewed = {
    ids: ['fixture-history'],
    include_cache: false,
    include_browser: false,
    include_history: false,
    include_ai_tracking: false,
  };
  const initial = {
    ids: ['fixture-empty'],
    include_cache: true,
    include_browser: false,
    include_history: false,
    include_ai_tracking: false,
  };
  const beforeConfirm = [
    ['GET', `${cleanup}/scan`, undefined],
    ['POST', `${cleanup}/plan`, initial],
    ['POST', `${cleanup}/plan`, reviewed],
  ];
  assert.deepEqual(requests, beforeConfirm);
  await phrase.fill(' DELETE ');
  const rescan = page.waitForResponse(res => res.url().endsWith(`${cleanup}/scan`));
  await submit.click();
  await rescan;
  assert.deepEqual(requests, [...beforeConfirm, ['POST', `${cleanup}/apply`, { ...plan, selection: reviewed, conversation_ids: reviewed.ids }], ['GET', `${cleanup}/scan`, undefined]]);
});

test('image configuration reads and saves through the management HTTP route', async t => {
  const path = '/__byok-api__/api/settings/image-generation';
  const initial = { model: 'fixture-image', base_url: 'https://images.invalid', api_key: 'fake-key' };
  const requests = [];
  const page = await browserPage(t, entry('ImageGenerationSettingsCard', 'settings/ImageGenerationSettingsCard'), (method, url, body) => {
    requests.push([method, url, body]);
    if (url === path && method === 'GET') return initial;
    if (url === path && method === 'PUT') return body;
    throw Error(`Unexpected ${method} ${url}`);
  });
  await page.getByText('fixture-image', { exact: true }).waitFor();
  await page.getByRole('button', { name: '编辑', exact: true }).click();
  await page.getByRole('textbox', { name: '模型名称' }).fill(' updated-image ');
  await page.getByRole('button', { name: '保存' }).click();
  await page.getByText('updated-image', { exact: true }).waitFor();
  assert.deepEqual(requests, [['GET', path, undefined], ['PUT', path, { ...initial, model: 'updated-image' }]]);
});

test('image settings block editing after a failed initial load until retry succeeds', async t => {
  const saved = { model: 'saved-image', base_url: 'https://images.invalid', api_key: 'masked-key' };
  const retry = Promise.withResolvers();
  const methods = [];
  const page = await browserPage(t, entry('ImageGenerationSettingsCard', 'settings/ImageGenerationSettingsCard'), (method, path) => {
    assert.equal(path, '/__byok-api__/api/settings/image-generation');
    methods.push(method);
    if (methods.length === 1) throw Error('Settings unavailable');
    return retry.promise;
  });
  const configure = page.getByRole('button', { name: '编辑', exact: true });
  await page.getByRole('alert').waitFor();
  assert.equal(await configure.isDisabled(), true);
  await configure.evaluate(button => button.click());
  assert.equal(await page.getByRole('button', { name: '保存' }).count(), 0);
  await page.getByRole('button', { name: '重试' }).click();
  await page.getByText('加载中…', { exact: true }).waitFor();
  assert.equal(await configure.isDisabled(), true);
  retry.resolve(saved);
  await page.getByText(saved.model, { exact: true }).waitFor();
  await configure.click();
  assert.equal(await page.getByLabel('服务器地址', { exact: true }).inputValue(), saved.base_url);
  assert.equal(await page.getByLabel('模型名称', { exact: true }).inputValue(), saved.model);
  assert.equal(await page.getByLabel('API Key', { exact: true }).inputValue(), saved.api_key);
  assert.deepEqual(methods, ['GET', 'GET']);
});

for (const afterSave of [false, true]) {
  test(`image settings retain the ${afterSave ? 'saved model' : 'open draft'} across an Activity refresh`, async t => {
    const initial = { model: 'initial-image', base_url: 'https://images.invalid', api_key: 'fixture' };
    const refresh = Promise.withResolvers();
    const page = await browserPage(t, entry('ImageGenerationSettingsCard', 'settings/ImageGenerationSettingsCard', true), (method, path, body) => {
      assert.equal(path, '/__byok-api__/api/settings/image-generation');
      if (method === 'GET') return initial;
      assert.equal(method, 'PUT');
      return body;
    });
    const configure = page.getByRole('button', { name: '编辑', exact: true });
    const model = page.getByRole('textbox', { name: '模型名称' });
    await page.getByText('initial-image', { exact: true }).waitFor();
    await page.route('**/settings/image-generation', async route => {
      if (route.request().method() === 'GET') await route.fulfill({ json: await refresh.promise });
      else await route.continue();
    });
    await page.getByRole('button', { name: 'Leave settings' }).click();
    const request = page.waitForRequest(req => req.url().endsWith('/settings/image-generation') && req.method() === 'GET');
    await page.getByRole('button', { name: 'Return to settings' }).click();
    await request;
    await configure.click();
    await model.fill('edited-image');
    if (afterSave) {
      await page.getByRole('button', { name: '保存' }).click();
      await page.getByText('edited-image', { exact: true }).waitFor();
    }
    const received = page.waitForResponse(res => res.url().endsWith('/settings/image-generation') && res.request().method() === 'GET');
    refresh.resolve({ ...initial, model: 'refresh-image' });
    await (await received).finished();
    if (afterSave) {
      await configure.click();
    } else {
      await page.getByText('refresh-image', { exact: true }).waitFor();
    }
    assert.equal(await model.inputValue(), 'edited-image');
  });
}