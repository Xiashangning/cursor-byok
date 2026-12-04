import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire, Module } from 'node:module';

const require = createRequire(import.meta.url);
const filename = require.resolve('../../generated/runtime.cjs');
const source = fs.readFileSync(filename, 'utf8');
const marker = '  module.exports = Object.freeze(captured);';
assert.equal(source.split(marker).length, 2);
// Expose the real private profile/resolver in memory, without editing assets.
const module = new Module(filename);
module.filename = filename;
module.paths = Module._nodeModulePaths(new URL('../../generated/', import.meta.url).pathname);
module._compile(source.replace(marker, `
  init_managed_local_subagent_profile();
  captured.resolveProfile = resolveManagedLocalSubagentConfig;
  captured.resolveModel = resolveSubagentModel;
  captured.typeName = getSubagentTypeName;
  captured.jobNotifications = shouldEnableJobCompletionNotifications;
${marker}`), filename);
const runtime = module.exports;

test('advertised history specialist resolves only when enabled', () => {
  const profile = runtime.resolveProfile('pastConversationExplorer', {enablePastConversationExplorerSubagent: true}, []);
  assert.equal(runtime.typeName(profile.subagent_type), 'pastConversationExplorer');
  assert.equal(runtime.resolveProfile('pastConversationExplorer', {enablePastConversationExplorerSubagent: false}, []), undefined);
});

test('the child finish marker changes only the notification guidance selector', () => {
  assert.equal(runtime.jobNotifications({disableBackgroundTaskFollowUp: false}), true);
  assert.equal(runtime.jobNotifications({disableBackgroundTaskFollowUp: false, childFinishBarrier: true}), false);
});

test('explore honors specified, inherited and default model policies', async () => {
  const flags = {enableExploreSubagent:true};
  const resolve = async (overrides, defaults) => {
    const subagentConfig = runtime.resolveProfile('explore', flags, [], overrides);
    if (defaults) subagentConfig.defaultModelIds = defaults;
    return runtime.resolveModel({subagentConfig, parentModelId:'parent',
      enableExploreParentModelInheritance:false, subagentModelForcePolicy:'none', parentMaxMode:false,
      subagentModels:{modelsBySlug:new Map([['parent',{}],['specified',{}],['cheap',{}]])},
      isModelBlocked:()=>false,isModelValid:id=>['parent','specified','cheap'].includes(id),compareModelCosts:()=>0});
  };
  assert.equal(await resolve({explore:{type:'model',modelId:'specified'}}), 'specified');
  assert.equal(await resolve({explore:{type:'inherit'}}), 'parent');
  assert.equal(await resolve({}, ['cheap']), 'cheap');
  assert.equal(await resolve({}, ['unconfigured-official-model']), 'parent');
});
