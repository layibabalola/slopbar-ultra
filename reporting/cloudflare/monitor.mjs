import {dailyUsage,limits,query} from './capacity.mjs';

// Cloudflare Monitors enforce their own rolling window. Compute the UTC-day
// totals first so a rolling request rate cannot be mistaken for a daily quota.
const size="SELECT MAX(databaseSizeBytes) AS bytes FROM states.d1Storage WHERE databaseId = $id AND timestamp >= NOW() - INTERVAL '1' HOUR";

export default {
  async scheduled(event,env) {
    const now=new Date();
    if(now.getTime()-event.scheduledTime>=60000)return;
    const [daily,storage]=await Promise.all([
      dailyUsage(env,now),query(env.METRICS,size,{id:env.DATABASE_ID})
    ]);
    const values={...daily,bytes:storage.bytes};
    const available=limits.flatMap(([key,,limit])=>{
      const used=values[key];
      if(!Number.isFinite(used)||used<0||(key==='bytes'&&!used))return [];
      return [used*100/limit];
    });
    if(!available.length)throw Error('No capacity readings');
    if(new Date().getUTCDate()!==now.getUTCDate())return;
    // MAX is idempotent over duplicate samples. No inbox or account IDs in the dataset.
    env.SIGNAL.writeDataPoint({doubles:[Math.max(...available)]});
  }
};
