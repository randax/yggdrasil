# Developing yggdrasil

For the container image, reference Compose deployment, first boot, and
upgrades, see [Deployment](DEPLOYMENT.md).

## Prerequisites

- Rust (stable — `rust-toolchain.toml` pins the channel and pulls in rustfmt + clippy)
- Git 2.45 or newer (workers disable implicit promisor fetches, and refuse
  to start with an older git)
- Docker with the compose plugin

## Dev services

`docker compose up -d` starts the two backing services the Index Server needs:

| Service | Image | Endpoint | Credentials |
|---|---|---|---|
| Postgres (control plane) | `postgres:17` | `localhost:5432`, database `yggdrasil` | `yggdrasil` / `yggdrasil` |
| RustFS S3 API (Shard storage) | `rustfs/rustfs` (pinned, see below) | `http://localhost:9000` | `yggdrasil` / `yggdrasil` |
| RustFS console | — | `http://localhost:9001` | `yggdrasil` / `yggdrasil` |

Connection string: `postgres://yggdrasil:yggdrasil@localhost:5432/yggdrasil`

RustFS is pinned to `1.0.4` by digest; the S3 API is what yggdrasil actually
needs. It replaced MinIO when the `minio/minio` image stopped being pullable.
A one-shot `rustfs-init` service creates the `yggdrasil` Shard bucket, so a
clean stack is immediately usable. (Compose versions older than ~v2.22 fail
`up --wait` when that one-shot exits; use the CI sequence instead:
`docker compose up -d --wait postgres rustfs && docker compose run --rm rustfs-init`.)

If a default host port collides with something already running, override it:
`YG_POSTGRES_PORT`, `YG_RUSTFS_PORT`, `YG_RUSTFS_CONSOLE_PORT` (e.g.
`YG_POSTGRES_PORT=15432 docker compose up -d`).

These credentials are for local development only. Data persists in named
volumes (`yggdrasil-dev_postgres-data`, `yggdrasil-dev_rustfs-data`);
`docker compose down -v` resets everything.

## Running the Index Server

The server is configured through `YG_*` environment variables; everything
defaults to the dev compose stack above except the bootstrap Admin token and
cursor-signing secret, which are required for API-serving roles. All of them
resolve through one typed config
(`crates/yg-cli/src/deploy_config.rs` — the source of truth this table
mirrors), and `yg config-check [--role=api|worker|all]` prints the resolved
configuration (credentials redacted) with every validation error, without
starting the server. Each role resolves, validates, and reports only the
settings its process uses — a worker ignores `YG_LISTEN` and, unless its
optional metrics listener is enabled, `YG_BOOTSTRAP_TOKEN`; an api process ignores the poll/GC cadences and
`YG_GIT_CACHE`. The one exception is the Forge token: its env var
name is stored per Forge org in the control plane (`YG_GITHUB_TOKEN` by
default), so the Sync worker reads it per job and config-check — which
never connects — cannot report it:

| Variable | Default | Purpose |
|---|---|---|
| `YG_BOOTSTRAP_TOKEN` | — (required for api/all and authenticated worker metrics) | Bootstrap Admin bearer token |
| `YG_CURSOR_SECRET` | — (required for api/all) | At least 32 bytes of high-entropy secret material for HMAC-signed pagination cursors; keep stable across server restarts |
| `YG_LISTEN` | `127.0.0.1:7311` | Server bind address |
| `YG_WORKER_METRICS_ADDR` | — (disabled) | Worker-only `/metrics` bind address (for example `0.0.0.0:9400`); absent means no HTTP listener |
| `YG_METRICS_UNAUTHENTICATED` | `false` | Expose `GET /metrics` without a bearer token for scraper convenience |
| `YG_TOKEN_RATE_LIMIT_REQUESTS` | `1000` | Requests allowed per bearer token in each rate-limit window |
| `YG_TOKEN_RATE_LIMIT_WINDOW` | `60` | Per-token rate-limit window in seconds |
| `YG_SEARCH_CONCURRENCY` | `8` | Server-wide concurrent `search` execution cap across REST and MCP |
| `YG_MCP_BATCH_SIZE` | `32` | Maximum JSON-RPC messages accepted in one MCP batch |
| `YG_REQUEST_TIMEOUT` | `30` | Whole-request server deadline in seconds |
| `YG_DATABASE_URL` | dev compose Postgres | Control-plane database |
| `YG_S3_ENDPOINT` | `http://localhost:9000` | Object storage endpoint |
| `YG_S3_BUCKET` | `yggdrasil` | Shard bucket |
| `YG_S3_ACCESS_KEY` / `YG_S3_SECRET_KEY` | `yggdrasil` / `yggdrasil` | Object storage credentials |
| `YG_S3_REGION` | `us-east-1` | Object storage region |
| `YG_S3_PREFIX` | *(empty)* | Key prefix all objects land under; empty means the bucket root |
| `YG_SHARD_CACHE` | `./data/shard-cache` | Server-local tier of Shard segments |
| `YG_SHARD_CACHE_MAX_BYTES` | `10737418240` (10 GiB) | Maximum disk space retained by the server-local Shard cache; positive bytes |
| `YG_GIT_CACHE` | `./data/git` | Worker-local cache of bare partial clones (full clones when filtering is unsupported) |
| `YG_GITHUB_TOKEN` | — (optional) | Forge token for `github.com` Sync |
| `YG_POLL_INTERVAL` | `300` | Seconds between a repo's default-branch head checks (per-repo override: `repo add --poll-interval`) |
| `YG_DISCOVERY_INTERVAL` | `3600` | Seconds between connected-forge org discovery reconciliations |
| `YG_GC_GRACE` | `3600` | Seconds a superseded Shard is kept before it is garbage-collected |
| `YG_GC_INTERVAL` | `600` | Seconds between Shard garbage-collection sweeps |
| `YG_ORPHAN_RECONCILE_INTERVAL` | `3600` | Seconds between object-storage scans for rowless Shard prefixes |
| `YG_JOB_RETENTION` | `604800` | Seconds a terminal job row is kept before the GC cadence removes it (bounds queue-table growth) |

An invalid value (an unparseable listen address, a duration that is not a
whole number of seconds, a non-positive count, or a cache capacity that is not
a positive byte count) refuses to boot with every problem listed, not just the
first.

`yg serve --role=api|worker|all` picks what the process runs: `api` serves
HTTP only, `worker` drains the Sync and indexing queues (it needs the
control plane, a git cache, and object storage — Shards land there — but no
API listen address), and `all` runs both in one process. A worker binds no HTTP
listener by default. Set `YG_WORKER_METRICS_ADDR` to expose its process-local
`GET /metrics`; the endpoint requires `YG_BOOTSTRAP_TOKEN` unless
`YG_METRICS_UNAUTHENTICATED=true` is set behind a deployment network boundary.

### Forge token scope

Sync only ever reads from a Forge — give it read-only credentials. For
GitHub, use a **fine-grained personal access token** with *Contents:
Read-only* (and *Metadata: Read-only*, which GitHub adds automatically) on
the repositories you sync. Classic tokens can't express read-only access to
private repositories (`repo` grants write), so prefer fine-grained. Public
repositories sync without any token, within GitHub's anonymous rate limits.
The worker passes the token to git per invocation (HTTP header via
process-local config); it is never written to disk or stored in the control
plane.

The CLI talks to a server via `YG_SERVER` (default `http://127.0.0.1:7311`)
and `YG_TOKEN`; both can instead be set as top-level `server` and `token`
keys in `~/.config/yg/config.toml` (standard TOML; the environment wins
over the file).

### CLI automation

Every administrative write command supports `--json`, matching the existing
machine-readable convention on read commands. JSON is written as one typed
response document to stdout; diagnostics remain on stderr. Without `--json`,
the existing human-readable output is unchanged. The write commands are
`admin repo add`, `admin forge add`, `admin forge discover`, `admin rules add`,
`admin token issue`, and `admin token revoke`. Token issuance includes its
one-time secret in the JSON response, so callers must protect stdout as
credential material.

Scripts can branch on this stable exit-code vocabulary:

| Code | Meaning |
|---:|---|
| 0 | Success |
| 1 | Other failure, including rejected non-authentication 4xx requests |
| 2 | Command-line usage error |
| 3 | Authentication or authorization failure (HTTP 401 or 403) |
| 4 | Resource not found (HTTP 404) |
| 5 | Server or transport failure (HTTP 5xx, connection, timeout, or invalid server response) |

Code 2 preserves clap's command-line convention. Codes 3 through 5 form a
small contiguous set for the failure classes where automation normally takes a
different action: replace credentials, stop looking for a resource, or retry the
server request.

Node and edge filters use distinct vocabulary: `search --node-kinds` filters
result node kinds, while `neighbors --edge-kinds` filters traversed edge kinds.
The previously ambiguous `--kind` spelling is intentionally not retained.

End to end from a clean checkout:

```sh
docker compose up -d --wait
export YG_BOOTSTRAP_TOKEN=ygt_dev_$(whoami)
export YG_CURSOR_SECRET=$(openssl rand -hex 32)
cargo run -p yg-cli -- serve --role=all &
export YG_TOKEN=$YG_BOOTSTRAP_TOKEN
cargo run -p yg-cli -- status
cargo run -p yg-cli -- admin repo add https://github.com/octocat/Hello-World
cargo run -p yg-cli -- admin status   # synced commit, then Shard revision + counts once indexed
```

`GET /healthz` (no token) reports per-dependency readiness as bare
`ok`/`error` verdicts (failure detail goes to the server log, never to
anonymous callers); every `/v1` route requires
`Authorization: Bearer $YG_TOKEN`. Member tokens reach the Verbs, MCP, and
the read-only `/v1/status`; `/v1/admin/*` requires the Admin token.
`GET /metrics` serves Prometheus text exposition and requires the Admin token
by default; set `YG_METRICS_UNAUTHENTICATED=true` only when the scrape endpoint
is protected by the deployment network boundary. Metrics are process-local:
`serve --role=all` exposes both API and worker observations; in a split-role
deployment the API endpoint cannot aggregate the separate worker process.
Configure `YG_WORKER_METRICS_ADDR` on each split worker and scrape that endpoint
to collect its job and forge observations.

`yggdrasil_job_duration_seconds_{bucket,sum,count}` measures the full claimed
job attempt by `kind`. The histogram
`yggdrasil_job_stage_duration_seconds_{bucket,sum,count}` breaks that time down
by `kind` and `stage`, including failed and discarded attempts:

| Kind | Stages |
| --- | --- |
| `fetch` | `clone`, `fetch`, `other` |
| `index` | `clone`, `fetch`, `archive`, `history`, `parse`, `resolve`, `segment_build`, `upload`, `publish`, `other` |

All valid stage series are registered at startup. Clone and fetch are separate
operations. Workers retain bare mirrors and fetch incrementally; new mirrors
request blobless partial clones (servers without filter support send a full
clone). Index jobs use clone/fetch to repair missing, stale or damaged mirrors,
and record the single batch fetching missing current-tree blobs under fetch.
A server that filters packs but refuses requests for individual blobs
(protocol v0/v1 without `uploadpack.allowAnySHA1InWant`) cannot serve that
batch: the index job then refetches the branches with all of their blobs,
also under fetch, and the mirror stays a full one from then on. Only git's
own refusal (`does not allow request for unadvertised object`) triggers
that refetch; any other failed blob fetch (an unreachable remote, a rate
limit, a stalled transfer, an object the server no longer has) fails the
job with its own error
and leaves the mirror blobless.
A mirror is re-cloned only when it is damaged, and only once its remote
answers:

- its skeleton (`HEAD`, `objects/`, `refs/`) is missing or unreadable;
- a local git read during indexing (tree inspection, `git archive`,
  `git log`) exited with an error code of its own, which marks the mirror
  for the next sync to rebuild. A git that was killed, timed out or could
  not start, a failure that belongs to `tar`, and a failed blob fetch never
  mark it;
- a fetch failed and `git fsck --connectivity-only` then exited with fsck's
  error bits. A check without a verdict (a timeout, a signal, git's own
  exit 128) is not damage.

A fetch that fails against a healthy mirror (a stalled transfer, a dangling
remote HEAD) fails the job with the fetch's own error and keeps the mirror.
All git work on a mirror happens under its mirror lock, so before fetching
an existing mirror the worker removes the lock files a killed git left
inside it (`HEAD.lock`, `config.lock`, `packed-refs.lock`, `shallow.lock`
and `*.lock` under `refs/`), which would otherwise fail every later fetch.
No git command a worker runs fetches lazily, so reading history or archiving
a tree never makes a network request for git objects.
`upload` measures Shard publication to object storage; `publish` measures
control-plane settlement. `other` accounts for everything not explicitly timed,
including mirror-lock waits. Summing stage `_sum` values for a kind gives its
job-duration `_sum` (for completed attempts, apart from scrape interleaving).
A job observes each stage at most once: time spent in a stage it enters more
than once (an index job's mirror fetch and its blob fetch are both `fetch`)
is summed into one observation, so a stage's `_count` is the number of jobs
that entered it. Stage counts only advance for stages actually attempted (or
`other` for each reported job), so a skipped stage remains at zero until it
runs.

The index worker exposes two history counters:

- `yggdrasil_index_history_walks_total{mode="full"|"incremental"}`
  counts completed history extraction by strategy. Both series start at zero.
  A previously published immutable revision bypasses the history stage
  entirely; this publication fast path does not increment either counter.
- `yggdrasil_index_history_commits_walked_total` counts commits freshly walked
  by git log, not those loaded from stored facts. Incremental walks add only
  newly reachable commits.

These process-local counters and the history stage timing distinguish
incremental history from a full walk (for example, on the first index or
after a history rewrite).

`yggdrasil_index_file_extractions_total{source="parsed"|"cached"}` counts
syntactic file extractions by source. Both series start at zero. It counts
the files of completed passes only: when its syntactic pass completes, the job
adds one count per parsed or cache-served source file, even if it later fails
to publish, while a pass that fails or is cancelled part-way adds nothing.
Unchanged files and identical content moved to a different path can reuse the
worker-local extraction cache. An extraction whose cache entry would exceed
4 MiB is not stored, so such a file counts as `parsed` in every pass.
The `parse` stage includes the cache lookups and materialisation; resolution
still runs over the complete current tree. A publication fast path that skips the
syntactic pass does not increment this counter.

Shard-cache corruption remains `yggdrasil_shard_cache_evictions_total`; LRU
capacity removals use the distinct
`yggdrasil_shard_cache_capacity_evictions_total` counter so dashboards do not
conflate rejected bytes with normal cache pressure.

## Checks

CI runs exactly this on every Change Request, as two jobs; run it locally
before pushing. The cheap job needs no services:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --exclude yg-cli --locked
```

The e2e job runs the `yg-cli` suites against the compose stack (each test
gets its own database, and its object-store keys are prefixed with that
database's name, so parallel tests never share state):

```sh
docker compose up -d --wait postgres rustfs
docker compose run --rm rustfs-init
cargo test -p yg-cli --locked
```

The toolchain is pinned in `rust-toolchain.toml` so a new stable clippy can't
redden unrelated Change Requests; bump it deliberately.

## Layout

The cargo workspace follows [RFC 0001 §9](rfc/0001-yggdrasil-v1.md#9-crate-layout):
eight `yg-*` crates under `crates/`.
