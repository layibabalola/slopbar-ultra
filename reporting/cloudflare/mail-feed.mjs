import {dailyUsage,limits,activityBytes} from './capacity.mjs';

// Only the standalone Apps Script knows the random key. The verifier cannot
// authorize dashboard or CSV requests. Never forward client input to SQL.
export async function mailFeed(request,env,now=new Date()){
  const headers={'Cache-Control':'private, no-store','X-Robots-Tag':'noindex, nofollow'};
  const url=new URL(request.url);
  const key=request.headers.get('authorization')?.match(/^Bearer ([0-9a-f]{64})$/)?.[1];
  const denied=()=>new Response(null,{status:404,headers});
  if(request.method!=='GET'||url.protocol!=='https:'||url.search||!key||
    !/^[0-9a-f]{64}$/.test(env.MAIL_FEED_VERIFIER)) return denied();
  const expected=Uint8Array.from(env.MAIL_FEED_VERIFIER.match(/../g),v=>parseInt(v,16));
  const digest=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(key));
  if(!crypto.subtle.timingSafeEqual(digest,expected))return denied();
  const [daily,bytes]=await Promise.all([dailyUsage(env,now),activityBytes(env,now)]);
  const readings={...daily,bytes};
  const values=limits.map(([key,,limit])=>{
    const value=readings[key];
    return {key,limit,used:Number.isFinite(value)&&value>=0&&(key!=='bytes'||value>0)?value:null};
  });
  if(!values.some(v=>v.used!==null))return new Response(null,{status:503,headers});
  return Response.json({asOf:now.toISOString(),values},{headers});
}
