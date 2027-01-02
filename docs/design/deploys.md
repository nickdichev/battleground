# Deploys: deploy-control as a source

How Battleground shows deploy-control's deploys on the canvas, and lets agents
read and wait on them with `bgr`. It is the third source after the agent
console's Fleet feed (`sources.md`) and agent-desk's queue (`desk.md`), in the
same plugin shape: deploy-control owns its nodes and decides who may do what.
Code: `crates/source` (`deploys.rs`, topic `deploys`, `fakedeploys.rs`),
`crates/cli/src/source.rs`, `src/canvas/deploys.rs` and
`src/canvas/deploys_act.rs`. Written 2026-12-30. Status: **B1 + B2 built**
(records and actions), against the fake.

The protocol is deploy-control's "Deploy source protocol v1"
(deploy-orchestrator `docs/deploy-control/battleground-source.md`; the plan,
with the decisions behind it, is `battleground-source-plan.md` there). The UI
is the recommended option of every question in `deploys-mockups/`, chosen on
`desk:item/80693406-185b-4809-9778-9078ac27b857`.

## Decisions in one screen

1. **Topic `deploys`.** `source "deploy" url=… topic="deploys"`. No
   `history` request. Records are `Target`, `Deployment`, `Promotion` and
   `Request`, typed for what the views use, the rest kept (`extra`).
2. **Nodes:** `deploy:target/<name>`, `deploy:deployment/<uuid>`,
   `deploy:promotion/<uuid>` and `deploy:request/<staging|candidate|promotion>/<uuid>`.
   A push is an upsert. The model keeps the last 100 finished deployments,
   closed promotions and decided requests, so `bgr wait` sees how one ended.
3. **The token goes in a header.** deploy-control refuses a credential in a
   URL. `token-in="header"` (with `token-env=`) sends it as
   `Authorization: Bearer` on the handshake instead of `?token=`; `"query"`
   is the default. Without a token, the app is you, through Tailscale Serve.
   Your socket identity is never "fresh", so a release start or a recovery
   step is a `deployctl` terminal, not a socket action (D2).
4. **Actions are what a node lists, pressed twice** (mockup 8A). The first
   press arms a button for 5 s and says what it will do; only a second press
   sends it. Each arming has its own `attempt_id`. A lost reply is "may have
   happened": the app never resends, and the pushed record settles it. While
   the restore fence holds, the buttons are disabled.
   - **Request staging…** (staging card): asks for a full commit SHA in the
     palette, then arms.
   - **Prepare promotion** (production stepper): when the newest candidate
     is prepared and no promotion is on its way.
   - **Ship to production**: an approved promotion.
   - **Cancel deployment**: a queued or running deployment's node.
   - **Start release** (production card): sends nothing to the source. It
     opens a terminal on this computer running the app's own fixed command,
     `deployctl release prepare --target <target> --wait 600`, beside the
     card and linked to it by a line (6A). A release needs your fresh
     Tailscale identity, which only a request from your device carries; the
     socket never is one. With the terminal open, one press flies there.
     When herdr-core cannot start it (`deployctl` not installed on this
     computer) the card says so on its note line, not only the status line.
   - **Open in browser ↗** (target cards and deployment nodes, no second
     press: it changes nothing): deploy-control's web page on the source's
     own host (`wss://host/…` becomes `https://host`): a deployment's
     `/deployments/<record id>`, else the overview `/`. Only for a source
     configured with `url=`.
   - **Approving stays in the browser:** **Review and approve ↗** opens the
     promotion's `review_url` (only `https://`), where the passkey ceremony is.
5. **Labels say only what the records say.** An observation shows its age
   and is stale after 15 minutes. With no observation the card says
   "nothing recorded". An empty `waits` reads "none recorded", never "safe".
   State words are shown as sent.

## On the canvas

A **Deploys** region under the Fleet and Desk regions. One row per target,
production first:

- **The target card** (mockup 2A) has these rows:
  - chips: environment, freshness, a legacy owner, the restore fence;
  - observed release and age;
  - the last deployment and who asked;
  - what is deploying;
  - `waits`.

  The lower half depends on the target:
  - **Staging:** the release train's staging requests (4A), the newest first.
  - **Production:** the release stepper (5A): candidate, promotion, passkey,
    ship. Each step shows ● done, ◐ now, ✕ refused or ○ not yet, read from
    the newest records.
- **Deployment nodes** (3A) sit beside their target, one per unfinished
  deployment. Each is a step list: position, state, family and subject, and
  time taken. Bookkeeping steps are faint, since they never change the
  outcome. `bgr open` on a finished deployment opens it there too, with a ×
  to close it.
- **⌘J and toasts** (7A) take what the source flagged (`attention`):
  - A held deployment and a promotion waiting for a passkey come with the
    blocked terminals.
  - A failure that is still its target's latest, and a refused request, come
    after.
  - A flag that arrives by push also raises a toast (Open · Dismiss). Deploy
    toasts show on any canvas; run toasts still follow the fleet HUD.

![cards](../deploys/deploys-2-cards.png)
![⌘J to the held deployment](../deploys/deploys-3-attention.png)
![a refused request, pushed live](../deploys/deploys-4-toast.png)
![Start release, armed by a first press](../deploys/deploys-5-armed.png)
![a deployment cancelled from its node (two presses)](../deploys/deploys-7-later.png)

## `bgr`

```sh
bgr source list                       # 4 targets, 2 deploying, 2 need attention
bgr read deploy:target/cms-staging    # the source's text view (with the log for a deployment)
bgr wait deploy:deployment/<id> --ok  # until final; exit 1 unless it succeeded
bgr wait deploy:request/staging/<id>  # until admitted or refused
bgr wait deploy:promotion/<id> --ok   # until approved (exit 0) or declined/expired/stale (1)
bgr open deploy:deployment/<id>       # fly to it in the app
bgr action deploy:target/cms-staging request_staging --arg commit=<40-hex sha>
bgr action deploy:target/cms-production promotion_prepare --arg candidate_id=<uuid>
bgr action deploy:promotion/<id> ship
bgr action deploy:deployment/<id> cancel
```

`bgr action` adds an `attempt_id` to `request_staging`, `promotion_prepare`
and `ship` when you give none, and prints it. After a lost reply, send again
with `--arg attempt_id=<it>`: deploy-control joins the first request rather
than making a second. A refusal prints its code (`not_available`,
`validation_failed` with the fields, `client_runs_it` for `release_start`).

`--ok` applies to deployments, requests and promotions only. A deployment
that is not in the snapshot finished a while ago: `bgr read` says how.

## Try it

```sh
devenv shell -- cargo run -p battleground-source --features fake --bin bg-fake-source -- --deploys --play --token dca_test
printf 'source "deploy" url="ws://127.0.0.1:4000/deploy/socket/websocket" topic="deploys" token-env="DCK" token-in="header"\n' > /tmp/bg-deploys.kdl
export BG_CONFIG=/tmp/bg-deploys.kdl DCK=dca_test
bgr source list
bgr wait deploy:deployment/0193f0a1-7c2e-7d4b-9e1a-3c5d7e9f1a2b --ok
```

The fake refuses a token in the URL (`400 credential_in_url`), any `Origin`
header (`403`), and a wrong bearer (`401`), as deploy-control does. It
answers the actions as for an operator: it joins a repeated `attempt_id`,
refuses while fenced and refuses `release_start`. `--play` moves the staging
deployment a step every 10 s.

Screenshot scene: `BG_SHOT_SCENE=deploys` with the isolated core of
`sources.md`. Shots: connect, overview, cards, ⌘J, a refused request pushed
live (toast), Start release armed (never pressed twice: that would run the
real `deployctl`), a cancel pressed twice, later. The overview frames every node on the canvas, so it
shows whatever the shell in the isolated core prints; keep it out of the
docs.

Against the real service: `url="wss://<deploy-control host>/deploy/socket/websocket" topic="deploys"`
from your own device (no token), or with an agent key in
`token-env=` and `token-in="header"`.

## Open for Nick

- Try it against the deployed service once both deploy-control PRs land.
- `recovery settle|resume` could use the same terminal mechanism as Start
  release (both need a fresh identity). Not built.
