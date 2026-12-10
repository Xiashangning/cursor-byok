// Real React + keepalive-for-react coverage for CommitSettingsCard. The harness
// serves the compiled bundle on loopback with test doubles only; the test drives
// it through a local Chrome. Never point it at a live service.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { build } from "vite";

const HOST = "127.0.0.1";
const card = fileURLToPath(new URL("../src/features/settings/CommitSettingsCard.tsx", import.meta.url));
const state = `
import {useSyncExternalStore} from 'react';
const listeners=new Set();
export const s={messages:[],gates:[],lifecycle:[],settings:null,snapshot:null,nav:null,alive:null};
export function update(patch){s.snapshot={...s.snapshot,...patch};listeners.forEach(fn=>fn())}
export function reset(){s.messages=[];s.gates=[];s.lifecycle=[];
 s.settings={mode:'custom',model_id:'selected',parameters:{fast:true},prompt:'Server prompt',prompt_locale:'zh-CN',default_prompt:'Default'};
 update({locale:'zh-CN',models:[{model_hash:'selected',model_id:'a',display_name:'Selected',type:'openai',base_url:'https://model.invalid/a',api_key:'fixture-key-a'},
 {model_hash:'draft',model_id:'d',display_name:'Draft',type:'openai',base_url:'https://model.invalid/d',api_key:'fixture-key-d'},
 {model_hash:'other',model_id:'b',display_name:'Other',type:'openai',base_url:'https://model.invalid/b',api_key:'fixture-key-b'}],plugins:[]});}
export const subscribe=fn=>(listeners.add(fn),()=>listeners.delete(fn));
export const useAppStore=()=>useSyncExternalStore(subscribe,()=>s.snapshot);
export const appStore={getSnapshot:()=>s.snapshot};
export const useI18n=()=>({locale:useAppStore().locale});
export const message=text=>s.messages.push(text);
export const api={commitSettings:async()=>({...s.settings}),setCommitSettings:input=>new Promise((resolve,reject)=>s.gates.push({input,resolve,reject}))};
export function remove(id){if(s.settings.mode==='custom'&&s.settings.model_id===id)s.settings={...s.settings,mode:'direct',model_id:'',parameters:{}};
 update({models:s.snapshot.models.filter(model=>model.model_hash!==id)});}
export function settle(fails){const gate=s.gates.shift();if(!gate)throw Error('No pending PUT');
 if(fails)gate.reject(Error('legal failure'));else{s.settings={...s.settings,...gate.input};gate.resolve({...s.settings})}}
reset();
`;
const ui = `
import React from 'react';
export const Button=({children,onClick,disabled})=><button disabled={disabled} onClick={onClick}>{children}</button>;
export const TitledCard=({children,action})=><section>{action}{children}</section>;
export const Modal=({open,busy,onClose,onSubmit,children})=>open?<div role="dialog"><form onSubmit={e=>{e.preventDefault();onSubmit()}}>{children}<button disabled={busy}>Save prompt</button><button type="button" onClick={onClose}>Cancel prompt</button></form></div>:null;
export const Select=({value,options,disabled,ariaLabel,onChange})=><select aria-label={ariaLabel} value={value} disabled={disabled} onChange={e=>onChange(e.target.value)}>{options.map(o=><option key={o.value} value={o.value}>{o.label}</option>)}</select>;
export const ModelSelect=({value,options,onChange,disabled})=><select aria-label="Model" value={value} disabled={disabled} onChange={e=>onChange(e.target.value)}>{options.map(o=><option key={o.value} value={o.value}>{o.label}</option>)}</select>;
`;
const entry = `
import React,{useEffect,useState} from 'react';
import {createRoot} from 'react-dom/client';
import {KeepAlive,useKeepAliveRef} from 'keepalive-for-react';
import {CommitSettingsCard} from ${JSON.stringify(card)};
import {s,reset,update,remove,settle} from 'activity:state';
globalThis.t=text=>text;
function Probe({run}){useEffect(()=>{s.lifecycle.push('setup:'+run);return()=>s.lifecycle.push('cleanup:'+run)},[run]);return <CommitSettingsCard/>}
function App({run}){const [page,setPage]=useState('settings');const alive=useKeepAliveRef();s.nav=setPage;s.alive=alive;
 return <div data-run={run}><KeepAlive aliveRef={alive} activeCacheKey={page} enableActivity duration={0} max={2}>{page==='settings'?<Probe run={run}/>:<p>Away</p>}</KeepAlive></div>}
const root=createRoot(document.getElementById('app'));
const check=(value,text)=>{if(!value)throw Error(text)};
const wait=async(fn,message)=>{for(let i=0;i<180;i++){if(fn())return;await new Promise(requestAnimationFrame)}throw Error(message||'DOM/effect condition did not settle')};
const button=text=>[...document.querySelectorAll('button')].find(el=>el.textContent===text);
const click=text=>{const el=button(text);check(el&&!el.disabled,'Missing/enabled button '+text);el.click()};
const modelSelect=()=>document.querySelector('select[aria-label="Model"]');
const draft=async(kind,model='draft')=>{click(kind==='prompt'?'提示词设置':'编辑');await wait(()=>kind==='prompt'?document.querySelector('textarea'):modelSelect());
 if(kind==='prompt'){const el=document.querySelector('textarea');Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value').set.call(el,'User draft');el.dispatchEvent(new Event('input',{bubbles:true}))}
 else{const el=modelSelect();el.value=model;el.dispatchEvent(new Event('change',{bubbles:true}))}
 await new Promise(requestAnimationFrame)};
const isDraft=kind=>kind==='prompt'?document.querySelector('textarea')?.value==='User draft':modelSelect()?.value==='draft';
let sequence=0;const fresh=async()=>{reset();sequence++;root.render(<App key={sequence} run={sequence}/>);await wait(()=>document.querySelector('[data-run="'+sequence+'"]')&&button('编辑')&&!button('编辑').disabled)};
const transition=async(change)=>{if(change==='delete')remove('other');else if(change==='locale')update({locale:'en-US'});else{s.nav('away');await wait(()=>s.lifecycle.includes('cleanup:'+sequence))}};
const reveal=async()=>{s.nav('settings');await wait(()=>s.lifecycle.at(-1)==='setup:'+sequence,'Settings not reactivated')};
async function runSuite(){const results=[];const run=async(name,fn)=>{try{await fn();results.push({name,pass:true})}catch(error){results.push({name,pass:false,error:String(error)})}};
for(const change of ['delete','locale','activity'])for(const kind of ['prompt','model']){
 await run(change+' unsaved '+kind,async()=>{await fresh();await draft(kind);await transition(change);if(change==='activity')await reveal();
 await wait(()=>isDraft(kind),'Draft lost');check(!s.gates.length,'Draft unexpectedly saved')});
 for(const fails of [false,true])await run(change+' '+kind+' '+(fails?'failure':'success'),async()=>{await fresh();await draft(kind);click(kind==='prompt'?'Save prompt':'保存');
 await wait(()=>s.gates.length===1);await transition(change);settle(fails);await wait(()=>fails?s.messages.includes('legal failure'):!document.querySelector(kind==='prompt'?'textarea':'select'));
 if(change==='activity')await reveal();await wait(()=>document.querySelector('[data-cache-key="settings"]'));
 if(fails){await wait(()=>isDraft(kind));check(s.messages.includes('legal failure'),'Legal error lost');check(!(kind==='prompt'?document.querySelector('form button'):modelSelect()).disabled,'Busy not released')}
 else{await wait(()=>!document.querySelector(kind==='prompt'?'textarea':'select'));check(!s.messages.includes('legal failure'),'Unexpected failure')}
 });}
for(const kind of ['prompt','model'])for(const fails of [false,true])await run('selected delete hidden '+kind+' '+fails,async()=>{await fresh();await draft(kind,'selected');click(kind==='prompt'?'Save prompt':'保存');await wait(()=>s.gates.length===1);
 const gate=s.gates.shift(),oldResponse={...s.settings,...gate.input};await transition('activity');remove('selected');
 if(fails)gate.reject(Error('obsolete failure'));else gate.resolve(oldResponse);await reveal();
 await wait(()=>button('编辑')&&!button('编辑').disabled&&!document.querySelector('select'));
 check(!document.querySelector('textarea'),'Deleted editor restored');check(!s.messages.length,'Obsolete save notified');check(!document.body.textContent.includes('selected'),'Deleted hash restored')});
for(const kind of ['prompt','model'])for(const fails of [false,true])await run('cache destroy '+kind+' '+fails,async()=>{await fresh();await draft(kind);click(kind==='prompt'?'Save prompt':'保存');await wait(()=>s.gates.length===1);
 s.nav('away');await wait(()=>s.lifecycle.includes('cleanup:'+sequence));await s.alive.current.destroy('settings');settle(fails);await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);check(!s.messages.length,'Destroyed save notified')});
return results;}
window.activityResults=runSuite();
`;
const result = await build({
  configFile: false, logLevel: "silent", define: { "process.env.NODE_ENV": '"production"' },
  plugins: [{
    name: "real-activity-boundaries", enforce: "pre",
    resolveId(id, importer) {
      if (id.startsWith("activity:")) return `\0${id}`;
      if (importer?.includes("/features/settings/CommitSettingsCard.tsx") && id.startsWith(".")) {
        if (id.includes("/api")) return "\0activity:api";
        if (id.includes("appStore")) return "\0activity:state";
        if (id.includes("i18n/store")) return "\0activity:i18n";
        if (id.includes("ui/message")) return "\0activity:message";
        if (id.endsWith(".scss")) return "\0activity:styles";
        if (id.includes("ui/icons")) return "\0activity:icons";
        if (id.includes("modelProvider")) return "\0activity:provider";
        return "\0activity:ui";
      }
    },
    load(id) {
      if (id === "\0activity:entry") return { code: entry, map: null };
      if (id === "\0activity:state") return state;
      if (id === "\0activity:ui") return ui;
      if (id === "\0activity:api") return `export {api} from 'activity:state';export const getDisabledPluginModelIds=()=>new Set();export const pluginText=value=>value;`;
      if (id === "\0activity:i18n") return `export {useI18n} from 'activity:state';`;
      if (id === "\0activity:message") return `import {message} from 'activity:state';export const useMessage=()=>message;`;
      if (id === "\0activity:provider") return `export const modelProviderName=()=>"Provider";`;
      if (id === "\0activity:icons") return `export const claudeIcon=null,flatColorOrganizationIcon=null,openAiIcon=null;`;
      if (id === "\0activity:styles") return `export default {};`;
    },
    transform(code, id) {
      if (id === "\0activity:entry" || id === "\0activity:ui") {
        return import("vite").then(({ transformWithOxc }) => transformWithOxc(code, `${id.slice(1)}.jsx`, { lang: "jsx", jsx: { runtime: "automatic" } }));
      }
    },
  }],
  build: { write: false, minify: false, rollupOptions: { input: "activity:entry", output: { format: "iife" } } },
});
const bundle = result.output.find(item => item.type === "chunk").code;

async function startHarness() {
  const server = createServer((request, response) => {
    if (request.url === "/bundle.js") {
      response.setHeader("Content-Type", "text/javascript");
      response.end(bundle);
    } else {
      response.setHeader("Content-Type", "text/html; charset=utf-8");
      response.end('<!doctype html><div id="app"></div><script src="/bundle.js"></script>');
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, HOST, resolve);
  });
  const { port } = server.address();
  return {
    url: `http://${HOST}:${port}/`,
    close: () => new Promise(resolve => server.close(resolve)),
  };
}

test("activity cache preserves drafts across model deletion, locale switches and deactivation", { timeout: 90_000 }, async (t) => {
  const harness = await startHarness();
  let browser;
  t.after(async () => {
    try { await browser?.close(); } finally { await harness.close(); }
  });
  browser = await chromium.launch({ channel: "chrome", headless: true });
  const page = await browser.newPage();
  await page.goto(harness.url);
  const results = await page.evaluate(() => window.activityResults);
  assert.equal(results.length, 26, `expected 26 activity cases, got ${results.length}`);
  const failures = results.filter(result => !result.pass);
  assert.deepEqual(failures, [], `activity cases failed:\n${JSON.stringify(failures, null, 2)}`);
});
