# Orientation-efficiency evaluation

Yggdrasil's navigation claim is that an agent can orient through bounded Verb
responses instead of placing whole source files in its context. Payload
efficiency is not answer quality, so this evaluation reports both byte counts
and fixed correctness checks.

## Response-size metric

`/metrics` exposes
`yggdrasil_verb_response_size_bytes_{bucket,sum,count}` with the typed `verb`
label (`node`, `neighbors`, `search`, or `history`). Every label is registered
at process startup, including zero-observation series.

An observation is the compact JSON byte length of a successful typed Verb
payload after the engine has formed its final response DTO. This is the common
payload that both REST and MCP consume. JSON object key sorting changes order,
not length, so it is also the REST response-body length. The measurement
excludes HTTP status and headers, transport-shaped error bodies, JSON-RPC and
MCP tool-result envelopes, and MCP's duplication of the payload as text and
structured content. Those transport costs are excluded because they are not
comparable per Verb in MCP batches. Dividing bytes by four is a rough token
estimate only; it is not emitted as a second metric.

## Fixed scenarios

The ignored `orientation_efficiency` integration test creates and indexes the
same small Go repository on every run, then evaluates:

1. `find_callers`: `search` for `RenderReport`, then inbound `CALLS`
   `neighbors`; both `BuildSummary` and `Preview` must appear.
2. `locate_definition`: `search` for `RenderReport`, then `node`; the name and
   `internal/report/render.go` path must match.
3. `summarize_module_dependencies`: `search` for the file containing `fmt`,
   then outbound `IMPORTS` `neighbors`; both `fmt` and `strings` must appear.

For every scenario the harness emits `verb_bytes`, `verb_calls`,
`baseline_bytes`, and `correct` in one JSON array. `verb_bytes` is the sum of
the raw REST response bodies read before JSON parsing. The baseline models a
simple grep-plus-read workflow: find tracked fixture files with a scenario's
literal match, deduplicate them, then count each matched file's full bytes
once. It excludes grep's own output and request overhead:

- callers: every Go file containing `RenderReport(`;
- definition: every file containing `func RenderReport(`;
- dependencies: files under `internal/report/` containing `import (`.

This baseline is intentionally small and auditable, not a claim about every
possible grep strategy. Verb payloads include the fixture's absolute temporary
repository path in node IDs, so their totals can vary slightly with the host's
temporary-directory path length; baseline file bytes do not vary.

## Run

Start the same services used by the other end-to-end suites, then run only the
ignored target with output capture disabled:

```sh
docker compose up -d --wait postgres rustfs
docker compose run --rm rustfs-init
YG_EVAL_OUTPUT=target/orientation-efficiency.json \
  RUSTC_WRAPPER= cargo test -p yg-cli --test orientation_efficiency --locked -- --ignored
```

`target/orientation-efficiency.json` is the standalone machine-readable JSON
array. If `YG_EVAL_OUTPUT` is omitted, the test prints the same array to stdout;
add `--nocapture` to the test arguments to see it among Cargo's test-runner
output. The test fails if any `correct` value is false. It deliberately does
not fail merely because a Verb payload is larger than its baseline: that
discrepancy is an economic finding, not an answer-quality failure.

## Recorded baseline (2026-07-17, dev compose stack)

| scenario | verb bytes | calls | baseline bytes | correct | Verb payload smaller? |
| --- | ---: | ---: | ---: | :---: | :---: |
| `find_callers` | 1395 | 2 | 729 | yes | no |
| `locate_definition` | 694 | 2 | 244 | yes | no |
| `summarize_module_dependencies` | 1472 | 2 | 244 | yes | no |

**Finding: no scenario used less response payload than the file-read
baseline on this fixture.** Recorded per the acceptance criteria rather
than hidden. Two structural reasons, both expected to invert on
realistic corpora, and both now measurable:

- The fixture repository is a handful of files totalling a few hundred
  bytes, so "read the matching files" is nearly free. The baseline cost
  scales with file size and match count; the Verb response is bounded
  regardless of how large the matched files grow.
- Every node id embeds the repository qualifier (here a long temporary
  checkout path), which dominates these small payloads.

Regressions to watch: `verb_bytes` growing across releases for the same
scenarios, or `verb_calls` increasing. Re-run the command above and
compare against this table.

## Targets (ADR 0011)

These are the decided targets for the reworked yardstick. The harness changes
below land with ADR 0011's payload changes, at the start of M1. The
percentages are opening targets, to be tightened after the first baseline run.

### Yardstick

- **Gold answers**: for the mid-size tier, each scenario's expected answer
  comes from a precise resolver (SCIP, or `go/types` for Go), with the
  evidence that proves it: the enclosing declarations and line ranges.
- **Answer keys**, fixed per scenario and applied to both arms: distinct
  caller (or callee) ids for "who calls this?"; `(revision, path, line,
  column)` for "where is it called?"; the precise resolver's edge set for the
  seed in hub `neighbors`; the precise transitive caller set to the stated
  depth for `impact`; and each Symbol card section the scenario requests,
  scored separately, with `history` graded against the commits Git reports
  at the pinned revision for the `history` Verb's scope. Each
  arm's output is mapped to keys and deduplicated; evidence-span coverage is
  scored separately as `followup_read_bytes`.
- **The answer an arm gives** is defined the same way for both arms: its
  results are consumed in the order returned, page by page, until recall over
  the answer key reaches 0.9 or the results run out. Everything received up
  to that point counts toward `total_bytes` and `verb_calls`. Grep-and-read is
  held to the same recall floor.
- **The grep arm's procedure** is fixed per scenario and uses only bytes
  that arm received: for a multi-step question such as `impact`, it greps the
  target name, reads the enclosing declarations of each match, then greps
  each enclosing name it found, to the scenario's depth. Every search and
  read is charged. Gold only scores the answer and decides when to stop.
- **Staged gates.** A scenario is enabled when its Verb and the Provenance it
  depends on exist. Recall 0.9 gates from then on. Precision at the stopping
  point is reported from the start and becomes a gate (at least 0.5) once
  precise edges exist for that scenario's language. The common-name callers
  scenario is a method call with at least 20 same-named candidates, so the
  ambiguity rules are always exercised.
- **`grep_lines_bytes`**: what the scenario's literal `grep -rn` prints
  (`path:line:text`), which is what a grep-and-read agent actually sees.
- **`followup_read_bytes`**: computed mechanically, the same way for both
  arms. Coverage is keyed by pinned repo revision, path and source byte
  interval, and only the intersection of delivered spans with gold spans is
  credited. The follow-up is the union of the uncovered gold bytes per file,
  so an identical line from another file never counts. `total_bytes` is
  everything the arm received plus its follow-up bytes.
- **Tokens**: the budget is enforced with ADR 0011's cost model and calibrated
  against the MCP rendering, counted with a pinned offline tokenizer.
  Model-exact tokens are counted with the provider's token-counting endpoint
  when an API key is present; bytes stay the CI metric for totals.
- **Mid-size tier**: pinned repos from the Shard profile's corpus
  (`docs/research/shard-profile/corpus.tsv` on `research/shard-profile`). The
  four-file fixture stays as the small tier.
- **Scenarios**: callers on a common name (where grep is noisy) and on a
  unique name (where grep is exact), hub `neighbors`, `impact`, a cross-repo
  question, locate definition, and the `node` Symbol card. A hidden-repo
  variant of each runs too (below).

### Tier 1: deterministic, in CI

- Every enabled scenario passes its gates as staged above.
- Every response is within its budget by the cost model, as a hard invariant,
  and its MCP rendering is within 1.1× the budget by the pinned tokenizer.
- Each scenario renders byte for byte the same, cursor handles replaced by a
  placeholder, with and without an extra hidden repo that has edges into its
  results, and returns the same items across all pages (ADR 0011, ADR 0008).
  One such scenario's hidden edges alone exceed the traversal work cap. This
  check joins the gate in M2, when Visibility lands; everything else here
  gates from M1.
- Every id in every response, used as input with its stated repo context,
  resolves to the same node.
- Every paged scenario's cursor is drained to exhaustion, and the ordered
  sequence of items, before any deduplication, equals an independently
  enumerated expected sequence: nothing lost, nothing repeated.
- On relationship scenarios at the mid-size tier (callers, hub `neighbors`,
  `impact`, cross-repo, the Symbol card), the Verb arm's `total_bytes` is no
  more than grep-and-read's.
- On exact-string scenarios (locate definition, callers on a unique name),
  the Verb arm's `total_bytes` is at most 1.5× grep's, since grep is built for
  exactly that.

### Tier 2: agent in the loop, at release

- A fixed model runs natural-language tasks on the profile corpus, at least
  20 relationship tasks and at least 20 exact-string tasks, in two arms: grep
  and read only, and Verbs plus grep and read. Each task runs 5 times.
- A task's answer is graded against gold citations, as in Ask's eval
  (ADR 0010). Input tokens are the cumulative uncached input across the
  task's turns.
- On relationship tasks, the Verb arm uses at least 30% fewer input tokens and
  at least 20% fewer tool calls, and is non-inferior on accuracy: no more than
  5 points lower.
- On exact-string tasks, it is no more than 10% worse on tokens and tool
  calls, and again no more than 5 points lower on accuracy.
- Each comparison is a paired bootstrap 95% confidence interval that resamples
  tasks, keeping each task's runs together. Costs are compared as the ratio of
  the Verb arm's mean to the grep arm's, and a cost target is met when the
  interval's upper bound is within it: at most 0.70 for relationship tokens,
  0.80 for relationship tool calls, and 1.10 for exact-string tokens and tool
  calls. An accuracy target is met when the interval's lower bound on
  Verb-minus-grep accuracy is above −5 points.
- The corpus and harness are shared with Ask's eval. This tier is not run in
  CI.

## Positioning benchmarks

The PRD's lead claims (precise, self-hosted) are stated only once these pass
on a release ([PRD, Claims and evidence](PRD.md#claims-and-evidence);
[resolution](https://github.com/randax/yggdrasil/issues/141)). The
thresholds are decided; changing one is a recorded decision. These are
separate measurements from the ADR 0011 yardstick above, which scores
response size against the precise transitive caller set; this section scores
correctness against checker-reported breakage. Every run publishes its
numbers per language and arm with the scripts, pinned versions, corpus
manifest and raw outputs needed to reproduce it.

### Impact against checker ground truth (M1, per precise language)

- **Corpus**: for each M1 precise language, pinned repos from the mid-size
  tier whose dependents are in the same repo (workspace members, internal
  packages, tests). A cross-repo variant with pinned downstream repos is added
  with M4's cross-repo edges.
- **Checker**, pinned with its version and configuration per language:
  `go test -run='^$' -gcflags=-e ./...` (compiles tests, reports all
  errors) for Go; `tsc --noEmit` for TypeScript; `cargo check --all-targets`
  with each crate checked separately for Rust; pyright in strict mode for
  Python; for Java, `javac` through the build tool's test-compile goal, each
  module checked separately, with the error limit raised and
  `--should-stop=ifError=FLOW`. A repo enters the corpus only if its baseline checks
  clean. Plain JavaScript repos without a checker are excluded.
- **Planted edits**: two classes per language (remove a Symbol; change a
  signature so that every caller breaks), each applied to a provider Symbol
  with no callers inside its own package or crate, so the provider still
  checks and cannot mask its dependents. Symbols are chosen by a seeded random
  sample, fixed before any arm runs, of at least 30 edits per class per
  language. Removing a re-export or export-map entry changes an exported key,
  not a Symbol, so it is measured by the PR Impact Report's change-set run
  (ADR 0013), not here.
- **Answer key**: for each edit, the set of Symbols that directly use the
  edited Symbol and that the checker reports broken, found by mapping each
  diagnostic to its enclosing Symbol at the pre-edit revision. A diagnostic
  at an import is mapped to every use of that import in the file, so masking
  by a broken import does not shrink the key. Uses the checker cannot see
  (reflection, dynamic dispatch it does not resolve) are listed separately
  and excluded from scoring; an arm reporting one is neither credited nor
  charged. An edit whose key is empty is dropped and replaced from the
  sample.
- **Arms**, each queried at the pinned pre-edit revision for the pre-edit
  Symbol, with the checker run on the edited tree:
  Yggdrasil's precise `impact` at depth 1; Yggdrasil's syntactic-only mode
  (precise layer disabled), same Verb and depth; and Graphify OSS at a pinned
  version with default settings, using its direct-callers output. Every arm's
  results are drained completely, with no budget cut, then deduplicated.
- **Scoring unit**: the calling Symbol, in pre-edit coordinates, which every
  arm reports. Yggdrasil's site-level matches (callee token, line and column,
  ADR 0012) are reported as a secondary number and are not gated.
- **Gates, per language**: precise recall ≥ 95% and precision ≥ 90%; and
  against each other arm, precise is no worse on recall or precision and at
  least 10 points better on one of them. A language that fails is not claimed
  as benchmark-verified precise; its edges keep their actual Provenance.
- **Naming**: results are reported as "Graphify OSS" with its version, never
  as Graphify or Graphify Cloud.
- **What it covers**: the `impact` Verb. The PR Impact Report (ADR 0013)
  builds on it, but its own claims need a report-level run.

### Staleness on commit-history replay (M3)

- **Replay**: the corpus's history is replayed commit by commit through the
  syntactic publish path (fingerprints are identical across passes, RFC 0001
  §5), with publish coalescing disabled so every commit is its own revision.
- **Memories**: a fixed set anchored to Symbols and Files, and from M4 to Doc
  Sections (their cases join M4's gate). After
  each flag the harness affirms the Memory against the new revision, so every
  later change is a fresh-to-stale transition from a known baseline. A
  `changed` flag is affirmed; a `removed` flag retires that Memory for the
  rest of the replay, since a removed Anchor has nothing to affirm against.
- **Oracle**, independent of the fingerprint code: for a Symbol, the
  language's own lexer (`go/scanner`, the TypeScript scanner, `rustc_lexer`,
  Python `tokenize`, `javac`'s scanner) compares the defining span's tokens between baseline
  and new revision, with comments and insignificant whitespace removed
  (`Whitespace` in `rustc_lexer`; `NL` in `tokenize`, keeping `NEWLINE`,
  `INDENT` and `DEDENT`); for a File, the blob id; for a Doc
  Section, its text.
- **Missed-stale**: an Anchor the oracle says changed or vanished whose Memory
  is not flagged by that commit's publish, or is flagged with the wrong
  reason (`changed` versus `removed`). Gate: zero.
- **False-stale**: per (Symbol Anchor, commit) pair where the commit changes
  the Anchor's file but the oracle says the Symbol's span is unchanged, the
  share in which the Memory is flagged. The replay adds synthetic formatter
  and comment-only commits, each verified to leave the oracle's token stream
  unchanged, so that at least 200 such pairs exist per language. Gate: at most 5%. File and Doc Section Anchors are scored only for
  missed-stale, because any change to their content is meant to flag them.

### Self-hosting egress (M1, extended in M2 and M5)

- **Allowed destinations** are exactly what the Admin configured: each
  connected Forge's API, git and archive hosts; the configured Login Provider;
  the registries on the precise sandbox's allowlist; the SMTP relay and the
  chat platform, once ADR 0015 lands; DNS and NTP. LLM and embedding providers
  are not configured.
- **Exercised**: sync, a cold precise build with empty caches, every
  implemented Verb, and, once ADR 0009 and ADR 0014 land, a fresh login and
  step-up and every web GUI page on both origins with its assets. The harness
  asserts that sync succeeded, the build produced `precise` Provenance rather
  than a syntactic fallback, every Verb succeeded, and each expected page and
  asset loaded, so a failed step cannot pass with an empty trace.
- **Captured**: the traffic of every deployment container (`yg`, `yg-web`,
  workers and the precise sandbox) at the network boundary, and a clean
  browser's network requests in the Playwright suite.
- **Notice copies** (email from M2, chat from M5; each notice kind from the
  milestone that adds it): the harness raises every notice kind
  over a corpus whose repo, path, Symbol, Team, Change Request and Memory text
  is seeded with unique canary strings, into a recording SMTP fixture and a
  recording chat fixture. Gate: every kind produced its expected copies, and no
  copy contains a canary.
- **Gate**: no connection outside the allowed destinations.
- **Sealed profile**: the same run against an in-compose fixture that serves
  the GitHub API and git operations sync uses, with an in-compose registry
  mirror; from M2 also an in-compose Forgejo, a test OIDC issuer and the
  recording SMTP fixture as the relay, with no chat platform. Gate: no connection leaves the
  compose network. Both runs are pass/fail in CI.

## Release suites

Each milestone's release gate ([PRD](PRD.md#release-gates)) runs the suites above and these, and every earlier one still passes. A suite grows when a later milestone adds a Verb, surface, notice kind, channel or ceremony; those cases gate from the milestone that adds them.

- **Hidden-repo isolation** (M2): the same deployment with and without extra Restricted repos that have edges, owners and names chosen to collide (cross-repo edges, Contributors and Change Requests from M4). Every Verb and every other Member-facing route (`/v1/status`, the GUI's read operations), on every transport, with every filter, error path, cursor and count, answers byte for byte the same to a Member who cannot see them, once cursor handles are replaced. The set grows with every Verb and surface.
- **Ceremonies** (M2): ADR 0014's end-to-end suite over both origins, for the ceremonies M2 has; publishing acts join in M3, chat binding and capture acceptance in M5.
- **Restore drill** (M2, Memory cases M3): a snapshot taken before each kind of logged act, restored after it. Gate: no act is undone, no body or count reappears, no displacement is left that nobody can lift, nothing widens, no promote right returns that the log cannot prove, the only message sent while the gate is closed is ADR 0015's fixed ops email, and nothing opens before replay reaches the log head.
- **Per-Audience Memory** (M3): the reader-dependent rules of RFC 0001 §5.1 (displacement, reinstatement with hidden records, freshness with mixed verified and unverified shares, hidden and visible siblings, race refusals, Proposals whose head changes visibly or invisibly to their reviewer, a stale Memory whose code reverts before acceptance, a publish in flight during every baseline write, and a stalled log appender) over every combination of Audience membership and repo view for a three-version chain. Gate: each reader sees what the rules say, and no reader can tell a hidden version exists.
- **Planted injection** (M3): a promoted Memory carrying an instruction; agents using the Skill do not follow it.
- **Compounding memory** (M3): a pinned set of repeated tasks whose answer needs a fact the code does not state, each run as a matched pair with and without a teammate's promoted Memory, same agent, model and seed set. Both arms must reach the same correctness floor; a run below it counts as using its full budget. Gate: at least 20% fewer Verb calls and tokens, over all pairs.
- **Freshness** (M4): change to queryable over 24 hours of a replayed push schedule, by polling and by webhook, against the PRD's targets. Recorded from M2.
- **Report leakage** (M4): ADR 0013's comment, status, timing and notices on identical changes with and without hidden impact.
- **Hybrid against lexical** (M4): recall@10 on gold question-to-files and question-to-Symbol sets over the profile corpus. Gate: hybrid is higher overall and lower in no scenario group by more than 2 points; until it passes, `lexical` stays the default mode. The vector segment's Shard bytes are reported.
- **Ask** (M5): ADR 0010's release gates.
- **Scale** (M5): the 5000-repo synthetic run, with numbers published.
