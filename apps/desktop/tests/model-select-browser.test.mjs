import assert from 'node:assert/strict';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { browserPage } from './component-browser.mjs';

const modelSelect = fileURLToPath(new URL('../src/shared/ui/ModelSelect.tsx', import.meta.url));
const entry = `
import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ModelSelect } from ${JSON.stringify(modelSelect)};
globalThis.t = (text, vars) => vars ? text.replace(/\\{(\\w+)\\}/g, (_, key) => vars[key]) : text;
const options = [
  { value: 'a', label: 'Alpha', group: 'OpenAI' },
  { value: 'c', label: 'Gamma', group: 'Anthropic' },
  { value: 'b', label: 'Beta', group: 'OpenAI' },
];
function App() {
  const [single, setSingle] = useState('a');
  const [multiple, setMultiple] = useState(['a']);
  return <div>
    <ModelSelect label="Model" mode="single" value={single} options={options} onChange={setSingle} />
    <ModelSelect label="Models" mode="multiple" value={multiple} options={options} onChange={setMultiple} />
    <ModelSelect label="Disabled" mode="single" value="a" options={options} disabled onChange={() => {}} />
  </div>;
}
createRoot(document.getElementById('app')).render(<App />);`;

test('grouped ModelSelect changes only the chosen supplier and restores its own trigger focus', async t => {
  const page = await browserPage(t, entry);
  const trigger = name => page.getByRole('button', { name: new RegExp(`筛选项：${name}，`) });
  const focused = el => el.evaluate(node => document.activeElement === node);
  assert.equal(await trigger('Disabled').isDisabled(), true);
  await trigger('Model').click();
  const single = page.getByRole('listbox', { name: 'Model', exact: true });
  await single.getByRole('option', { name: 'Beta' }).click();
  await single.waitFor({ state: 'detached' });
  assert.match(await trigger('Model').getAttribute('aria-label'), /Beta/);
  assert.equal(await focused(trigger('Model')), true);

  await trigger('Models').click();
  const menu = page.getByRole('listbox', { name: 'Models' });
  const group = menu.getByRole('checkbox', { name: 'OpenAI', exact: true });
  const selected = () => menu.getByRole('option', { selected: true }).allTextContents();
  assert.equal(await group.getAttribute('aria-checked'), 'mixed');
  assert.deepEqual(await selected(), ['Alpha']);
  await menu.getByText('OpenAI', { exact: true }).click();
  assert.deepEqual(await selected(), ['Alpha', 'Beta']);
  await menu.getByRole('option', { name: 'Gamma' }).click();
  await menu.getByText('OpenAI', { exact: true }).click();
  assert.deepEqual(await selected(), ['Gamma']);
  await page.getByRole('button', { name: '全不选' }).click();
  assert.deepEqual(await selected(), []);
  await page.getByRole('button', { name: '全选' }).click();
  assert.deepEqual(await selected(), ['Alpha', 'Beta', 'Gamma']);
  await page.keyboard.press('Escape');
  await menu.waitFor({ state: 'detached' });
  assert.equal(await focused(trigger('Models')), true);
});
