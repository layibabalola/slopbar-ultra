import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { readFileSync } from 'node:fs';
import { snapshot } from './snapshot.mjs';
import { collect } from '../collector.mjs';

const header='period,starts,installations\r\n';
test('invalid snapshots fail before import',()=>{
  for(const d of ['month,2027-01-02,1','week,2027-01-01,1','day,2027-02-29,1',
    'year,2027-01-01,1','day,2027-01-01,1\nday,2027-01-01,1','day,2027-01-01,-1','day,2027-01-01,1,2']){
    assert.throws(()=>snapshot(header+d));
  }
  assert.equal(snapshot(header),'');
});
test('separate source totals survive native reports, interrupted, stale and repeated imports',async t=>{
  const db=new DatabaseSync(':memory:');
  t.after(()=>db.close());
  const schema=readFileSync(new URL('schema.sql',import.meta.url),'utf8');
  db.exec(schema);
  const d1={
    prepare:sql=>({bind:(...values)=>()=>db.prepare(sql).run(...values)}),
    batch:batch=>batch.forEach(run=>run())
  };
  const response=await collect(new Request('https://example.invalid/v1/active',{
    method:'POST',body:'2027-01-04,1,1',headers:{'content-length':'14','content-type':'application/octet-stream'}
  }),d1,new Date('2027-01-04'));
  assert.equal(response.status,204);
  const csv=header+'day,2027-01-04,8\r\nweek,2027-01-04,7\r\nmonth,2027-01-01,25\r\n';
  const totals=()=>db.prepare('SELECT installations FROM combined_activity ORDER BY period').all().map(x=>x.installations);
  db.exec(snapshot(csv));
  db.exec(schema);
  db.exec(snapshot(csv));
  assert.deepEqual(totals(),[9,26,8]);
  db.exec('BEGIN');
  db.exec(snapshot(csv.replace(',8',',9')));
  db.exec('ROLLBACK');
  assert.deepEqual(totals(),[9,26,8]);
  db.exec(snapshot(csv.replace(',8',',9')));
  db.exec(snapshot(csv));
  assert.deepEqual(totals(),[10,26,8]);
  assert.equal(db.prepare('SELECT SUM(installations) AS n FROM activity').get().n,3);
});
