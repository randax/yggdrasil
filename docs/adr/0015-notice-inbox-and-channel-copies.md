# Notices live in an inbox, and channels carry only copies

Status: accepted. Supplies the notification path that [ADR 0008](0008-team-granted-repository-visibility.md), [ADR 0009](0009-human-login-agent-binding-forge-sync.md), [ADR 0010](0010-ask-agent-and-chat-adapters.md) and [ADR 0013](0013-pr-impact-report.md) left open, and amends ADR 0009 (which claims a login stores, and the GitHub login scope), ADR 0010 (what the Slack adapter delivers), [ADR 0014](0014-web-gui-stack.md) (header, account page and one ceremony-origin page without a login) and RFC 0001 (§2, §5.1 and §7).

Earlier ADRs promise some two dozen kinds of notice. Some are never to be dropped, and some must reach a Member fast because the Member may be the victim of the act. None of them says where a notice is kept or how it travels. Yggdrasil had no inbox, no email and no stored delivery address.

Three ideas run through the rules:

- **The record is ours, the copy is not.** A notice is a row in Postgres. What goes to Slack or email is a copy that Yggdrasil can neither recall nor narrow, so a copy says almost nothing.
- **Never dropped means committed with the act.** A third party accepting a message is not a record.
- **A lost alert is worse than a repeated one.** Where a failure or a restore leaves doubt, a security alert is sent again.

## Decision

### The inbox

- Every notice is a row addressed to one human Member, or held for the first Member who later qualifies (ADR 0008). It is written in the transaction that commits the act, or, for the passes that run on their own (the impact pass, staleness, a condition that starts), in the transaction that records their result.
- The web GUI's notices page is where notices are read. Each is rendered for the reader's current effective view, without any Break-glass Session, when it is opened.
- A row about a repo that is outside the reader's view is left out of the list, the unread count and every banner, and returns, still unread, if the repo comes back into view. A link to such a row, to a purged row, to someone else's row and to a row that never existed all show one fixed text: "This notice is not available."
- ADR 0008's Admin alert about a repo is the one exception: Admins are not filtered by view for it. It names the repo, in the inbox only, and carries nothing else.
- Service Agents receive no notices. A notice about a Personal Agent goes to its principal.

### What a copy may say

- A copy carries the notice kind, a count of items, account facts and a link. It carries nothing derived from a repo: no repo, path, Symbol, Team or Change Request name, and no Memory text.
- **Account facts** concern the recipient's own account, or for an Admin the deployment: the token kind, the source address and coarse location the server observed, a passkey change, a budget figure. They do not depend on Visibility. An Admin copy about a Member may name that Member.
- A link opens the inbox row after login. The one other link a copy may hold is the revoke-only link below.
- Ask's replies, private ones included, are answers rendered for their asker under ADR 0010. They are not notices and no rule here applies to them.

### Channels

- **Slack direct message**, through ADR 0010's adapter `Notice` type, to the account of an active Chat-account Binding. Delivery needs the Slack adapter but no LLM provider, so an Organization may run it with Ask's answers off.
- **Email**, sent by the `yg` server itself through an SMTP relay an Admin configures. The relay needs TLS; configuring or changing it takes an Admin hardware-key step-up, a reason, audit and a notice to every Admin, because the relay sees every copy.
- **Waddle direct message**, once its bots can send one (W3 in ADR 0010).
- There is no Web Push: it passes through browser vendors' push services, which no Admin chose.
- **Every channel** means every push channel the recipient has, and is what "other channels" means in ADR 0009. An act that takes a channel away (a binding revoked, an address changed, an account recovered) also notifies the channel it removed.
- With neither SMTP nor a chat adapter, notices reach only the inbox. With Slack alone, every push copy passes through the Ask host, which could suppress it. The admin status page states either condition.

### The delivery address

- An email address comes only from a Login Provider, and nobody can type one in. For each provider an Admin declares, with step-up, the claim that holds a verified address: for a standard OIDC provider `email`, only when `email_verified` is true; for Entra, whose `email` claim is not guaranteed verified, the claim the Admin names; for GitHub the account's verified primary address, which adds `user:email` to the login scope.
- The value is stored on the login identity, replaced or cleared by every validated login in the order ADR 0009 sets for SSO-match values. It is a delivery address only: never a key, and never evidence for a match.
- A Member with several login identities chooses among the addresses they assert. With none asserted, the Member has no email channel and the account page says so.
- A change of the address in use, whatever caused it, is a security notice, sent to the old address and to every other channel. The old address is discarded once its copy has been sent or has finally failed.

### Tiers

| Tier | Notices | Push copies |
|---|---|---|
| **Security** (locked) | device-grant approval; passkey enrolment and removal; login-identity attachment; Forge Link set or moved; Chat-account Binding made or revoked; account recovery; delivery-address change; use of a revoke-only link | immediate, every channel |
| **Widening** (locked) | ADR 0008 widening and Break-glass notices, including ADR 0010's batched ones | always; the Member chooses immediate, hourly or daily |
| **Admin locked** | bootstrap-credential use; `yg admin recover`; provider re-key; SCIM deactivation bursts and identifier conflicts; restore-gate events; Admin key changes; SMTP relay changes | immediate, every channel of every Admin |
| **Admin operational** | Forge sync lapse; Ask budget and anomalous spend; overdue or impossible comment withdrawals; expiring Forge tokens; a Member no push channel reaches; the pending-login digest; ADR 0008's Admin-tier impact alert | each Admin's choice, by kind and channel |
| **Optional** | impact notices; Proposals waiting for review; stale Memories | each Member's choice, by kind and channel, including none |

- Preferences govern copies. The inbox receives every notice. The server ignores any preference for a locked kind, other than the widening tier's cadence.
- Recipients, deduplication, rate limits and holding stay as ADR 0008 and ADR 0013 decide. A batch of widening notices is one copy whose count covers every act, and the inbox lists each act.
- The pending-login digest is a kind of its own with its own daily batch. It never shares a copy or a batch with widening notices, so neither can bury the other. This is ADR 0009's "separate channel".
- Proposals waiting and stale Memories are coalesced into at most one row of each kind per recipient per day. A Proposal goes to the human Members who may decide it; a stale Memory to the human Members who may affirm it.
- **A condition alerts once.** An operational alert that reports a state (a lapse, a paused budget, an overdue withdrawal, an expiring token) is sent when the state starts. The state itself stays on the admin status page until it clears.
- **A shared ops channel.** An Admin may route operational alerts, as copies, to one Slack channel as well. Its readers need not be Admins: they see a kind, a count and a link that opens only for an Admin, so these copies name no Member. Locked tiers never go to a shared channel.

### Delivery

- The row's transaction also writes one pending copy per channel. A dispatcher in the `yg` server sends copies with retries and backoff, and records each as `sent`, `failed` or `suppressed`. No act waits for a copy.
- A hard bounce or a removed chat account marks that channel unhealthy for the Member, and the account page shows it.
- A security or Admin-locked notice that has failed on every channel, or whose recipient has no channel, is pinned: a banner on every page of the web GUI, and one line on the standard error of a human CLI session ("you have an unread security notice", with a link), until the notice is opened. An operational condition tells Admins which Member no channel reaches. It names the Member and never the notice.
- `sent` means the relay or platform accepted the copy. It is not proof that anyone read it, and for chat it is the Ask host's report.

### Revoke-only links

- A device-grant copy and a Chat-account Binding copy carry a link that can revoke, and do nothing else, without a login. It opens a page on the ceremony origin saying what would be revoked. Opening the page changes nothing, because mail scanners and link previews open links. A form post with the page token revokes.
- The link is single-use, bound to one device grant (and the token it produced) or one binding, and stored only as a hash. It ends with that credential, after 14 days, or when the deployment generation changes, whichever comes first. An ended link leads to login. Revocation through it is serialised with redemption exactly as ADR 0009 requires.
- The page sets `Referrer-Policy: no-referrer`, shows no repo, and is rate-limited per address and per link. Each use is audited and sends a security notice.
- It cannot grant, read or undo anything, and never touches a passkey, a Forge Link or a login identity. Alerts about those link to the account page after login, because a bearer link there could lock a Member out.
- Whoever reads the copy (a shared mailbox, the relay, the Ask host) can revoke that one credential. The Member repairs it by granting it again.

### Agents

- The `notices` Verb lists the optional tier, read-only, for a human Member or a Personal Agent. Everything is rendered at read time for the principal's current effective view, and rows outside it are omitted. Waiting Proposals appear as a count: a Proposal's body and anchors are read only by those who may decide it.
- Locked and operational notices never leave through a Verb, whatever token asks. A stolen agent token must not learn which alerts its principal was sent.
- A notice is marked read only in the web GUI. No Verb marks, dismisses or acts on one, and the CLI shows only the pinned line, because an agent may share that shell.

### Restore

- A locked notice is appended to RFC 0001 §5.1's object-storage log through the outbox that authority changes already use, in the same transaction as the row, so replay rebuilds it. Acts with a locked notice and no authority entry today (opening a Break-glass Session, a SCIM burst, a change of delivery address or relay) gain one.
- An entry holds the notice kind, the act's id and time, the actor's and repos' ids, and the recipients' ids or the held condition. It never holds an address, a source location, a stated reason or any content, because the log may be object-locked. A rebuilt notice whose detail existed only in Postgres says that the detail was not recovered. A recipient's id in the log cannot be erased before the log's own retention ends.
- While the restore gate is closed no copy is sent, since who is an Admin, and which addresses and bindings hold, is what the gate is establishing. When it reopens:
  - every copy of a locked notice not recorded as sent goes out, combined into one copy per recipient, channel and tier, and marked "may be a repeat". Pending copies of other tiers are suppressed;
  - an address change replayed from the log clears the restored address until its Member's next login, and bindings follow ADR 0010's restore rule;
  - held notices are addressed only to a Member whose admission has been proven again;
  - revoke-only links are dead, and a resent device-grant or binding copy carries a fresh one;
  - every Member gets one security notice: the server was restored to its state at a given time, and optional notices after that time may be missing.
- Read times are not logged, so a notice read after the snapshot returns unread.

### Retention

- Locked rows are kept for one year after they are read. An Admin may change this, to no less than 90 days. An unread locked row and a held notice never expire, and the admin status page counts the held ones.
- Optional and operational rows are deleted 90 days after they were created.
- A suspended Member keeps their rows. Deleting a Member record deletes them, and the audit log remains the record of the act. Replay skips an entry whose period has passed or whose Member was deleted.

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
- **Keeping rows forever, or one period for all.** The first is an unbounded store of who did what. The second drops a Break-glass notice someone on leave never saw.

## Consequences

- ADR 0008, 0009, 0010 and 0013's promises now share one path, and ADR 0014 gains a notices page.
- The server gains tables for notices, copies, preferences, conditions, delivery addresses and revoke links, a dispatcher, an SMTP client and a purge job, and the ceremony origin gains its first page that works without a login.
- A copy is not enough to triage from: a reader must log in to learn what a notice is about.
- The egress benchmark must cover the relay, and tests must show that: no copy of any kind contains repo-derived text; a locked kind ignores preferences and never leaves through a Verb; opening a revoke link changes nothing; failure on every channel pins the notice; and replay rebuilds each locked kind.
- Where this lands is part of milestone resequencing. Security notices are needed as soon as ADR 0009's ceremonies ship, and widening notices as soon as ADR 0008's do.
