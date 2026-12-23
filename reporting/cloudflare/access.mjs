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

// Optional Wrangler-only mode for an owner without an Access application.
// The provisioner generates a full-entropy 32-byte password. Only a verifier
// is deployed. An Access configuration always disables password sign-in.
export function passwordMode(env) {
  return !env.ACCESS_ISSUER && !env.ACCESS_AUD && !env.DASHBOARD_OWNER_EMAIL &&
    /^[a-f0-9]{64}$/.test(env.OWNER_VERIFIER);
}

export async function passwordAccepted(request, env) {
  if (!passwordMode(env) || new URL(request.url).protocol !== 'https:') return false;
  const encoded=request.headers.get('authorization')?.match(/^Basic ([a-z0-9+/]{64,68}={0,2})$/i)?.[1];
  if (!encoded) return false;
  try {
    const value=atob(encoded);
    if (!/^owner:[a-zA-Z0-9_-]{43}$/.test(value)) return false;
    const digest=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(value.slice(6)));
    const expected=Uint8Array.from(env.OWNER_VERIFIER.match(/../g),hex=>parseInt(hex,16));
    return crypto.subtle.timingSafeEqual(digest,expected);
  } catch {
    return false;
  }
}
