# Notices live in an inbox, and channels carry only copies

Status: accepted. Supplies the notification path that [ADR 0008](0008-team-granted-repository-visibility.md), [ADR 0009](0009-human-login-agent-binding-forge-sync.md), [ADR 0010](0010-ask-agent-and-chat-adapters.md) and [ADR 0013](0013-pr-impact-report.md) left open, and amends ADR 0009 (which claims a login stores, and the GitHub login scope), ADR 0010 (what the Slack adapter delivers, and a notices-only mode), [ADR 0014](0014-web-gui-stack.md) (header, account page and one ceremony-origin page without a login) and RFC 0001 (§2, §5.1 and §7).

Earlier ADRs promise some two dozen kinds of notice. Some are never to be dropped, and some must reach a Member fast because the Member may be the victim of the act. None of them says where a notice is kept or how it travels. Yggdrasil had no inbox, no email and no stored delivery address.

Three ideas run through the rules:

- **The record is ours, the copy is not.** A notice is a row in Postgres. What goes to Slack or email is a copy that Yggdrasil can neither recall nor narrow, so a copy says almost nothing.
- **Never dropped means committed with the act.** A third party accepting a message is not a record.
- **A lost alert is worse than a repeated one.** Where a failure or a restore leaves doubt, a security alert is sent again.

## Decision

### The inbox

- Every notice is a row addressed to one human Member, or held for the first Member who later qualifies (ADR 0008). It is written in the transaction that commits the act, or, for the passes that run on their own (the impact pass, staleness, a condition that starts), in the transaction that records their result.
- **A row has one subject**: a repo, a Memory, a credential or login identity, a condition, or a Member. An act over several repos writes one row per repo and recipient, so a row is either visible or not, never half of each. Rows that concern one act or one batch are grouped when shown.
- The web GUI's notices page is where notices are read. Each row is rendered, and each count computed, for the reader's current effective view and role, without any Break-glass Session. A Proposal's row also needs the right to decide it now, and a stale Memory's the right to affirm it.
- A row the reader may not see now is left out of the list, the unread count and every banner, and returns, still unread, if they may see it again. Row ids are random UUIDs. A link is one lookup scoped to the reader, so a row they may not see, a purged row, someone else's row and a row that never existed return the same status, headers and fixed text: "This notice is not available."
- ADR 0008's Admin-tier notices are the one exception: Admins are not filtered by view for them. Each names the repo, in the inbox only and while its reader is an Admin, and carries nothing else.
- **Opening is not acknowledging.** Rendering, listing and fetching a row change nothing. A row is marked read by its own validated POST (ADR 0014): sent when an optional or operational row is opened, and by an explicit control on a locked one. A pinned row (Delivery, below) is acknowledged only by a step-up.
- Service Agents, Ask's on-behalf-of token included, receive no notices. A notice about a Personal Agent goes to its principal.

### What a copy may say

- A copy carries the notice kind, a count of items, account facts and a link. It carries nothing derived from a repo: no repo, path, Symbol, Team or Change Request name, and no Memory text.
- **Account facts** concern the recipient's own account, or for an Admin the deployment: the token kind, the source address and coarse location the server observed, a passkey change, a budget figure. They do not depend on Visibility. An Admin copy about a Member may name that Member.
- A link opens the inbox row after login. The one other link a copy may hold is the revoke-only link below.
- Ask's replies, private ones included, are answers rendered for their asker under ADR 0010. They are not notices and no rule here applies to them.

### Channels

- **Slack direct message**, through ADR 0010's adapter `Notice` type, to the account of an active Chat-account Binding. Delivery needs the Slack adapter but no LLM provider: the Ask role starts in a notices-only mode without one, with question handling, capture and every query off.
- **Email**, sent by the `yg` server itself through an SMTP relay, over TLS. The relay and its credentials are set in the server's environment, as the bootstrap credential is, and never stored in Postgres, so no restore brings an old relay back. At boot the server compares the relay's identity (host, port, account, sender) with the last one used, and a change is audited and notifies every Admin. Whoever sets the server's environment already controls the server.
- **Waddle direct message**, once its bots can send one (W3 in ADR 0010).
- There is no Web Push: it passes through browser vendors' push services, which no Admin chose.
- **Every channel** means every push channel the recipient has, and is what "other channels" means in ADR 0009. An act that takes a channel away (a binding revoked, an address changed, an account recovered) also notifies the channel it removed.
- With neither SMTP nor a chat adapter, notices reach only the inbox. With Slack alone, every push copy passes through the Ask host, which could suppress it. The admin status page states either condition.

### The delivery address

- An email address comes only from a Login Provider, and nobody can type one in. For each provider an Admin declares the claim that holds a verified address: for a standard OIDC provider `email`, only when `email_verified` is true; for Entra, whose `email` claim is not guaranteed verified, the claim the Admin names; for GitHub the account's verified primary address, which adds `user:email` to the login scope. Declaring or changing it takes an Admin hardware-key step-up, a reason and audit, and notifies every Admin.
- The value is stored on the login identity, replaced or cleared by every validated login in the order ADR 0009 sets for SSO-match values. GitHub issues no ID token, so its value is ordered by a sequence the server takes before it asks GitHub, and an older answer is discarded. A failed request changes nothing; an answer with no verified primary address clears the value.
- It is a delivery address only: never a key, and never evidence for a match. It counts while its login identity is attached, inside its Liveness Window and neither suspended nor awaiting a re-key's self-verification (ADR 0009), and its provider is enabled.
- A Member with several login identities uses the first that asserts one, or chooses another with a passkey step-up. With none asserted, the Member has no email channel and the account page says so.
- A change of the address in use, whatever caused it, is a security notice, sent to the old address and to every other channel. The old address is kept only on that copy, and is discarded once the copy is sent or has finally failed.

### Tiers

| Tier | Notices | Push copies |
|---|---|---|
| **Security** (locked) | device-grant approval; passkey enrolment and removal; login-identity attachment; Forge Link set or moved; Chat-account Binding made or revoked; account recovery; delivery-address change; a credential revoked through a revoke-only link; a restore | immediate, every channel |
| **Widening** (locked) | ADR 0008 widening and Break-glass notices to every tier, Admins included, and ADR 0010's batched ones | always; the Member chooses immediate, hourly or daily |
| **Admin locked** | bootstrap-credential use; `yg admin recover`, and its cancellation; provider re-key; a delivery-address claim declared or changed; SCIM deactivation bursts and identifier conflicts; restore-gate events; Admin key changes; SMTP relay changes | immediate, every channel of every Admin |
| **Admin operational** | a Forge poll cycle that overran; Forge-derived state past half its maximum age; its lapse; a Team-bound channel losing its row; Ask budget and anomalous spend; overdue or impossible comment withdrawals; expiring Forge tokens; a Member no channel reaches; the pending-login digest; ADR 0008's Admin-tier impact notice | each Admin's choice, by kind and channel |
| **Optional** | impact notices to Owning Teams and Team Maintainers; Proposals waiting for review; stale Memories | each Member's choice, by kind and channel, including none |

- Preferences govern copies. The inbox receives every notice. The server ignores any preference for a locked kind, other than the widening tier's cadence.
- Recipients, deduplication, rate limits and holding stay as ADR 0008 and ADR 0013 decide. A batch of widening notices is one copy, and the inbox lists each act.
- The pending-login digest is a kind of its own with its own daily batch. It never shares a copy or a batch with widening notices, so neither can bury the other. This is ADR 0009's "separate channel".
- A Proposal's row goes to the human Members who may decide it, and a stale Memory's to the human Members who may affirm it. Their copies are batched daily, each kind on its own.
- **A condition alerts once.** An operational alert that reports a state (a lapse, a paused budget, an overdue withdrawal, an expiring token) is sent when the state starts. The state itself stays on the admin status page until it clears.
- **A shared ops channel.** An Admin may, with step-up and audit, route copies of operational conditions to one Slack channel as well. Its readers need not be Admins: they see a kind, a count and a link that opens only for an Admin, so these copies name no Member. Locked tiers never go there, nor does anything a Member's query or Change Request can trigger, the impact notice and anomalous spend included, because its presence and timing would tell the caller what ADR 0008 hides.

### Delivery

- The row's transaction also writes one pending copy per channel, bound to the endpoint it will use: that binding, or that address. A retry never looks the endpoint up again, so a replacement account cannot receive an older grant's link. A copy whose endpoint has since gone is suppressed, except the one that warns of its removal.
- A dispatcher in the `yg` server sends copies with retries and backoff, and records each as `sent`, `failed` or `suppressed`. No act waits for a third party to accept a copy.
- Before every attempt the dispatcher checks that the restore gate is open and the deployment generation current on that database connection, and that the recipient still qualifies: their role, and their view for each row. The count covers only rows that still qualify, and a copy left with none is suppressed.
- A locked notice's copy is sent only after its log entry is durable (Restore, below).
- A rejected recipient or a removed chat account marks that endpoint unhealthy, and the account page shows it. Only what the relay or platform answers at handover counts: Yggdrasil receives no mail, so a bounce that arrives later is seen by the relay's operator alone.
- A security or Admin-locked notice is **pinned** when its recipient has no channel, or when no copy has been accepted within 15 minutes: a banner on every page of the web GUI, and one line on the standard error of a human CLI session ("you have an unread security notice", with a link), until the notice is acknowledged with a step-up on the ceremony origin: a passkey touch, or an Admin's hardware key. One step-up acknowledges the pinned notices its page lists, and no others. A copy accepted later does not unpin a notice, and a session alone cannot, because the session may be what the notice warns about. An operational condition tells Admins which Member no channel reaches; it names the Member and never the notice. A deployment with no channel configured raises one condition for itself, not one per Member.
- `sent` means the relay or platform accepted the copy. It is not proof that anyone read it, and for chat it is the Ask host's report.

### Revoke-only links

- A device-grant copy and a copy about a new Chat-account Binding carry a link that can revoke, and do nothing else, without a login. It opens a page on the ceremony origin saying what would be revoked. Opening the page changes nothing, because mail scanners and link previews open links. A form post with the page token revokes.
- The link is single-use, bound to one device grant (and the token it produced) or one binding, and stored only as a hash. It ends with that credential, after 14 days, or when the deployment generation changes, whichever comes first. An ended link leads to login. Revocation through it is serialised with redemption exactly as ADR 0009 requires.
- The page sets `Referrer-Policy: no-referrer`, shows no repo, and is rate-limited per address and per link. The one post that revokes the credential is audited and writes one security notice in the same transaction. Opening the page, a rejected post and a repeated post write none.
- It cannot grant, read or undo anything, and never touches a passkey, a Forge Link or a login identity. Alerts about those link to the account page after login, because a bearer link there could lock a Member out.
- Whoever reads the copy (a shared mailbox, the relay, the Ask host) can revoke that one credential. The Member repairs it by granting it again.

### Agents

- The `notices` Verb lists the optional tier, read-only, for a human Member or a Personal Agent. Everything is rendered at read time for the principal's current effective view, without any Break-glass Session, and rows outside it are omitted. Waiting Proposals appear as a count: a Proposal's body and anchors are read only by those who may decide it.
- The Verb refuses Service Agents and is not among the read Verbs ADR 0010 grants Ask.
- Locked and operational notices never leave through a Verb, whatever token asks. A stolen agent token must not learn which alerts its principal was sent.
- No Verb marks, dismisses or acts on a notice. `yg notices` is the Verb. Beyond it, the CLI shows only the pinned line, because an agent may share that shell.

### Restore

- **Logged with the act.** A locked notice is recorded in RFC 0001 §5.2's object-storage log through the outbox that authority changes already use, in the same transaction as its rows. One entry per act lists every row it wrote, keyed by the act's commit id, so replay is idempotent and rebuilds all of them under their original ids. Acts with a locked notice and no authority entry today (opening a Break-glass Session, a SCIM burst, a change of delivery address, of its declared claim or of the relay) gain one. Such an act is acknowledged and takes effect, and its copies may be sent, only once the entry is durable.
- **What an entry holds.** The notice kind, the act's id and time, the ids of the actor, repos and credentials, and the recipients' ids or the held condition. It never holds an address, a source location, a stated reason or any content, because the log may be object-locked. A rebuilt notice whose detail existed only in Postgres says that the detail was not recovered. A recipient's id in the log cannot be erased before the log's own retention ends.
- **Later events are logged too, as ids alone:** assigning a held notice to a Member, purging a locked row, and deleting a Member. Replay therefore never assigns a held notice twice or brings back a purged row. Read times are not logged, so a notice read after the snapshot returns unread.
- **While the gate is closed** no copy is sent, since who is an Admin, and which addresses and bindings hold, is what the gate is establishing. The one exception is the closing itself: the server sends a fixed, content-free email to an ops address set in its environment beside the relay, where one is set. Admins get their restore-gate notices when it reopens.
- **When it reopens:**
  - every locked notice that replay rebuilt, and every locked copy still pending in the snapshot, goes out to recipients who still qualify, combined into one copy per recipient, channel and tier and marked "may be a repeat". Copies that had already failed are not retried. Pending copies of other tiers are suppressed;
  - an address change replayed from the log clears the address it touched until its Member's next login. A changed claim declaration replayed from the log clears that provider's declaration and every address stored through it, and logins store none until an Admin declares the claim again with step-up. Where the log cannot be proved complete, every provider's declaration and every stored address is cleared the same way. The restore notice covers these clearings, so none sends a change notice of its own. Bindings follow ADR 0010's restore rule; the shared ops channel's route is cleared unless the log proves it current;
  - a warning still owed to an address or binding that the replayed act removed can no longer reach it, because the log holds no address; it goes to the Member's other channels and the inbox;
  - an unassigned held notice is tested again against its whole original condition, the actor's exclusion included;
  - revoke-only links are dead. A resent copy carries a fresh link for each credential that replay shows live; one that the restore or its replay ended is listed as history, with no link;
  - every Member gets one security notice: the server was restored to its state at a given time, and optional notices after that time may be missing.

### Retention

- Locked rows are kept for one year after they are read. An Admin may change this, to no less than 90 days. An unread locked row and a held notice never expire, and the admin status page counts the held ones.
- Optional and operational rows are deleted 90 days after they were created.
- A suspended Member keeps their rows. Deleting a Member record deletes them, and the audit log remains the record of the act.

## Considered options

- **Push only, with no inbox.** "Never dropped" would depend on a third party accepting a message.
- **An inbox with no push.** A device-grant alert read at the next login is too late.
- **Copies with full content.** Useful without a click, but each becomes a permanent leak when Visibility narrows, and Slack and a mail archive become a second copy of the brain.
- **An Admin setting for how much a copy says.** A setting that can switch the Visibility guarantee off.
- **Slack alone, or one generic webhook.** Slack alone leaves no channel independent of the Ask host. A webhook delivers nothing by default, and nobody can tell whether it arrived.
- **An address the Member types, confirmed by link, or the SCIM `emails` attribute.** The first lets a hijacked session redirect the alerts about itself behind one touch. The second gives ADR 0009's deliberately inert directory records a second job.
- **Letting Members turn everything off, or nothing.** The first silences the alert about the attack. The second makes people mute the bot, alerts included.
- **Admin alerts to a shared channel only.** No record that each Admin was told.
- **Blocking the act until its alert is delivered.** Login would be only as available as Slack or the relay.
- **Agents see no notices, or all of them.** The first loses a natural agent task, triaging what changed in code the principal's Team owns. The second shows a stolen token the alerts about itself.
- **A restore that suppresses every pending copy.** Acts survive a restore through replay, so their notices must too.
- **A login and a passkey touch to revoke from a copy.** A victim without their passkey at hand could not act while the attacker held the token. Revoking only narrows.
- **The relay in Postgres, behind an Admin step-up.** A restore would bring back a retired relay and send it every unsent copy, revoke links included.
- **An ordinary button to clear a pinned notice.** A hijacked session could silence the only signal left about itself.
- **Keeping rows forever, or one period for all.** The first is an unbounded store of who did what. The second drops a Break-glass notice someone on leave never saw.

## Consequences

- ADR 0008, 0009, 0010 and 0013's promises now share one path, and ADR 0014 gains a notices page.
- The server gains tables for notices, copies, preferences, conditions, delivery addresses and revoke links, a dispatcher, an SMTP client and a purge job, and the ceremony origin gains its first page that works without a login.
- In a deployment with no channel every security notice is pinned and costs a touch, and a Member who lost their passkeys keeps the banner until recovery.
- A copy is not enough to triage from: a reader must log in to learn what a notice is about.
- The egress benchmark must cover the relay, and tests must show that: no copy of any kind contains repo-derived text; a locked kind ignores preferences and never leaves through a Verb; two identical changes, one with hidden impact and one without, look the same to their caller in every channel; the four unavailable cases answer alike; opening a revoke link or a notice changes nothing; Ask's token cannot call the Verb; failure on every channel pins the notice; and replay rebuilds each locked kind once, without reviving what was purged.
- It lands in M2 with the ceremonies and Visibility, with email as the only channel; Proposal and staleness notices and the `notices` Verb follow in M3, impact notices in M4, and Slack copies in M5 with the adapter.
