# Yggdrasil — Architecture Document (ARD)

Status: Draft for review · Date: 2026-06-10
Companion docs: [PRD](./PRD.md) · [RFC 0001](./rfc/0001-yggdrasil-v1.md) · [ADRs](./adr/) · [Glossary](../CONTEXT.md)

## Overview

One Rust binary, four roles (`api`, `worker`, `ask`, `all`). Stateless compute around two stateful, self-hostable systems: Postgres (control plane) and S3-compatible object storage (Shards).

```
            Forges (GitHub / GitLab / Codeberg)
                 │ poll + webhooks          │ git fetch / API
                 ▼                          ▼
          ┌─────────────┐  jobs   ┌──────────────────┐
          │ Sync service │───────▶│ Indexing Workers  │  (sandboxed SCIP builds,
          │ + discovery  │        │  (stateless, ×N)  │   tree-sitter, extractors)
          └──────┬──────┘         └─────────┬────────┘
                 │                          │ write Shard, swap pointer
                 ▼                          ▼
       ┌──────────────────┐      ┌───────────────────────┐
       │ Postgres          │      │ Object storage (S3/    │
       │ control plane     │      │ RustFS/Garage):        │
       │ repos·jobs·tokens │      │ immutable per-repo     │
       │ cross-repo edges  │      │ Shards (graph+FTS+ANN) │
       └────────┬─────────┘      └──────────┬────────────┘
                │ bounded fan-out            │ mmap via NVMe/mem cache
                ▼                            ▼
          ┌─────────────────────────────────────┐
          │ Query Nodes (stateless, ×N)          │
          │ Verb engine · REST · MCP (HTTP)      │
          └────────────────┬────────────────────┘
                           │ bearer tokens
            ┌──────────────┼──────────────┐
            ▼              ▼              ▼
        yg CLI      MCP clients      yg mcp (stdio→HTTP proxy)
                    + the Skill
```

## Components

### Control plane (Postgres)
System of record: Forge connections, repo registry + discovery state, sync cursors, job queue (`SELECT … FOR UPDATE SKIP LOCKED`), Shard pointers, Members, logins and credentials, the cross-repo indexes (package → repo and repo → repo dependency edges for `deps`/`dependents`, and a symbol-level reference index that bounds `callers`/`impact` fan-out to the repos that reference a Symbol, ADR 0012), Contributor identity merges, and (from M3) Memories — knowledge asserted by Members (human or agent) and anchored to graph nodes, the only graph knowledge that cannot be rebuilt from git and the Forges (ADR 0007). Everything else is rebuildable, except the authority log (from M2; Memory entries from M3) and, from M4, the impact report's comment-intent journal, each under a dedicated object-storage prefix (object-locked where the store supports it) that must never be rolled back (RFC 0001 §5.2, ADR 0013); Postgres and object storage are the only backup targets.

### Sync service
Per-Forge adapters behind one trait: discovery (orgs/groups → repos, include/exclude rules, private = opt-in), poll loop with conditional requests against rate-limit budgets, optional webhook receiver as accelerator (poll always reconciles, so missed webhooks only cost latency, never correctness). Emits jobs: `fetch`, `index_syntactic`, `index_precise`, `extract_{history,docs,owners,artifacts}`, `embed`.

### Indexing Workers (stateless, horizontal)
Pull jobs from the queue. Two-pass indexing:

1. **Syntactic pass** (fast, always succeeds): tree-sitter parse, heuristic edges, docs/history/owners extraction → publish Shard within minutes of a change.
2. **Precise pass** (slow, best-effort): SCIP indexer runs the repo's build inside a **sandbox** (container, controlled egress for dependency fetch, no credentials beyond read-only clone token); it builds per Precise Root and only roots whose inputs changed; on success its precise evidence replaces syntactic evidence per call site in a new, complete Shard revision, and unchanged roots' stored precise output is reused (ADR 0012).

Every edge records Provenance (`precise` | `syntactic` | `extracted` | `inferred`; RFC 0001 §5) + confidence (ADR 0002). A failed build degrades a repo to syntactic — never to absent.

### Shard store (object storage)
One immutable Shard per repo per revision: graph segment (SQLite file as artifact format), full-text segment (tantivy), vector segment (ANN index, M4), plus a source-contents segment, as loose files under a manifest that lists each file's sha256 (ADR 0012). Query-node caches are keyed by file sha256; re-index publishes a new Shard, lets holding nodes pre-warm, then swaps the pointer for every node at once in Postgres with a compare-and-swap under a per-repo lease; old Shards garbage-collected after a grace window. No locks, no partial states, trivially cacheable (ADR 0005).

### Web GUI (`yg-web`, stateless)
A Next.js server behind the Rust front door (ADR 0014): Rust reverse-proxies product pages and `/api/trpc` to it on one origin, serves every identity ceremony itself on a separate ceremony origin (the WebAuthn relying-party id, which the app origin cannot claim), and hands `yg-web` a request-bound assertion instead of the session cookie. `yg-web` calls back the proxying node's internal-only listener with that assertion and a GUI-surface credential. It renders pages and shapes view models only; every ceremony, session and authorisation decision stays in Rust, and Member data is never cached in Next.js or by intermediaries. The pages are code-first: repo, file and diff views with Memories, callers and impact laid in a margin beside the code (ADR 0014).

### Notice dispatcher
Runs in the `yg` server. Every notice is a Postgres inbox row written with the act that caused it, plus one pending copy per channel; the dispatcher sends copies (email through the Admin's SMTP relay, Slack through Ask's adapter) with retries and records each outcome. A copy carries a kind, a count, account facts and a link, never repo-derived content (ADR 0015).

### Query Nodes (stateless, horizontal)
Serve the Verb engine over REST + MCP (Streamable HTTP). Hot Shards are cached memory → NVMe → object storage (turbopuffer/Zoekt pattern). Single-repo Verbs touch one Shard. Cross-repo Verbs (`dependents`, `impact`, org-wide `callers`) consult the control-plane edge index first, then fan out only to the bounded set of implicated Shards. Org-wide `search` fans out across cached tantivy segments with early termination.

### Clients
- **`yg` CLI** — human-ergonomic subcommand per Verb (`yg callers pkg.Symbol --json`), plus `yg admin` (Forge connections, rules, status) and `yg mcp` (stdio→HTTP proxy for MCP clients that can't reach remote servers).
- **MCP** — one tool per Verb, schema-identical to CLI/REST (ADR 0003).
- **The Skill** — versioned with the Verb set; teaches: `map` first, search → traverse → read, trust `precise`, verify `syntactic`.

## Deployment topologies

| Size | Topology |
|---|---|
| Dev / evaluation | `yg serve --role=all` + Postgres + RustFS (docker compose; the in-repo dev compose ships the two backing services — `yg` runs from cargo) |
| Standard org | 1–2 API/query nodes, 4–8 workers, managed Postgres, any S3 |
| Large org (design point) | N query nodes behind LB, 20–40+ autoscaled workers, Postgres + read replica, object storage with NVMe cache volumes on query nodes |

Worker fleet math (large org): 5000 repos × ~4 worker-minutes (precise pass, cached deps) ≈ 333 worker-hours → ~40 workers re-index the org overnight; steady-state incremental load is far smaller (only changed repos re-index).

## Non-functional requirements

Targets as in the PRD: verb p95 < 300 ms warm, search p95 < 500 ms warm, syntactic freshness p50 ≤ 8 min (poll) / ≤ 3 min (webhook), 99% SLO attainment, overnight full re-index, all derived state rebuildable from git + Forge APIs. The PRD's non-functional targets also characterize the cold-search long-tail, including its measurement conditions and non-gating smoke-test policy.

## Security model

- **Authn:** until M2, the bootstrap token and Admin-issued bearer tokens. From M2, humans log in through a Login Provider and a passkey; a Personal Agent's token comes from a device grant or MCP OAuth its principal approved, a Service Agent's from an Admin (ADR 0009). Every ceremony runs on the Rust-only ceremony origin (ADR 0014). TLS terminated at or before query nodes.
- **Authz:** until M2, every Member sees everything indexed and exposure is controlled by what the Admin admits (ADR 0001). From M2, Visibility is decided per repository and granted through Teams; a hidden repository is indistinguishable from a nonexistent one, and published artifacts are computed under a server-enforced reader ceiling (ADR 0008).
- **Build sandboxing:** the precise pass executes repo-controlled code. Containers with read-only source mounts, scoped egress (package registries only), no ambient credentials, resource limits. This is the most security-sensitive surface in the system.
- **Data egress:** the Index Server never sends code to a model. Embeddings are a pluggable provider, local-capable and **off by default** (when enabled, the local provider is the default; an external one is an explicit Admin opt-in under ADR 0010's egress set). Ask is the only LLM egress, also off by default (ADR 0010).

## Failure modes

| Failure | Behavior |
|---|---|
| Missed webhook | Poll loop reconciles within one interval — latency cost only |
| Worker crash mid-index | Job lease expires, retried; immutable Shards mean no partial state visible |
| Precise build fails | Repo stays at syntactic provenance; surfaced in `yg admin status` |
| Query node loss | Stateless — LB routes around; cache rewarms from object storage |
| Postgres loss | Restore from backup; Shard pointers re-validated against object storage manifests; from M2, Member-facing requests stay disabled until authority is rebuilt from the log and the bootstrap operator confirms it, each repo stays hidden until its Forge visibility is re-checked, and Memory Verbs also until the retraction/erasure log is replayed (RFC 0001 §5.2) |
| Object storage loss | Full re-index from Forges (overnight); control plane intact. The authority and retraction log is not rebuildable, so it is replicated or backed up separately; if it is lost, every Member-facing route closes until bootstrap recovery re-establishes credentials or reissues them with uncertain grants cleared, and Memory Verbs stay disabled until an Admin proves completeness from an independent replica or discards every restored Memory body whose withdrawal status cannot be established; ordinary recall, history included, omits Memories whose shared status cannot be proven, and eligible publishers inspect them through `recall` with `unverified` set before re-affirming (RFC 0001 §5.2) |

## Why not …

See ADRs: org-visible access (0001), precise-with-fallback extraction (0002), Verbs over a query language (0003), embedded-SQLite-on-one-box (0004, superseded), object-storage-native Shards (0005), syntactic ambiguity as spread confidence (0006), the code-anchored team brain and Memories (0007), Team-granted Visibility (0008), login, agent binding and Forge sync (0009), Ask and chat adapters (0010), budgeted payloads (0011), Shard layout and incremental indexing (0012), the PR impact report (0013), the web GUI stack (0014), notices (0015).
