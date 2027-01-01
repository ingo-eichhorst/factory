# Web analysis: the collector

Counts visits to public sites without a third party. A measured page reports to
this small service on a public server; Factory fetches the totals and shows them
in Process → Operations → Web analysis. The service never calls Factory, because
the daemon's HTTP interface must stay on the private network.

| File | What it is |
|---|---|
| `collector.mjs` | the service: Node 22.13 or newer, no dependencies, one SQLite file |
| `snippet.html` | what a measured page carries |
| `web-analysis.service` | the systemd unit, with no network access beyond localhost |
| `collector.test.mjs` | `node --test examples/web-analysis/collector.test.mjs` |

## What is counted

- **View:** every page load.
- **Visit:** an arrival from another site, or from none, that stayed 4.5 seconds.
  Another arrival of the same visitor within 30 minutes of their last page is the
  same visit. counter.dev uses the same rule, but marks the session in the
  browser; two tabs opened within 30 minutes are two visits there and one here.
- **Visitor:** counted once a day.
- **Viewer:** anyone who opened a page, counted once a day, also when they left
  within 4.5 seconds: where a funnel starts.
- **Step** (`kind=step`, optional): something a visitor did on the way to a goal,
  such as opening the shop. Its name must be in `WEB_ANALYSIS_STEPS`; one request
  may carry several. Each is counted once per visitor and day. The site's own
  server may report a step for its visitor: it sends the site as `Origin` and
  passes on the visitor's address as `X-Forwarded-For`, their User-Agent, `DNT`
  and `Sec-GPC`, and never says who is signed in.
- **Compared** (`kind=compare`, optional): for a page that loads the service being
  replaced only after consent. The page sends it when that service counts, 4.5
  seconds after its script has loaded. It is totalled apart from the visits, once
  per visit, and only this number is held against the old service.
- Per day also: page, first page of a visit, referring host, country, language,
  browser, platform, device (computer, phone, tablet) and hour, plus how many
  requests were left out because they came from a bot or an objecting browser.
- The last 30 visits, with time, country, referring host, device and platform.

A field keeps at most 200 different values a day; the rest is `Other`.

## What it does with personal data

- **Nothing is stored in the browser.** The page sends its path and the host the
  visitor came from. Everything else comes from the request's own headers.
- **The IP address stays in memory.** It gives the country (from a local file) and
  part of a key: HMAC-SHA-256 of site, address and User-Agent with a random
  secret. The key recognises a visitor within one day. Secret and keys are
  thrown away within 30 seconds of midnight and at every restart, and neither they nor the address
  reach the disk or a log. The privacy notice of a measured site has to say this.
- **An objection is honoured:** a browser that sends `DNT: 1` or `Sec-GPC: 1` is
  not counted (Art. 21(5) GDPR).
- **The reverse proxy must not log these requests either.** Caddy keeps no access
  log unless a site has a `log` directive, but it logs an error for every request
  the collector does not answer, for example while it restarts (502), and that
  entry names the address, the User-Agent and the Referer. Step 2 below takes
  them out.

Device classes come from the request headers. The snippet never queries the
screen. For sharing, use the CSV download within your own network. The
collector has no public statistics link. Localhost, IP origins, known
translation proxies and requests with a missing or loopback client address
are excluded.

## Setting it up

1. Make a token and keep it where Factory fetches from. The server only gets its hash.

       umask 077; openssl rand -hex 32 > token; printf %s "$(cat token)" | shasum -a 256

2. Before the collector runs: keep visitors out of Caddy's log. In the global
   options, the block without a name at the top of the Caddyfile:

       {
           log {
               format filter {
                   wrap json
                   fields {
                       request>remote_ip delete
                       request>remote_port delete
                       request>client_ip delete
                       request>headers delete
                   }
               }
           }
       }

   It applies to every site of that server. Only a site whose own `log` directive
   has an `output` or a `format` needs the same filter there.
3. On the server: `collector.mjs` to `/opt/web-analysis/`, the unit to
   `/etc/systemd/system/`, `apt install geoip-database` for the countries, and
   `/etc/web-analysis.env`:

       WEB_ANALYSIS_SITES=example.org
       WEB_ANALYSIS_TOKEN_SHA256=<the hash>
       WEB_ANALYSIS_DB=/var/lib/web-analysis/totals.sqlite
       WEB_ANALYSIS_STEPS=click,shop          # optional, the steps that may be reported

   Then `systemctl daemon-reload && systemctl enable --now web-analysis`.
4. In the site block of the reverse proxy. The service trusts the last entry of
   `X-Forwarded-For`, which Caddy sets to the address it sees:

       handle /stats/* {
           reverse_proxy 127.0.0.1:3110 {
               header_up -Cookie
           }
       }

5. On the measured page: `snippet.html` with the server's name, and that name in
   `connect-src` if the page has a Content-Security-Policy.
6. Fetch: `curl -H "Authorization: Bearer $(cat token)" https://<server>/stats/export?from=2027-01-01`,
   on a schedule, into the file the scope names under `web_analysis:` (README,
   "Operations"). Write it under another name first and rename it, so that nobody
   reads half a document.

To delete a site and its data, stop the service and remove the site from
`WEB_ANALYSIS_SITES`. Delete both sets of rows together in SQLite:

```sql
BEGIN IMMEDIATE;
DELETE FROM totals WHERE site = 'example.org';
DELETE FROM recent WHERE site = 'example.org';
COMMIT;
```

Remove the site's snippet and scheduled fetch, its scope declaration, and its
local exports including days saved from an older service. For a shared export,
remove only that site's entry. Restart the service with the remaining sites.

The country file is Ubuntu's `geoip-database`: this product includes GeoLite data
created by MaxMind, available from <http://maxmind.com/>.
