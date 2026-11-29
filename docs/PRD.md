# Yggdrasil — Product Requirements Document

Status: Draft for review · Date: 2026-06-10 · Amended 2026-11-22 (ADR 0007), 2026-11-28 (positioning), 2026-11-29 (ADR 0015) · Owner: Øyvind Randa

## Problem

AI coding agents navigate codebases the way 1970s tools do: grep, file listings, and whatever fits in a context window. That breaks down completely at organization scale — an agent working in one repo cannot answer *"who calls this API across our 5000 repos?"*, *"what breaks if I change this?"*, or *"who actually knows this code?"*. Humans have the same problem with worse patience.

Existing tools each solve a fragment ([landscape research, 2026-11](research/team-brain-landscape.md)):

- **Graphify** builds a syntactic (tree-sitter) knowledge graph of a checkout on a developer's machine, shared by committing a JSON file. Its hosted Graphify Cloud (2026), as documented, adds push-driven sync, cross-repo graphs, impact over direct callers and callees, OAuth MCP and agent memory: facts anchored to code nodes, a stale flag when the anchored code changes, agent memories used only after someone keeps them, and no expiry. It documents no compiler-precise indexing, no change-detection mechanism, no private-to-shared sharing ladder, and no erasure or append-only log (removal is restorable, with history kept); it is closed and SaaS-first (self-hosting is Enterprise early access). Nothing here was exercised against a live account. *Checked 2026-11-23 against [Graphify Cloud memory](https://docs.graphify.com/platform/memory.md) and [capabilities](https://docs.graphify.com/agents/capabilities) ([parity matrix](https://github.com/randax/yggdrasil/blob/8cd44f9/docs/research/parity-matrix.md)).*
- **Sourcegraph** solved org-scale search and precise code intelligence, but as a heavyweight proprietary platform (closed since 2024, from $16K/year) with no write path and no non-code sources — not an open, lightweight, agent-first graph.
- **Answer engines** (Glean, Unblocked, Atlassian Rovo, Onyx) embed what a team writes and answer with citations, but index code, if at all, as text chunks; none documents a call graph, so they cannot enumerate call sites or say what a change breaks.
- **Memory engines** (Zep/Graphiti, mem0) and GitHub Copilot Memory let agents remember facts, but the facts float free of the code's structure. Copilot Memory re-checks code citations and expires memories after 90 days by default; it is GitHub-only SaaS with no graph.
- **turbopuffer** proves the storage blueprint (object-storage-native indexes, cache tiers) but is a search primitive, not repo-aware.

*The Sourcegraph, answer-engine, memory-engine and turbopuffer entries were checked 2026-11-22 against the primary sources cited in the [landscape research](research/team-brain-landscape.md), and are rechecked with the rest at the next milestone.*

Nothing self-hostable continuously syncs an organization's repos from their forges, serves a **precise, queryable knowledge graph** designed for AI agents, and lets the team's agents share what they learn about that code — anchored to the code it describes.

## Product

Yggdrasil is a self-hosted **Index Server** that syncs git repositories from **Forges** (GitHub, GitLab, Codeberg), builds a **Knowledge Graph** of code, history, people, docs, and forge artifacts, and serves it to AI agents over **MCP** and to humans over a **CLI** — through one curated set of **Verbs**. A shipped **Skill** teaches agents the navigation method; a **Map** verb gives them fresh per-repo orientation.

**Positioning: the precise, self-hosted team brain for code** (ADR 0007). *Precise* is the lead claim: compiler-resolved edges with Provenance on every edge (planned, M1), the `impact` Verb's answers built on them (planned, M1) and the PR Impact Report that draws on them (planned, M4, ADR 0013), and Memories anchored to stable Symbols that go stale when that Symbol's own code changes, not merely its file (planned, M3). *Self-hosted* is the second: open and AGPL; source code, graph data and Memories stay inside the deployment, and it connects out only to destinations an Admin configured: the connected Forges (for sync and the narrow Impact Report comment), allowlisted registries or a mirror for precise builds, and the configured Login Provider, with no LLM, embedding or chat provider until an Admin enables one; a sealed profile runs with no connection outside the deployment at all (planned, M1). Each clause is stated in the present tense only once its benchmark passes (Claims and evidence, below). Team-granted Visibility (ADR 0008), cross-repo scale and the Memory Audience ladder support them. The graph is the spine, and team knowledge enters only by attaching to it: Forge Artifacts, Doc Sections and ownership as derived layers, and **Memories** — what Members (human or agent) learned that the sources don't say — as anchored, attributed, lowest-trust claims that go stale when the code they describe changes. Yggdrasil does not become a company-wide answer engine; it is the code back end that agents call over MCP, as can answer engines that accept custom MCP sources (Unblocked does today).

*The world-tree connecting all the realms of your code.*

## Roles

- **Admin** — operates the deployment: connects Forges and Login Providers, writes admission rules, grants Visibility, and wires optional providers (embeddings, Ask's LLM).
- **Member** — an engineer or their AI agent, querying the graph through the CLI, MCP and the web GUI, within the Visibility their Teams grant.
- **Contributor** — appears *in* the graph (wrote or owns the code); not necessarily a Member.

## Goals (v1)

### Sync
- G1. Connect GitHub, GitLab, and Codeberg orgs/groups; auto-discover repos; include/exclude rules. Public and internal repos auto-index; **private repos are explicit opt-in** (ADR 0001).
- G2. Poll-based convergence (default 5 min, configurable) plus optional webhook accelerator (RFC 0001 §3).
- G3. Default branch fully indexed; full history by default (shallow configurable). Every open Change Request targeting the default branch of an admitted repo gets a syntactic head revision, queryable with `revision: {repo, cr: <n>}`, and a deterministic PR impact report: one revocable narrow comment on the Forge (plus an advisory status on GitHub), with the full report in the web GUI (ADR 0013).

### Knowledge Graph
- G4. Code structure with **compiler-precise** call/reference edges via SCIP indexers, tree-sitter fallback where SCIP can't reach; every edge carries Provenance + confidence (ADR 0002).
- G5. Cross-repo Dependency edges resolved through package manifests to indexed repos.
- G6. Git history layer: commits, Contributors (identity-merged across Forges via .mailmap + tagged heuristics).
- G7. Forge Artifacts: Change Requests, issues, reviews, linked to commits and code.
- G8. Doc Sections as nodes with doc→code edges; ownership from CODEOWNERS and Admin rules. No model writes to the graph: every node and edge is derived deterministically from code, git and Forge data.

### Query
- G9. One Verb set as the entire public contract — the graph Verbs search, map, node, neighbors, path, callers, callees, deps, dependents, owners, history, impact, plus the Memory Verbs remember, recall, promote, retract (G15) and the read-only `notices` (G18) — identical across CLI, MCP, HTTP, except that acts needing a step-up factor (human publishing, Admin chain withdrawal) are refused over MCP (ADR 0007). No query language (ADR 0003).
- G10. Full-text search core (code, symbols, docs, commits, artifacts); semantic search via pluggable embedding provider (off by default; when enabled the local provider is the default, external APIs explicit opt-in), shipping in M4 with question-to-files ranking (`unit: file`) and semantic `recall`. Hybrid lexical+semantic is the target end state: Cursor's published evals ([semsearch](https://cursor.com/blog/semsearch)) show grep+semantic beats either alone, with gains concentrating in large codebases — exactly our design point. Scheduled after the core graph proves out, by explicit decision.

### Interfaces
- G11. MCP over Streamable HTTP natively; `yg` CLI doubles as stdio→HTTP MCP proxy. Humans log in through a Login Provider and a passkey; agents hold tokens their principal approved, or use MCP OAuth (ADR 0009).
- G12. The Skill ships with the product, versioned with the Verb set; instructs agents to call `map` first.

### Operations
- G13. Designed and certified for **5000+ repos, 500+ Members**; object-storage-native Shards + Postgres control plane + stateless workers and query nodes (ADR 0005).
- G14. Self-hosting floor: the `yg` binary (role modes) + the stateless `yg-web` GUI image + Postgres + S3-compatible store (RustFS/Garage), via docker compose, served on two hostnames (the app and its ceremony origin) (ADR 0014).

### Memory (ADR 0007; numbered after the original goals)
- G15. Members (human or agent) `remember` a fact, decision, convention or gotcha anchored to graph nodes; `recall` it by anchor, scope or full-text query; `promote` it from the author's private overlay to a wider Audience (one or more Teams, or the Organization), and widen its Scope from repo to cross-repo; and affirm or supersede it (via `remember`) or `retract` it. Every Memory carries `asserted` trust, its author and its staleness. Derived Verbs never return Memories, and `recall` returns bodies as untrusted data — claims to verify, never instructions.
- G16. Staleness follows the code: when a published Shard revision changes an anchored node's fingerprint or removes it, its Memories are flagged stale with a reason, never silently deleted. Semantic Memory never expires by time; Episodic Memory is session-bound and expires.
- G17. Safe sharing:
  - Memories are private on write. Promotion, and affirming a stale shared Memory, are explicit, audited and limited to Members granted the right (by default human Members). By default an agent's promotion becomes a Proposal that waits in the target Audience's review queue; an Admin may explicitly grant an agent the right.
  - A Memory is recallable only by Members in its Audience, and only while every repo it anchors to is in the caller's effective view (ADR 0008).
  - Writes a secret scanner flags are rejected; quotas apply per human, their Personal Agents included.
  - Retraction suppresses a Memory everywhere, and Admin erasure deletes its body. Both go to an append-only object-storage log (object-locked where the store supports it) that is excluded from restores and replayed before reads resume.
  - Memories live in the control plane and are covered by its backups. They are the only graph knowledge that cannot be rebuilt from git and the Forges.
- G18. Notices reach people: every notice is kept in an inbox in the web GUI, with copies by Slack direct message and by email through the Admin's own SMTP relay. A copy never carries anything derived from a repo. Copies of security, widening and locked Admin notices cannot be turned off, and those notices survive a restore (ADR 0015).

## Non-goals (v1)

- Mirroring per-person Forge permissions — Visibility is granted per repository to Teams (ADR 0008, amending ADR 0001's org-visible model).
- A public graph query language (ADR 0003).
- Indexing non-default branches other than open CR heads, and running the precise pass on CR heads.
- Code review, hosting, CI or merge gating — Forges keep their jobs. Yggdrasil writes only the impact report's comment and, on GitHub by default, an advisory status (ADR 0013).
- A company-wide answer engine (ADR 0007): no ingestion of chat, ticket systems outside the Forges, or documents outside indexed repos; the Index Server synthesizes no natural-language answers and is no chat or wiki front end; the one answering surface is Ask, an optional shipped agent over the Verbs that cites what it retrieved (ADR 0010). Agents compose answers from Verb results; answer engines that accept custom MCP sources can call Yggdrasil for the code questions they can't answer.
- IDE plugins (CLI/MCP first). The web GUI is in scope: a code-first browser with Memories in the margin, from which the graph browser, the Memory workspace, web Ask, the admin console and the full impact report (drawn on the diff) are reached (ADR 0014).
- SaaS offering — self-hosted only, for now.
- Indexing local working trees / uncommitted edits (Cursor's territory) — yggdrasil serves org-truth from the default branch; the agent's local tools own working-tree truth. The Skill documents this division of labor.

## Non-functional targets

| Dimension | Target |
|---|---|
| Scale | 5000+ repos, 500+ Members, ~100M LOC org-wide |
| Verb latency | p95 < 300 ms (warm cache) |
| Search latency | p95 < 500 ms (warm), cold long-tail characterized below |
| Freshness (poll path) | change → syntactic layers queryable: p50 ≤ 8 min; precise layer when its build lands |
| Freshness (webhook path) | p50 ≤ 3 min to syntactic layers |
| Full-org re-index | overnight with ~40 workers (≈ 5000 repos × ~4 worker-min) |
| Durability | All Shards rebuildable from git + Forge APIs; Postgres is the only stateful backup target besides object storage |
| Security | Sandboxed builds (SCIP runs repo-controlled code), login and agent tokens bound by passkey (ADR 0009), default-deny external providers |

A **cold search** is the first query against a freshly published Shard with an empty local Shard cache. It includes the object-storage round-trip plus FTS segment download and unpack, so its latency scales with Shard size and object-store latency. Observed by a documented run of `cold_search_latency_is_documented` against the dev-compose MinIO with a tiny fixture Shard: cold ≈ 22 ms first search, ≈ 11 ms immediately warm — the cold premium here covers the manifest and FTS-archive fetches from the loopback object store plus a small unpack; production Shards pay the same shape scaled by segment size and store latency. The smoke test emits both figures (visible with --nocapture) and applies only a generous 30 s sanity bound to the cold path; it documents the long tail rather than making it a performance gate.

## Success metrics

- Agent adoption: graph Verb calls per agent session in dogfooding orgs (target: agents choose graph over grep ≥ 70% of navigation tasks).
- Precise coverage: % of org LOC under SCIP-precise indexing (target ≥ 60% for Go/TS/Python/Rust-dominant orgs).
- Freshness SLO attainment ≥ 99%.
- Time-to-orientation: agent answers "where is X handled and who owns it" in an unfamiliar repo in ≤ 3 Verb calls.
- Compounding memory: on a repeated-task scenario added to the docs/EVAL.md harness, an agent given a teammate's promoted Memories uses ≥ 20% fewer Verb calls and tokens than one without; 100% of Memories whose anchor changed are flagged stale before they are recalled.

### Claims and evidence

A positioning claim is stated in the present tense only once a release passes its benchmark in the EVAL harness ([docs/EVAL.md](EVAL.md#positioning-benchmarks)); until then it reads "planned (M#)". Every statement about a competitor in this PRD carries a primary source and the date it was checked, and is rechecked at each milestone. The PRD is the only living place for such statements: research notes are dated sources for it, and ADR 0007's dated correction is a frozen record, not a living comparison. Changing a benchmark threshold is a recorded decision.

- **Precise impact** (M1, per precise language): on planted Symbol removals and caller-breaking signature changes, precise `impact` at depth 1 has recall ≥ 95% and precision ≥ 90% against checker-reported breakage, and against each other arm (Yggdrasil's syntactic-only mode, Graphify OSS) is no worse on either and at least 10 points better on one. A language that has not passed is not claimed as benchmark-verified precise; its edges keep their actual Provenance.
- **Staleness** (M3): no missed fresh-to-stale transition on the commit-history replay, and Symbol-anchored Memories are falsely flagged in at most 5% of the cases where a commit changes their file but not the Symbol's normalized span.
- **Self-hosting** (M1, extended as login and the web GUI land): every outbound connection goes to a destination the Admin configured (Forges, the Login Provider, allowlisted registries, and the SMTP relay and chat platform where configured), with the server and a clean browser both captured; a sealed profile makes no connection outside the deployment.

## Milestones

v1 is M0–M5. Each milestone needs only the ones before it, and items inside one are listed in build order.

- **M0 — Tracer (GitHub, syntactic).** One vertical slice: control plane → sync → worker → Shard on object storage → query node → search/node/neighbors/history Verbs → CLI + MCP + Skill v0. Proves the architecture end-to-end.
- **M1 — Precise core.**
  1. The hub `neighbors` defects, and ADR 0012's worker work (per-stage metrics, mirror, incremental history, blob cache).
  2. ADR 0011's payload changes.
  3. One schema bump, so the fleet re-indexes once: the tuned graph, contents segment, loose files, import bindings, per-root precise outputs, stable cross-pass Symbol IDs, fingerprints, the interface hash, `TESTS` and `EXPORTS` edges, and parsed CODEOWNERS.
  4. `callers`, `callees`, `impact` and `map`.
  5. The precise pass for Go, TypeScript/JS, Python and Rust, then Java, with the impact benchmark per language.
  6. The sealed profile and the egress benchmark.
- **M2 — Organization.**
  1. The ceremony origin, login, passkeys, device grants, MCP OAuth, Personal and Service Agents, `yg-web` with the account and notices pages, the inbox with email copies, and the authority log with its restore gate (ADR 0009, 0014, 0015).
  2. Teams and Forge sync with push webhooks for GitHub, GitLab and Codeberg (the last two arrive here as Forges).
  3. Visibility with reader ceilings, widening notices and Break-glass (ADR 0008); CODEOWNERS and rule ownership with the `owners` Verb, which those notices need.
  4. The landing, Team and admin pages.
- **M3 — Shared memory.**
  1. `remember`/`recall`/`promote`/`retract`, Anchors, code-driven staleness, per-Audience Promotion and review queues, the log's Memory entries and the `notices` Verb (ADR 0007, RFC 0001 §5.1).
  2. The code view with Memories in its margin.
  3. The review page.
- **M4 — Whole graph and impact report.**
  1. History and people layers (Contributors, identity merging, the Contributor part of `owners`), Doc Sections, Forge Artifacts, cross-repo dependency resolution, `path`/`deps`/`dependents`.
  2. CR heads and the PR impact report, with its private notices (ADR 0013).
  3. Communities, the second syntactic tier (C, C++, C#, Ruby, Kotlin, PHP, Swift, Scala), commit-message search, the graph page.
  4. Semantic and hybrid search, `unit: file` ranking and semantic `recall`: embedding provider (off by default, with its own recipient, egress approvals and query check) and the vector segment.
- **M5 — Ask and scale.**
  1. Chat-account Bindings and Ask's LLM provider controls; the Ask panel with web capture; Slack: answers, capture and notice copies (ADR 0010, 0014, 0015). Waddle follows when its own prerequisites land and does not hold up v1.
  2. The 5000-repo certification run.

Until M2 lands, ADR 0001's model is in force: every token holder sees everything indexed, so an Admin admits only repositories that everyone using the deployment may see.

Memory comes after M2 because recalling one needs Audiences and Visibility, publishing one needs a passkey on the ceremony origin, and a Proposal needs a review queue. It comes before the rest of the graph because its staleness needs only M1's stable IDs and fingerprints, and because the impact report names the Memories a change would make stale.

### Release gates

A milestone is released when its suite passes and every earlier suite still does. A precise language that fails its benchmark loses only its claim (above); the safety suites (isolation, ceremonies, restore, per-Audience Memory, injection, report leakage, Ask's leak and injection gates) allow no exception.

| Milestone | Suite |
|---|---|
| M1 | ADR 0011's eval targets; precise impact per language; sealed profile and egress |
| M2 | hidden-repo isolation over every Verb and transport; every ceremony end to end; a restore drill; the egress run extended to login and the GUI |
| M3 | staleness replay; recall of a planted injection; per-Audience Memory; the compounding-memory scenario; the restore drill's Memory cases |
| M4 | the report leakage suite; hybrid against lexical search; freshness SLO |
| M5 | Ask's release gates (ADR 0010); the 5000-repo run with published numbers |

Dogfooding (agents prefer the graph over grep for the navigation tasks a milestone claims) is recorded at M1, M3 and M4 and does not block.

### Parity decisions

Gaps against comparable tools ([matrix](https://github.com/randax/yggdrasil/blob/8cd44f9/docs/research/parity-matrix.md), [decision](https://github.com/randax/yggdrasil/issues/135)):

| Gap | Decision | Where |
|---|---|---|
| MCP OAuth | close: Yggdrasil is the authorization server, consent is ADR 0009's passkey page, tokens are Personal Agent tokens | M2 |
| Semantic and hybrid search, file ranking | close: `search` modes and `unit`, semantic `recall` | M4 |
| Callers, callees, impact; path | keep | M1; M4 |
| Language breadth | close in part: precise Java; a second syntactic tier | M1; M4 |
| Cross-repo edges | keep: manifests and import bindings, with SCIP monikers where only precise can see | M4 |
| Tests for a Symbol; exports | close: `TESTS` and `EXPORTS` edges | M1 |
| Communities | close: Leiden over confidence-weighted CALLS and IMPORTS | M4 |
| Commit-message full text | close: `search` `kind: commit` | M4 |
| Push freshness | close: push webhooks; polling stays the truth | M2 |
| Regex and diff-content search | defer | after v1 |

## Post-v1 directions

- Per-person visibility by mirroring Forge ACLs (revisits ADR 0008).
- LLM-extracted Concepts. Removed from v1: ADR 0010 keeps the Index Server from ever sending code to a model, and bulk extraction would need its own egress, budget and restore design.
- Regex and diff-content search over the stored contents (a `trigram` segment is reserved, ADR 0012), and precise languages beyond M1's five, driven by demand.
- Org-local feedback-trained retrieval (graph Verb traces only; Memory Verbs contribute operational metadata, never bodies or queries, RFC 0001 §5.1): with opt-in telemetry, learn from this deployment's Verb-call traces which results actually helped agents, and rerank/fine-tune the embedding provider on it — Cursor's training loop, applied per-deployment instead of centrally.

## Risks

- **SCIP indexer maturity varies by language** — mitigated by the syntactic fallback and provenance tags (ADR 0002).
- **Builds are arbitrary code execution** — mitigated by containerized sandboxes with controlled egress; this is the security-critical surface.
- **Scope weight** — mitigated by tracer-bullet staging: six milestones, each resting only on earlier ones and each ending in a release gate.
- **Identity merge errors** (Contributors across Forges) — merges are tagged and reversible like all inferred data.
- **Memory leakage, poisoning and injection** — a promoted Memory reaches its whole Audience (ADR 0008), so a careless claim, a wrong claim or an instruction aimed at other agents spreads. Mitigated by:
  - private-on-write, with Promotion restricted and audited;
  - secret scanning and quotas;
  - `asserted` as the lowest trust level, with bodies returned as untrusted data;
  - code-driven staleness;
  - Visibility- and Audience-bound recall;
  - retraction and Admin erasure.
- **Agents acting under human credentials** — an agent that reaches a human's token can bypass the promotion gate. Mitigated by agent-only tokens for `yg mcp`, Skill guidance and an interactive step-up credential for human publishing acts (RFC 0001 §5.1). The server cannot fully verify who is at the keyboard, so the residual risk is stated, not hidden.
- **Competitive window** — Graphify Cloud and Copilot Memory iterate quickly on adjacent ground, and Graphify Cloud already documents anchored memory with a stale flag ([checked 2026-11-23](https://docs.graphify.com/platform/memory.md)). Being first with Memory is no longer the mitigation. The mitigation is the precise lead and its proof: the positioning benchmarks under Claims and evidence, run against Graphify OSS on the same corpus and reported as "Graphify OSS" with its version, never as Graphify or Graphify Cloud, with each language claimed only once it passes.

## License & development

AGPL-3.0, developed in the open; DCO/CLA retained for a future dual-licensing option. Self-hosters are the first-class audience — the Codeberg of code intelligence, not the next SaaS.
