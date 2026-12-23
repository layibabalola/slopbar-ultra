import { createRemoteJWKSet, jwtVerify } from 'jose';

let issuer, keys;
function signingKeys(team) {
  if (issuer !== team) {
    keys = createRemoteJWKSet(new URL('/cdn-cgi/access/certs', team));
    issuer = team;
  }
  return keys;
}

// Never trust identity headers offered directly by a visitor. Only the signed
// Access assertion for this dashboard and the configured owner may read D1.
export async function isOwner(request, env, resolveKeys = signingKeys) {
  const token = request.headers.get('cf-access-jwt-assertion');
  const { ACCESS_ISSUER: team, ACCESS_AUD: audience, DASHBOARD_OWNER_EMAIL: owner } = env;
  if (!token || !audience || !owner?.trim() ||
      !/^https:\/\/[a-z0-9-]+\.cloudflareaccess\.com$/.test(team)) return false;
  try {
    const { payload } = await jwtVerify(token, resolveKeys(team), {
      issuer: team, audience, algorithms: ['RS256'],
      requiredClaims:['exp','sub','email']
    });
    return Boolean(payload.sub && typeof payload.email==='string' &&
      payload.email.toLowerCase() === owner.trim().toLowerCase());
  } catch {
    return false;
  }
}
