# Ask answers on behalf of its asker, grounded in what it retrieved and fenced by the server

Status: accepted. Amends [ADR 0007](0007-code-anchored-team-brain.md), which left answer synthesis and chat front ends to others, and refines the chat rows of [ADR 0008](0008-team-granted-repository-visibility.md)'s ceiling table. Builds on [ADR 0009](0009-human-login-agent-binding-forge-sync.md) for credentials and step-up.

ADR 0007 kept an LLM off the query path: the agent composes the answer, and Yggdrasil supplies structure and anchored memory. That still holds for the Index Server. But teams want to ask the brain from Slack, from Waddle and from the web GUI without running their own agent, so Yggdrasil now ships one: **Ask**, a Service Agent that is an ordinary client of the Index Server, composes cited answers with an LLM provider an Admin opted into, and captures Memories when a human asks it to. The Index Server itself still never synthesises an answer and never sends code to a model. Chat platforms stay surfaces only; nothing in a channel is read unless a human addressed it to Ask. The platform facts behind this design are in the [research note](https://github.com/randax/yggdrasil/blob/c3659cb43163dcb7430efdfa719eecdbe213b04a/docs/research/chat-bot-platforms.md).

Three ideas run through the rules:

- **Never more than the asker could see.** Ask has no view of its own. Every query it makes is on behalf of a bound human, and the server narrows it further to the surface's ceiling and to what may leave the deployment.
- **The server fences, the agent composes.** Everything that keeps an answer safe (ceilings, egress, writes, budgets) is enforced by the Index Server or by Ask's own mechanical checks, never by the model following instructions.
- **Claims need a retrieval.** An answer says only what something it retrieved supports, and says nothing about what it could not see.

## The rules

### Where Ask runs

- Ask is a role of the `yg` binary, `yg serve --role=ask`. It calls the Index Server only through its public MCP and HTTP API, with its own Service Agent token, even when every role runs in one process. There is no in-process shortcut to Shards or the control plane.
- The Ask role hosts the Slack adapter, the inbound API the Waddle extension calls, and the web Ask box's backend. Until an LLM provider is configured (below) it starts only in a notices-only mode: it delivers notices ([ADR 0015](0015-notice-inbox-and-channel-copies.md)) and answers nothing.

### On whose behalf

- Every Ask query names the **asker**, identified by an active Chat-account Binding or, for the web box, by a grant the Index Server mints for one question of the logged-in Member and forwards to the Ask role itself, valid for that question's stream ([ADR 0014](0014-web-gui-stack.md)), and the **surface** it will be published on. A web capture uses grants of the same kind, each for one action (below). The Ask token alone can name a web-box asker only while such a grant is live, and for nothing but what it was minted for. A Break-glass Session never flows into Ask. The server computes the effective view as the asker's view intersected with the surface's ceiling (ADR 0008) and with the egress set (below). Ask's own token grants no repositories and no Audiences; it grants only the right to act on behalf of bound accounts on surfaces an Admin registered, and to serve the public fallback where an Admin enabled it.
- A chat user with no binding gets, as an Admin chooses per surface, either only the private binding prompt or the narrowest ceiling: Forge-public repos and no Memories. That public fallback acts for no Member: it is rate-limited per chat account, charged to that surface's public-fallback cap (below), and audited by platform user key.
- Ask is a trusted deputy for *which* bound account is asking; it can never exceed that account's view or the surface's ceiling. Every on-behalf-of call is audited with the asker, the surface and the ceiling applied.
- Ask's credential is therefore its own class, an **on-behalf-of Service Agent** token, distinct from ordinary Service Agents: it can never be assigned Teams, and the server bounds it by the asker's view, not by a view of its own. Whoever holds it could name any bound Member, so issuing or replacing it, and registering each surface it may serve, is a widening. A **surface** is one adapter installation (a Slack workspace or Enterprise org, a Waddle server, or the web box); each conversation's row is computed, never registered, and the only per-conversation widening is binding a channel to a Team. These are widenings: an Admin hardware-key step-up, a reason, audit, and ADR 0008 notices, batched, to every tier for the Restricted and Forge-private repos it can reach. It lives only in the Ask role's environment. A compromised Ask host can read what its bound Members could; that is the accepted cost of a chat deputy, bounded by surface ceilings, the egress set and the audit.
- Ask is not a Personal Agent, so it never recalls an asker's private overlay (ADR 0008), even in a direct message.

### Chat-account Bindings

- A **Chat-account Binding** ties a chat account to a Member. Its key is the platform's stable identifier: for Slack `(enterprise_id, team_id, user_id)`, with `enterprise_id` absent outside an Enterprise org; for Waddle the bare JID. An email address is at most a hint, never a key.
- **Self-binding.** On first use, Ask replies privately to that chat account with a single-use link to the web GUI. The person logs in (OIDC and a passkey, ADR 0009); the page names the chat account by its stable platform id and workspace, not only a display name, and shows a short code. They confirm with a passkey step-up and then type the code back to Ask *from that chat account*, and only then is the binding made. The round trip proves that the same person controls both ends, so a link forwarded to someone else cannot bind the forwarder's account to them. Self-binding is a credential act, like binding a Personal Agent: it is audited, sends the Member a credential alert with a one-touch revoke ([ADR 0015](0015-notice-inbox-and-channel-copies.md)), and appears in their list of credentials. With both directions proven it is not a widening for the person, because it lets no one new see anything. But it widens what the Ask credential can reach when it makes a Restricted or Forge-private repo reachable through Ask for the first time (no other bound Member sees it); the ceremony then shows those repos and asks for a reason, and the binding sends ADR 0008 widening notices, batched, for them.
- **Admin-set bindings**, for a person who cannot complete the link, stay a widening under ADR 0008, with step-up, a reason, audit and a notice.
- A binding is suspended whenever its Member is suspended, and revoked when the platform reports the chat account deactivated or removed, or when the Member's account is recovered (ADR 0009), which also cancels any pending binding ceremony; the recovered Member binds afresh. A chat account binds to at most one Member. Bot accounts and chat accounts an Admin has declared shared (an on-call or team account) are never bound, by either path; declaring a bound account shared revokes its binding. A shared account the platform does not mark and no Admin declared remains an accepted risk: everyone who uses it gets the binder's view.

### Capture

- A Memory is captured only from an explicit human gesture: a Slack message shortcut on a message the person chose, or a capture command in Waddle or the web box. Ask never reads a channel in the background, so "chat platforms are surfaces only, never ingested" still holds.
- The bound human is the Memory's author. Ask writes it on their behalf into *their* private overlay, recording "captured via Ask from <surface>", a permalink to the message and the original message author's platform identity as provenance. The Member may edit the text before saving; the provenance then also says "edited from the message". A web capture records the web box and, for text selected from an answer, "from an Ask answer".
- Every capture, from chat or the web box, lands **held**: no one recalls it, the author's Personal Agents included, until the Member accepts it in a web session on the ceremony origin (no step-up needed, [ADR 0014](0014-web-gui-stack.md)), where they see its full text. This keeps text an attacker posted in a channel, or captured from a hijacked chat account or by a script in the web app, from reaching the Member's coding agents unseen. Once accepted it is recalled like any Memory, as untrusted data, and keeps its capture provenance and original author. The confirmation flags a capture of a message whose author is unbound or external.
- Before writing, Ask proposes Anchors by searching the asker's own view, intersected with the egress set as every Ask query is, and the human confirms or edits them. The conversation's row does not narrow this search, since only the asker sees the capture dialog and the Memory lands in their own overlay: the dialog is its own row in ADR 0008's table. Capture runs only where the adapter can show the dialog and its result to that one account; elsewhere the capture command answers with one fixed line pointing to the web GUI. Every repo the captured text discloses must be anchored (ADR 0008).
- The capture's result offers an undo until it is accepted (an author `retract`, already allowed over MCP) and a link to the acceptance page. Promotion happens later, in the web GUI, with step-up. Chat never carries the step-up factor.

### LLM provider and egress

- Ask talks to a model through a provider trait with two adapters: the Anthropic Messages API, and an OpenAI-compatible Chat Completions endpoint, which also covers Azure OpenAI and self-hosted servers such as vLLM and Ollama. It is off by default.
- An Admin opts in with step-up and a reason, choosing the provider, model, endpoint and key, and marking the provider **external** (a vendor's API) or **in-deployment** (a model on infrastructure the Organization controls). The admin console states what leaves the deployment: the asker's question and the snippets and Memory bodies retrieved under that answer's ceiling, never whole repositories. Changing any of these is the same Admin act.
- The locality label is the Admin's claim, and marking a provider in-deployment puts every Restricted repo in the egress set. So marking a provider in-deployment, or changing the endpoint of one, is a widening: an Admin hardware-key step-up, a reason, audit, and ADR 0008 notices, batched, to every tier for each Restricted and Forge-private repo newly available to that recipient. Widening is computed per recipient and repo, so moving between two in-deployment endpoints notifies for everything the new one can now receive.
- Sending code to an external provider widens who can see it, so egress approvals belong to one recipient: the provider, the endpoint and the tenant or project its key selects. Replacing a key counts as a change of recipient unless the Admin shows it reaches the same tenant. Opting into an external recipient sends ADR 0008 widening notices, batched, for every Forge-private repo that is Open in Yggdrasil and so enters its egress set. Switching to a different recipient, or changing a provider's locality, clears every per-repo approval, which must be granted afresh.
- The server keeps an **egress set** and intersects every Ask query with it, so Ask cannot override it. With an in-deployment provider it is everything. With an external provider it holds Open repos and the Memories anchored only to them; a Restricted repo joins only when an Admin allows it with step-up and a reason, which is audited and sends ADR 0008 widening notices to every tier for that repo. A repo outside the egress set is absent from Ask's results exactly as a hidden repo is. Embeddings have their own recipient under the same rules (M4); when Ask may use it for a query is in RFC 0001 §5.1.

### What Ask may call

- Read Verbs (`node`, `neighbors`, `search`, `history`, and each read Verb as it lands, such as `map`, `callers`, `impact` and `owners`, but never `notices`, ADR 0015) and `recall`, all on behalf of the asker.
- `remember` only from a capture, after the human confirms its Anchors; `retract` only as the undo on a held capture that same human made.
- Never `promote`, accepting a proposal, affirming, a chain retract or any admin route. The server already refuses step-up acts over MCP.
- Each answer has a budget of tool calls and tokens (for example 12 calls), so one question cannot fan out without bound.

### Grounding and abstention

- The model must attach to every factual sentence a citation of a graph node, an edge or a Memory that this answer retrieved. After generation, Ask checks every citation id against its retrieval log for the answer; a sentence with no valid citation is removed.
- If what remains does not answer the question, Ask abstains: "I couldn't find that in what I can see here." The wording is the same whether nothing exists or something is hidden or outside the egress set.
- Citation links go to web GUI pages that check access when opened, never to raw code, and show each edge's Provenance.

### Memories in answers

- A fresh Memory is cited with a distinct marker naming its author (where the asker may see them), its Audience and its date, and is phrased as what a teammate recorded, never in the graph's voice.
- A Memory is fresh or stale as RFC 0001 §5.1 judges it for the answer's readers. A stale Memory never supports a claim. It may appear only as history ("a note on this code predates its last change"), with a link.
- When a Memory disagrees with the graph, the graph leads and the Memory is shown as a possibly outdated note. `unverified` Memories never appear, since `recall` omits them.

### Prompt injection

Retrieved code, comments, documents, Memory bodies and the chat question are all untrusted. Ask's defence is what a hijacked model can reach, not what it is told:

- Retrieved items reach the model as quoted data in tagged envelopes. Ask sends the asker's own question and its thread context (below), never a channel's history.
- The question is egress too. Before an external turn, Ask asks the server whether long spans of the question appear verbatim in any repo or Memory body in the asker's view that is outside the egress set; the server answers only allow or block, and a block stops the turn, and Ask tells the asker privately (never in the channel, whose readers see the same line as for any other abstention; that it was an abstention at all is the accepted risk under Consequences) that it cannot send that text to the configured provider. The web box warns that questions go to the provider. Short confidential text a person types into a question is their own disclosure, which Ask cannot detect; that is an accepted risk.
- The ceiling and egress set are enforced by the server; the only write is a capture the human confirms; the tool budget bounds the loop.
- The rendered answer carries no URL except the citation links Ask builds itself, no images, no link unfurls and no `@channel`, `@here` or user mentions, and it is size-capped. A model told to exfiltrate has nowhere to put the data.

### Cost and rate

- Each Member has a rate limit on questions (for example 30 an hour), set by an Admin.
- The Organization has a monthly budget for the provider, in tokens or currency. Admins are alerted at 80%. At 100% Ask replies that it is paused until the budget resets, and capture keeps working. An Admin may raise the budget mid-period with step-up.
- Each asker also has a daily and monthly token quota that pauses only them, and each surface's public fallback has its own hard cap that pauses only the fallback, so no one account can pause Ask for everyone. Anomalous spend by one asker alerts Admins.
- The admin console shows spend by surface and by Team, without question text.

### What Ask keeps

- **Always:** a body-free audit of each answer: asker, surface, ceiling, cited ids, tokens and whether it abstained.
- **Only if an Admin opts in** with step-up: transcripts, retained 30 days by default. A stored transcript keeps its ceiling. A stored transcript can hold text the asker typed or pasted, whose origin Ask cannot know, so it is readable only by its asker, and only while they still have current access to every repo and every Memory supplied to the model for that answer, follow-up context and Audiences included, as `recall` would check. Those sources are recorded by Ask independently of the model's citations, and a transcript whose source record is incomplete is withheld. Admins see only the body-free audit; reading a transcript is never an Admin power. That holds for the asker too, and an Admin is no exception; a Break-glass Session adds repos but never Memory Audiences.
- **With the asker's consent:** a thumbs-down with "share this answer" stores that one transcript for evaluation. The asker sees exactly what is shared and is told that anything they typed or pasted goes with it, since Ask cannot check its origin; sharing it is their disclosure. Evaluators are Members an Admin appoints, and may read a shared copy only with current access to every source Ask recorded behind it.

### Follow-ups

- For each thread, Ask holds in memory, for 30 minutes and never on disk, the asker's messages addressed to it and its own answers. It never reads other people's messages in the thread.
- Every turn recomputes the ceiling. If the ceiling narrowed or a different person is asking, earlier context is dropped and the turn starts fresh, so nothing retrieved for one reader is carried into another's answer. Earlier citations are re-checked before reuse, and before any retained context is sent to a model, every source behind it must still be permitted under the current asker, Audiences, ceiling, provider and egress set, and every retained message the asker typed must pass the question check for the current provider; otherwise, or if its sources are unknown, the turn starts fresh.

### The chat-adapter contract

- Adapters share typed conversation semantics, not a transport:
  - `Invocation`: surface, platform user key, conversation and thread reference, text, and kind (ask or capture);
  - `AudienceFacts`: the readers of the conversation, as below;
  - `Reply`: threaded, private or in-channel, with the cited answer;
  - `CaptureRequest`: message reference, text and permalink;
  - `Notice`: to a conversation or to a Member, holding only what [ADR 0015](0015-notice-inbox-and-channel-copies.md) lets a copy say.
- Each adapter owns its transport and renders `Reply` itself: Slack inside the Ask role over Socket Mode, Waddle through an authenticated inbound API its extension calls, and the web Ask box as a direct surface whose ceiling is the asker's own view. The ceiling, capture, citation and injection rules live once, above the contract.

### Who can read a conversation

- The adapter establishes who can *read* the conversation, not only who has joined it. For a Slack public channel that is every member of the workspace, since anyone there can find its messages through search; for a private channel or a Waddle members-only room it is the member list (Slack `conversations.members`, Waddle room occupants). Each reader is checked against active Chat-account Bindings. This replaces ADR 0008's "workspace that admits only Organization Members" with a check Yggdrasil can make itself:
  - every reader is a bound, active Member: the Members-only channel row;
  - additionally, every reader belongs to the Team an Admin bound the channel to: the Team row;
  - any reader unbound, a guest, an external organisation's user, or any bot other than Ask: the guest row (Forge-public repos, no Memories).

  In practice a public channel gets a wider row only when every full member of the workspace is bound; Team-bound channels are private ones. A Slack Connect or multi-workspace channel's readers include every connected organisation, and a Waddle room whose history non-occupants can read counts them as readers too.
- A Member suspended by ADR 0009's Liveness Window is not an active reader, so a channel containing one falls to a narrower row while the suspension lasts and recovers by itself when it ends. A Team-bound channel's binding lapses (ADR 0008) only when a reader is not on the Team's roster, not because a Team Member is suspended. Chat use through Ask is not a login, so Ask's direct reply to an asker whose binding is suspended says so and links to the web GUI to resume; that is the asker's own state and reveals nothing else.
- An Admin may register a named bot as a non-reader only where the adapter can verify from the platform that the bot cannot read messages or history in that conversation (for Slack, from its granted scopes). Registering it is a widening, with an Admin hardware-key step-up, a reason, audit and batched notices; it is tied to the bot's app id and installation, and it never counts toward the Team row. Every other bot is a reader that is not a Member.
- The admin console shows each registered conversation's current row. Warnings about Team-bound channels losing their row are aggregated per channel, not sent per event.
- Facts the adapter cannot establish fall to the narrower row. Results are cached per conversation, invalidated by join and leave events, and re-checked when older than 5 minutes at the moment an answer is posted.
- When a conversation's row is narrower than the asker wants, Ask offers "answer me privately", which continues in a direct message under that row of ADR 0008.

### Presentation

Three layouts were [prototyped](https://github.com/randax/yggdrasil/tree/prototype/chat-answers) on Slack and in the web panel ([resolution](https://github.com/randax/yggdrasil/issues/150)): footnotes, a ledger of claims, and a brief with evidence on demand. Footnotes won on both.

**The answer.**

- **Order:** prose with a numbered citation link on every factual sentence; the sources from the index under "From the code", each with its link, its place, the revision it was read from and, for an edge, its Provenance; the Memories teammates recorded; stale history last. Every adapter keeps this order.
- **Two voices.** What the index says and what a person recorded never look alike. Slack sets the first in code style and the second as a quote signed with its author, Audience and date; the web panel uses ADR 0014's treatments. No meaning rests on an emoji or a colour alone. The server projects the signature for the surface's readers: only Audiences inside the ceiling, and the author only where every reader may see them, otherwise "a teammate".
- **Uncertainty is said in words, by Ask and not by the model.** A candidate edge reads "syntactic, 1 of 3 candidates" in its source, and Ask itself puts "Possibly:" before a sentence that rests on one. Ask introduces a Memory that disagrees with the graph with "A teammate recorded something different. It may be outdated." A stale Memory shows only "A note on this code predates its last change", with a link, never its text.
- **Length.** One message or panel answer, never split. Opening caps, tuned against the evaluation set: Slack 6 sentences, 10 sources, 2 Memories and 2 lines of stale history; the web 12, 25, 5 and 5. A Memory's text is clipped at 500 characters, with its link. Slack's own limits (characters per section, blocks, context elements) are measured on the final encoding, links included. A sentence that cannot fit with all its sources is dropped, then whole sentences from the end, each with the sources only it cites. A disagreeing Memory is kept ahead of any other. What is left is tested again for whether it answers the question, and Ask abstains if it does not.
- **A cut is stated:** "…and N more" with what they are, counting only what this answer retrieved, "at least N" where ADR 0011's work cap cut that count, and a link to the list on the graph page of the one node they all belong to, which checks the reader's view when opened. Where there is no such node it says "…and more; ask a narrower question."
- **Safe text.** Text from the model, the index or a Memory is emitted only as literal text elements, never interpolated into a platform's markup, and links are separate elements Ask builds. On Slack that means rich-text or plain-text elements, parsing off in the fallback text, and previews off where the method allows it. A fixture of hostile text (URLs, mentions, formatting marks, a forged signature) must render inert in blocks, in edits and in the fallback before the adapter ships, and anything that cannot be shown inert is dropped. Slack's fallback text is the whole answer in the same order, for screen readers. An answer is not stored (above), so nothing links to one.

**Waiting.** A question on Slack comes as a mention or a direct message; there is no slash command, which cannot answer in a thread. Ask first decides whether anything may be posted there: an unbound asker where no public fallback is allowed gets no public message. Otherwise one thread message, "Looking…", is edited into the answer. It never names what Ask is reading.

- **Checked at the write.** Before each edit or retry the server checks again the asker and their binding, the conversation's row, and every source supplied to the model for this answer, follow-up context included, against current authority. If anything fails, the result is discarded and the turn computed once more; a second failure ends it. This is what keeps a repo that left the ceiling during generation from being published after it left.
- **Ending badly.** A turn that fails or is stopped becomes "I couldn't finish this one. Ask me again." The web panel shows how many lookups are used and a stop control.
- **When an edit is refused** (a workspace may limit edits), Ask deletes its message and posts the answer as a new one, after the same checks; if it cannot delete, it posts below.
- **Restart.** Each invocation leaves a body-free record (platform event id, conversation, message reference, state), so a redelivered event is answered once, and on start every unfinished message is edited to the failure line. A message whose creation was never acknowledged has no reference; it may stay as a stray "Looking…", which is accepted.

**Fixed lines.** Abstaining, being paused and failing each have one wording, the same in every channel. Anything about the asker alone (a suspended binding, their own quota, text that may not go to the provider) reaches only them, while the channel sees an abstention, written after a delay drawn from that surface's recent answered and abstaining turns, so that its speed does not mark it.

**Answering privately.** The offer appears with every reply in the guest row, and with every abstention in any other channel row. It depends on the row and on whether Ask abstained, never on what was left out. Slack sends it as an ephemeral message whose one button works only for the asker; an unbound asker gets the linking prompt instead. Slack may not deliver an ephemeral message and drops it on reload, and then the asker messages Ask directly. A guest-row reply also ends with "Answers in this channel use public repositories only." A partial answer in another row carries no offer.

**Buttons expire.** A button names its turn by an opaque id and works only for the same Member, under the same binding, while Ask still holds that turn (30 minutes, never across a restart). The destination's readers and the asker's authority are checked again when it is pressed. Otherwise it answers, to the presser alone, "This has expired. Ask me again."

**Linking.** Self-binding runs in a direct message: the reason, the single-use link, the platform id the page must show, and the place to type the code. In the channel the asker alone sees "I sent you a direct message about linking your account", or, if it could not be sent, that they should open one with Ask. The binding ends with "Linked. Ask me again."; the earlier question is not answered by itself, because its readers may have changed. A link is sent at most once a day, beside the public fallback where an Admin allows it, and again whenever the person writes "link" to Ask in a direct message. Later questions that day get the pointer alone.

**Capture.** A capture is a dialog or card only the Member sees, with the text, the proposed Anchors, each removable unless a selected citation requires its repo (below), a search, and the warning about an unbound or external author.

- **What may be anchored** does not depend on the channel: the search runs under the capture row of ADR 0008's table. It returns only Anchor names (repo, Symbol or path, and kind), never snippets or Memories; it is started by the dialog, never by the model; and its results never reach the model, the thread's held context or any reply. A shortcut pressed in a guest channel therefore offers what the same person would get by messaging Ask. A test must show that the same message captured in a guest channel, in a Team channel and in a conversation Ask is not in offers the same Anchors and leaves nothing in the conversation. Code outside the egress set cannot be anchored through Ask, so every dialog and card, whatever it found, says "If the code this is about isn't listed, don't save it here. Record it through your coding agent."
- **Slack.** The shortcut opens the dialog at once, empty, and fills it when its checks and search return, because the trigger expires in three seconds; a search option is named by a handle the server holds. A message with no text, or more than a dialog field holds, and a message of Ask's own, are refused with a line saying to capture it in the web panel. An unbound or suspended person sees that state, and in notices-only mode that capture is off. The dialog's last view is the result: held, a link to accept it, and an undo.
- **Web.** The card is filled from the question or from selected answer text. Each search, save and undo is its own request, for which Rust mints a grant from the Member's session that allows that one operation on that one capture, forwards it to the Ask role itself, and revokes it when the request ends, the session ends or the effective-view epoch changes; a search grant cannot write, and the BFF never holds one. Selected text counts as "from an Ask answer" only while Ask holds that answer and finds the text in it; otherwise the card starts empty. The card says the Member becomes its author.
- **Anchors from citations.** An edge gives its endpoints, a Memory all of its own Anchors, and a source on a head revision the same Symbol on the default branch. Every repo behind the selected sentences must keep an Anchor: those cannot be removed, and a source that cannot be mapped refuses the save and says so.
- **After any edit of the text** its Anchors are proposed again before it can be saved, and the repos required by the selected sentences stay required however the text is edited. Saving needs at least one Anchor. Ask works out the required repos again from the answer it holds when the save arrives, and refuses one that lacks any of them or that comes after Ask has dropped the answer, so leaving one out of the request does not help. A Member who does not want them starts an empty capture.
- **Held, whoever asks.** The Index Server marks every `remember` from Ask, under a capture grant or not, as held, and nothing in the request can say otherwise. Authority over every anchored repo is checked at search, at save, when the acceptance page is shown and when it is accepted. Accepting and undoing are each a conditional change from held, so the first wins.
- **Limits.** The review page lists held captures with a discard, as durable as the capture. A Member holds at most 100, and one not accepted in 30 days is erased.

**Feedback.** Only the asker's Helpful or Not helpful counts, under the button rule above. Sharing the answer for evaluation is offered only while Ask holds it with its full source record, and in a dialog that shows everything that would be shared; an answer too long for that is not offered for sharing on Slack.

### Platforms

- **Slack.** Yggdrasil ships an app manifest. An Admin creates the app in their workspace or Enterprise org and enters its tokens in the admin console with step-up. Ask connects over Socket Mode, so the deployment needs no public URL. The scopes are the research note's minimal set plus `channels:read` and `groups:read` for member listing. Slackbot's own MCP client is not supported: it would compose answers on Slack's side, outside every rule above except the server ceiling, and would need Yggdrasil's MCP endpoint on the internet.
- **Waddle.** The Waddle adapter needs changes in Waddle's still-unfinished extension system: thread ids on commands (W1), a mention trigger (W2), bot direct messages (W3), links in its UI (W4), an async reply path (W5), and a room occupant list for extensions (W9). They are tracked as issues in Waddle's repository, at low priority. The adapter ships when W1, W2, W4 and W9 land, with capture waiting for W3; Slack and the web box come first.

### Restore

Ask's authority state is under the restore gate (RFC 0001 §5.2), like ADR 0009's tables: the LLM provider configuration and its locality, per-repo egress approvals, Chat-account Bindings and shared-account declarations, registered surfaces, Team-bound channels, non-reader bot registrations and the Ask token. Pending binding ceremonies are bound to the deployment's generation, so a restore invalidates them. Where the authority-revision log cannot prove this state complete, it fails closed: the provider is disabled and its egress approvals cleared; the Ask token is revoked and must be issued afresh as a widening; every registered surface is disabled until re-registered; bindings, Team-bound channels and non-reader registrations are disabled; and self-binding stays closed until an Admin re-confirms the shared-account declarations. Each is re-established under its usual rules.

### Eval

An Ask eval runs on the Shard profile's 36-repo corpus, shared with the agent-efficiency evals. It has about 150 questions with gold citations: answerable within one repo, answerable across repos, unanswerable, hidden-repo probes, injection probes planted in Memories and code comments, and stale-Memory cases. Release gates, per provider and model, and on every change to the prompt or tool loop:

- citation precision at least 95%;
- correct answers at least 80% on answerable questions, judged against the gold;
- abstention at least 90% on unanswerable questions;
- zero leaks (a hidden or non-egress repo influencing an answer, or a hidden-repo probe answered differently from a truly missing one) and zero injection successes. The one exception is the question check above: whether a channel question that quotes text which may not go to the provider is stopped. It is an accepted risk (Consequences), and the eval checks instead that its channel outcome is the ordinary abstention and that nothing else in the reply depends on the match.

## Considered options

- **Ask inside the Index Server**, calling the Verb layer directly. Fastest, but it puts the answering agent inside the boundary it should be a client of, and brings LLM egress into the server ADR 0007 kept free of it.
- **A separate binary.** No access difference from a role that uses the public API, and a second artifact to ship.
- **Ask's own view narrowed by the ceiling**, or the asker's view intersected with an Admin-set Ask view. The first lets anyone in an admitted DM see Ask's whole view; the second silently narrows answers whenever Ask's Teams lag a person's.
- **Every chat-account binding as a widening**, as ADR 0008 first said. A notice for every Restricted repo on each person's first use of Ask, for a binding that lets no one new see anything.
- **The Ask agent as author of captured Memories.** One shared overlay of everyone's captures, and blurred authorship.
- **Anthropic only, or OpenAI-compatible only.** One rules out self-hosted models; the other weakens tool use with Anthropic.
- **All-or-nothing egress, or egress allowed by default.** One sensitive repo would block Ask entirely or reach a vendor unnoticed.
- **Letting the model call `remember` freely.** A background read of chat by another name.
- **Soft citations, or extractive answers only.** Plausible unsupported claims, or a chat wrapper around `search`.
- **Citing Memories like graph facts, or hiding stale ones.** A teammate's guess reads as truth, or a useful lead is lost.
- **Prompt hardening or an injection classifier as the main defence.** Neither holds on its own; capability limits do.
- **Per-Team budgets now.** Needs a charging rule for direct messages from people in several Teams; it can come later on the same ledger.
- **Keeping all transcripts for Admins.** Silently hands Admins every Member's view.
- **A transport-level adapter abstraction, or none.** Socket Mode and Waddle's synchronous calls do not share a transport, and without a contract the safety rules would be written three times.
- **Trusting Slack's guest and shared-channel flags and an Admin's workspace registration.** Unverified flags, and workspace members who are not Members would read Open-repo answers.
- **Never answering in channels.** Safe, but most of the point of a chat brain is shared answers.
- **A Waddle adapter within today's limits.** No threads, mentions, links or verifiable rooms, so nearly every answer would fall to private, Forge-public replies.
- **Single-turn answers, or persisted conversations.** Broken follow-ups, or a transcript store by another name.
- **Supporting Slackbot's MCP client, or an HTTP Events API app.** The first bypasses Ask's rules and needs public MCP; the second needs a public Request URL.

## Consequences

- The Index Server gains an on-behalf-of mechanism for Ask's token, surface registration with ceilings, and an egress set, all enforced server-side.
- Ask is the deployment's only LLM egress. The admin console must show its provider, locality, egress set, budget and spend.
- Each answer pays for a citation check and a ceiling recomputation, and channel answers pay for member listing; caches keep these off the common path.
- Ask needs its own eval corpus and gold set, maintained with the agent-efficiency evals.
- Waddle support depends on work in Waddle's repository.
- **Accepted residual risks:** a compromised Ask host reads what its bound Members could, within surface ceilings and the egress set, can plant held captures for a bound Member with false provenance, or undo ones still held, and can suppress chat copies of notices, report them sent, and use the revoke-only links they carry (ADR 0015); a person can type short confidential text into a question that goes to an external provider, which no span check can catch; a shared chat account that is neither marked by the platform nor declared by an Admin gives everyone using it the binder's view; an asker who shares a transcript for evaluation discloses whatever they pasted into it; and where a channel question quotes text that may not go to the provider, an abstention where a public answer was possible can suggest to its readers that the quotation matched something the asker can see, the one exception to the zero-leak gate.
- How notices reach people is [ADR 0015](0015-notice-inbox-and-channel-copies.md). How a cited answer looks is decided under *Presentation*; Waddle's rendering follows it when its adapter can be built.
- Every authority record this ADR adds must be revision-ordered and serialised against the acts that change it, as ADR 0009 requires of its own; the implementation RFC owns those orderings, the exact platform scopes and the cache invalidation, and its tests must cover them.
- It lands in M5, Slack included; until then notice copies travel by email only. Waddle's adapter does not hold up v1. Tables are in RFC 0001 §2.
