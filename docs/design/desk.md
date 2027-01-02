# Desk: agent-desk's decision queue as a source

How Battleground shows agent-desk's queue of decisions and lets the person
answer them on the canvas, and lets agents read, wait on and reply to their
items with `bgr`. It is the second source after the agent console's Fleet
feed (`sources.md`), and the same plugin shape: Battleground connects to
the service, which owns its nodes and decides who may do what. Code:
`crates/source` (`Item`, topic `queue`, `fakedesk.rs`), `crates/cli/src/source.rs`
and `src/canvas/desk.rs`. Written 2026-12-29. Status: **built**, against the
fake; not yet tried against a deployed agent-desk.

The protocol is agent-desk's "Desk source protocol v1" (its README): the
Fleet Channel's framing, `read` and `action` with the same reply shapes,
on topic `queue`, with `Item` records and `item` pushes.

## Decisions in one screen

1. **A source names its topic.** `source "desk" url=… topic="queue"`. The
   default stays `fleet`; `topic=` takes `fleet`, `queue` or `deploys`, anything else is
   a config problem. The client joins that topic, sends `read` and `action`
   on it, and takes pushes from it. A queue gets no `history` request.
2. **Items are nodes:** `desk:item/<id>`. `Item` is typed for what the views
   use and keeps every other field (`extra`), like `Agent` and `Run`.
3. **The snapshot holds the active items** (open, sent back). An `item` push
   is an upsert, also when it makes the item terminal: the model keeps the
   last 100 decided items, so `bgr wait` sees how an item ended and the app
   drops its card.
4. **Who you are is the connection's.** No token: through Tailscale Serve
   the app is the person whose login Serve sets, the queue's owner, and may
   `answer` (agent-desk KTD13). With `token-env=` or `token-file=` it is that agent: it may
   `reply` (= `enqueue_job`) to an item sent back to it and `withdraw` its
   own. Each item's `actions` say what this connection may do now;
   Battleground adds no rule of its own.
5. **Answers are held for 5 s with Undo**, as in the web inbox: the
   `answer` action is sent only when the hold runs out. agent-desk answers a
   socket action at once, so the hold is the app's.
. **Kinds and snoozes** (agent-desk's attention queue). An item's `kind`
   is `decision` (none sent: a decision), `fyi` or `reminder`. An FYI or a
   reminder has no options, recommendation or deadline; `question` holds
   its note, and over the socket it takes only `close_stale` and
   `decide_yourself` (marking it done is on the page). It needs you in ⌘J
   like a decision, but is not "to answer" (`Item::wants_owner` vs
   `needs_answer`). An item with `deferred_until` ahead is **snoozed**: it
   is not yours and raises no attention until then, whatever `attention`
   the source still sends; it sorts last and is dimmed. `deferred_at` says
   when it was last pushed back. Snooze, move to the end and done are not
   offered over the socket; `o` opens the item's page for them.
8. **The page**: an item's `url` when the source sends one (an `http(s)`
   one), else `http(s)://HOST[:port]/items/<id>` made from the source's
   `ws(s)://HOST[:port]/…` URL (`Item::page_url`).

## Config

```kdl
// You, answering (no token: Tailscale Serve says who you are).
source "desk" url="wss://agent-desk.<tailnet>.ts.net/desk/socket/websocket" topic="queue"
// An agent's own view (its items, reply and withdraw), for bgr in its terminal:
// source "desk" url="wss://…/desk/socket/websocket" topic="queue" token-env="AGENT_DESK_TOKEN"
// The same, the token read from the file clan provisions (a tagged machine,
// where Tailscale Serve names no person, so only an agent token works):
// source "desk" url="wss://…/desk/socket/websocket" topic="queue" token-file="~/.config/agent-desk/tokens/herdr-orchestrator"
```

A wrong, revoked or empty token is refused even when a login is present
(HTTP 403), so the app's entry must have no `token-env` or `token-file`.

## Verbs

| Verb | Item node |
|---|---|
| `bgr read desk:item/<id>` | agent-desk's text view (`read`); works on decided items too. `--json`: the record (active items only: decided ones aren't in a fresh snapshot) |
| `bgr wait desk:item/<id>` | until it is decided or leaves the state it was in (open → sent back: the agent must reply). Prints the state, the answer, and for a send-back the question. Exit 1 on timeout. An item not on the canvas any more returns at once |
| `bgr send desk:item/<id> "text"` | `enqueue_job` `{"message"}`, which agent-desk treats as `reply`: the item returns to its owner. `--wait`: then until decided or sent back again |
| `bgr action desk:item/<id> answer --arg form=accept_recommendation` | any action the item lists; `answer` forms: `accept_recommendation`, `choose_option` (`--arg option=<label>`), `own_words` (`--arg text=…`), `send_back` (`--arg question=…`), `close_stale`, `decide_yourself` |
| `bgr open desk:item/<id>` | the app flies to the card |
| `bgr source list` | open items, how many are yours to answer, how many are snoozed, how many need attention (a snoozed one never does) |

Agents file items with agent-desk's MCP tool `desk_file`; `bgr` has no
verb for filing.

## The app

A **Desk region** per queue source sits under the Fleet regions (or where
they would start), labelled `desk · decisions · <url>` with counts. In it,
one **card** per active item, urgent first then oldest, three to a row.
Cards are ordinary boxed nodes (header, minimize, maximize); one the user
moved keeps its place until the app restarts. Nothing is stored.

A card shows an FYI or Reminder chip (decisions have none), the urgency,
"blocks its orchestrator", the deadline counting
down (red under 5 min; paused while sent back), the filer and age,
"snoozed until <local time>" or "pushed back <age> ago", the
question, the options (the recommended one marked), why it is recommended,
what it blocks, and the last two messages of a send-back. An FYI or a
reminder shows its note as text instead, and no options. A snoozed card is
dimmed. Then the answers:

| Button | Key | Sends (after the 5 s hold) |
|---|---|---|
| an option row | `1`–`9` | `choose_option` |
| Accept | `a` | `accept_recommendation` |
| Own words… | `w` | `own_words`, typed in the palette's ask line |
| Send back… | `r` | `send_back`, the question typed in the palette's ask line |
| Stale | `s` | `close_stale` |
| Agent decides | `d` | `decide_yourself` |
| Undo (while held) | `u` | nothing: the hold is dropped |
| Open in browser | `o` | nothing: opens the item's page on the agent-desk web app (every card) |

The keys work on the focused card. A sent-back item shows only Stale and
Agent decides (agent-desk takes no other form then). So does an FYI or a
reminder; on one, `a`, `w`, `r` and `1`–`9` say so in the status bar and send
nothing. A second answer on
the same item replaces the hold; one on another item sends the held one at
once. An item that leaves the canvas while held (answered on the web,
withdrawn) drops the hold, and the status bar says it was not sent. The
reply (accepted, refused and why, or "may have happened" after 15 s) goes
in the status bar and stays on the card.

All item text is the agent's: drawn as text with control characters
removed, never acted on. Links are shown, not opened.

## Try it

```sh
# A fake agent-desk on :4711, you as the owner; files an item every 20 s:
devenv shell -- cargo run -p battleground-source --features fake --bin bg-fake-source -- --desk --play --listen 127.0.0.1:4711
#   --as-agent: the filing agent instead (reply, withdraw; answers refused)
printf 'source "desk" url="ws://127.0.0.1:4711/desk/socket/websocket" topic="queue"\n' > /tmp/bg-desk.kdl
export BG_CONFIG=/tmp/bg-desk.kdl
bgr source list
bgr read desk:item/01JD8M3Q7Z
bgr action desk:item/01JD8M3Q7Z answer --arg form=choose_option --arg option="Keep read-only"
bgr wait desk:item/01JD8N0K2A --timeout 600     # answer it in the app meanwhile
```

The `desk` screenshot scene (a fake desk in-process, the owner) is now a
headless test (`src/canvas/tests/sources.rs`, `the_desk_scene`): the cards, ⌘J to
the urgent one, an answer held and sent after 5 s, Undo, the own-words ask line
(docs/testing.md, "The scenes").

Against a local agent-desk (`mix phx.server`): only as an agent, since its
dev login covers the pages, not the Desk socket, which takes a token or
Tailscale Serve's login header (Battleground sends no login header; with
`token-in="header"` on the source it sends the token as `Authorization:
Bearer`, otherwise in the URL's query). Make a token
on `/tokens` and use
`url="ws://127.0.0.1:4000/desk/socket/websocket" topic="queue" token-env="AGENT_DESK_TOKEN"`.
Answering from the app needs the deployed service behind Tailscale Serve.

## Open

1. **Hold in the app or the service?** agent-desk holds web answers on the
   server (`Desk.Hold`) but answers socket actions at once; the app holds
   them itself, so closing the app inside the 5 s drops the answer.
   *Recommendation:* keep it in the app; it is what the person sees.
2. **Item toasts.** A new urgent item only says so in the status bar and
   glows; the fleet's toast (Step in / Open run) is run-shaped.
   *Recommendation:* a desk toast (Accept / Open / Later) if the status line
   proves too quiet.
3. **Decided items in `bgr read --json`.** A fresh connection's snapshot has
   only active items, so `--json` on a decided one fails while the text view
   works. agent-desk could answer `read` with the record too.
