// Shared by the collector and the optional legacy Sites forwarding route. No request logs, IDs or public reads.
export const upsert = 'INSERT INTO activity (period, starts, installations) VALUES (?, ?, 1) ' +
  'ON CONFLICT(period, starts) DO UPDATE SET installations=installations+1';

export async function collect(request, db, now = new Date()) {
  return handle(request, now, async (day, monday, month, body) => {
    const count = (period, start) => db.prepare(upsert).bind(period, start);
    const statements = [count('day', day)];
    if (body[11] === '1') statements.push(count('week', monday));
    if (body[13] === '1') statements.push(count('month', month));
    await db.batch(statements);
  });
}

// Older apps reserve the day locally and will not follow a redirect. Forward
// only the validated report, once, without copying visitor headers or adding a
// second local count on an uncertain response. The destination is deployment
// configuration, never provided by a visitor.
export async function relay(request, destination, now = new Date(), send = fetch) {
  return handle(request, now, async (_day, _monday, _month, body) => {
    if (!/^https:\/\/slopbar-ultra-activity\.[a-z0-9-]+\.workers\.dev\/v1\/active$/.test(destination))
      throw Error('Missing destination');
    const res=await send(destination, {
      method:'POST', redirect:'manual', body,
      headers:{'Content-Type':'application/octet-stream','User-Agent':'SlopBar-Ultra-Relay'},
      signal:AbortSignal.timeout(4000)
    });
    if (res.status !== 204) throw Error('No receipt');
  });
}

async function handle(request, now, write) {
  const reply = status => new Response(null, { status, headers: {'Cache-Control': 'no-store'} });
  if (request.method !== 'POST' || new URL(request.url).pathname !== '/v1/active') return reply(404);
  const h = request.headers;
  if (new URL(request.url).search || h.has('origin') || h.has('authorization') || h.has('cookie')
    || h.get('content-length') !== '14' || h.get('content-type') !== 'application/octet-stream') return reply(400);
  try {
    const day = now.toISOString().slice(0,10);
    const body = await request.text();
    if (body.length !== 14 || !/^\d{4}-\d\d-\d\d,[01],[01]$/.test(body) || body.slice(0,10) !== day) return reply(400);
    const back = n => new Date(now.getTime() - n * 86400000).toISOString().slice(0,10);
    const monday = back((now.getUTCDay() + 6) % 7);
    const month = day.slice(0,7) + '-01';
    if ((monday === day && body[11] !== '1') || (month === day && body[13] !== '1')) return reply(400);
    await write(day, monday, month, body);
    return reply(204);
  } catch { return reply(503); }
}
