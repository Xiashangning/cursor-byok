import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const runtime = require('../../index.cjs');
const { prepareSubagentAction } = require('../subagent_context.cjs');

function action(text) {
  return new runtime.ConversationAction({ action: { case: 'userMessageAction', value: { userMessage: { text } } } });
}
for (const mode of ['branch changes', 'uncommitted changes']) {
  test(`Bugbot obtains ${mode} through native Git diff before inference`, async () => {
    const original = action(`Full Repository Path: /fixture\nDiff: ${mode}\nCustom Instructions: Check array mutation`);
    let args;
    const prepared = await prepareSubagentAction({ runtime, ctx: {}, kind: 'bugbot', action: original,
      resources: {get(resource) { assert.equal(resource, runtime.gitDiffExecutorResource); return {async execute(_ctx, request) {
        args = request;
        return { diff: { toJson: () => ({diffs: [{from: 'src/app.cjs', to: 'src/app.cjs', chunks: [{lines: ['-if (values.length === 0)', '+if (values.length = 0)']}]}]}) } };
      }};}} });
    assert.ok(args instanceof runtime.GetDiffRequest);
    assert.equal(args.cwd, '/fixture');
    assert.equal(args.baseRef, mode === 'branch changes' ? '' : 'HEAD');
    assert.equal(args.ref, mode === 'branch changes' ? 'HEAD' : '');
    assert.equal(args.mergeBase, mode === 'branch changes');
    assert.equal(args.outputFormat, 3);
    assert.match(prepared.action.value.userMessage.text, /\+if \(values.length = 0\)/);
    assert.match(prepared.action.value.userMessage.text, /Check array mutation/);
    assert.doesNotMatch(original.action.value.userMessage.text, /review_diff/);
  });
}
test('diff failures abort review before inference and do not invent a diff', async () => {
  const original = action('Full Repository Path: /fixture\nDiff: branch changes');
  await assert.rejects(prepareSubagentAction({ runtime, ctx: {}, kind: 'bugbot', action: original,
    resources: {get() {return {execute: async () => {throw Error('not a git repository')}}}} }), /not a git repository/);
});
test('ordinary child action is untouched', async () => {
  const original = action('Read app.cjs');
  assert.equal(await prepareSubagentAction({runtime, kind:'explore', action:original}), original);
});
test('hosted run cancellation interrupts diff preparation before inference', async () => {
  const {addSubagentContext}=require('../subagent_context.cjs');
  const controller=new AbortController();
  let inferenceStarted=false, begin;
  const started=new Promise(resolve=>{begin=resolve});
  const client=addSubagentContext({run:async()=>{inferenceStarted=true}},runtime);
  const resources={get:()=>({execute:ctx=>new Promise((resolve,reject)=>{
    ctx.signal.addEventListener('abort',()=>reject(ctx.signal.reason),{once:true});begin();
  })})};
  const turn=client.run({signal:controller.signal},{},action('Full Repository Path: /fixture\nDiff: branch changes'),{}, {},resources,{}, {},{}, [],{subagentTypeName:'bugbot'});
  await started;
  controller.abort(new Error('native Stop'));
  await assert.rejects(turn,/native Stop/);
  assert.equal(inferenceStarted,false);
});

test('hosted client passes prepared action and unchanged resources into the runtime', async () => {
  const {addSubagentContext}=require('../subagent_context.cjs');
  let received;
  const client=addSubagentContext({run:async(...args)=>{received=args;return 'completed'}},runtime);
  const original=action('Full Repository Path: /fixture\nDiff: branch changes');
  const resources={get:()=>({execute:async()=>({diff:{toJson:()=>({diffs:[]})}})})};
  const args=[{}, {},original,{}, {},resources,{}, {},{}, [],{subagentTypeName:'bugbot'}];
  assert.equal(await client.run(...args),'completed');
  assert.match(received[2].action.value.userMessage.text,/review_diff/);
  for(const i of [0,1,3,4,5,6,7,8,9,10]) assert.equal(received[i],args[i]);
  assert.doesNotMatch(original.action.value.userMessage.text,/review_diff/);
});
