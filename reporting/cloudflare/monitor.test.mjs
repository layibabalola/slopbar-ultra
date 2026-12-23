import test from 'node:test';
import assert from 'node:assert/strict';
import monitor from './monitor.mjs';

function fixture(values={}){
  const points=[],queries=[];
  const env={DATABASE_ID:'fixture',METRICS:{async query({query,params}){
    queries.push({query,params});
    if(query.includes('d1Storage'))return {data:[{bytes:values.bytes}]};
    if(query.includes('workersInvocations'))return {data:[{requests:values.requests}]};
    if(values.fail)throw Error('unavailable');
    return {data:[{writes:values.writes,reads:values.reads}]};
  }},SIGNAL:{writeDataPoint(point){points.push(point)}}};
  return {run:(age=0)=>monitor.scheduled({scheduledTime:Date.now()-age},env),queries,points,env};
}

test('schedule publishes only the peak percent across the four dashboard budgets',async()=>{
  for(const [key,unit] of Object.entries({requests:1000,writes:1000,reads:50000,bytes:5000000})){
    for(const level of [70,85,95,100]){
      const f=fixture({requests:42,bytes:16384,[key]:level*unit});
      await f.run();
      assert.deepEqual(f.points,[{doubles:[level]}]);
      assert.equal(f.queries.length,3);
      for(const q of f.queries){
        if(q.query.includes('d1Storage'))assert.deepEqual(q.params,{id:'fixture'});
        else assert.equal(q.params.start,new Date().toISOString().slice(0,10)+'T00:00:00.000Z');
      }
    }
  }
});

test('missed, repeated, partial and interrupted checks never fabricate usage or queue alerts',async()=>{
  const f=fixture({requests:85000,bytes:0,fail:true});
  await f.run(61000);
  assert.equal(f.queries.length,0);
  await f.run();
  await f.run();
  assert.equal(Math.max(...f.points.map(p=>p.doubles[0])),85);
  const missing=fixture({bytes:0,requests:-10,fail:true});
  await assert.rejects(missing.run(),/No capacity/);
  assert.equal(missing.points.length,0);
  f.env.SIGNAL.writeDataPoint=()=>{throw Error('interrupted')};
  await assert.rejects(f.run(),/interrupted/);
  assert.equal(f.points.length,2);
  assert.equal(monitor.fetch,undefined);
});
