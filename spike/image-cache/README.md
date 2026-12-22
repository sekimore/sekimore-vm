# spike/image-cache: a shared image cache in the gw VM (Issue #40)

One pull-through cache for container images, shared by every project's zone.
Public images are shared. A private image is served only to someone the upstream registry
would serve it to.

## What it shows

- Off the shelf, `registry:3` (proxy mode) and zot (sync, `onDemand`) both serve A's private
  image to B, with or without credentials. Each holds one set of upstream credentials and
  serves whoever reaches it.
- A thin layer (`cache.py`, Python stdlib plus the openssl CLI) passes that test. Every blob
  served from the store is first authorized upstream with the requester's own credentials.
- "Authorized upstream" must mean a real answer about the blob. `registry:3` answers an
  anonymous `HEAD /v2//team-a/secret/blobs/<digest>` with **301, before checking auth**. A
  first version that took any 3xx as yes would have served A's private blob to B. The cache
  now refuses non-canonical paths and does not count a redirect within the registry.
- The gateway's Squid resolves names itself (`upstream_dns`), not through dnsmasq. So the
  explicit-proxy (`CONNECT`) path would bypass the cache unless Squid gets the same answer
  (section 3).
- The nested Docker (Docker 29, containerd image store) pulls and builds through the cache.
  Two things are needed: DNS that answers the cache's address for registry names, and the
  cache CA.
- A warm pull moves no blob bytes over the WAN. On a fast link that hardly changes the time.
  On a slow link it does.

## Run

```
python3 -m unittest discover -s test -v      # 22 unit tests, about 30 s
bash test/cache-in-docker.sh                 # Docker integration, about 6 min (HUB=0 skips Docker Hub)
SHAPE=20mbit TC_IMAGE=<image with iproute2 tc> bash test/cache-in-docker.sh   # adds a policed-WAN round
```

`-s test` matters: without it, a local `test/` directory shadows the stdlib `test` package.
The integration script names everything `i40c-*`, publishes no ports, and removes what it made
(`KEEP=1` keeps it).
It exits non-zero only on a FAIL in the cache's own rows; `cand.*` rows grade the candidates.

## Files

| File | What |
|---|---|
| `cache.py` | The cache: `make-ca`, `serve CONFIG`, `issue` (a leaf cert for a test server) |
| `test/test_cache.py` | Unit tests: cache in-process against `mockreg.py`, wires told apart by 127.0.0.2 / .3 / .4 |
| `test/mockreg.py` | Stdlib mock registry: Bearer token flow, per-repo blob links, 307 to a CDN host, counters, a corruptible blob |
| `test/regclient.py` | Minimal registry client (SNI, source address, Bearer/Basic); a CLI for the integration probes |
| `test/tokensrv.py` | Token service for `registry:3` (RS256 JWTs signed with openssl). It also fronts the registry so `/token` is on the same origin, as on ghcr.io |
| `test/cache-in-docker.sh` | Candidates, cache probes, DinD pull/build, Docker Hub timing |

## 1. Candidates (the discriminating test)

Setup: the upstream is `registry:3` with token auth. It serves `library/*` to anyone,
`team-a/*` to alice and `team-b/*` to bob. Each candidate is configured with alice's
credentials for that upstream.

| Row | registry:3 proxy | zot sync onDemand |
|---|---|---|
| Upstream itself: anonymous pull of `team-a/secret` | 401 (PASS) | 401 (PASS) |
| A (alice) pulls `team-a/secret` through the candidate | 200 (PASS) | 200 (PASS) |
| B, no credentials, same image | **200: served (FAIL)** | **200: served (FAIL)** |
| B as bob, same image | **200: served (FAIL)** | **200: served (FAIL)** |
| Several upstreams in one instance | No: `proxy.remoteurl` is one URL (INFO) | Yes, merged into one namespace (INFO; which upstream wins on a name collision: not tested) |
| **cache.py**, same test (B with no credentials, or as bob) | | **401: refused (PASS)** |

Notes:
- `registry:3` 3.1.5 as a proxy only trusts a token realm on the upstream's own origin, or
  `auth.docker.io` for Docker Hub. The stand-in therefore serves `/token` on the registry's
  origin (`tokensrv.py`).
- The candidates' own client auth (htpasswd, zot's access control) identifies a client *to the
  cache*. It does not ask the upstream whether that client may read the repo. Making either
  per-requester would mean a layer in front of it, and that layer is the thin layer.

## 2. The thin layer: design

```
 zone container (DinD)            gw VM
 ───────────────────────          ─────────────────────────────────────────────────────────
 docker pull ghcr.io/x/y
   │ DNS: ghcr.io -> cache  (the gateway's dnsmasq; --add-host in the test)
   │ TLS SNI ghcr.io, trusts the cache CA
   ▼
 gateway (per wire) ──src addr──► cache.py
                                   1. wire = source address -> allowed registry hosts (else 403)
                                   2. Host == SNI (else 421); host allowed for the wire
                                   2b. /v2 path canonical (repo name grammar, no //, /./, %)
                                       else 400
                                   3. non-/v2 (token endpoints) -> upstream as-is, not cached
                                   4. /v2/, manifests, tags   -> upstream with the requester's
                                      Authorization; 401 + WWW-Authenticate passed back verbatim
                                   5. blob GET/HEAD sha256:…
                                      in store?  HEAD upstream with the requester's
                                                 Authorization: 2xx, or 3xx to ANOTHER host
                                                 (a CDN) -> serve from store; 3xx within the
                                                 registry -> 403; else pass the status back
                                      miss:      GET upstream with the requester's credentials
                                                 (that GET is the authorization), follow
                                                 redirects by hand, drop Authorization when the
                                                 host changes (CDN), tee to client + temp file,
                                                 sha256 check, hold back the last chunk until
                                                 the digest checks, then commit
                                   store: blobs/sha256/<hex>, LRU by last-served (mtime),
                                          size cap, a blob being served is never evicted
                                   upstream: keep-alive connection pool
```

- Store: digest-addressed and shared by every wire and registry. Only blobs are kept.
  Manifests and tags always go upstream, so a moved tag is seen at once.
- Leaf certs: one per host name, signed by the cache CA and made on first SNI. Only names in
  some wire's allowlist get one; an unknown SNI fails the handshake.
- Corrupt upstream blob: the client gets a short body (connection closed before the last
  chunk), and nothing is stored.
- Wire identity: the source address the gateway presents. There is one gateway per wire, so
  the gateway's own address on the gw VM side identifies the wire.
- `auth_ttl` (optional, default 0): skips the per-blob HEAD when, within the TTL, the same
  Authorization was accepted upstream for the same (registry, repo), **and** the digest is
  already known to belong to that repo. That second fact (a "link", persisted) is what keeps a
  token for a public repo from unlocking a private digest under that repo's name.

### Unit tests (`python3 -m unittest discover -s test`): 22 PASS (10 runs in a row)

| Test | Checks |
|---|---|
| private pull then cache hit | second pull: 0 upstream blob GETs, 0 CDN GETs, 3 authorization HEADs |
| B without credentials | blob is in the store, B gets 401 for the image and for the blob |
| B with other credentials (bob) | 401 under `team-a/secret`, 404 under bob's own repo |
| private digest under a public repo name | 404, for anonymous and for bob |
| public image shared across wires | B's pull: 0 upstream blob GETs |
| tag moved upstream | new manifest digest and new layer returned |
| corrupt upstream blob | client read fails, not stored, no temp file left; refetched once fixed |
| Authorization not sent to the CDN | CDN saw no Authorization header |
| token endpoint passes through | 2 token calls reach upstream, store stays empty |
| registry not allowed for the wire | 403 from wire b; wire a gets the upstream's 401 |
| unknown source address | 403 |
| unknown SNI | TLS handshake fails |
| Host != SNI | 421 |
| LRU eviction under the cap | the least recently *served* blob goes |
| eviction skips a blob being served | the oldest blob is in flight: the next one is evicted instead, the in-flight body is intact |
| store and links survive a restart | no refetch after a restart |
| Range on a hit | 206 with the right bytes |
| auth_ttl skips the HEAD | B's pull: 0 HEADs, 3 remembered |
| auth_ttl still checks a private digest under a public repo | 404 / 401 |
| non-canonical paths (`//`, `/./`, `/../`, `%2f`, upper case) | 400, against a mock that 301s `//` before auth |
| a redirect within the registry is not authorization | 403 (with the rule disabled, B gets A's private blob: 200) |

### Integration (`test/cache-in-docker.sh`): 29 PASS (28 with `HUB=0`, 30 with `SHAPE`), 0 FAIL in the cache's rows

Probes (a Python client on each wire):

| Row | Result |
|---|---|
| A (alice) pulls `priv.registry.test/team-a/secret:1` | PASS 200 |
| its private layer is in the store; A's second GET is a hit | PASS |
| B anonymous, then B as bob: GET that blob under `team-a/secret` | PASS 401, 401 |
| B: the same digest under `library/alpine` (public repo) | PASS 404 |
| B: `/v2//team-a/secret/blobs/…`, `/v2/./team-a/…` | PASS 400 (the upstream itself answers 301 to an anonymous HEAD on the `//` form) |
| B: `a-only.registry.test` (not on wire b's list) | PASS 403 |
| token endpoint through the cache | PASS 200 |

Docker 29.10.1 in `docker:dind`:

| Row | Result |
|---|---|
| A: `docker login` (OAuth POST `/token` through the cache), `docker pull` private | PASS |
| B: pull A's private image without login; as bob | PASS refused; the 401 came from upstream |
| A pulls public images; B pulls the same | PASS, B: 0 upstream blob GETs, 4 hits |
| `a-only.registry.test` from wire b / wire a | PASS refused / PASS |
| `docker build` `FROM pub.registry.test/...` (anonymous) | PASS |
| `docker build` `FROM` the private image, alice, CA in the system store | PASS |
| B's engine (bob; then logged out): `docker build` `FROM` A's private image | PASS refused, both; each with an upstream 401 in the cache log (not a TLS error) |
| CA only in the system store, no `certs.d`: pull and build | PASS |
| tag moved upstream, pulled again | PASS, new content |
| Docker Hub through the cache, warm: 0 upstream blob GETs | PASS |

Findings (INFO):

| Finding | Detail |
|---|---|
| `certs.d` alone is not enough for `docker build` | BuildKit fetches the token itself and checks it against the system store only. With the realm on a steered host (ghcr-style `/token` on the registry's own name) a build fails with `x509: certificate signed by unknown authority`. `docker pull` works with `certs.d` alone. **Put the cache CA in the system store** (that alone covers pull and build). |
| Docker Hub's `certs.d` directory is `docker.io` | Not `registry-1.docker.io`, with the containerd image store. |
| `hosts.toml` mirrors work for non-Hub registries | `/etc/docker/certs.d/<host>/hosts.toml` is honored by Docker 29. The request reaches the mirror with `?ns=<registry>`. `/etc/containerd/certs.d` is not read by dockerd. |
| BuildKit reuses a cached token across logins | In one engine: alice logs out and bob logs in, yet the build still resolves A's image. No new token was requested for that repo. This is local to the engine, not to the cache. |
| Range requests | Docker 29 sent none for blobs. The cache serves a single range on a hit anyway. |

## 3. Pointing the nested Docker at the cache

- `registry-mirrors` covers Docker Hub only. Steer the registry **names** instead: the
  gateway's dnsmasq answers the cache's address for each registry host on the wire's list
  (`--add-host` stands in for it here).
- Install the cache CA in the zone container's system store before dockerd starts. That covers
  `docker pull`, `docker build` and the token fetch.
- Token hosts on other names (`auth.docker.io`) can stay direct. If steered, they pass through.
- Alternative tested: a `hosts.toml` mirror in `/etc/docker/certs.d/<host>/`. That gives one
  cache name plus `?ns=`, with no per-registry TLS interception for Docker. But it covers only
  dockerd: not BuildKit run standalone, other tools, or `curl`. DNS steering covers them all.
- Squid (design, not tested): the gateway's Squid resolves names itself via `upstream_dns`, not
  via dnsmasq. A client that uses the explicit proxy would therefore `CONNECT` to the real
  registry and bypass the cache. To land on the cache, Squid needs the same answer (point
  `dns_nameservers` at dnsmasq, or a `hosts_file` for registry names). The cache's private
  address probably also needs an `allowed_destinations` exception to the address deny of
  sekimore-gw Issue #178 (not checked).

## 4. Measured (`python:3.13-slim`, linux/arm64)

Image: 45 MB of compressed blobs (8 blobs), 201 MB unpacked. Upstream: the real Docker Hub,
reached through this development environment's own egress gateway (round trip about 160 ms,
new TLS connection about 0.7 s). Each pull uses a fresh `docker:dind` with an empty
`/var/lib/docker`.

| Pull | Run 1 | Run 2 | Run 3 | Run 4 (final code) | Policed WAN (20mbit ingress police; about 2 Mbit/s effective) |
|---|---|---|---|---|---|
| direct, no cache | 3.8 s | 60.3 s | 3.7 s | 3.6 s | 171.5 s |
| cold: empty cache (wire a) | 4.3 s | 5.0 s | 4.7 s | 4.4 s | 168.8 s |
| warm: per-blob HEAD (wire b) | 3.2 s | 3.4 s | 2.7 s | 2.7 s | 4.1 s |
| warm: `auth_ttl=60` (wire b) | 4.5 s | 3.3 s | 3.3 s | 3.4 s | 3.5 s |

- Warm pulls: 0 upstream blob GETs every time (45 MB not fetched).
- On the fast link, the warm time (about 3 s) is manifest and token round trips plus unpacking,
  not bytes. The cache passes manifests through, and Docker makes 4 to 5 sequential manifest
  and token requests. The remaining blobs come off the cache in under 1 s.
- The 60 s direct pull in run 2 is an outlier on the shared egress path. The policed round
  shows the case that matters: a slow WAN costs every project the full download once without a
  cache, and once in total with it.
- `auth_ttl` saves 8 HEADs per pull. On this link the gain is lost in the noise.

## What the stand-ins do not prove

- **A real private registry.** `mockreg.py` emulates the Bearer flow, per-repo blob links and
  the CDN redirect **from memory**. `tokensrv.py` + `registry:3` is a real distribution
  registry, but with my own token service. Check by hand: **a real private ghcr.io pull, and a
  private Docker Hub pull, through the cache** (login, pull, build), and that another person's
  credentials are refused.
- ECR (Basic, a password from `aws ecr get-login-password`, blobs redirected to S3) and GCR /
  Artifact Registry (`gcloud` helper): not tested.
- The gateway: DNS steering is `--add-host`; the wires are Docker networks; the source address
  is the engine's own, not a gateway's NAT address. Squid is not in the path.
- Scale: no concurrent pulls of the same cold blob (each runs its own upstream GET; the last
  commit wins, and the content is identical); no multi-GB layers; no disk-full handling.
- Redirect targets are not restricted: the cache follows a registry's redirect to any host
  (CDN). In the gw VM the cache's own egress must go through the same allowlist and address deny.
- Leaf certs last 30 days and are not reissued (spike).
- `registry:3` 3.1.5 and zot 2.1.5 only. A newer `registry:3` has `proxy.trustedrealms`; it
  does not change the discriminating result.

## Open decisions

| Decision | Options | Recommendation |
|---|---|---|
| The gw sees registry credentials in transit (it terminates TLS) | accept, and keep the cache in the gw VM's trust zone; or a `hosts.toml` mirror for Docker only (still TLS to the cache, so the same exposure) | Accept. The gw is already the trust anchor for the wire. The cache logs no Authorization and stores no tokens; `auth_ttl` keys on a hash. Say so in the threat model. |
| What counts as "upstream said yes" | 2xx, or 3xx to another host (now); follow the HEAD and require a final 2xx; 3xx only to a per-registry list of CDN hosts | A per-registry CDN host list. A final-2xx rule breaks on presigned URLs that are signed for GET only (S3-style; not tested). A sign-in redirect to another host still counts as yes today. |
| Per-blob HEAD vs remembering authorization | always HEAD (default); `auth_ttl` per (credential, repo) plus the known digest-in-repo link | Default HEAD; offer `auth_ttl` of about 60 s. Revoked access then lasts at most the TTL, only for digests the cache has already seen in that repo. |
| Concurrent misses for one blob | independent upstream GETs (now); singleflight (the second waiter reads the first's temp file) | Singleflight before shipping: N projects starting the same base image at once would each pull it. |
| Caching manifests by digest | pass through (now); cache `manifests/sha256:…` with the same HEAD check | Later. That saves 1 to 2 round trips per pull; tags must always go upstream. |
| ECR / GCR credential helpers | they run in the zone (the engine gets a token and sends it); the cache only forwards | Nothing for the cache to do. Check ECR's Basic + S3-redirect flow by hand (it goes through the same code as the CDN redirect). |
| Where the CA trust is installed | `certs.d` per host; the system store | The system store in the zone image (BuildKit needs it). |
| Steering | DNS (dnsmasq answers the cache for the wire's registry hosts); `hosts.toml` | DNS. It covers every client; `hosts.toml` covers dockerd only. |
| Registry allowlist per wire | the cache's own list; derived from the gateway's allowed domains | Derive it from the gateway config, so one list decides both. |
