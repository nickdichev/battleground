# Deploys: deploy-control as a source

How Battleground shows deploy-control's deploys on the canvas, and lets agents
read and wait on them with `bgr`. It is the third source after the agent
console's Fleet feed (`sources.md`) and agent-desk's queue (`desk.md`), in the
same plugin shape: deploy-control owns its nodes and decides who may do what.
Code: `crates/source` (`deploys.rs`, topic `deploys`, `fakedeploys.rs`),
`crates/cli/src/source.rs` and `src/canvas/deploys.rs`. Written 2026-12-30.
Status: **B1 built** (read-only), against the fake. Actions (D2 + B2) come
next.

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
4. **Read-only.** D1 lists no actions. The one outward step is
   **Review and approve ↗** on a production card, which opens the
   promotion's `review_url` (only `https://`) in the browser, where the
   passkey ceremony is.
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

## `bgr`

```sh
bgr source list                       # 4 targets, 2 deploying, 2 need attention
bgr read deploy:target/cms-staging    # the source's text view (with the log for a deployment)
bgr wait deploy:deployment/<id> --ok  # until final; exit 1 unless it succeeded
bgr wait deploy:request/staging/<id>  # until admitted or refused
bgr wait deploy:promotion/<id> --ok   # until approved (exit 0) or declined/expired/stale (1)
bgr open deploy:deployment/<id>       # fly to it in the app
```

`--ok` applies to deployments, requests and promotions only. A deployment
that is not in the snapshot finished a while ago: `bgr read` says how.

## Try it

```sh
devenv shell -- cargo run -p battleground-source --bin bg-fake-fleet -- --deploys --play --token dca_test
printf 'source "deploy" url="ws://127.0.0.1:4000/deploy/socket/websocket" topic="deploys" token-env="DCK" token-in="header"\n' > /tmp/bg-deploys.kdl
export BG_CONFIG=/tmp/bg-deploys.kdl DCK=dca_test
bgr source list
bgr wait deploy:deployment/0193f0a1-7c2e-7d4b-9e1a-3c5d7e9f1a2b --ok
```

The fake refuses a token in the URL (`400 credential_in_url`), any `Origin`
header (`403`), and a wrong bearer (`401`), as deploy-control does.
`--play` moves the staging deployment a step every 10 s.

Screenshot scene: `BG_SHOT_SCENE=deploys` with the isolated core of
`sources.md`. Shots: connect, overview, cards, ⌘J, a refused request pushed
live (toast), later. The overview frames every node on the canvas, so it
shows whatever the shell in the isolated core prints; keep it out of the
docs.

Against the real service: `url="wss://<deploy-control host>/deploy/socket/websocket" topic="deploys"`
from your own device (no token), or with an agent key in
`token-env=` and `token-in="header"`.

## Open for Nick

- D2 + B2 (actions): request staging, prepare a promotion, ship, cancel,
  each with a second press and disabled while fenced; and release start as
  a `deployctl release prepare` terminal beside the production card.
