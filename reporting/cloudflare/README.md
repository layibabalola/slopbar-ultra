# Direct Cloudflare Free hosting

This is the deployment source for the [migration plan](../MIGRATION.md). The [public collector](https://slopbar-ultra-activity.slopbar-ultra.workers.dev) and [owner dashboard](https://slopbar-ultra-dashboard.slopbar-ultra.workers.dev/dashboard) share one database. The Sites service remains a compatibility path for older clients. Recheck the selected account and its Workers plan. The free tier has daily request and database limits. Do not enable a paid subscription, change nameservers or overwrite an existing service as part of initial setup.

## Boundaries

- The public Worker serves the privacy notice at `/` and the existing write-only `POST /v1/active` contract. It never serves dashboard files or exports.
- The separate dashboard Worker serves `/`, `/dashboard` and the CSV query. Disable preview URLs. The dashboard denies all reads until an owner authentication method is configured. Choose a single method below.
- D1 database `slopbar-ultra-activity` separates native counts in `activity` from the latest verified legacy snapshot in `sites_history`. The read-only view `combined_activity` totals matching periods. Store only the three aggregate fields. Preserve indefinitely under the [retention policy](../README.md). Review before reaching 80% of capacity. No application request logs or raw report archive. Check independent provider log and backup policies before activation.

## Free plan capacity

The dashboard and scheduled Worker use the Analytics SQL binding. The dashboard reads the current UTC day's account-wide Worker invocation count and D1 row reads and writes. Cloudflare can sample or delay these estimates. D1 query metadata supplies the current activity database size. The four budgets are 100,000 Worker requests, 5 million rows read, 100,000 rows written and 500 MB for this database. Review the [Workers limits](https://developers.cloudflare.com/workers/platform/limits/), [D1 pricing](https://developers.cloudflare.com/d1/platform/pricing/) and [database size limit](https://developers.cloudflare.com/d1/platform/limits/) when maintaining these values.

On load and every five minutes while visible, the dashboard displays the highest threshold reached by any available reading. At 70% review usage, at 85% check remaining capacity, and at 95% expect possible reporting gaps. At 100% check Cloudflare for service errors. Daily quotas reset at midnight UTC. Storage does not reset. Only the owner can approve disposal of history or a plan change.

Each refresh uses one authenticated Worker request, two aggregate analytics queries and one indexed activity lookup. Readings live only in the current no-store response and page, replaced on refresh and discarded when closed. No capacity table, logs or historical snapshots are created. Missing data shows as unavailable. A failed refresh flags the last reading as stale. If D1 stops responding, account readings remain available while the Worker can serve requests.

## Capacity email monitors

The separate scheduled Worker `slopbar-ultra-capacity` has no public route, app credentials, D1 write binding or email address. Use the generated `wrangler.local.monitor.jsonc` with Wrangler deploy. Every minute it reads UTC daily usage and the activity database's largest observed size during the last hour. It writes only the highest available percentage to `events.analyticsEngine.slopbar_capacity` in double1. Missing values are skipped. If all sources fail the job fails without writing. Delivery can be delayed or missed if Cloudflare samples late, a quota is exhausted, or the monitor stops. No paid fallback.

Cloudflare Alerts owns the recipient and three thresholds. Use a five-minute evaluation and averaging interval, >= 70, >= 85 and >= 95, with a 24h repeat interval. Each band monitors the maximum across resources, so simultaneous crossings may trigger multiple emails. Verify with a test notification, never fake production usage. Keep the address in Alerts only. Substitute the account ID locally and let Monitors supply the time window. The sampled dataset requires APPROX_MAX.

```sql
SELECT APPROX_MAX(double1) AS value
FROM events.analyticsEngine.slopbar_capacity
WHERE accountTag = '<ACCOUNT_TAG>'
```

Retention belongs to the SlopBar owner. One double per minute (1,440/day plus any duplicate executions), no local spool or retry log. Analytics Engine automatically expires samples after [three months](https://developers.cloudflare.com/analytics/analytics-engine/limits/), about 133,000 normal samples or 1.1 MB of numeric payload. Check oldest timestamp and daily sample count in Analytics SQL. Review any sustained excess over 1,500/day and stop the schedule if unbounded. No custom deletion or archive. Test missing data, interrupted writes and repeats with disposable bindings before activation. Keep the three named monitor definitions while active. Cloudflare manages delivery history and the owner manages received mail. To retire, obtain owner approval, verify the exact monitors and cron, disable those only, verify the last sample stops advancing and check expiry after three months. Preserve the installed activity history separately.

## Optional detailed email via Google Apps Script

Keep Cloudflare's three existing monitors active until the owner confirms the new sample and authorizes retiring the old delivery path. Both systems may email during overlap. The private Worker also provides a read-only, no-store `/capacity-mail` feed. It accepts a separate random key from the owner's standalone private script and returns only the four quota values, limits and measurement time. It never returns activity totals. Without a configured verifier it returns 404. Capacity figures are estimates. Storage comes from the same D1 metadata as dashboard refreshes.

1. Test with `npm test` and the bundle smoke workflow before deploying the private Worker. Preserve OWNER_VERIFIER and verify dashboard and CSV access.
2. In a new private Google Apps Script project copy [CapacityMail.gs](CapacityMail.gs) and set the single recipient in that private copy. Only the intended owner should have editor access. Authorize sending mail, making outbound HTTPS requests and managing the script's trigger. No inbox or Drive access is required.
3. Run prepareCapacityMail. Install only its SHA-256 verifier as the private Worker's MAIL_FEED_VERIFIER secret via Wrangler secret input. The original key stays in Script Properties. Never log or paste the key. To revoke access remove the verifier. For rotation, prepare an independent replacement, validate it and retire the old trigger with owner authorization.
4. Run installCapacityMail to validate the feed and register one five-minute trigger. Run sendCapacitySample once with permission. It uses synthetic readings and does not affect the live cooldown. Check the owner received the sample before changing legacy delivery. Check the first scheduled execution for success.

The owner script makes up to 288 regular checks per day. Each uses one Worker request, two aggregate queries and an indexed D1 lookup. It groups simultaneous crossings in one message, sends the highest newly reached band per resource and repeats after 24 hours if still active. Daily quotas rearm at midnight UTC. A missing reading cannot clear an existing warning. Checks are locked, with no queue. A failed send may retry at the next check. Interruption after mail acceptance but before checkpointing can cause a duplicate.

Retention belongs to the owner. Keep the private project, recipient and one trigger while enabled. Script Properties holds only feedKey, sampleSent and sentState (at most four current resource checkpoints, under 2 KiB total). Successful checks replace state in place and expire prior UTC days for daily resources. Storage clears below 70%. No local history or retry files. Verify one trigger and bounded property count on setup and maintenance. Google manages script execution history. Sent and received messages follow the owner's Gmail retention. On retirement obtain owner approval, identify the exact script and trigger, stop it, revoke the verifier, confirm the feed denies access and remove only the approved project and properties. Do not delete owner email or activity history.

## Owner sign-in

**Wrangler-only deployment.** The owner signs in over HTTPS with the username `owner` and a generated 256-bit random password. The Windows helper `Show-DashboardPassword.ps1 -Create` creates one DPAPI-encrypted file under `%LOCALAPPDATA%/SlopBarUltraOwner/dashboard.dpapi` for the current user and refuses to replace an existing file. Running the same helper without arguments reveals the password on request in a local dialog for up to 60 seconds. Use the Start menu shortcut on the enrolled computer. Close the private browser session after use on a shared machine. The browser may cache HTTP authentication.

Provision only the lowercase SHA-256 hex digest of the 43-character unpadded base64url password as the private Worker's `OWNER_VERIFIER` via Wrangler secret input. No plaintext password in configuration, arguments, source files or logs. Keep this method limited to the helper's high-entropy generated value. A human-chosen password would require a different storage scheme. Keep the encrypted file under 4 KiB and the single helper and shortcut under 32 KiB until owner-approved replacement or retirement. Confirm the replacement sign-in works and revoke the previous verifier before discarding old material.

**Optional Cloudflare Access deployment.** Remove the password verifier when changing to this mode. Set a policy for the owner only on the private Worker. Configure the team origin, application audience and owner email. The Worker [validates the Access assertion](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/) and rejects unsigned identities. Access configuration disables password authentication.

## Local checks

Use Node 24 or later, npm and Wrangler 4.145.0 or later for the [Analytics SQL binding](https://developers.cloudflare.com/workers/runtime-apis/bindings/analytics-sql/). Run in this directory. Keep generated configuration, bundles and smoke fixtures outside Git. For the smoke step, provide the path to a separate package.json beside node_modules with Miniflare 4 installed. Tested with Wrangler 4.177.0 and Miniflare 4.20260515.0. Use a clean test checkout so the placeholder cannot overwrite deployed settings.

```text
npm ci --ignore-scripts
npm test
node config.mjs 00000000-0000-4000-8000-000000000000
wrangler deploy --dry-run --config wrangler.local.public.jsonc --outdir <scratch>/public
wrangler deploy --dry-run --config wrangler.local.private.jsonc --outdir <scratch>/private
node smoke.mjs <scratch> <toolchain-package.json>
```

The smoke test uses an ephemeral local D1 database and synthetic access identities. It submits reports over loopback HTTP so the runtime receives the same fixed-size request as the desktop client. Internal service dispatch can change body framing. Keep the collector's length check intact.

## Deployment order

1. Authenticate with Wrangler's interactive sign-in. Verify account and user with `wrangler whoami`. Check existing databases, Worker names, the account's workers.dev subdomain and plan before provisioning. Use explicit account selection for multiple memberships. Inspect existing resources before any retry.
2. Create a dedicated D1 database with `wrangler d1 create slopbar-ultra-activity`. Run `node config.mjs <database-uuid>` to create ignored local bindings. Verify the database UUID, then apply `wrangler d1 execute DB --remote --config wrangler.local.public.jsonc --file schema.sql`. Inspect both tables and the view. Both Workers share this binding.
3. Deploy the locked dashboard using `wrangler deploy --config wrangler.local.private.jsonc`. Use the chosen sign-in method above. For Access only, enable the owner policy, set `DASHBOARD_OWNER_EMAIL` through Wrangler, run `node config.mjs <database-uuid> <https-team-origin> <access-audience>` and redeploy. Verify owner reads and CSV, denied unsigned requests, and denied invalid credentials.
4. Deploy the public Worker with `wrangler deploy --config wrangler.local.public.jsonc`. Verify the privacy notice, denied reads and rejected invalid writes. Use staging for successful synthetic posts. Avoid adding artificial counts to production.
5. Follow the migration plan for snapshots. `node snapshot.mjs <verified-csv>` writes import SQL to standard output. Direct this to a private file outside the repository. Inspect every key and compare against the last snapshot before running. Reject regressions and missing keys. The generated upserts never decrease or add twice. A partial run can be completed by replaying the same verified snapshot after reconciliation. Check every row in both source tables and the combined view. A header-only export generates no statements. Keep the two latest snapshots and final evidence per the plan.
6. Before release, change the client to the verified HTTPS endpoint, preserve local exclusions and opt-outs, and verify that [workers.dev](https://developers.cloudflare.com/workers/configuration/routing/workers-dev/) accepts the desktop request with its existing header policy. Test the release path and update the privacy disclosures. The client ignores redirects. Publish a signed desktop release only after authorization. During overlap, configure the legacy Sites handler to call the tested relay from ../collector.mjs with the verified Worker URL. Only validated reports go to the new endpoint. No local increment, redirect, copied visitor headers or retries. Check the final legacy snapshot after requests in flight finish, import it separately, and preserve the original service until the owner approves retirement. Until the relay is enabled the old database remains an independent count source.

The dashboard configuration generator writes three deployment-local JSONC files and replaces them on each run. Keep them while maintaining this environment, under 8 KiB total, and remove only after verifying their replacement or authorized retirement. Keep scratch bundles and test logs below 120 MiB. Review after 90 days, verify the source commit and evidence, and remove only approved, inactive, reproducible files. Preserve rollback assets and owned data.
