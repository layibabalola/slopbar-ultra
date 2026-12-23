# Active installations of SlopBar Ultra

Windows Ultra releases count active installations by default. You can turn reporting off in **Settings → General → Anonymous usage reporting**. A Windows notification announces this on first use. SlopBar waits one minute and checks the preference again before the first report. Account management and provider readings work with reporting off.

## What counts

Opening the flyout or switcher or interacting with Settings counts. Startup, watchdog checks, automatic refresh, remote requests and downloads do not count. One Windows profile can contribute once per UTC day, ISO week (Monday start) and calendar month. These totals cannot identify individual people. Multiple installations, shared computers, opt-outs, unavailable notifications, reset profiles and failed connections can affect them. A public endpoint can also receive fabricated reports. Use the figures as estimates only.

## Privacy and retention

One HTTPS POST to `https://slopbar-ultra-activity.slopbar-ultra.workers.dev/v1/active` contains 14 ASCII bytes such as `2026-12-23,1,0` for the UTC day and the first activity flags for the week and month. No ID, computer name, app version, exact time, account data, provider readings or prompts are in the report. There are no application retries or redirects. The hosting service and network intermediaries necessarily see the source IP and timing. The counter does not log requests. Infrastructure and backup retention follow the host's own policies.

SlopBar keeps the switch, notice flag and last date reserved for sending in `%LOCALAPPDATA%\dev.thelio.slopbar\anonymous-usage.json`. The preference stays local and outside account backups. The app records the day before sending to prevent duplicate counts after restarts or lost responses. Turning off retains the date. An adjacent `anonymous-usage.pending` file protects interrupted writes. A pending file or unreadable state stops reporting. An explicit new choice replaces pending state. Each file is bounded to 1 KiB. Retain until the profile owner resets it. Removing the preference restores the default.

The public Cloudflare Worker runs [this module](collector.mjs). The private D1 table `activity` stores only period, start date and installation count. We keep these anonymous totals indefinitely for year-over-year comparisons. Expect about 430 new rows annually regardless of how many installations participate. Budget 1 MiB per year and review capacity before reaching 80% of the host limit. Only the owner can authorize disposal. Preserve a verified export when moving hosts. Aggregate entries cannot be separated by person.

## Excluding computers

Run `pwsh scripts/exclude-usage.ps1` to preview the exclusion in the Windows profile that runs SlopBar. Add `-Apply` to create the empty `usage-excluded` marker in the same local folder. Keep it through updates. Only the owner should remove it. The marker overrides the switch. For all profiles on a device, set the machine environment variable `SLOPBAR_DISABLE_USAGE=1` before launch. The presence of that variable disables reporting. No fleet inventory is embedded in published code. Local builds and isolated profiles are excluded automatically.

## Reading the report

The [owner dashboard](https://slopbar-ultra-dashboard.slopbar-ultra.workers.dev/dashboard) shows daily, weekly and monthly trends. Choose a year or recent periods. Historical years use the start date of each period. Comparisons use the same date, ISO week number or month one year earlier. They skip incomplete launch periods, current periods and dates without a matching period. Choose **Download all history (CSV)** for every stored aggregate, including current partial totals. Keep exports private and outside the repository. See the [migration plan](MIGRATION.md) for verification, retention and rollback.

For a direct cross-check, read the private Cloudflare D1 view `combined_activity` in `slopbar-ultra-activity`. It combines native counts and the frozen Sites snapshot by period and date. Ultra.68 still sends its original report to the Sites handler, which validates and forwards it once to Cloudflare. The relay does not forward visitor-provided headers, count locally, or retry. For today, this week and this month, use the `installations` values from the rows starting today, the latest Monday and the first of this month respectively, all UTC. Match the `period` column to day, week or month. A missing row means no reports received for that period. Adding daily values would double count returning installations. The public site offers a privacy notice and no read API.

Run `node --test reporting/collector.test.mjs` on Node 24 or later with synthetic requests and in-memory SQLite. Test both the Cloudflare collector and the Sites compatibility route before any app release. Keep tests out of production counts.
