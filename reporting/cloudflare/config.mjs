// Generate private per-account settings locally. Keep IDs out of source control.
// Worker scripts deploy separately so Access never challenges desktop reports.
import { writeFileSync } from 'node:fs';
const [database, issuer, audience] = process.argv.slice(2);
if(!/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(database) ||
    (!!issuer !== !!audience) || (issuer && (!/^https:\/\/[a-z0-9-]+\.cloudflareaccess\.com$/.test(issuer) ||
    !/^[a-f0-9]{64}$/i.test(audience)))) throw Error('Expected D1 UUID and optionally Access issuer and audience');
for (const service of ['public','private']) {
  const config={
    name:service==='public'?'slopbar-ultra-activity':'slopbar-ultra-dashboard',
    main:service+'.mjs',
    compatibility_date:'2026-03-01',
    workers_dev:true,
    preview_urls:false,
    observability:{enabled:false},
    d1_databases:[{binding:'DB',database_name:'slopbar-ultra-activity',database_id:database}]
  };
  if(service==='private') config.analytics={binding:'METRICS'};
  if(service==='private' && issuer) config.vars={ACCESS_ISSUER:issuer, ACCESS_AUD:audience};
  writeFileSync(new URL('wrangler.local.'+service+'.jsonc',import.meta.url),JSON.stringify(config,null,2)+'\n');
}
const monitor={
  name:'slopbar-ultra-capacity',main:'monitor.mjs',compatibility_date:'2026-03-01',
  workers_dev:false,preview_urls:false,observability:{enabled:false},
  triggers:{crons:['* * * * *']},vars:{DATABASE_ID:database},
  analytics:{binding:'METRICS'},
  analytics_engine_datasets:[{binding:'SIGNAL',dataset:'slopbar_capacity'}]
};
writeFileSync(new URL('wrangler.local.monitor.jsonc',import.meta.url),JSON.stringify(monitor,null,2)+'\n');
