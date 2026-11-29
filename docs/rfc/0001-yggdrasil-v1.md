# RFC 0001 — Yggdrasil v1 Technical Design

Status: Proposed · Date: 2026-06-10 · Author: Øyvind Randa
Scope: full v1 design (milestones M0–M5). Requirements live in the [PRD](../PRD.md); component overview in [ARCHITECTURE](../ARCHITECTURE.md); vocabulary in [CONTEXT.md](../../CONTEXT.md). Comments welcome on everything; **Open questions** at the end are genuinely open.

This RFC is the integrated reference: schema, parameters, state machines, layout and rollout. An ADR that decides a rule states it in full and gives the reasons; here it gets a sentence and a link. Where they disagree, the ADR wins on what was decided and this RFC on names, tables and parameters, and the disagreement is a bug to fix in both.

## 1. Summary

A Rust workspace producing one binary, `yg`, that is simultaneously the server (`yg serve --role=api|worker|ask|all`), the Admin/Member CLI, and a stdio MCP proxy (`yg mcp`). Stateless API/query nodes and indexing workers around Postgres (control plane) and S3-compatible object storage (immutable per-repo Shards). A second, stateless image, `yg-web`, renders the web GUI behind it (ADR 0014), and Ask is an optional role that calls the public API like any client (ADR 0010). The v1 contract targets twelve graph Verbs, four Memory Verbs (ADR 0007) and the read-only `notices` (ADR 0015) over REST + MCP; M0 currently serves four.

## 2. Control plane schema (Postgres)

The whole v1 schema, by area, with the milestone that adds each. Columns a rule does not depend on are left out. † marks an authority record: the acts that change it are revision-ordered, decided in the transaction that checks them, logged and covered by the restore gate (§5.2). What is logged is the act and its ids, never a secret, a token hash, a challenge or an address, and never an observation: last-used and last-login times, Forge-derived rows and their expiry, pending ceremonies and view epochs are not logged, because a restore treats them as unconfirmed or invalid anyway (ADR 0009).

```sql
-- Forges, repos, jobs (M0; CR tables M4)
forges(id, kind /* github|gitlab|codeberg */, base_url, token_ref, write_token_ref?, world_readable bool†,
       rate_budget)                                 -- write credential and attestation: ADR 0013
repos(id, forge_id, remote_id, slug, default_branch, last_synced_commit,
      forge_visibility, forge_visibility_observed_at, forge_visibility_expires_at,
      discovery_state /* discovered|included|excluded */,
      visibility /* open|restricted */†, sticky_restricted bool†, prior_visibility?†)  -- ADR 0008, M2
rules(id, forge_id, pattern, action /* include|exclude */, applies_to_private bool,
      admits_private_as_open bool)†
jobs(id, kind, repo_id, state, lease_until, attempts, run_after, finished_at)
publish_seq(value)                                  -- advanced by every pointer swap (ADR 0012)
shards(repo_id, revision, manifest_key /* per upload incarnation */, commit_sha,
       provenance_level /* weakest across Precise Roots */, published_at,
       valid_from_seq, valid_to_seq)                -- pointer history by publish sequence (ADR 0012)
precise_outputs(root_input_hash, scip_digest, sandbox_digest, outside_files, state, attempts, retry_at)
cr_heads(repo_id, cr_number, head_sha, generation, state /* pending|live|not_resident|too_large|closed|ineligible */,
         revision, manifest_key, merge_base, lease_until)          -- per-CR pointer (ADR 0013)
impact_comments(repo_id, cr_number, forge_comment_id, drew_on_repos /* union since last delete */,
                authority_generation, last_visible_change_at)     -- ADR 0013
report_runs(repo_id, cr_number, computation, inputs, result_ref, hunks)                -- M4
report_intents(repo_id, cr_number, sequence, outcome)              -- index of ADR 0013's intent journal, M4

-- Cross-repo (ADR 0012; resolution M4) and people (M4)
packages(id, ecosystem, name)
repo_packages(repo_id, package_id, version_range, relation /* provides|depends */)
xrepo_edges(from_repo, to_repo, via_package_id, kind)
xrepo_exports(key /* import binding | version-free moniker */, provider_repo, revision,
              denotes /* symbol_id | forwarded binding */, valid_from_seq, valid_to_seq)
xrepo_refs(key, from_repo, revision, kind,
           symbols_any, symbols_precise, symbols_syntactic, valid_from_seq, valid_to_seq)
              -- written in the pointer-swap transaction with repo_packages/xrepo_edges,
              -- which carry the same sequence range; kept for retention (ADR 0012)
contributors(id, display_name)
identities(contributor_id, kind /* email|forge_account */, value, merge_provenance, evidence_repo_id)

-- Identity and credentials (M2, ADR 0009; † except where noted)
members(id, kind /* human|personal_agent|service_agent */, name, principal_member_id?,
        service_purpose? /* ordinary|on_behalf_of (Ask, ADR 0010: no Teams, acts only for bound askers) */,
        is_admin /* no|pending|active */, recovery_generation, credential_generation)
member_suspensions(member_id, source /* admission|liveness|scim record|admin */, since)
login_providers(id, kind /* oidc|github */, issuer, login_allowed, mfa_evidence, pending_policy,
                address_claim, sso_claim?)
login_identities(id, member_id, provider_id, stable_key, verified_by /* self|admin, unconfirmed */,
                 last_login_at, liveness_expires_at, sso_value, sso_asserted_at, sso_expires_at, rekey_pending)
admission_rules(id, provider_id | forge_namespace, match, written_by)
admissions(login_identity_id, source /* rule|approval|bootstrap */, expires_at?, revoked_at)
pending_logins(provider_id, stable_key, expires_at)                -- not †
directory_records(provider_id, tenant, stable_id, active, revision, tombstone)     -- SCIM
passkeys(id, member_id, credential_id, grade /* member|hardware */, attestation, enrolled_at, removed_at)
member_tokens(id, member_id, kind /* exists from M0 without kinds; M2 replaces it */ /* web_session|human_cli|personal_agent|service_agent */,
              hash, approved_by_session?, generation, expires_at, last_used_at, revoked_at)
oauth_clients(id, metadata, redirect_hosts)                        -- MCP OAuth (M2)
device_grants(id, user_code_hash, requested_kind, agent_member_id?, approved_by?, observed_source,
              generation, state /* pending|approved|redeemed|cancelled */, expires_at)
              -- not † while pending; an approval, redemption or revocation is an act and is logged
enrolment_links(hash, member_id, purpose, bound_identity, recovery_generation, expires_at, used_at)
              -- not †: every link dies in a restore; recovery_generation on members is †
pending_acts(id, member_id, credential_id, act, arguments, challenge, expires_at)      -- step-up hand-off; not †
forge_links(forge_id, account_id, member_id, set_by /* self|admin */, sso_state, existence_expires_at)
sso_matches(forge_id, namespace, provider_id, claim)

-- Teams and Visibility (M2, ADR 0008; † for rows an Admin, Maintainer or Member made)
teams(id, name, forge_id?, forge_team_id?)
team_members(team_id, member_id, source /* forge|local|admin */, observed_at, expires_at)
team_unclaimed(team_id, forge_id, account_id)
team_maintainers(team_id, member_id)
promote_rights(member_id, audience /* team id | organization */, granted bool, set_by)
              -- absent row = default: yes for a human in that Audience, no for an agent
team_grants(team_id, repo_id, source /* forge|admin */, observed_at, expires_at, suspended bool)
local_revokes(kind /* grant|membership */, team_id, repo_id | member_id, made_by)
ownership_rules(id, repo_pattern, path_pattern, team_id)            -- CODEOWNERS entries live in the Shard
break_glass_sessions(id, member_id, token_id, repo_ids, reason, expires_at, ended_at)

-- Not authority
view_epochs(member_id, epoch)                                      -- advanced when an effective view changes, M2
audit_log(id, actor_member_id, act, subject, reason, at)           -- body-free, M2
cursors(id, requester, view_fingerprint, revisions | publish_seq, request_shape, state, expires_at)  -- ADR 0011, M1

-- Memories (M3, §5.1)
memories(id, author_member_id, kind /* semantic|episodic */, scope /* session|repo|cross_repo */,
         session_id, state /* held|active|retracted|erased */, body, supersedes,
         capture_provenance?, expires_at, created_at)
anchors(memory_id, node_id, repo_id, forge_id, remote_id, node_kind, path, name, fingerprint)
memory_shares(memory_id, audience, promoted_by, proposal_id?, unverified bool, at)
baselines(memory_id, audience /* team id | organization | private */, anchor_id, fingerprint,
          stale_reason /* null|changed|removed */, stale_basis /* precise|syntactic */, stale_revision)
affirmations(memory_id, audience, actor_member_id, fingerprints, at)
proposals(id, memory_id, audience, scope?, suggested_reviewer?, proposer_member_id,
          expected_head_id /* null = none */, baseline /* per anchor: fingerprint, stale_reason,
          stale_basis, stale_revision; copied when opened */,
          state /* pending|accepted|rejected|cancelled */, decided_by, created_at, decided_at)
                                                    -- one pending per (memory, audience)
displacements(correction_id, audience, displaced_memory_id, correction_repos, lifted_by, lifted_at)
memory_events(memory_id, actor_member_id, action, audience?, at)   -- audit, body-free

-- The log (M2, §5.2)
log_outbox(position /* global commit order */, commit_id, entry /* one per act */, sent_at)
log_position(generation, next_outbox_position /* the counter row */, contiguous_sequence, authority_revision)

-- Notices (M2, ADR 0015)
notices(id, kind, tier /* security|widening|admin_locked|admin_operational|optional */, act_id,
        subject /* repo|memory|credential|condition|member + id; one per row */,
        recipient_member_id /* null = held */, held_for, detail /* not logged; null once rebuilt */,
        created_at, read_at, pinned_at)                  -- id is a random UUID
notice_copies(id, notice_id, channel, endpoint /* binding or address snapshot */, generation,
              batch_id, state /* pending|sent|failed|suppressed */,
              attempts, next_attempt_at, failure, sent_at)
notice_preferences(member_id, kind, channel, enabled, cadence)
notice_conditions(id, kind, subject, started_at, cleared_at)
delivery_addresses(login_identity_id, address, ordering /* ID token issue time, or GitHub request sequence */, in_use)
notice_ops_route(channel_binding, set_by, set_at)†    -- cleared by a restore the log cannot prove it through
revoke_links(hash, device_grant_id | chat_binding_id, generation, expires_at, used_at)

-- Model recipients (embeddings M4, Ask M5; ADR 0010)
model_recipients(id, use /* embeddings|ask */, provider, endpoint, tenant, locality /* external|in_deployment */,
                 model, key_ref)†
egress_approvals(repo_id, recipient_id, approved_by, reason)†

-- Ask (M5, ADR 0010)
surfaces(id, agent_member_id, kind /* slack|waddle|web */, installation, public_fallback bool)†
chat_bindings(surface_id, platform_user_key, member_id, set_by, generation)†
shared_accounts(surface_id, platform_user_key)†
team_channels(surface_id, conversation, team_id)†
nonreader_bots(surface_id, app_id, installation)†
ask_grants(id, member_id, session_id, purpose /* question|capture search|save|undo */, expires_at)
ask_invocations(platform_event_id, conversation, message_ref?, state)   -- body-free
ask_answers(id, asker, surface_id, ceiling, cited_ids, tokens, abstained, at)   -- body-free audit
ask_transcripts(answer_id, body, sources, expires_at)                   -- only if an Admin opted in
ask_budgets(scope /* organization|member|surface fallback */, limit, spent, period)
```

Memories (§5.1) are the only knowledge in the control plane that cannot be rebuilt from git and the Forges. A Memory's body and Anchors (targets and original fingerprints) are immutable once written, and every content change is a new Memory linked through `supersedes`, so a Memory id *is* a version and a supersession chain is its history. What changes is its state, its Scope (only from `repo` to `cross_repo`), the Audiences it is shared with, and each Audience's baseline. Memory ids are random UUIDs generated at write time, never a database sequence, so they are never reused across restore histories; replay ignores a retraction or erasure whose Memory is absent from the restored database rather than guessing a target.

Job queue = `SELECT … FOR UPDATE SKIP LOCKED` with leases; priorities favor incremental over backfill. No Redis/Kafka in v1 — Postgres is enough at 5000 repos and removing a dependency beats theoretical throughput.

## 3. Sync protocol

- **Discovery loop** (per Forge connection, ~hourly + on demand): list orgs/groups → upsert `repos` with `discovery_state`. Public/internal → `included` unless an exclude rule matches; private → `discovered` until an include rule with `applies_to_private` covers it (ADR 0001). From M2 an admitted repo is Open or Restricted, by default Open if public or internal on the Forge and Restricted if private; a Forge change only narrows, and Open-to-Restricted is sticky (ADR 0008). Rule precedence is longest matching glob first, then newest rule for equal-length matches.
- **Poll loop** (default 5 min/repo, jittered, conditional requests): compare branch head via cheap API call; on change enqueue `fetch`. Rate budgeting per Forge token; backoff on 429/abuse signals.
- **Webhook receiver** (M2, optional accelerator): push events enqueue an immediate, debounced fetch and index; from M4, CR and issue events the same jobs as polling; team and permission events only an early re-poll of what they name, never a delta. Verified per Forge; idempotent with poll (poll is truth, webhooks are latency).
- **Access sync** (M2): Teams, membership, repo grants and repo visibility per connection, every 5 minutes, lapsing when not reconfirmed within 30 (both configurable); a poll older than a committed observation is discarded (ADR 0009). Its service credential is separate from the optional write credential the PR impact report uses (ADR 0013).
- **Fetch job**: incremental fetch into a persistent, bare, blobless partial clone on the worker (full commit and tree history; blobs fetched on demand for the tree being indexed; `--depth` per-repo override) (ADR 0012). Forge Artifacts synced via API cursors (updated-since), normalized to common shapes (Change Request, Issue, Review). From M4, for each open CR targeting the default branch, the head ref (`refs/pull/N/head`, `refs/merge-requests/IID/head`) is fetched into the same mirror, newest push only (ADR 0013).

## 4. Indexing pipeline

Two-pass per change (ADR 0002):

**Pass 1 — syntactic (target: minutes).** tree-sitter parse of every file whose blob misses the per-blob extraction cache (keyed by blob id, language, and extractor, grammar and schema versions; ADR 0012): Symbols, heuristic call/import/extends edges with confidence; markdown → Doc Sections + `MENTIONS` edges (lexical match against symbol names, tagged); CODEOWNERS → `OWNS` edges; `git log <previous>..<new>` delta merged with the previous revision's unfiltered commit/path facts, projected onto the current tree at compose (full walk after a force-push or rewrite) → commits, `TOUCHES`/`AUTHORED` edges; manifest parse → `packages`/`repo_packages`/`xrepo_edges`. Every candidate at an ambiguous call site is stored; calls through imported names are kept as external evidence keyed by import binding, and exported bindings are recorded. Publishes a complete Shard immediately, using the stored precise output of every Precise Root whose input hash still matches. Every job records per-stage timings.

**Pass 2 — precise (target: same hour).** Language detection → SCIP indexer matrix (M1: scip-go, scip-typescript, scip-python, rust-analyzer/scip, then scip-java; others after v1, driven by demand). M4 adds a second syntactic tier (C, C++, C#, Ruby, Kotlin, PHP, Swift, Scala) to pass 1, at call-edge depth. Runs in a sandbox: container, read-only source, egress allowlist (package registries), no credentials, CPU/mem/time limits, per-language dependency caches (e.g. shared module/crate caches) to hit the ~4-min average. Builds run per Precise Root (the unit each ecosystem builds) whenever the current revision has no stored output matching the root's input hash (its files, manifest and lockfile, workspace-level build inputs, sandbox image, indexer version, and in-repo dependency roots' hashes, with cycles hashed as one unit). Raw SCIP output is stored by its own digest and found by the root's input hash; precise evidence is derived from it per schema and ingest version → a compose job publishes a new revision of the desired head in which precise evidence replaces syntactic evidence per call site, in files the root owns and its build indexed. Publication holds a per-repo lease and compare-and-swaps on the base revision and the desired-head generation. Infrastructure failures retry until success; deterministic failures retry daily or on Admin request, the root staying syntactic and surfaced per root in admin status (ADR 0012).

**CR heads (M4).** Each eligible CR head is built as a complete syntactic revision (changed files parsed, the rest from the blob cache, unchanged Precise Roots reusing stored precise output) under a per-CR pointer, never current: no Memory staleness checks, no cross-repo rows. Each CR pointer has its own generation and lease; the poll loop lists open CRs per repo independently of default-branch changes. Head builds queue below default-branch jobs, with CRs by human authors with write access or a linked Member first, bot accounts next and others last; limits are 50 live heads per repo (30 reserved for those human authors, at most 10 for bot accounts), 30 days idle and 5,000 changed files, all Admin-configurable. Each head carries a change set and its own export, reference and package facts. The report's graph result is the `impact` Verb on the head seeded with the change set, deterministic in its inputs, recomputed on push, on narrowing, when the merge-base moves and hourly on drift when a dependency changed; the reporter, a built-in server principal, posts one revocable comment per CR and, on GitHub, an advisory status with fixed content (ADR 0013).

**Cross-repo linking (facts recorded from M1, resolved in M4).** A call into another repo is keyed by its import binding (ecosystem, provider-facing import specifier canonicalised through the referencing root's alias tables, imported name path), which both passes derive; only references the precise pass alone can see are keyed by version-free SCIP moniker. Shards resolve external edges per view at read time (ADR 0012). Workers emit `provides`/`depends` package facts, which the control plane resolves to `xrepo_edges` for `deps` and `dependents`, and per-revision `xrepo_exports` and `xrepo_refs` rows, which bound symbol-level cross-repo fan-out (`callers`, `impact`) to the repos that reference the Symbol, filtered to the caller's view and read at one pinned set of revisions (ADR 0012).

**Identity merge (M4).** Same email or .mailmap entry ⇒ merge (provenance `extracted`); same forge account across Forges via profile URLs ⇒ merge (`extracted`); name+similar-email heuristics ⇒ merge (`inferred`, reversible via `identities.merge_provenance`).

**Embeddings (M4).** `embed` jobs are planned to chunk code along Symbol and Doc Section boundaries — the graph gives semantic chunking for free, no line windows — and produce the vector segment for the next Shard revision. The provider API, local model, and inference runtime are deliberately deferred to M4 benchmarking; external API providers remain opt-in and follow ADR 0010's egress set and locality. Hybrid lexical+semantic is the deliberate end state: Cursor's semsearch evals report grep+semantic beating either alone (12.5% mean accuracy gain, growing with codebase size), and the effect concentrates at exactly our scale. Scheduled M4 by explicit decision — the core graph proves out first. Vectors are scored per repo before the merge, as lexical scores are.

**Communities (M4).** Leiden over confidence-weighted CALLS and IMPORTS edges, per repo, stored as `Community` nodes and shown through `map` and `node`. No model takes part in building the graph.

## 5. Graph schema

Node kinds: `Repo, File, Symbol, Package, Commit, Contributor, Team, ChangeRequest, Issue, Review, DocSection, Community`. `Team` in the graph is a Forge team named in CODEOWNERS; Yggdrasil's own Teams are control-plane records (§2).

Edge kinds (all carry `provenance ∈ {precise, syntactic, extracted, inferred}` + `confidence ∈ [0,1]` + locations where applicable):

```
DEFINES        File → Symbol            CALLS         Symbol → Symbol
REFERENCES     Symbol/File → Symbol     IMPORTS       File → File/Package
EXTENDS        Symbol → Symbol          IMPLEMENTS    Symbol → Symbol
DEPENDS_ON     Repo → Package/Repo      PROVIDES      Repo → Package
TOUCHES        Commit → File            AUTHORED      Contributor → Commit
TESTS          Symbol/File → Symbol     EXPORTS       File → Symbol
MEMBER_OF      Symbol → Community
OWNS           Contributor/Team → File/Dir
MENTIONS       DocSection/Issue/ChangeRequest → Symbol/File
PART_OF        ChangeRequest → Commit   CLOSES        ChangeRequest → Issue
```

Node IDs are stable content-derived strings (`repo:github.com/acme/api`, `sym:<…>`, `doc:<repo>:<path>#<heading-slug>`), so Shard rebuilds don't invalidate references held by agents mid-session. The exact Symbol ID form is settled in M1 under one constraint (ADR 0007): it stays stable across the syntactic and precise passes and across package versions, so a raw, versioned SCIP moniker is an attribute of the Symbol, not its ID. Each node also carries a content fingerprint — the hash of its normalized defining span for a Symbol, the blob hash for a File, the section text hash for a Doc Section (when Doc Sections land in M4). A Symbol also carries an interface hash of its declaration (ADR 0013). The span and its normalization come from the tree-sitter parse in both passes, so a node's fingerprint is identical across passes for the same blob. Stable Symbol IDs and fingerprints arrive with the M1 schema bump.

### 5.1 Memories (M3, ADR 0007, 0008)

Memories are control-plane records, not Shard nodes; derived Verbs never return them. Their trust level is `asserted`, a control-plane type kept separate from the Shard `Provenance` enum (and its `shards.provenance_level` CHECK), which stays four-valued.

**Anchors.** A Memory has one or more Anchors to a Symbol, File, Repo or (once Doc Sections land in M4) Doc Section of the default branch; `remember` refuses a CR-head Anchor (ADR 0013). Each Anchor stores the node ID plus kind, path, name, the repo's immutable Forge identity (`forge_id`, `remote_id`) and a fingerprint. Anchorable node references carry the repo's Forge identity, and the writer submits it with every Anchor; `remember` refuses an Anchor whose identity does not match the admitted repo, or whose repo is outside the writer's effective view, with the error for an unknown one. The writer also supplies the fingerprint it reviewed; `remember` compares it with the published one atomically and records the new Memory as stale on a mismatch, so a claim about code its author never saw is never presented as current. Commits and Contributors are not anchorable: they never change, so they could never go stale. Repo Anchors carry no fingerprint and never go stale. A Memory must anchor every repo whose content its body discloses, Open and Forge-public ones included (ADR 0008); this is a recorded obligation, not something the server can verify.

**Scope** says where a Memory is recalled.

- Episodic Memory always has `session` scope, and `session` scope is Episodic only. It is bound to a client-supplied `session_id` owned by the writing Member, given an `expires_at`, and never promotable. Its body and search entries are purged within a bounded retention period after expiry (configurable, default 7 days), which releases its quota, and the same cutoff is applied on restore. Every `recall` mode omits it unless the caller supplies the same Member and `session_id` before expiry.
- `repo` scope requires every Anchor to be in that repo. Anchors across repos require `cross_repo`.

**Audience** says who may recall it: its private overlay (the author and, between a human and their Personal Agents, each other), plus every Audience it has been promoted to. `recall` returns a Memory to a Member only while they are in one of its Audiences or its overlay *and* every anchored repo is in their effective view, with the Forge identity the Anchor recorded; a different repository at the same slug is a new repo. Leaving an Audience, losing a repo, or an Admin excluding one hides the Memory without deleting it.

**States.** Nothing but this is a state of a Memory: being shared is a row per Audience, being proposed a pending Proposal, being displaced a record per correction and Audience, and being stale a property of a baseline.

| State | Entered by | Leaves by |
|---|---|---|
| `held` | an Ask capture; recalled by no one; at most 100 a Member (ADR 0010) | its author accepts it → `active`; undoes or discards it → `retracted`; 30 days → `erased` |
| `active` | `remember`, or accepting a capture | `retracted`, `erased` |
| `retracted` | the author, its principal, or an Admin's chain withdrawal | `erased` |
| `erased` | an Admin, or a held capture's expiry | – |

Each is a conditional change, so the first wins, and each retraction and erasure is logged. Held and Episodic expiry are cutoffs computed from the record's own times: they are applied again after a restore, before Memory reads open, without an Admin act.

**Staleness.** Each Audience of a Memory, and its private overlay, has a *baseline*: the fingerprints it was last vouched for at. When a Shard revision is published, every baseline of every Memory anchored in that repo is compared with the *new* revision only, never with an older Shard that GC may have deleted. A changed fingerprint sets that baseline's `stale_reason = changed`, a missing node `removed`, with whether the Anchor was precise or syntactic-only when checked. This happens in the Postgres transaction of the `shards` pointer swap, so no reader sees the new code with an unflagged Memory.

- **Shares that count.** Freshness, Audience names, heads and baselines are computed only from shares that are verified (§5.2) and whose Audience the reader is in. A share outside that changes nothing the reader sees.
- A reader sees a shared Memory as fresh when every Anchor is fresh in the baseline of at least one such Audience. The private baseline decides only for a Memory that is not shared, and for its author or an overlay reader in none of its Audiences.
- Going stale reaches every Audience whose baseline the new revision differs from; an affirmation reaches only its own. A stale baseline stays stale until it is affirmed, even if the code returns to what it was. Ask, the margin, recall and the impact report use the reader's result. The review page, its badge and staleness notices are per Audience instead: a holder of an Audience's right is shown the Memory while *that* Audience's baseline is stale, even where another Audience makes it fresh for their own reading.
- A Promotion never clears or sets staleness. A direct one starts the new Audience from a baseline the step-up page names: that of one of the actor's counting Audiences (above), fresh before stale, the Organization first, then by Team id, or the private one where the actor has none. An accepted Proposal starts it from the baseline copied when it opened, chosen the same way for its proposer, which its reviewers are shown with its present staleness. A copy keeps every `stale_reason` it carries and gains one wherever the published revision now differs, so neither path turns a stale Memory fresh, even if the code has returned to what it was.
- Every insert or change of a baseline compares it with the published revision under the same per-repo lock the pointer swap takes, so a publish in flight can neither miss a new baseline nor leave an obsolete one fresh. A publishing act whose shown staleness changed before it commits is refused and shown again.

**Authority.**

- A private Memory may be promoted, proposed, affirmed or retracted only by its author, or by the principal of the Personal Agent that wrote it, and only while they can recall it: authorship opens nothing once an anchored repo has left their view. Affirming the private baseline uses the same atomic fingerprint check as any affirmation, and a Memory with a pending Proposal cannot be affirmed privately. A Personal Agent that only reads its principal's Memory through the overlay may supersede it, and nothing else.
- The **promote right** is held per Audience: one per Team, one for the Organization. Human Members of an Audience hold it by default; agents hold none. A Team Maintainer grants or revokes their Team's right for its human Members, with a passkey step-up; granting any agent the right, and every grant for the Organization, is an Admin act with a hardware-key step-up. Each is audited per Audience; revoking needs the same role. An agent granted the right publishes over MCP with no step-up, which is what that grant means. The right is checked when an act is completed, not when it was prepared.
- **Promoting.** A Promotion names one Audience and, only to widen it, a Scope (`repo` to `cross_repo`). Completing one needs that Audience's right, every anchored repo in the actor's view, and attests that the content is fit for that Audience. A Memory already shared may be promoted to a further Audience by any holder of that Audience's right who can recall it. Each added Audience is its own Promotion, and nothing narrows an Audience except retraction.
- **Proposing.** An author or principal without the right for the target opens a Proposal to that Audience, with a fresh id and optionally a suggested reviewer, who is notified first if they may decide it. It waits in the Audience's review queue. It records the target Audience's published head (below) as its proposer could recall it, and a copy of the baseline the proposer reads the Memory by, staleness included. Its body, Anchors and existence are readable only by its author and principal and by the Audience's right-holders, each only while they can see every anchored repo; decisions are by Proposal id, the first one settles it, and a decision on one no longer pending is refused, so an approval never applies to a later resubmission. One holder losing the right only loses sight of it. A Proposal is cancelled when its author or principal withdraws it, the Memory is retracted or erased, the proposer is suspended or deleted, the Audience is deleted or has no holder left, or Postgres is restored; a reviewer sees every case as withdrawn, and only the proposer is told which. Nothing else cancels one: a change its reviewer cannot see never moves it. Acceptance is refused, and a fresh Proposal needed, when the recorded head is one the reviewer could recall were it active (they are in its Audience and see its repos) and it is no longer their published head. Proposing again to the same Audience returns the pending Proposal. Proposing to an Audience the Memory already reaches looks the same to a proposer who is not in it, and accepting adds nothing. A rejected or cancelled Proposal leaves the Memory where it was: private, or shared with the Audiences it already had. An agent's `promote` without the right is always a Proposal, which is how agent-written knowledge reaches the team.
- **Affirming** a shared Memory clears staleness for the one Audience the act names, whose right the actor holds; affirming for several is several acts, which one step-up page may show together. It needs every Anchor to resolve in the actor's view, and compares the fingerprints they reviewed with the published ones under the lock above: on a match they become that Audience's baseline and an `affirmations` row is appended, on a mismatch the Memory stays stale and only `memory_events` records it. Without the right, an affirmation is recorded and changes nothing. The Anchor's original fingerprint is kept as evidence of what the claim first described. A `removed` Anchor cannot be affirmed; the Memory is superseded or retracted.
- **Retracting.** The author, or the principal of the Personal Agent that wrote it, retracts the named Memory only, from every Audience at once, never the Memories it supersedes. Withdrawing a whole supersession chain, and erasure, are Admin acts with a hardware-key step-up (ADR 0009) that record the Admin as actor.
- **Step-up.** For a human Member, completing a Promotion, accepting a Proposal, reinstating and affirming a shared Memory each need a passkey step-up by browser hand-off, which shows the exact act and the head it displaces (ADR 0009). MCP accepts only agent tokens and cannot carry a step-up, so human publishing acts, and an Admin's `retract` with `chain`, exist only on REST, the CLI and the GUI — the one deliberate exception to transport parity (ADR 0007). An author's ordinary `retract` keeps parity. Admin, Team Maintainer and Visibility acts, and what they need, are ADR 0008's and ADR 0009's.
- An inaccessible target is refused with the same error as an unknown one, everywhere. Every transition is written to `memory_events`.

**Supersession.** A superseding Memory may target only an active Memory its writer can currently recall, their own included. It is private, and changes nothing for anyone else, until it is promoted.

- **What a caller sees.** Of each chain, a caller gets the newest version they can recall, by creation time and then id, so one head; where two Teams corrected the same Memory, a reader in both gets the newer (ADR 0008). Older versions and siblings come only with `history`. Versions they cannot recall, and links to them, are omitted without placeholder or count.
- **Displacement** belongs to the correction's readers. When a correction is promoted to an Audience, each version it supersedes, directly or through the chain, gets a displacement record for that correction and Audience. A version is omitted for a caller who is in that Audience and can see every repo the correction anchors, unless `history` is set. This holds after the correction is retracted or erased: it was judged wrong, so it does not come back unreviewed. A caller outside that Audience, or who cannot see the correction's repos, is unaffected, so nothing reveals a hidden correction. A Member who leaves the Audience sees the older version again.
- A displacement lapses for a reader who cannot see the correction's repos, also when nobody can any more (an excluded or deleted repo, a lapsed grant). The older version then returns, unreviewed, rather than reveal that something hid it. That is accepted.
- **Reinstating.** `promote` with `reinstate` lifts, for one Audience, that Audience's displacement records of the version whose correction's repos the actor can see and whose correction is no longer active or no longer shared with that Audience. It needs that Audience's right and step-up like any Promotion, the version must be one the actor can recall with `history`, and it does not itself share the version with that Audience. While an active correction shared with that Audience, which the actor can recall, still displaces it, the act is refused: they retract it or write a newer one. Another Audience's records are neither lifted nor consulted. The outcome, receipt and audit row with nothing to lift are the same as when records exist that the actor cannot see.
- **Heads are the target's.** The *published head* for an Audience is the newest version shared with that Audience or the Organization that the actor can recall, leaving out the Memory being published and every private version; the actor's other Teams play no part. Every act that publishes (a Promotion, an accepted Proposal, a reinstatement, an affirmation of an unverified share) names the published head its actor reviewed, possibly none, and is refused if it has changed, or if it is not an ancestor of the Memory being published (a reinstatement excepted): whoever approves sees what it would displace, and a correction that lost a race is rewritten against the winner. A version the actor cannot recall never causes a refusal; the act succeeds as its sibling (ADR 0008).

**Under a reader ceiling** (Ask, ADR 0008), the newest version, displacement and freshness are judged as for one reader in exactly the ceiling's Audiences with exactly its repos, so a channel's answer never depends on which of its readers asked. For a direct message and the web Ask box that reader is the asker, without the private overlay.

**Untrusted content.** `recall` returns bodies as data marked untrusted. The Skill instructs agents to treat a Memory as a claim to verify against derived Verbs, never as an instruction, and the eval suite includes a promoted Memory containing an injected instruction.

**Abuse limits.** Writes are rejected when a secret scanner flags the body. Write-rate and storage quotas count superseded Memories too and are charged to a principal's shared budget across all their Personal Agents; body size, Anchor count and `recall` result size are bounded.

**Telemetry.** Memory Verbs contribute only operational metadata to logs, metrics, traces and any training input: Verb name, outcome, latency and counts. Bodies, free-text `recall` queries and step-up material are never captured, including for rejected requests; a secret-scanner rejection logs the rule id, never the matched text.

**Recall search.** Full-text `recall` runs on Postgres full-text search over Memory bodies and ranks separately; M4 adds a semantic mode. Neither is merged into `search`'s ranking. Embeddings have their own recipient, with ADR 0010's locality, egress set, per-repo approvals, widening notices and restore rule, from M4. Only code and bodies in that recipient's egress set are embedded. A query about to be embedded externally passes ADR 0010's question check; where that blocks it, the request runs lexically and says so, to its caller alone. Ask never depends on that check: its queries use an external embedding recipient only when it is the same provider, endpoint and tenant as Ask's own LLM, for which ADR 0010's question check has already decided the turn, and otherwise it searches lexically, whatever the question.

### 5.2 The authority log and the restore gate (M2; Memory entries M3)

Some acts must survive a Postgres restore, so they are also appended to a sequence-numbered, append-only log under a dedicated object-storage prefix, object-locked (WORM) where the store supports it. The prefix is excluded from Shard GC, bucket rebuilds and restores; it is neither rebuildable nor ever rolled back. ADR 0013's comment-intent journal (M4) has its own prefix under the same rules; if it cannot be recovered, the reporter stays closed. Recovery procedures name both.

**What it holds.** Retractions, erasures, shares with the displacements they cause, and liftings (with the correction's id, Audience, displaced ids and the Forge identities of the correction's repos, never a body); and authority revisions: every act that changes a † record, every change in a repo's effective admission or Visibility (including one caused only by the Forge), every Proposal decision or cancellation, and every locked notice, its assignment when held and its purge (ADR 0015).

**Writing.**

- Each entry claims the next sequence with a create-only conditional put and retries on conflict, so concurrent API nodes never collide.
- Retractions and erasures append first and update Postgres after, so a half-finished one errs towards suppression, and are acknowledged only when both writes are done, every reader suppressed.
- Everything else is decided in one Postgres transaction that checks authorisation and current state together; that commit is the authoritative point. The same transaction writes a `log_outbox` row; any API node appends pending rows to the log, keyed by commit id, and marks them sent, so a crash between commit and append loses nothing. The commit id is a random UUID generated in the transaction, never a sequence or transaction id, so it cannot repeat after a restore. Applying an entry is idempotent on commit id.
- Log order equals commit order for the whole deployment: each transaction takes the next outbox position as its last statement, by updating a single counter row (never a Postgres sequence, which commits out of order and leaves gaps), and one node at a time, under a lease, sends rows in position order. One act is one entry however many records it touches. An entry carries the deployment generation and its position, and readers of the log ignore one whose generation is older than the latest before it, or whose position is not above every earlier position of its generation, so a duplicate from an appender that stalled and lost its lease can never replay an old act after a newer one. Retractions and erasures, which append directly, carry no position and only ever suppress. An unsent row delays acknowledgements alike for every caller and refuses no one, so it reveals nothing about which chain or record is waiting. Authority acts are rare enough for one order.
- Every logged transition is acknowledged only once its entry is durable in the log's replicated store. An act with a locked notice also takes effect only then, and never waits for a copy to be delivered (ADR 0015).

**Applying.** Every API node continuously applies entries past the highest *contiguous* sequence whose effects Postgres holds, not only at boot. Every read of Memory state (`recall`, the Memory pointer on `node`, the margin, the review page, the report's Memory part, Ask, and the targets of Memory writes) stays closed until replay reaches the log head, across every affected Memory in a chain and every search entry, so a snapshot from before a retraction or erasure cannot republish a body or a count. Replay re-applies displacements and liftings in order even when the restored database has no row for the correction.

**The gate.** After any Postgres restore, a snapshot can predate an exclusion, a revocation or a rejection, so:

- A restore is declared and detected. The documented procedure first bumps a deployment generation stored under the log's prefix, and an API node refuses Member traffic while the generation Postgres last confirmed differs. As a backstop, each API node compares the authority revision Postgres holds with the log's at boot, after any reconnection or failover, before the first Member request on that connection, and on every pass of its log applier. A gate closed by the backstop starts a new generation too, before any new act is accepted. The gate closes only when Postgres is *behind* the log or the revision is missing; a revision ahead only because an outbox row is unsent is pending, not a restore. On reconnection or failover the node also keeps Memory reads closed until replay reaches the log head.
- While it is closed, every Member-facing request, graph Verbs and the web GUI included, stays disabled. Only the bootstrap credential (§8), held in memory and never stored in Postgres, may confirm the restore, revoke credentials, narrow grants, rights or admission rules, or run `yg admin recover`. Nothing widens while the gate is closed. Erasure and chain withdrawal are refused under every credential.
- Authority is rebuilt mechanically from the log, as ADR 0009 (logins, Forge Links, passkeys, credentials, SCIM), ADR 0010 (*Restore*) and ADR 0015 say: every web session and human CLI token is revoked, every pending ceremony is invalid, Forge-derived memberships, grants and admissions are unconfirmed until the next sync, and whatever the log cannot prove fails closed. Admin grants that cannot be proven are cleared. Where the log cannot prove every change to the promote right, the human default does not apply: no one holds any Audience's right until an Admin confirms it.
- Every restored pending Proposal is cancelled.
- Each restored repo, and every Memory anchored to it, stays hidden until its Forge identity and visibility have been re-fetched and its admission and Visibility re-evaluated, never to anything wider than the log proves; a repo whose Forge cannot be reached stays hidden.
- No notice copy is sent, except ADR 0015's fixed, content-free email to the ops address when the gate closes; replay rebuilds locked notices, and they go out when the gate reopens, marked as possible repeats (ADR 0015).
- `yg admin confirm-restore` reopens it, atomically against the exact state the bootstrap operator verified, and `yg admin status` reports each step.

**Losing the log.** If the log itself has to be recovered from a backup, its completeness cannot be proven from the restored data, and that covers authority revisions too. Every Member-facing route closes. Before graph access resumes, the bootstrap recovery must either establish current authority from independent evidence, or revoke every credential whose status cannot be established; promote rights are held by no one until confirmed; reissue never carries an uncertain grant forward, Members whose continued access cannot be established stay disabled, and every repo's admission and Visibility is re-verified, an uncertain one staying hidden with its Memories. Memory Verbs stay disabled until an Admin either proves completeness from an independent replica, or discards every restored Memory body and search entry whose withdrawal status cannot be established. In the second case a new log generation starts, outside Postgres; the replay cursor is bound to it and its baseline is set before any post-recovery snapshot is taken or Memory Verbs reopen, so sequence numbers never repeat across generations, and a later restore of a snapshot from an earlier generation repeats the discard.

**Unverified shares.** After such a recovery, each restored share whose current status cannot be proven, displacement included, gets `unverified`. It counts for no one in any ordinary `recall` mode, `history` included. Holders of that Audience's right who can see every anchored repo reach it only with `recall` `unverified: true`, as untrusted data with its Anchors and prior sharing evidence, and clear it by affirming or promoting it for that Audience under the usual publishing checks. Private Memories and cancelled Proposals are never marked. Body-free audit rows are kept.

Admin erasure (`yg admin memory erase`) deletes the body and its search entries but keeps the body-free audit rows. Deployments still bound backup retention, since old snapshots hold erased bodies.

## 6. Shard format

```
shards/<repo-id>/<revision>/<incarnation>/
  manifest.json      # commit, pass level, schema version, size + sha256 of every file,
                     # input hash of every Precise Root, embedding model + version
  graph.sqlite       # tuned: integer ids, interned strings, clustered WITHOUT ROWID edges
  fts/…              # tantivy files, merged to one segment; bodies indexed, not stored
  contents/…         # zstd file contents + line offsets: the only copy of source text
  vectors/…          # int8 vectors + mmap ANN graph (when semantic lands; library open, §11 Q2)
  trigram/…          # reserved for regex search after v1
```

Immutable; loose files, no archive; pointer swap in `shards` table; GC deletes one upload incarnation at a time after the retention window. Query nodes download only the files a Verb needs, as parallel byte-range GETs verified by sha256, into an NVMe cache keyed by sha256 that keeps one copy. A publisher holds a per-repo lease, lets holding nodes pre-warm the new revision, then swaps the pointer for every node at once; requests open exactly the revisions their Postgres snapshot names. SQLite survives ADR 0004's supersession as the *graph segment format* — single-file, mmap-friendly, queryable in-process — while object storage + Postgres carry the multi-node story (ADR 0005). Layout, fetch and incremental indexing: ADR 0012.

## 7. Verb contract (ADR 0003)

The v1 contract targets twelve graph Verbs, four Memory Verbs (ADR 0007, §5.1) and `notices` (ADR 0015). For the implemented rows, the shared
typed request definitions drive REST (`POST /v1/verbs/<name>`), MCP tools
(`<name>`), and CLI subcommands; planned rows describe milestone intent, not
available endpoints. From M1 every list takes `budget`, `detail` and a cursor, aggregates
edges, ranks before it cuts and states what was cut, and ids are repo-relative
with the repo stated once (ADR 0011). The served set is defined by `yg_verbs::Verb::ALL` and
`VERB_TOOLS`. Sketch:

| Verb | Status | In | Out |
|---|---|---|---|
| `search` | implemented | query, kinds? (`commit` planned-M4), repos?, mode: lexical (semantic, hybrid planned-M4), unit: symbol (file planned-M4) | ranked node refs + snippets |
| `map` | planned-M1 | repo | entry points, landmark Symbols (centrality over the caller's view), stats; owners from M2, doc index and communities from M4 |
| `node` | implemented | id; include? (planned-M1: callers, callees, history, tests, exports; owners from M2) | the node with its declaration line, then each included section under one budget; from M3 a pointer to anchored Memories, never their text |
| `neighbors` | implemented | id, edge_kinds?, direction?, depth≤3, provenance and confidence filters? | subgraph, one edge per (src, dst, kind) with its sites (planned-M1) |
| `path` | planned-M4 | from, to, max_len | shortest path(s) with edge provenance |
| `callers` | planned-M1 | symbol id, transitive? | call sites with locations |
| `callees` | planned-M1 | symbol id, transitive? | call sites with locations |
| `deps` | planned-M4 | repo\|package\|symbol | dependency closure (xrepo-bounded) |
| `dependents` | planned-M4 | repo\|package\|symbol | dependency closure (xrepo-bounded) |
| `owners` | planned-M2 | file\|dir\|symbol | owners from CODEOWNERS and Admin rules, each with its basis; Contributors from M4 |
| `history` | implemented | file or symbol, since? | commits touching the file or symbol's defining file, Contributors |
| `impact` | planned-M1 | symbol\|file (CR change set `{repo, cr}` planned-M4), depth, include_tests? | affected Symbols→Files→Repos, grouped, provenance-annotated, exported Symbols marked; across repos from M4 |
| `remember` | planned-M3 | op: create\|supersede\|affirm, body?, kind, scope: session\|repo\|cross_repo, session_id?, anchors, target?, audience? (affirming a shared Memory), expected_head? (affirming an unverified share; null = none) | Memory id (private to the author unless affirming) |
| `recall` | planned-M3 | anchor id \| scope \| query, mode: lexical (semantic planned-M4), session_id?, include_stale?, history?, proposed?, unverified? | Memories with author, scope, the Audiences the caller belongs to, state, supersession links (only where the caller may see both ends), `asserted` trust and the caller's staleness; bodies marked untrusted. `proposed` lists pending Proposals the caller may decide now; `unverified` lists unverified shares for holders of that Audience's right |
| `promote` | planned-M3 | memory id, audience: team id\|organization, scope?: cross_repo, expected_head (null = none), reinstate?, suggested_reviewer? — or proposal id, decision: accept\|reject\|withdraw, expected_head (null = none; accept only) | receipt: Memory id, Proposal id if any, Audience and Scope (never the body); attributed and audited |
| `retract` | planned-M3 | memory id, chain?: bool (Admin only) | Memory suppressed from every recall mode |
| `notices` | planned-M3 | kinds?, unread? | the caller's optional-tier notices, or a Personal Agent's principal's, rendered for the current effective view; waiting Proposals as a count; read-only, and locked or operational notices never (ADR 0015) |

Lexical search ranks with BM25 inside each repository, then divides every
score by that repository's maximum score before the cross-repository merge.
This maps each repository's best hit to `1.0`, preserves its internal score
ratios, and avoids comparing corpus-dependent raw BM25 scales. The final merge
is deterministic: normalized score descending, then repository and node id
ascending.

Graph Verbs accept `revision: {repo, cr: <n>}` to read a CR's head revision of that repo, after the visibility check (`head_unavailable` names why a head cannot be read); cross-repo hops from a head read the other repos' current revisions at the same publish sequence. Memory Verbs read only default-branch revisions, and `remember` refuses a `cr:` anchor (ADR 0013).

Verb additions are minor-version events; removals are major. The Skill is versioned against this table.

## 8. API, auth, clients

- REST + MCP Streamable HTTP on the same port; bearer tokens (`Authorization: Bearer ygt_…`), per-Member, hashed at rest, revocable. From M2 every credential is one of ADR 0009's four kinds: a web session (Login Provider plus passkey), a human CLI token and a Personal Agent token (each a device grant its human approves with a passkey), and an Admin-issued Service Agent token. MCP accepts only agent tokens. MCP clients may also use OAuth 2.1 (PKCE, public clients, client metadata documents or dynamic registration), where consent is the same passkey page and what it issues is a Personal Agent token with rotating refresh; an Admin may restrict clients and redirect hosts. Every step-up is a browser hand-off to the ceremony origin; passkeys only, hardware keys for Admins. Every query runs under the caller's effective view, and a Service Agent's under its reader ceiling (ADR 0008).
- Operational surface (non-Verb): `GET /healthz` — unauthenticated readiness, a bare `ok`/`error` per dependency (control plane, object storage; failure detail is logged server-side, never returned to anonymous callers); `GET /v1/status` — version and, from M2, the count of indexed repos in the caller's view (fleet totals only in Admin status) in the body, uptime in the `x-yggdrasil-uptime-seconds` header (bodies are cache-stable; volatile values ride in headers), behind auth (any valid token, including Member), surfaced as `yg status [--json]`. Authentication is per route class (ADR 0014): `/healthz` is open; REST and MCP take bearer tokens; Forge webhooks take their per-Forge verification (§3); ceremonies run on the separate ceremony origin; GUI paths need a fully authenticated session, except versioned static assets. `/v1`, MCP and webhook namespaces are never proxied to the GUI, including unmatched paths. Default listen address `127.0.0.1:7311`. Until M2 the server runs on Admin-issued Member tokens and a bootstrap Admin token in `YG_BOOTSTRAP_TOKEN` — held in memory, never stored; the `ygt_` prefix is convention, not enforced. From M2 it remains as the bootstrap credential: normal Verbs refuse it, and it runs only `yg admin bootstrap`, `yg admin recover` (ADR 0009) and, while the restore gate is closed, `confirm-restore` and the acts §5.2 lists, which no other credential may perform during that time. Deployments keep it out of Postgres backups and agent environments. The richer `yg admin status` (§4) arrives with the admin surface.
- Web GUI (ADR 0014): `yg-web`, a Next.js server behind `yg`, which reverse-proxies pages and `/api/trpc` to it on one canonical origin and serves `/v1`, MCP and webhooks itself; every identity ceremony runs on a separate ceremony origin that only Rust serves and that is the WebAuthn relying-party id. Rust validates the `__Host-` session cookie at the proxy, strips it, and passes `yg-web` an assertion signed by that node and bound to that one request (read, or write limited to one mutation's declared operations); the BFF calls back that node's internal-only listener with the assertion, a GUI-surface credential and the generated client's contract hash. `yg openapi` emits the public and internal OpenAPI documents, from which the BFF's TypeScript client is generated.
- `yg mcp` proxies stdio↔HTTP for local-only MCP clients, reading `YG_SERVER`/`YG_TOKEN` from config (`~/.config/yg/config.toml`). From M2 it holds only a Personal Agent token, obtained with `yg mcp login`, and has no fallback to the human's CLI token. The human gate on Memory promotion (§5.1) assumes this separation, which the server cannot verify: an agent that can reach a human's token can act as that human, so deployments keep human tokens out of agent environments.
- CLI: `yg <verb> …` for Members; `yg login`, `yg mcp login` (M2); `yg admin forge add|rules|status`, `yg admin token issue|revoke` (Service Agents), `yg admin memory erase` (M3) for Admins, each act needing a step-up handed off to the browser; `yg admin bootstrap|recover|confirm-restore` (M2) on the server host with the bootstrap credential, since they run when no Admin key exists or can be trusted (ADR 0009); `--json` everywhere; human output is the default.
- The Skill: markdown shipped in-repo + `yg skill install` (drops into agent skill dirs). Its M0 content covers when to use the graph vs reading files; the division of truth (yggdrasil answers org-truth at the default branch; the agent's local tools own working-tree truth, including uncommitted edits); `search`-first orientation; provenance trust rules; the four implemented Verbs; and failure etiquette (graph thin ⇒ fall back gracefully). It moves to `map`-first orientation when that planned-M1 Verb exists.

## 9. Crate layout

```
crates/
  yg-cli        # binary: subcommands, serve roles, mcp proxy
  yg-api        # REST + hand-rolled MCP server (axum)
  yg-verbs      # verb engine (pure: control-plane + shard reads)
  yg-shard      # shard read/write, cache tier, formats
  yg-control    # postgres models, job queue
  yg-sync       # forge trait + GitHub/generic-git adapters, polling and sync workers
  yg-index      # syntactic indexing, history extraction, Shard publication and reconciliation
                # planned:
  yg-precise    # M1: sandboxed SCIP builds, stored outputs, compose
  yg-access     # M2: the one effective-view function, ceilings, egress set
  yg-identity   # M2: Login Providers, WebAuthn, device grants, MCP OAuth, SCIM
  yg-teams      # M2: Teams, access sync, grants, ownership rules
  yg-log        # M2: authority log, outbox, restore gate
  yg-notice     # M2: inbox, dispatcher, SMTP
  yg-ceremony   # M2: ceremony-origin pages
  yg-gui        # M2: proxy, assertions, internal listener, OpenAPI
  yg-memory     # M3: §5.1
  yg-report     # M4: change sets, comment and status writers
  yg-ask        # M5: the Ask role, chat adapters, LLM providers
web/            # pnpm workspace (ADR 0014)
  app           # Next.js app (yg-web): pages, tRPC BFF
  api-client    # TypeScript client generated from `yg openapi`
  ui            # shared components, if they outgrow the app
```

Key dependencies present today: axum, sqlx, rusqlite (read path), tantivy,
tree-sitter grammars, and object_store. The workspace uses the system `git`
executable for repository operations and implements its MCP transport directly
over axum and serde_json. There is no MCP framework, Rust git implementation,
inference runtime, or ANN library in the current lockfile.

**Decision — implement the M0 MCP surface directly.** The earlier `rmcp` choice
was dropped. The served MCP subset is a small JSON-RPC/Streamable HTTP surface
whose tool inventory and schemas come from `yg-verbs`, so a direct axum +
serde_json implementation keeps the transport tied to the same typed Verb
catalog without another framework dependency. Cost: yggdrasil owns protocol
conformance, negotiation, framing, and error behavior; MCP conformance tests are
therefore part of the contract rather than delegated to a library.

**Decision — shell out to the system git CLI.** The earlier `gitoxide` choice
was dropped rather than retained as a primary implementation with an escape
hatch. Workers invoke non-interactive, locale-pinned git commands with explicit
deadlines. This reuses Git's mature protocol and repository behavior and keeps
one implementation path. Cost: the deployment image must contain git, process
execution is heavier than in-process calls, and command environment, output,
timeouts, and cleanup are yggdrasil's responsibility.

**Decision — defer inference and ANN dependencies to M4 evidence.** The earlier
`ort`/local-ONNX direction and leading ANN candidate are not current dependency
choices. M0 carries no provider implementation, and M4 will select the provider
API, local model, runtime, and vector index from benchmarks. Cost: semantic
search remains unavailable until that decision and its
implementation land; benefit: the workspace does not freeze a runtime or
artifact format before the graph and retrieval workload can measure it.

## 10. Alternatives considered

Recorded as ADRs: org-visible vs ACL mirroring (0001, superseded by Team-granted Visibility, 0008); precise+fallback vs tree-sitter-only vs precise-only (0002); Verbs vs Cypher/GQL (0003); embedded single-box vs object-storage-native (0004→0005); ambiguity spread (0006); the code-anchored team brain (0007); identity and Forge sync (0009); Ask (0010); budgeted payloads (0011); Shard layout (0012); the PR impact report (0013); the web GUI (0014); notices (0015); plus in-question rejections (Kuzu post-shutdown, everything-in-Postgres, specialist cluster zoo, Go and Rust+Go hybrid, webhook-only sync, generated per-repo skills).

## 11. Open questions

1. ~~SCIP language priority~~ — closed: Java joins M1; further precise languages come after v1, driven by demand.
2. ANN library: usearch vs hnsw_rs vs lance — decide at M4 with benchmarks.
3. Build caching strategy for the precise pass (shared registry caches vs sccache-style vs Nix) — biggest lever on worker fleet size.
4. Monorepo sub-projects: storage is settled as one Shard per repo with Precise Roots inside it (ADR 0012); whether `map` groups giant repos by root stays open.
5. Org-wide search tiering, lexical *and* vector: pure fan-out with early termination vs a small global "top symbols" index in the control plane; vector fan-out across thousands of per-repo ANN segments may want repo-scoping hints or a coarse global tier.
6. ~~CR-head indexing~~ — closed by ADR 0013: syntactic head revisions for every eligible CR, no precise pass on heads.
7. Webhook ingress hardening for internet-exposed deployments (signature schemes differ per Forge). To be closed in the M2 webhook slice, before it ships.
8. Local default embedding model selection: benchmark open code-retrieval models (and chunking-context variants) at M4, together with the ANN-library decision.

### Closed: Shard schema evolution

A `SCHEMA_VERSION` bump changes the deterministic Shard revision suffix. The
read path refuses older-schema artifacts, and each indexing worker checks at
boot for repositories whose current Shard lacks the new suffix, queues one
index job per repository (without duplicating work already in flight), and
publishes a current-schema Shard before swapping the pointer. Schema evolution
therefore means re-indexing the fleet, not migrating a Shard on read. Precise
evidence is re-derived from stored SCIP output rather than rebuilt in sandboxes,
and cursors issued under the old schema expire at the cutover (ADR 0012).

The cost is intentionally explicit: every schema bump requires one full
syntactic rebuild and new Shard publication for each included repository that
already has a synced commit and current Shard, consuming fleet worker time,
Git-cache and object-store I/O, and convergence time. The current implementation
does not establish a measured duration for that operation. For scale context,
the PRD's future full-org budget is approximately 5000 repositories × 4
worker-minutes, or about 333 worker-hours with the precise pass and cached
dependencies; roughly 40 workers make that planning estimate an overnight
operation. If the fleet-wide rebuild cost becomes unacceptable at scale, lazy
migration on read is the escape hatch to evaluate then, not behavior the current
system claims to provide.

## 12. Rollout

The [PRD's milestones](../PRD.md#milestones) are the plan, with each milestone's build order and release gate; this section adds what they mean for the schema and the deployment.

- **M1** carries the one Shard schema bump: tuned graph, contents, loose files, import bindings and export keys, per-root precise outputs, stable Symbol IDs, fingerprints, interface hash, `TESTS` and `EXPORTS` edges, parsed CODEOWNERS. Nothing in M2 or M3 needs another. M4 adds node and edge kinds, commit text and vectors, and is the next planned bump.
- **M2** adds the identity, Team, Visibility, log and notice tables, the ceremony hostname, `yg-web` and its internal listener. It starts from an empty access model: no token from before M2 is carried over, and each admitted repo takes ADR 0008's default for its Forge visibility. From then on the restore gate applies.
- **M3** adds the Memory tables and the Memory entries of the log.
- **M4** adds the write credential, CR heads, the reporter and its intent journal, and the embedding recipient with its egress approvals, under the restore gate.
- **M5** adds the Ask role, its token and its chat surfaces.

Each milestone ends with its release gate; safety suites allow no exception.
