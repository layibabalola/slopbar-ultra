import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dashboard as render, timeline } from './dashboard.mjs';
const now=new Date('2027-01-01T03:20:00Z');
const html=readFileSync(new URL('dashboard.html',import.meta.url),'utf8');
const request=(email,id='test',method='GET')=>new Request('https://example.invalid/dashboard',{method,headers:{
  'x-fixture-id':id,'x-fixture-email':email
}});
const authorize=(req,env)=>Boolean(req.headers.get('x-fixture-id') &&
  req.headers.get('x-fixture-email')?.toLowerCase()===env.DASHBOARD_OWNER_EMAIL);
const dashboard=(req,env,html,now)=>render(req,env,html,now,authorize);
const owner='person@example.invalid';
const row=(period,starts,installations)=>({period,starts,installations});
const sample=[row('day','2027-01-01',12),row('week','2026-12-28',89),row('month','2027-01-01',12),row('month','2026-12-01',318)];
const db=(results)=>({prepare(){return {bind(){return this},all:async()=>({success:true,results})}}});
test('require sign-in, ownership and configured owner before reading',async()=>{
 let reads=0;
 const env={DASHBOARD_OWNER_EMAIL:owner,get DB(){reads++;return db(sample)}};
 for(const [visitor,status] of [[request(''),403],[request(owner,''),403],[request('other@example.invalid'),403],[request(owner,'test','POST'),405]]){
   const res=await dashboard(visitor,env,html,now);
   assert.equal(res.status,status);
   assert.match(res.headers.get('cache-control'),/no-store/);
   assert.doesNotMatch(await res.text(),/318|__STATS__|person@example/);
 }
 assert.equal((await dashboard(request(owner),{},html,now)).status,403);
 assert.equal((await render(request(owner),env,html,now)).status,403);
 assert.equal(reads,0);
});
test('owner receives dashboard with calendar totals and private cache policy',async()=>{
 const res=await dashboard(request(owner.toUpperCase()),{DASHBOARD_OWNER_EMAIL:owner,DB:db(sample)},html,now);
 assert.equal(res.status,200);
 assert.equal(res.headers.get('cache-control'),'private, no-store');
 const body=await res.text();
 assert.doesNotMatch(body,/__STATS__|person@example/);
 assert.match(body,/"total":318/);
 new Function(body.split('<script>')[1].split('</script>')[0]);
});
test('missing database or invalid values never appear as zero',async()=>{
 for(const DB of [null,db([row('day','2027-01-01',-1)]),db(null)])
  assert.equal((await dashboard(request(owner),{DASHBOARD_OWNER_EMAIL:owner,DB},html,now)).status,503);
});
test('independent periods, missing days, Monday and launch coverage',()=>{
 const s=timeline(sample,now);
 assert.deepEqual(s.day.map(x=>x.total),[12,0,0,0,0,0,0,0,0,0]);
 assert.deepEqual(s.week.map(x=>x.total),[89,0]);
 assert.deepEqual(s.month.map(x=>x.total),[12,318]);
 assert.equal(s.week[0].date,'2026-12-28');
 assert.equal(s.week[0].end,'2027-01-03');
 for(const period of [s.day,s.week,s.month]){
   assert.equal(period[0].current,true);assert.equal(period.at(-1).partial,true);
 }
});
test('old years remain selectable while the recent chart stays bounded',()=>{
 const old=timeline(sample,new Date('2034-02-01'),2027);
 assert.equal(old.day.length,365);
 assert.equal(old.day.at(-1).total,12);
 assert.equal(old.latest.day.total,0);
 assert.equal(old.month.length,12);
 assert.equal(old.month[0].prior,null);
 assert.equal(old.week.at(-1).date,'2027-01-04');
 const recent=timeline(sample,new Date('2034-02-01'));
 assert.deepEqual([recent.day.length,recent.week.length,recent.month.length],[90,13,12]);
});
test('calendar comparisons exclude leap day, incomplete periods and unmatched ISO week 53',()=>{
 const data=timeline([...sample,row('day','2027-03-01',7),row('week','2027-01-04',41)],new Date('2029-01-03'),2028);
 assert.equal(data.day.length,366);
 assert.equal(data.day.find(d=>d.date==='2028-02-29').prior,null);
 assert.equal(data.day.find(d=>d.date==='2028-03-01').prior,7);
 assert.equal(data.month.at(-1).prior,12);
 assert.equal(data.month[0].prior,0);
 assert.equal(data.week.at(-1).prior,41);
 assert.equal(data.latest.day.prior,null);
 const weeks=timeline([],new Date('2033-01-10'),2032).week;
 assert.equal(weeks[0].date,'2032-12-27');
 assert.equal(weeks[0].prev,null);
 const next=timeline([],new Date('2033-01-12')).week;
 assert.equal(next[1].prev,'2031-12-29');
});
test('CSV requires owner, includes all years, and rejects malformed rows',async()=>{
 const values=Array.from({length:800},(_,i)=>row('day',new Date(+now+86400000*i).toISOString().slice(0,10),i+1));
 const env={DASHBOARD_OWNER_EMAIL:owner,DB:db(values)};
 const exportReq=email=>new Request('https://example.invalid/dashboard?export=csv',{headers:request(email).headers});
 assert.equal((await dashboard(exportReq(''),env,html,now)).status,403);
 assert.equal((await dashboard(exportReq('other@example.invalid'),env,html,now)).status,403);
 const csv=await dashboard(exportReq(owner),env,html,now);
 assert.match(csv.headers.get('content-type'),/text\/csv/);
 assert.match(csv.headers.get('cache-control'),/no-store/);
 const lines=(await csv.text()).trim().split('\r\n');
 assert.equal(lines.length,801);
 assert.equal(lines[1],'day,2027-01-01,1');
 assert.match(lines.at(-1),/,800$/);
 env.DB=db([row('day','invalid',3)]);
 assert.equal((await dashboard(exportReq(owner),env,html,now)).status,503);
});
test('year parameter is bounded and does not change current totals',async()=>{
 const get=year=>dashboard(new Request('https://example.invalid/dashboard?year='+year,{headers:request(owner).headers}),
  {DASHBOARD_OWNER_EMAIL:owner,DB:db(sample)},html,now);
 for(const year of ['1990','2035','NaN','2027x'])assert.equal((await get(year)).status,400);
 const body=await (await get('2026')).text();
 const data=JSON.parse(body.split('const data=')[1].split(';')[0]);
 assert.equal(data.latest.day.total,12);
 assert.equal(data.year,2026);
 assert.equal(data.day.length,9);
});
