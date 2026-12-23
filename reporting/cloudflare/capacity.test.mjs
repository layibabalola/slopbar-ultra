import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
import {renderCapacity,capacity} from './capacity.mjs';
import {dashboard} from './dashboard.mjs';

const now=new Date('2027-01-01T00:04:36Z');
const html=readFileSync(new URL('./dashboard.html',import.meta.url),'utf8');
const baseline={requests:0,writes:0,reads:0,bytes:16384};
const page=(path,env,allowed=true)=>dashboard(new Request('https://example.invalid/dashboard'+path),
  env,html,now,async()=>allowed);

test('each quota alerts inclusively without rounding up early',()=>{
  for(const [key,unit] of Object.entries({requests:1000,writes:1000,reads:50000,bytes:5000000})){
    for(const [pct,previous] of [[70,0],[85,70],[95,85],[100,95]]){
      const render=n=>renderCapacity({...baseline,[key]:n},now);
      assert.match(render(pct*unit-1),new RegExp('status level-'+previous+'"'));
      const at=render(pct*unit);
      assert.match(at,new RegExp('status level-'+pct+'" role="alert"'));
      assert.match(at,new RegExp('<b>'+pct+'%</b>'));
    }
  }
  const high=renderCapacity({...baseline,reads:3500000,writes:85000,requests:100001},now);
  assert.match(high,/Limit reached/);
  assert.match(high,/max="100000" value="100000"/);
});

test('authenticated current-day account queries are independent of chart year, CSV and D1 failure',async()=>{
  const queries=[];
  const env={METRICS:{async query({query,params}){
    queries.push({query,params});
    return {data:[query.includes('d1Queries')?{reads:1,writes:95000}:{requests:75000}]};
  }},DB:{prepare(){return {bind(){return this},async all(){
    return {success:true,results:[],meta:{size_after:25000000}};
  }}}}};
  for(const path of ['', '?capacity=1','?export=csv'])
    assert.equal((await page(path,env,false)).status,403);
  assert.equal((await page('?export=csv',env)).status,200);
  assert.equal(queries.length,0);
  const body=await (await page('?year=2026',env)).text();
  assert.equal(queries.length,2);
  for(const {query,params} of queries){
    assert.match(query,/timestamp >= \$start/);
    assert.equal(params.start,'2027-01-01T00:00:00.000Z');
  }
  assert.match(body,/95% reached/);
  assert.match(body,/25 of 500 MB/);
  assert.doesNotMatch(body,/__CAPACITY__|__STATS__/);
  const fragment=await page('?capacity=1',env);
  assert.equal(fragment.headers.get('cache-control'),'private, no-store');
  assert.doesNotMatch(await fragment.text(),/<script|Active installations/);
  const failed=await page('',{METRICS:env.METRICS});
  assert.equal(failed.status,503);
  assert.match(await failed.text(),/95% reached[\s\S]*const data=null;/);
});

test('unavailable analytics are distinct from zero and never suppress other alerts',async()=>{
  const env={METRICS:{async query({query}){
    if(query.includes('d1Queries'))throw Error('private failure');
    return {data:[{requests:85000}]};
  }}};
  const partial=await capacity(env,now,12345);
  assert.match(partial,/85% reached/);
  assert.equal(partial.match(/Unavailable/g).length,2);
  assert.doesNotMatch(partial,/private failure/);
  const missing=renderCapacity({requests:-1,writes:NaN,reads:'<script>',bytes:null},now);
  assert.equal(missing.match(/Unavailable/g).length,4);
  assert.doesNotMatch(missing,/Below 70%|<script>|<progress/);
  assert.match(renderCapacity(baseline,now),/Below 70%/);
  assert.match(await capacity({},now),/Incomplete readings/);
});

test('capacity refresh pauses when hidden, preserves stale readings and recovers',async()=>{
  const script=html.split('<script>')[1].split('</script>')[0].replace('__STATS__','null');
  let time=0, calls=0, tick, onVisible;
  const nodes={refresh:{},activity:{},metrics:{},stamp:{},readings:{},stale:{hidden:true}};
  const document={hidden:false,getElementById:key=>nodes[key],addEventListener(type,fn){
    if(type==='visibilitychange')onVisible=fn;
  }};
  runInNewContext(script,{
    document,window:{addEventListener(){}},Date:{now:()=>time},AbortSignal,
    setInterval(fn){tick=fn},
    async fetch(path){
      if(path!=='/dashboard?capacity=1')throw Error();
      calls++;
      return {ok:calls!==2,text:async()=>renderCapacity({...baseline,writes:calls===1?85000:95000},now)};
    }
  });
  time=299999;
  await tick();
  document.hidden=true;
  time=300000;
  await tick();
  assert.equal(calls,0);
  document.hidden=false;
  await onVisible();
  await tick();
  assert.equal(calls,1);
  assert.match(nodes.readings.innerHTML,/85% reached/);
  time+=300000;
  await tick();
  assert.equal(nodes.stale.hidden,false);
  assert.match(nodes.readings.innerHTML,/85% reached/);
  time+=300000;
  await tick();
  assert.equal(nodes.stale.hidden,true);
  assert.match(nodes.readings.innerHTML,/95% reached/);
});
