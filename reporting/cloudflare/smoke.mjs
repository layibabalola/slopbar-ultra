import { createHash, randomBytes } from 'node:crypto';
import { createRequire } from 'node:module';
// Optional second argument points at the package.json of an isolated Wrangler toolchain.
const { Miniflare, Response: WorkerResponse } = createRequire(process.argv[3] ? resolve(process.argv[3]) : import.meta.url)('miniflare');
import { exportJWK, generateKeyPair, SignJWT } from 'jose';
import { readFileSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';
import assert from 'node:assert/strict';

const path=resolve(process.argv[2]);
const {privateKey,publicKey}=await generateKeyPair('RS256');
const jwk={...await exportJWK(publicKey),kid:'fixture',alg:'RS256'};
const team='https://fixture.cloudflareaccess.com';
const owner='test@example.invalid';
const config=name=>{
  const dir=resolve(path,name);
  const html=readdirSync(dir).find(n=>n.endsWith('.html'));
  return {name,bindings:{ACCESS_ISSUER:team,ACCESS_AUD:'fixture',DASHBOARD_OWNER_EMAIL:owner},
    outboundService:async req=>{
      assert.equal(req.url,team+'/cdn-cgi/access/certs');
      return WorkerResponse.json({keys:[jwk]});
    }, compatibilityDate:'2026-03-01',d1Databases:{DB:'synthetic'},
    modulesRoot:dir, modules:[
      {type:'ESModule',path:resolve(dir,name+'.js')},
      {type:'Text',path:resolve(dir,html)}
    ]};
};
const secret=randomBytes(32).toString('base64url');
const verifier=createHash('sha256').update(secret).digest('hex');
const feedKey=randomBytes(32).toString('hex');
const basic={...config('private'),name:'basic',bindings:{OWNER_VERIFIER:verifier,
  MAIL_FEED_VERIFIER:createHash('sha256').update(feedKey).digest('hex')}};
const mf=new Miniflare({host:'127.0.0.1',workers:[config('public'),config('private'),basic],d1Persist:false});
try{
 const db=await mf.getD1Database('DB','public');
 for(const part of readFileSync('schema.sql','utf8').split(';')){
   if(part.trim())await db.prepare(part.trim()).run();
 }
 const pub=await mf.getWorker('public'),priv=await mf.getWorker('private');
 const origin='https://test.invalid';
 assert.match(await (await pub.fetch(origin+'/')).text(),/indefinitely/);
 for(const route of ['/dashboard','/dashboard?export=csv','/dashboard?capacity=1']){
   assert.equal((await pub.fetch(origin+route)).status,404);
   assert.equal((await priv.fetch(origin+route)).status,403);
 }
 const body=new Date().toISOString().slice(0,10)+',1,1';
 const base=await mf.ready;
 const send=()=>fetch(new URL('/v1/active',base),{method:'POST',headers:{'Content-Type':'application/octet-stream'},body});
 assert.equal((await send()).status,204);
 assert.equal((await send()).status,204);
 const items=await db.prepare('SELECT * FROM combined_activity ORDER BY period').all();
 assert.deepEqual(items.results.map(r=>[r.period,r.installations]),[['day',2],['month',2],['week',2]]);
 const read=async(email,route)=>{
   const token=await new SignJWT({email,sub:'synthetic'}).setIssuer(team).setAudience('fixture')
     .setExpirationTime('2m').setProtectedHeader({alg:'RS256',kid:'fixture'}).sign(privateKey);
   return priv.fetch(origin+route,{headers:{'Cf-Access-Jwt-Assertion':token}});
 };
 assert.equal((await read('other@example.invalid','/dashboard')).status,403);
 const page=await read(owner,'/dashboard');
 assert.equal(page.status,200);
 assert.match(await page.text(),/"total":2/);
 const exportResponse=await read(owner,'/dashboard?export=csv');
 assert.equal(exportResponse.status,200);
 assert.match(await exportResponse.text(),/day,\d{4}-\d\d-\d\d,2/);
 const passwordWorker=await mf.getWorker('basic');
 const feed=origin+'/capacity-mail';
 const bearer=key=>({headers:{Authorization:'Bearer '+key}});
 assert.equal((await pub.fetch(feed,bearer(feedKey))).status,404);
 assert.equal((await priv.fetch(feed,bearer(feedKey))).status,404);
 assert.equal((await passwordWorker.fetch(feed)).status,404);
 assert.equal((await passwordWorker.fetch(feed,bearer('f'.repeat(64)))).status,404);
 assert.equal((await passwordWorker.fetch(feed+'?export=csv',bearer(feedKey))).status,404);
 assert.equal((await passwordWorker.fetch(feed,{...bearer(feedKey),method:'POST'})).status,404);
 assert.equal((await passwordWorker.fetch(origin+'/dashboard',bearer(feedKey))).status,401);
 assert.equal((await passwordWorker.fetch(origin+'/dashboard?export=csv',bearer(feedKey))).status,401);
 const json=await passwordWorker.fetch(feed,bearer(feedKey));
 assert.equal(json.status,200);
 assert.equal(json.headers.get('cache-control'),'private, no-store');
 const data=await json.json();
 assert.deepEqual(Object.keys(data),['asOf','values']);
 assert.deepEqual(data.values.map(v=>v.key),['requests','writes','reads','bytes']);
 assert.ok(data.values[3].used>0);
 assert.equal(data.values[0].used,null);
 assert.doesNotMatch(JSON.stringify(data),/installations|email|verifier/i);
 for (const route of ['/dashboard','/dashboard?export=csv','/dashboard?capacity=1']){
   const auth=value=>({headers:{authorization:'Basic '+btoa('owner:'+value)}});
   const anon=await passwordWorker.fetch(origin+route);
   assert.equal(anon.status,401);
   assert.match(anon.headers.get('www-authenticate'),/Basic/);
   assert.equal((await passwordWorker.fetch(origin+route,auth('X'.repeat(43)))).status,401);
   assert.equal((await priv.fetch(origin+route,auth(secret))).status,403);
   const result=await passwordWorker.fetch(origin+route,auth(secret));
   assert.equal(result.status,200);
   const content=await result.text();
   assert.doesNotMatch(content,/cdn-cgi\/access\/logout/);
   if(!route.includes('csv'))assert.match(content,/of 500 MB/);
 }
 console.log('PASS - Worker bundles, D1, privacy page, two reports, authorized and denied dashboard and CSV reads.');
}finally{await mf.dispose()}
