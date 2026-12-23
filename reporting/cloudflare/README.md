# Direct Cloudflare Free hosting

This is the deployment source for the [migration plan](../MIGRATION.md). The existing Sites service remains live until cutover. Recheck the selected account and its Workers plan. The free tier has daily request and database limits. Do not enable a paid subscription, change nameservers or overwrite an existing service as part of initial setup.

## Boundaries

- The public Worker serves the privacy notice at `/` and the existing write-only `POST /v1/active` contract. It never serves dashboard files or exports.
- The separate dashboard Worker serves `/`, `/dashboard` and the CSV query. Enable [Cloudflare Access on the production Worker](https://developers.cloudflare.com/changelog/post/2025-10-03-one-click-access-for-workers/) for the owner only. Disable preview URLs. Use the Access team URL and this application's audience tag. The Worker [verifies the signed identity](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/) and matches the owner email before reading D1. Missing configuration denies access. Keep the email in a Worker secret.
- D1 database `slopbar-ultra-activity` separates native counts in `activity` from the latest verified legacy snapshot in `sites_history`. The read-only view `combined_activity` totals matching periods. Store only the three aggregate fields. Preserve indefinitely under the [retention policy](../README.md). Review before reaching 80% of capacity. No application request logs or raw report archive. Check independent provider log and backup policies before activation.

## Local checks

Use Node 24 or later, npm and a separate Wrangler installation. Run in this directory. Keep generated configuration, bundles and smoke fixtures outside Git. For the smoke step, provide the path to a package.json beside node_modules with Miniflare 4 installed. Tested with Wrangler 4.92.0 and Miniflare 4.20260515.0. Use a clean test checkout so the placeholder cannot overwrite deployed settings.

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
3. Deploy the locked dashboard using `wrangler deploy --config wrangler.local.private.jsonc`. Enable Access only on this Worker for the owner. Use the dashboard or the supported interactive secret prompt to set `DASHBOARD_OWNER_EMAIL`. Run `node config.mjs <database-uuid> <https-team-origin> <access-audience>` and redeploy the private Worker. Verify owner reads, CSV and signed-out denial. Never grant reads based on an unsigned email header.
4. Deploy the public Worker with `wrangler deploy --config wrangler.local.public.jsonc`. Verify the privacy notice, denied reads and rejected invalid writes. Use staging for successful synthetic posts. Avoid adding artificial counts to production.
5. Follow the migration plan for snapshots. `node snapshot.mjs <verified-csv>` writes import SQL to standard output. Direct this to a private file outside the repository. Inspect every key and compare against the last snapshot before running. Reject regressions and missing keys. The generated upserts never decrease or add twice. A partial run can be completed by replaying the same verified snapshot after reconciliation. Check every row in both source tables and the combined view. A header-only export generates no statements. Keep the two latest snapshots and final evidence per the plan.
6. Before release, change the client to the verified HTTPS endpoint, preserve local exclusions and opt-outs, and use a fixed descriptive User-Agent without version or identifiers for [workers.dev](https://developers.cloudflare.com/workers/configuration/routing/workers-dev/). Test the release path and update the privacy disclosures. The client ignores redirects. Publish a signed desktop release only after authorization. During overlap refresh the legacy snapshot and show its age with migration evidence. Keep the original service available until the owner approves retirement.

The dashboard configuration generator writes two deployment-local JSONC files and replaces them on each run. Keep them while maintaining this environment, under 8 KiB total, and remove only after verifying their replacement or authorized retirement. Keep scratch bundles and test logs below 120 MiB. Review after 90 days, verify the source commit and evidence, and remove only approved, inactive, reproducible files. Preserve rollback assets and owned data.
