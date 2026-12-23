import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
import {createHash,randomUUID} from 'node:crypto';
import {limits} from './capacity.mjs';

function fixture(){
  const store=new Map(),sent=[],triggers=[],logs=[];
  const data={asOf:new Date().toISOString(),values:limits.map(([key,,limit])=>({key,limit,used:1}))};
  const props={getProperty:key=>store.get(key),setProperty:(key,val)=>store.set(key,val)};
  const ctx={console:{log:s=>logs.push(s)},PropertiesService:{getScriptProperties:()=>props},
    Utilities:{getUuid:randomUUID,DigestAlgorithm:{SHA_256:'sha256'},computeDigest:(alg,key)=>[...createHash(alg).update(key).digest()]},
    MailApp:{sendEmail:mail=>sent.push(mail)},
    LockService:{getScriptLock:()=>({tryLock:()=>true,releaseLock(){}})},
    ScriptApp:{getProjectTriggers:()=>triggers,newTrigger:fn=>({timeBased(){return this},
      everyMinutes(n){assert.equal(n,5);return this},create(){triggers.push({getHandlerFunction:()=>fn})}})},
    UrlFetchApp:{fetch(url,options){
      assert.equal(url,'https://slopbar-ultra-dashboard.slopbar-ultra.workers.dev/capacity-mail');
      assert.equal(options.followRedirects,false);
      assert.equal(options.headers.Authorization,'Bearer '+store.get('feedKey'));
      return {getResponseCode:()=>200,getContentText:()=>JSON.stringify(data)};
    }}};
  const src=readFileSync(new URL('CapacityMail.gs',import.meta.url),'utf8');
  runInNewContext(src.replace('owner@example.invalid','fixture@example.test'),ctx);
  ctx.prepareCapacityMail();
  return {ctx,store,sent,logs,triggers,data};
}

test('one feed key, schedule and labeled test, with no inbox access or key logging',()=>{
  const {ctx,store,sent,logs,triggers}=fixture();
  for(let i=0;i<2;i++){ctx.prepareCapacityMail();ctx.installCapacityMail();ctx.sendCapacitySample();}
  assert.equal(triggers.length,1);
  assert.equal(sent.length,1);
  assert.match(sent[0].subject,/^\[TEST\]/);
  assert.match(sent[0].body,/D1 rows written — 87,342 of 100,000 \(87.34%\)/);
  assert.match(sent[0].htmlBody,/href="https:\/\/slopbar-ultra-dashboard.slopbar-ultra.workers.dev\/dashboard"/);
  assert.ok(logs[0].endsWith(createHash('sha256').update(store.get('feedKey')).digest('hex')));
  assert.equal(logs.join('').includes(store.get('feedKey')),false);
  assert.equal(store.has('sentState'),false);
});

test('below, at and above thresholds for every resource, with units, reminders and resets',()=>{
  for(const [key,name,limit] of limits){
    const {ctx,data}=fixture();
    const row=data.values.find(v=>v.key===key);
    let state={};
    for(const band of [70,85,95]){
      row.used=limit*band/100-1;
      assert.equal(ctx.plan_(data,state).alerts.length,0);
      row.used++;
      const alert=ctx.plan_(data,state);
      state=alert.state;
      const msg=ctx.message_(alert,false);
      assert.ok(msg.subject.includes(name));
      assert.ok(msg.body.includes(band+'% alert'));
      if(key==='bytes')assert.ok(msg.body.includes('MB of 500 MB'));
      assert.equal(ctx.plan_(data,state).alerts.length,0);
    }
    data.asOf=new Date(Date.parse(data.asOf)+86400000).toISOString();
    assert.equal(ctx.plan_(data,state).alerts.length,1);
    data.asOf='2027-01-01T23:59:00Z';
    state=ctx.plan_(data,{}).state;
    data.asOf='2027-01-02T00:01:00Z';
    assert.equal(ctx.plan_(data,state).alerts.length,key==='bytes'?0:1);
  }
});

test('batch simultaneous alerts, preserve missing readings and fail closed on bad data or delivery',()=>{
  const {ctx,sent,data,store}=fixture();
  data.values[0].used=70000;data.values[1].used=95100;
  const send=ctx.MailApp.sendEmail;
  ctx.MailApp.sendEmail=()=>{throw Error('interrupted')};
  assert.throws(ctx.checkCapacity,/interrupted/);
  assert.equal(store.has('sentState'),false);
  ctx.MailApp.sendEmail=send;
  ctx.checkCapacity();
  assert.equal(sent.length,1);
  assert.match(sent[0].subject,/95% alert · D1 rows written \+1/);
  assert.match(sent[0].body,/Worker requests/);
  data.values[1].used=null;ctx.checkCapacity();
  data.values[1].used=96000;ctx.checkCapacity();
  assert.equal(sent.length,1);
  data.values[1].used=-1;
  assert.throws(ctx.checkCapacity,/Invalid usage/);
  data.asOf='2000-01-01T00:00:00Z';
  assert.throws(ctx.checkCapacity,/stale/);
  assert.equal(sent.length,1);
});
