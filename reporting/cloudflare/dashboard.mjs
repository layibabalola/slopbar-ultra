import { isOwner, passwordAccepted, passwordMode } from './access.mjs';
import { capacity } from './capacity.mjs';
const launch = '2026-12-23';
const dayMs = 86400000;
const iso = d => new Date(d).toISOString().slice(0, 10);
const start = (p, d) => p === 'month' ? d.slice(0,7) + '-01' :
  p === 'week' ? iso(Date.parse(d) - ((new Date(d).getUTCDay()+6)%7)*dayMs) : d;

function previousYear(p,d) {
  const date=new Date(d);
  if (p==='week') {
    // Thursday identifies the ISO year. Match week numbers, including week 53.
    const y=new Date(+date+3*dayMs).getUTCFullYear();
    const first=y=>Date.parse(start('week',y+'-01-04'));
    const candidate=first(y-1)+(+date-first(y));
    return candidate<first(y) ? iso(candidate) : null;
  }
  const prev=(date.getUTCFullYear()-1)+d.slice(4);
  return iso(Date.parse(prev))===prev ? prev : null;
}

function validate(rows) {
  if(!Array.isArray(rows)) throw Error('No data');
  for(const {period,starts,installations} of rows){
    if(!['day','week','month'].includes(period) || !/^\d{4}-\d\d-\d\d$/.test(starts) ||
       iso(Date.parse(starts))!==starts || start(period,starts)!==starts ||
       !Number.isSafeInteger(installations) || installations<0) throw Error('Invalid total');
  }
}

export function timeline(rows, now, year=null) {
  validate(rows);
  const today=iso(now);
  const totals=new Map(rows.map(r=>[r.period+r.starts,r.installations]));
  const stats={asOf:now.toISOString(),launch,year,latest:{}};
  for(const period of ['day','week','month']){
    const first=start(period,launch), current=start(period,today);
    const point=d=>{
      const next=period==='month'?iso(Date.UTC(+d.slice(0,4),+d.slice(5,7),1)):
        iso(Date.parse(d)+(period==='week'?7:1)*dayMs);
      const prev=previousYear(period,d);
      return {date:d,end:iso(Date.parse(next)-dayMs),total:totals.get(period+d)??0,
        current:d===current,partial:d===first,prev,
        prior:prev && prev>first && d<current ? totals.get(period+prev)??0 : null};
    };
    stats.latest[period]=point(current);
    const points=[];
    // Weeks appear in the year of their Monday. Always compare by ISO week.
    let d=year && year<now.getUTCFullYear()?start(period,year+'-12-31'):current;
    const limit={day:90,week:13,month:12}[period];
    while(d>=first && (year?d.startsWith(year+'-'):points.length<limit)){
      points.push(point(d));
      d=start(period,iso(Date.parse(d)-dayMs));
    }
    stats[period]=points;
  }
  return stats;
}
export async function dashboard(request, env, html, now=new Date(), authorize=isOwner) {
  const headers = {
    'Content-Type':'text/html; charset=utf-8', 'Cache-Control':'private, no-store',
    'X-Robots-Tag':'noindex, nofollow', 'Referrer-Policy':'no-referrer',
    'X-Content-Type-Options':'nosniff', 'X-Frame-Options':'DENY',
    'Content-Security-Policy':"default-src 'none'; connect-src 'self'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
  };
  const reply=(body,status)=>new Response(body,{status,headers});
  const message=(title,body,link,label)=>'<!doctype html><meta charset=utf-8><meta name="viewport" content="width=device-width,initial-scale=1"><title>SlopBar Ultra</title><main style="font:1rem/1.6 system-ui;max-width:28rem;margin:14vh auto;padding:2rem;color:#182923"><strong>SlopBar Ultra</strong><h1>'+title+'</h1><p>'+body+'</p><a style="color:#096c52" target="_top" href="'+link+'">'+label+'</a></main>';
  if (request.method !== 'GET') return reply('Method not allowed',405);
  if (passwordMode(env)) {
    if (!await passwordAccepted(request,env)) {
      headers['WWW-Authenticate']='Basic realm="SlopBar Ultra owner", charset="UTF-8"';
      return reply('Owner sign-in required.',401);
    }
    html=html.replace('<a href="/cdn-cgi/access/logout" target="_top">Sign out</a>',
      '<span>Owner access</span>');
  } else if (!await authorize(request, env)) return reply(message('Owner access only',
    'Sign in through Cloudflare Access with the account that owns this dashboard.',
    '/cdn-cgi/access/logout','Switch account'),403);
  const url=new URL(request.url);
  const exportCsv=url.searchParams.get('export')==='csv';
  if(!exportCsv && url.searchParams.get('capacity')==='1'){
    let bytes;
    try {
      const row=await env.DB.prepare('SELECT installations FROM activity WHERE period=? AND starts=?')
        .bind('day',iso(now)).all();
      if(row.success) bytes=row.meta?.size_after;
    } catch { /* Account metrics remain useful even when D1 refuses queries. */ }
    return reply(await capacity(env,now,bytes),200);
  }
  try {
    const sql='SELECT period, starts, installations FROM combined_activity';
    if(exportCsv){
      const {success,results}=await env.DB.prepare(sql+' ORDER BY period, starts').all();
      if(!success) throw Error('Export failed');
      validate(results);
      const csv=['period,starts,installations',...results.map(r=>[r.period,r.starts,r.installations].join(','))].join('\r\n')+'\r\n';
      headers['Content-Type']='text/csv; charset=utf-8';
      headers['Content-Disposition']='attachment; filename="slopbar-activity-'+iso(now)+'.csv"';
      return reply(csv,200);
    }
    const requested=url.searchParams.get('year');
    const year=requested===null?null:Number(requested);
    if(requested!==null && (!/^\d{4}$/.test(requested)||year<Number(launch.slice(0,4))||year>now.getUTCFullYear()))
      return reply('Year unavailable',400);
    const y=year??now.getUTCFullYear();
    // Two earlier years cover rolling windows, their comparisons and ISO crossovers.
    const {success,results,meta}=await env.DB.prepare(sql+' WHERE (starts BETWEEN ? AND ?) OR starts >= ?')
      .bind((y-2)+'-01-01',y+'-12-31',iso(+now-31*dayMs)).all();
    if(!success) throw Error('Read failed');
    const summary=timeline(results,now,year);
    if(!summary.day.length) throw Error('No coverage');
    html=html.replace('__CAPACITY__',await capacity(env,now,meta?.size_after));
    return reply(html.replace('__STATS__',JSON.stringify(summary).replaceAll('<','\\u003c')),200);
  } catch {
    if(!exportCsv) return reply(html.replace('__CAPACITY__',await capacity(env,now)).replace('__STATS__','null'),503);
    return reply(message('Activity unavailable','The counter could not be read. No totals are shown.','/dashboard','Try again'),503);
  }
}
