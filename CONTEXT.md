# Yggdrasil

An Organization-deployed server that syncs git repositories from forges and serves a queryable knowledge graph of them, for AI agents (via MCP) and humans (via CLI).

## Language

**Index Server**:
The long-running yggdrasil service, deployed once per Organization, that syncs repositories and answers graph queries.
_Avoid_: Indexer, daemon, backend

**Forge**:
A git hosting platform that yggdrasil syncs from: GitHub, GitLab, or Codeberg.
_Avoid_: Provider, platform, host

**Organization**:
The single entity an Index Server deployment serves. It owns every Forge connection, Member, Team and repository in the deployment, and it is the widest Audience a Memory can be promoted to. Separate companies run separate deployments.
_Avoid_: Org (also used for a Forge Namespace), tenant, workspace, company

**Forge Namespace**:
A Forge's own grouping of repositories: a GitHub organization, a GitLab group or subgroup, or a Codeberg organization. One Organization connects any number of Forge Namespaces, across Forges.
_Avoid_: Org, group (forge-specific words)

**Knowledge Graph**:
The queryable graph of entities and relationships that yggdrasil extracts from synced repositories.
_Avoid_: Index, database, map

**Symbol**:
A named code entity (function, method, class, type, constant) extracted from a repository's source, with its location.
_Avoid_: Node, definition, identifier

**Dependency**:
A manifest-declared requirement of one repository on a package, resolved where possible to another indexed repository.
_Avoid_: Link, reference

**Change Request**:
A proposed set of commits under review on a forge — GitHub/Codeberg "pull request", GitLab "merge request".
_Avoid_: PR, MR (forge-specific)

**Head Revision**:
A Shard revision built from a Change Request's head commit. It can be queried like the default branch, but it is never the repo's current revision and Memories never anchor to it.
_Avoid_: PR shard, branch index

**Impact Report**:
The deterministic, graph-derived answer to "what breaks if this Change Request merges now": changed exported API, cross-repo callers and dependents, affected tests, owners and Teams, and (for signed-in Members only) the Memories it would make stale. It appears as a narrow comment on the Forge and in full in the web GUI.
_Avoid_: PR review, bot review (it gives no opinion)

**Forge Artifact**:
Data synced from a forge's API rather than from git: change requests, issues, reviews.
_Avoid_: Metadata

**Provenance**:
How a graph edge was derived: precise (compiler-grade indexer), syntactic (heuristic parsing), extracted (deterministically derived from non-code sources: manifests, forge data, identity matches), or inferred (heuristic guess, reversible). Every edge carries it, with a confidence tag. Memories carry a separate control-plane trust level, asserted, which is lower than all of these.
_Avoid_: Source, origin (both overloaded in this domain)

**Doc Section**:
A heading-delimited unit of a markdown document, addressable as a graph node with edges to the code it mentions.

**Contributor**:
A person appearing in synced repositories' history or forge artifacts, identity-merged across forges.
_Avoid_: User, author, committer (git-mechanical terms)

**Member**:
An authenticated human or agent authorized to query an Index Server. A human becomes a Member by matching a Member Admission Rule when they log in, or by an Admin's approval.
_Avoid_: User, client

**Login Provider**:
An identity provider an Admin allows humans to log in with: a corporate IdP, or a Forge acting as one. A person is known to a Login Provider by its stable account identifier, never by an email or a login name.
_Avoid_: IdP (a Forge can be one too), SSO, auth provider

**Member Admission Rule**:
An Admin's rule naming who becomes a Member on logging in: everyone in an IdP group, everyone with a verified email domain, or everyone active in a Forge Namespace. A login that matches no rule waits for an Admin and grants nothing meanwhile. A rule never makes anyone an Admin.
_Avoid_: Allowlist, invitation

**Forge Link**:
A proven binding between a Member and one of their Forge accounts, made by the Member signing in to that Forge or set by an Admin. Synced Team membership reaches a Member only through their Forge Links, and so does their link to Contributors. A Member may have several; a Forge account links to at most one Member.
_Avoid_: Identity merge (that is how Contributors are combined, and never makes a Forge Link), account mapping

**Liveness Window**:
How long a human Member may go without logging in before their Membership, and every Personal Agent bound to them, is suspended.
_Avoid_: Session timeout, inactivity timeout

**Personal Agent**:
An agent Member bound to one human Member, its principal. It belongs to exactly its principal's Teams, never sees more than its principal, and loses access when its principal does. It shares its principal's private overlay: each recalls the other's private Memories, while every Memory keeps its true author. It holds no promote right through its principal. Its principal is the human who approved its token, and that never changes.
_Avoid_: Bot, assistant, delegate

**Service Agent**:
An agent Member that acts for no particular human, such as a CI job. An Admin assigns its Teams explicitly, and it does not hold the promote right by default. Ask is a Service Agent of a special kind: it has no Teams and answers each person within their own view.
_Avoid_: Bot, system user, robot account

**Team**:
A named set of Members within the Organization, and an Audience for shared Memories: a Memory promoted to a Team is recalled by that Team's Members, in addition to its author and any other Audience it has, always subject to the Audience rule that the recaller must see every repository it is anchored to. A Team may be synced from a Forge team (a GitHub or Codeberg team, a GitLab group). A Member may belong to several Teams, and a Memory's Audience may include several Teams, each added by its own Promotion. Teams are flat: a Team has no parent, and its Members are exactly the Members it lists. A Team decides *who* sees a Memory; it never changes *where* the Memory is recalled, which is its Scope.
_Avoid_: Group, squad, workspace

**Admission**:
An Admin's choice, made by rule, of which discovered repositories are indexed. A repository that is not admitted is indexed for no one and visible to no one.
_Avoid_: Inclusion, onboarding

**Visibility**:
Which admitted repositories a Member may see, decided per repository and never per path. An Open repository is visible to every Member. A Restricted repository is visible only to Members of the Teams granted it. A Team is granted a repository either by its Forge, when the Team is synced from a Forge team that has itself been given access to read the repository's code (never access that comes only from the repository being public or internal), or explicitly by an Admin. A Forge's own public, internal or private setting informs whether a repository starts Open or Restricted, but it is not Visibility. Visibility is separate from a Memory's Audience.
_Avoid_: Access, permission, audience (reserved for Memories)

**Break-glass Session**:
A time-boxed, audited exception that lets a human Admin see named Restricted repositories their Teams do not grant. It requires step-up (a factor outside any agent's environment, ADR 0007) and a stated reason, it expires quickly, and the people responsible for the repositories are told it happened. Being an Admin grants no Visibility by itself.
_Avoid_: Override, sudo, impersonation

**Owning Team**:
A Team responsible for a piece of code. Ownership is derived from the code where possible: a CODEOWNERS entry naming a Forge team that is synced as a Team. Where no such entry exists, ownership is assigned by an Admin-set rule. Ownership routes notices and impact reports, but it never decides who may see the code.
_Avoid_: Steward, maintainer team, code owner (a code owner may be an individual Contributor)

**Team Maintainer**:
A human Member, named by an Admin, who manages one Team. A Team Maintainer adds and removes that Team's human Members and grants or revokes that Team's promote right. For a Team synced from a Forge team, the Forge decides membership, and the Team Maintainer can only remove Members. The role has no power over other Teams, the Organization-wide right, Service Agents or the Admin role.
_Avoid_: Team admin, team owner, lead

**Ask**:
The answering agent Yggdrasil ships for Slack, Waddle and the web GUI. It answers on behalf of the person asking, never seeing more than they could, cites only what it retrieved, and captures a Memory only when a person asks it to. It is a Service Agent and a client of the Index Server, which itself never composes answers.
_Avoid_: Bot, assistant, chatbot

**Chat-account Binding**:
A proven link between a person's chat account (Slack or Waddle) and their Member, made by that person through a one-time link and a passkey, or set by an Admin. Ask answers within a person's own view, and captures for them, only through their binding; an unbound chat account gets at most public answers.
_Avoid_: Chat identity, account mapping

**Notice**:
A record that tells one Member about something they should know: hidden impact on code they own, an act that widened who can see a repository, a change to their own credentials, work waiting for them. It is kept in the Inbox and never depends on a message being accepted elsewhere. For some kinds a Member may turn off the Channel Copies, never the Notice.
_Avoid_: Notification, message, alert (as a separate thing: an alert is a Notice)

**Inbox**:
Where a human Member's Notices are kept and read, each shown for what that Member may see at that moment.
_Avoid_: Feed, notification centre, review queue (that holds Proposals)

**Channel Copy**:
A short message outside Yggdrasil (a Slack direct message, an email) saying that a Notice exists. It names its kind and links to it, and carries nothing derived from a repository. Losing one never loses the Notice.
_Avoid_: Notification, the notice itself

**Admin**:
A human Member who operates the Index Server deployment for the Organization: configures forges, chooses what gets indexed, wires up providers. Only another Admin, or the deployment's bootstrap credential, makes someone an Admin; no Forge or IdP role does.
_Avoid_: Operator, owner

**Sync**:
The continuous process by which an Index Server converges with forge reality: git data via clone/fetch (poll + optional webhook), forge artifacts via API.
_Avoid_: Mirror, import, crawl

**Verb**:
A named operation in the public contract — a graph query (e.g. callers, impact, owners) a Memory operation (remember, recall, promote, retract), or reading one's own notices — exposed identically via CLI, MCP, and HTTP, except that step-up acts (a human Member's promote, accept, reinstate and shared affirm, and an Admin's chain-wide retract) are refused over MCP (ADR 0007).
_Avoid_: Endpoint, command, tool (interface-specific words for the same thing)

**Skill**:
The hand-written navigation-method document shipped and versioned with yggdrasil, teaching agents how to traverse the Knowledge Graph well.
_Avoid_: Prompt, instructions

**Map**:
The generated per-repo orientation returned by the map verb: entry points, landmark symbols, doc index, owners. Always derived fresh from the graph.
_Avoid_: Overview, summary, report

**Shard**:
The immutable per-repo index artifact (graph, source contents, full-text, vectors) produced by indexing and swapped atomically on re-index. Every revision is complete.
_Avoid_: Index file, snapshot

**Precise Root**:
A project inside a repo, defined by one build manifest, that the precise pass builds as a unit. A Precise Root is precise or syntactic on its own, so one repo can be precise in some roots and syntactic in others.
_Avoid_: Module, package, workspace (each means something narrower in some ecosystem)

**Memory**:
A unit of knowledge a Member (human or agent) asserts about one or more repositories — a fact it learned, a decision, a gotcha — stored as a control-plane record anchored to graph nodes and recallable in later sessions. Member-authored and revisable, carrying asserted trust; not extracted from source. Contrast the Knowledge Graph, which is derived and immutable.
_Avoid_: Note, fact, observation (these name parts of a Memory, not the whole)

**Semantic Memory**:
A Memory holding durable knowledge that compounds: a fact, decision, convention, or gotcha about a repository. Persists and is reinforced or superseded — never expired by time.

**Episodic Memory**:
A Memory holding task- or session-scoped working state — what an agent was doing and where it left off — meant to be resumed after compaction and then archived or expired.

**Anchor**:
A link from a Memory to the graph node it concerns (a Symbol, File, Repo, or — once Doc Sections land — Doc Section), carrying that node's content fingerprint (none for Repo anchors), making the Memory recallable from that node and detectably stale when it changes.
_Avoid_: Reference, mention (a memory→memory connection is a link, not an Anchor)

**Scope**:
Where a Memory is recalled, bounded by its Anchors: session (Episodic only), repo (every Anchor in one repository) or cross-repo (required when Anchors span repositories; a repo-scoped Memory may be widened to it by Promotion). Scope never decides who sees a Memory; its Audience does.
_Avoid_: Visibility, reach, org scope

**Audience**:
Who may recall a Memory: only its author's private overlay (which a human shares with their Personal Agents), one or more Teams, or the whole Organization. A Memory whose Audience is wider than the private overlay is *shared*. A Member recalls a Memory only when they are in its Audience and can see every repository it is anchored to. Audience is independent of Scope.
_Avoid_: Visibility (reserved for which repositories a Member may see), sharing level

**Proposal**:
A Memory offered for Promotion into an Audience whose promote right its author lacks. It waits in that Audience's review queue, where every holder of the right who can see every repository it is anchored to can see it, until one of them accepts or rejects it.
_Avoid_: Request, submission, pull request

**Promotion**:
Widening a Memory's Audience, its Scope, or both. Its Audience can grow from its author's private overlay to one or more Teams, or to the whole Organization. Its Scope can widen from repo to cross-repo. Promotion makes knowledge learned narrowly available to more Members. The promote right is held per Audience: for each Team, and for the Organization as a whole. A Team's human Members hold its right by default; agent Members hold none unless explicitly granted. A Member without the right for the target Audience can only propose, and a holder of that right decides. Episodic (session-scoped) Memory is never promoted; a lesson worth keeping from a session is written as a new Semantic Memory.
_Avoid_: Publish, share, merge

**Baseline**:
What an Audience last vouched a Memory against: the content fingerprints of its Anchors. The Memory is stale for that Audience once the published code differs from it, until someone affirms it.
_Avoid_: Snapshot, version

**Affirmation**:
A holder of an Audience's promote right vouching that a Memory still holds for the code as it is now. It clears staleness for that Audience only; a reader sees the Memory as fresh if any Audience they share it through has affirmed it.
_Avoid_: Renewal, approval

**Correction**:
A Memory that supersedes another. Once promoted to an Audience it **displaces** the older version for that Audience's Members who can see everything it anchors, and for no one else. Retracting it does not bring the older version back.
_Avoid_: Edit, update

**Reinstatement**:
Lifting a displacement for one Audience, by a holder of its promote right, after the Correction is gone.
_Avoid_: Undo, restore (that is a database restore)

**Reader Ceiling**:
The repositories and Audiences an artifact read by several people may draw on: what every one of them may see. The server sets it from where the artifact will be read, never from the agent that writes it.
_Avoid_: Filter, scope

**Authority Log**:
The append-only record, outside the database, of every act that must survive a database restore: who may see or do what, and which Memories were withdrawn or displaced.
_Avoid_: Audit log (that is a record for people, inside the database)

**Restore Gate**:
The state in which no Member is served after a database restore, until authority has been rebuilt from the Authority Log and confirmed.
_Avoid_: Maintenance mode
