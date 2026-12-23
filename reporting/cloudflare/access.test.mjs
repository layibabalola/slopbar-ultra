import { test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPair, SignJWT } from 'jose';
import { isOwner } from './access.mjs';

test('Access checks team, dashboard audience, expiration and owner', async () => {
  const env = { ACCESS_ISSUER:'https://example.cloudflareaccess.com',
    ACCESS_AUD:'test-app', DASHBOARD_OWNER_EMAIL:'owner@example.invalid' };
  const { privateKey, publicKey } = await generateKeyPair('RS256');
  const issue = (overrides={}) => new SignJWT({
    email:env.DASHBOARD_OWNER_EMAIL, sub:'test', iss:env.ACCESS_ISSUER, aud:[env.ACCESS_AUD],
    exp:Math.floor(Date.now()/1000)+120, ...overrides
  }).setProtectedHeader({alg:'RS256'}).sign(privateKey);
  const check = async (claims,settings=env) => isOwner(new Request('https://test.invalid/',{
    headers:{'cf-access-jwt-assertion':await issue(claims)}
  }), settings, ()=>publicKey);
  assert.equal(await check({}), true);
  for(const claims of [{email:'other@example.invalid'},{aud:'another-app'},{exp:1},{iss:'https://other.cloudflareaccess.com'}]) {
    assert.equal(await check(claims), false);
  }
  assert.equal(await check({},{}),false);
  assert.equal(await isOwner(new Request('https://test.invalid/'),env),false);
});
