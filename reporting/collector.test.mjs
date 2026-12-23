import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { collect, relay } from './collector.mjs';
const date = new Date('2026-12-23T04:00:00Z');
const make = (body,headers={},query='') => new Request('https://counter.invalid/v1/active'+query, {
  method: 'POST', headers: { 'content-length': '14', 'content-type':'application/octet-stream', ...headers }, body,
});
function fixture(t) {
  const db = new DatabaseSync(':memory:');
  t.after(() => db.close());
  db.exec('CREATE TABLE activity(period text NOT NULL, starts text NOT NULL, installations integer NOT NULL, PRIMARY KEY(period,starts))');
  return {
    rows: () => db.prepare('SELECT * FROM activity ORDER BY starts').all(),
    prepare: sql => ({bind: (...args) => () => db.prepare(sql).run(...args)}),
    batch(actions) {
      db.exec('BEGIN');
      try {
        actions.forEach((f,i) => { f(); if (this.interrupt && i===1) throw Error('interrupted'); });
        db.exec('COMMIT');
      } catch (err) { db.exec('ROLLBACK'); throw err; }
    },
  };
}
test('no public reads, malformed or identifying payloads cannot write', async t=>{
  const db=fixture(t);
  for (const req of [new Request('https://counter.invalid/v1/active'),make('2026-12-23,1,1',{},'?a'),
    make('2026-12-23,1,1',{origin:'https://unrelated.invalid'}), make('2026-12-23,1,1',{cookie:'test'}),
    make('2026-12-23,1,1',{'content-length':'1000'}),make('2026-12-23,1,1',{'content-type':'text/plain'}),
    make('2026-12-23,1,1\n'),make('2026-12-21,1,1'),make('2026-12-23,2,1'),make('person@example.invalid')]) {
    assert.ok((await collect(req,db,date)).status>=400);
  }
  assert.deepEqual(db.rows(),[]);
});
test('two profiles today, one returning tomorrow, only three aggregate columns',async t=>{
  const db=fixture(t);
  for(const s of ['2026-12-23,1,1','2026-12-23,1,1','2026-12-24,0,0']){
    assert.equal((await collect(make(s),db,new Date(s.slice(0,10)))).status,204);
  }
  assert.deepEqual(db.rows().map(r=>Object.values(r)),[
    ['month','2026-12-01',2],['week','2026-12-21',2],['day','2026-12-23',2],['day','2026-12-24',1]
  ]);
});
test('failed transactions roll back and complete years survive new and repeated writes',async t=>{
  const db=fixture(t);
  const send=d=>collect(make(d.toISOString().slice(0,10)+',1,1'),db,d);
  await send(date);
  db.interrupt=true;
  assert.equal((await send(new Date('2027-04-04'))).status,503);
  assert.equal(db.rows().length,3);
  db.interrupt=false;
  for(let n=1;n<=800;n++) assert.equal((await send(new Date(+date+n*86400000))).status,204);
  const rows=db.rows();
  assert.equal(rows.filter(r=>r.period==='day').length,801);
  assert.equal(rows.filter(r=>r.period==='week').length,115);
  assert.equal(rows.filter(r=>r.period==='month').length,28);
  const first=rows.filter(r=>r.starts<'2027-01-01');
  assert.equal(first.length,12);
  assert.equal(first.find(r=>r.period==='month').installations,9);
  await send(new Date(+date+800*86400000));
  assert.equal(db.rows().length,rows.length);
  assert.deepEqual(db.rows().filter(r=>r.starts<'2027-01-01'),first);
});

test('legacy posts pass only validated report fields, never identity or duplicate fallback writes',async t=>{
  const db=fixture(t);
  const dest='https://slopbar-ultra-activity.fixture.workers.dev/v1/active';
  let attempts=0;
  const send=async(url,opts)=>{
    attempts++;
    assert.equal(url,dest);
    assert.equal(opts.redirect,'manual');
    assert.deepEqual(Object.keys(opts.headers).sort(),['Content-Type','User-Agent']);
    return collect(make(opts.body),db,date);
  };
  const valid=()=>make('2026-12-23,1,1',{'x-visitor':'synthetic'});
  assert.equal((await relay(valid(),dest,date,send)).status,204);
  assert.equal(db.rows().length,3);
  assert.equal((await relay(make('2026-12-23,1,1',{cookie:'test'}),dest,date,send)).status,400);
  assert.equal((await relay(valid(),'https://example.invalid/',date,send)).status,503);
  assert.equal(attempts,1);
  for(const result of [302,500,null]){
    assert.equal((await relay(valid(),dest,date,async()=>{
      attempts++;
      if(!result)throw Error('timeout');
      return new Response(null,{status:result});
    })).status,503);
  }
  assert.equal(attempts,4);
  assert.ok(db.rows().every(r=>r.installations===1));
});
