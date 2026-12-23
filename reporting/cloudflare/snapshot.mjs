// Convert only a complete, independently verified Sites export. Values are
// validated before generating any SQL. Never mix legacy and native increments.
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

export function snapshot(csv) {
  const lines=csv.replace(/\r\n/g,'\n').replace(/\n$/,'').split('\n');
  if(lines.shift()!=='period,starts,installations') throw Error('Unexpected header');
  const keys=new Set();
  return lines.map(line=>{
    const match=/^(day|week|month),(\d{4}-\d{2}-\d{2}),(0|[1-9]\d*)$/.exec(line);
    if(!match) throw Error('Invalid columns');
    const [,p,d,n]=match;
    const date=new Date(d);
    if(date.toISOString().slice(0,10)!==d || !Number.isSafeInteger(+n) ||
       (p==='week' && date.getUTCDay()!==1) || (p==='month' && date.getUTCDate()!==1) ||
       keys.has(p+d)) throw Error('Unexpected or duplicate period');
    keys.add(p+d);
    return "INSERT INTO sites_history(period,starts,installations) VALUES ('"+p+"','"+d+"',"+n+") "+
      'ON CONFLICT(period,starts) DO UPDATE SET installations=excluded.installations '+
      'WHERE excluded.installations >= sites_history.installations;';
  }).join('\n');
}
if(process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  process.stdout.write(snapshot(readFileSync(process.argv[2],'utf8')));
}
