// Same module shipped in the Sites Worker. No request logs, IDs or public reads.
export const upsert = 'INSERT INTO activity (period, starts, installations) VALUES (?, ?, 1) ' +
  'ON CONFLICT(period, starts) DO UPDATE SET installations=installations+1';
export const trim = 'DELETE FROM activity WHERE starts < ?';

export async function collect(request, db, now = new Date()) {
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
    const count = (period, start) => db.prepare(upsert).bind(period, start);
    const statements = [db.prepare(trim).bind(back(89)), count('day', day)];
    if (body[11] === '1') statements.push(count('week', monday));
    if (body[13] === '1') statements.push(count('month', month));
    await db.batch(statements);
    return reply(204);
  } catch { return reply(503); }
}
