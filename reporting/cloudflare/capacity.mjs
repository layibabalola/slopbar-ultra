// Account-wide Cloudflare Analytics SQL. No visitor dimensions.
const requests = 'SELECT COUNT(*) AS requests FROM events.workersInvocations WHERE timestamp >= $start';
const rows = 'SELECT SUM(rowsRead) AS reads, SUM(rowsWritten) AS writes FROM events.d1Queries WHERE timestamp >= $start';
export const limits = [
  ['requests','Worker requests',100_000],
  ['writes','D1 rows written',100_000],
  ['reads','D1 rows read',5_000_000],
  ['bytes','Activity database',500_000_000]
];
const valid = n => Number.isFinite(n) && n >= 0;
const format = new Intl.NumberFormat('en-US',{maximumFractionDigits:2});

export async function query(binding,sql,params) {
  if (!binding) return {};
  let timer;
  try {
    const result=await Promise.race([
      binding.query({query:sql,params}),
      new Promise(resolve=>{timer=setTimeout(resolve,3000,null)})
    ]);
    return result?.data?.length===1 ? result.data[0]??{} : {};
  } catch { return {}; }
  finally { clearTimeout(timer); }
}

export async function activityBytes(env,now){
  try{
    const row=await env.DB.prepare('SELECT installations FROM activity WHERE period=? AND starts=?')
      .bind('day',now.toISOString().slice(0,10)).all();
    if(row.success)return row.meta?.size_after;
  }catch{ /* Account metrics remain useful even when D1 refuses queries. */ }
  return null;
}

export async function dailyUsage(env,now) {
  const day=now.toISOString().slice(0,10), start=day+'T00:00:00.000Z';
  const [worker,db]=await Promise.all([query(env.METRICS,requests,{start}),query(env.METRICS,rows,{start})]);
  return {requests:worker.requests,writes:db.writes,reads:db.reads};
}

export async function capacity(env,now,bytes) {
  return renderCapacity({...await dailyUsage(env,now),bytes},now);
}

export function renderCapacity(values,now) {
  let peak=0, missing=0;
  const meters=limits.map(([key,label,limit])=>{
    const value=values[key], storage=key==='bytes';
    if(!valid(value) || (storage && !value)){
      missing++;
      return `<div class="quota missing"><strong>${label}</strong><p>Unavailable</p></div>`;
    }
    const ratio=value*100/limit;
    const level=[100,95,85,70].find(n=>ratio>=n)??0;
    peak=Math.max(peak,level);
    // Truncate to avoid displaying a threshold before it is actually reached.
    const pct=ratio>0 && ratio<0.01?'&lt;0.01':format.format(Math.floor(ratio*100)/100);
    const used=storage ? (value<10000?'&lt;0.01':format.format(value/1e6)) : format.format(value);
    const max=storage?'500 MB':format.format(limit);
    return `<div class="quota level-${level}"><div><strong>${label}</strong><b>${pct}%</b></div>
      <progress aria-label="${label}" max="${limit}" value="${Math.min(limit,value)}"></progress>
      <small>${used} of ${max}</small></div>`;
  }).join('');
  const message={
    0:missing?'Incomplete readings':'Below 70%',
    70:'70% reached · Watch usage',
    85:'85% reached · Check remaining capacity',
    95:'95% reached · Reporting may stop soon',
    100:'Limit reached · Reports may be missed'
  }[peak];
  const stamp=now.toISOString().slice(0,16).replace('T',' ');
  return `<div class="row"><h2 id="capacity-title">Cloudflare Free</h2>
    <strong class="status level-${peak}${missing&&!peak?' missing':''}" role="${peak?'alert':'status'}">${message}</strong></div>
    <div class="quotas">${meters}</div>
    <p class="note">Checked ${stamp} UTC · Account estimates may lag. Daily limits reset at 00:00 UTC. Storage persists.</p>
    <p class="note">Alerts at 70%, 85% and 95% · Updates every 5 minutes while visible.</p>`;
}
