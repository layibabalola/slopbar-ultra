// Standalone, private Google Apps Script. Set the one recipient in the installed copy only.
const RECIPIENT = 'owner@example.invalid';
const SITE = 'https://slopbar-ultra-dashboard.slopbar-ultra.workers.dev';
const DASHBOARD = SITE + '/dashboard';
const NAMES = {requests:'Worker requests', writes:'D1 rows written', reads:'D1 rows read', bytes:'Activity database storage'};
const DAY = 86400000;

function prepareCapacityMail() {
  const props = PropertiesService.getScriptProperties();
  let key = props.getProperty('feedKey');
  if (!key) {
    key = (Utilities.getUuid() + Utilities.getUuid()).replace(/-/g,'').toLowerCase();
    props.setProperty('feedKey', key);
  }
  const digest = Utilities.computeDigest(Utilities.DigestAlgorithm.SHA_256, key);
  console.log('Cloudflare verifier ' + digest.map(b => ('0' + (b & 255).toString(16)).slice(-2)).join(''));
}

function installCapacityMail() {
  withLock_(function(props) {
    readFeed_(props);
    if (!ScriptApp.getProjectTriggers().some(t => t.getHandlerFunction() === 'checkCapacity')) {
      ScriptApp.newTrigger('checkCapacity').timeBased().everyMinutes(5).create();
    }
    console.log('Capacity feed connected. Five-minute schedule active.');
  });
}

function sendCapacitySample() {
  withLock_(function(props) {
    if (props.getProperty('sampleSent')) return;
    const sample = {asOf:new Date().toISOString(), values:[
      {key:'writes',used:87342,limit:100000}, {key:'requests',used:70650,limit:100000}
    ]};
    const result = plan_(sample, {});
    deliver_(result, true);
    props.setProperty('sampleSent', 'yes');
  });
}

function withLock_(run) {
  if (!RECIPIENT || RECIPIENT.endsWith('.invalid') || /[,;\s]/.test(RECIPIENT)) throw Error('Configure a single recipient.');
  const lock = LockService.getScriptLock();
  if (!lock.tryLock(10000)) return;
  try { run(PropertiesService.getScriptProperties()); }
  finally { lock.releaseLock(); }
}

function readFeed_(props) {
  const key = props.getProperty('feedKey');
  if (!key) throw Error('Run prepareCapacityMail first.');
  const response = UrlFetchApp.fetch(SITE + '/capacity-mail', {
    headers:{Authorization:'Bearer ' + key}, followRedirects:false, muteHttpExceptions:true
  });
  if (response.getResponseCode() !== 200) throw Error('Capacity check unavailable. HTTP ' + response.getResponseCode());
  const data = JSON.parse(response.getContentText());
  if (!Number.isFinite(Date.parse(data.asOf)) || Math.abs(Date.now()-Date.parse(data.asOf)) > 300000 ||
      !Array.isArray(data.values) || data.values.length !== 4 ||
      !Object.keys(NAMES).every(k => data.values.some(v => v.key === k))) throw Error('Invalid or stale capacity data.');
  return data;
}

function checkCapacity() {
  withLock_(function(props) {
    const previous = props.getProperty('sentState') || '{}';
    const result = plan_(readFeed_(props), JSON.parse(previous));
    if (result.alerts.length) deliver_(result, false);
    const next = JSON.stringify(result.state);
    if (previous !== next) props.setProperty('sentState', next);
  });
}

// Keep only the highest notified band per resource. Daily counters reset in UTC.
// Missing data cannot reset the cooldown. A storage warning persists across days.
function plan_(data, previous) {
  const state = {}, alerts = [], time = Date.parse(data.asOf);
  for (const item of data.values) {
    const {key,used,limit} = item;
    if (!Object.prototype.hasOwnProperty.call(NAMES,key)) throw Error('Unknown quota');
    const prior = previous[key];
    if (prior && (key==='bytes' || Math.floor(time/DAY)===Math.floor(prior.time/DAY))) state[key] = prior;
    if (used === null) continue;
    if (!Number.isFinite(used) || used<0 || !Number.isSafeInteger(limit) || limit<=0) throw Error('Invalid usage');
    const percent = used*100/limit;
    const band = [95,85,70].find(n => percent>=n);
    if (!band) {
      if (key==='bytes') delete state[key];
      continue;
    }
    if (state[key] && state[key].band>=band && time-state[key].time<DAY) continue;
    state[key] = {band,time};
    alerts.push({key,used,limit,band,percent});
  }
  alerts.sort((a,b)=>b.percent-a.percent);
  return {state,alerts,asOf:data.asOf};
}

function message_(result, sample) {
  const first = result.alerts[0];
  const subject = (sample?'[TEST] ':'')+'SlopBar Ultra · '+first.band+'% alert · '+NAMES[first.key]+
    (result.alerts.length>1?' +'+(result.alerts.length-1):'');
  const intro = sample?'Sample data only. No action needed.':'A Cloudflare Free resource reached an alert threshold.';
  const lines = result.alerts.map(a=>{
    const number = n=>n.toLocaleString('en-US',{maximumFractionDigits:2});
    const amounts = a.key==='bytes'?number(a.used/1e6)+' MB of '+number(a.limit/1e6)+' MB':
      number(a.used)+' of '+number(a.limit);
    const pct = number(Math.floor(a.percent*100)/100)+'%';
    return {name:NAMES[a.key],detail:amounts+' ('+pct+')',band:a.band+'% alert'};
  });
  const note = 'Checked '+new Date(result.asOf).toISOString().slice(0,16).replace('T',' ')+
    ' UTC. Daily account estimates can lag and reset at 00:00 UTC. Storage does not reset.';
  const body = [intro,...lines.map(r=>r.name+' — '+r.detail+' · '+r.band),'Open SlopBar Ultra dashboard '+DASHBOARD,note].join('\n\n');
  const htmlBody = '<div style="max-width:560px;margin:12px auto;font:16px/1.5 Arial,sans-serif;color:#192d2a">'+
    '<b style="color:#086653">SlopBar Ultra</b><h2 style="margin:8px 0">'+(sample?'Test capacity alert':'Cloudflare Free capacity')+'</h2><p>'+intro+'</p>'+
    lines.map(r=>'<div style="background:#f3f7f5;border-left:4px solid #aa4623;margin:12px 0;padding:14px"><b>'+r.name+
      '</b> &nbsp;·&nbsp; '+r.band+'<br><strong style="font-size:21px">'+r.detail+'</strong></div>').join('')+
    '<p style="margin:24px 0"><a style="display:inline-block;padding:12px 18px;background:#086653;color:#fff;text-decoration:none;border-radius:6px" href="'+DASHBOARD+'">Open SlopBar Ultra dashboard</a></p>'+
    '<p style="font-size:13px;color:#546864">'+note+'</p></div>';
  return {subject,body,htmlBody};
}

function deliver_(result,sample) {
  const msg=message_(result,sample);
  MailApp.sendEmail({to:RECIPIENT,name:'SlopBar Ultra',subject:msg.subject,body:msg.body,htmlBody:msg.htmlBody});
}
