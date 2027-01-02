# SigNoz: from an alert to its triage, on one canvas

The goal: a SigNoz alert fires, the `o11y-triage` agent in agent-console picks
it up, any VMs the triage starts appear, and all of it shows on one
Battleground canvas, linked. Written 2027-01-01. Status: **steps 1a and 1b built** (2027-01-02:
the adapter, the `Alert` record, `bgr`, the alerts widget); the adapter
works against the real SigNoz Cloud, the widget is tried against a fake
only. The rest is a proposal. SigNoz Cloud (region `us2`).

## What already exists

Most of the chain is built, outside Battleground:

```mermaid
flowchart LR
  S["SigNoz Cloud alert rule<br/>(Terraform: portal/tofu observability-signoz-*.tf)"]
  I["agent-ingress<br/>/webhooks/signoz-alert<br/>dedup, one job per incident"]
  R["agent-console<br/>o11y-triage run<br/>subject: alert incident_key"]
  B["Battleground<br/>Fleet source"]
  V["VMs<br/>(virtual-machine-agentd)"]
  S -- "webhook" --> I --> R -- "fleet topic" --> B
  R -. "not today" .-> V
```

- **Alert to run: built.** Every SigNoz alert goes to agent-ingress
  (`clan/services/agent-ingress/`), which turns each incident into one
  `o11y-triage` job (`clan/inventory/services/alert-agents/o11y-triage.nix`).
- **Run on the canvas: built.** Battleground's Fleet source shows
  agent-console's agents and runs live (`fleet-viz.md`). A triage run
  carries the subject `{"kind": "alert", "incident_key": "signoz:<key>"}`.
  No source is configured on this computer yet, so this is the first thing
  to try. It needs no code.
- **The alert itself: not on the canvas.** The canvas shows the run, not the
  alert: its name, severity, whether it still fires.
- **Alert ↔ run: no usable link.** `incident_key` is a SHA-256 of the
  Alertmanager `groupKey` (`agent-ingress.py`, `Dedup.incident_key`). It
  can't be matched to a SigNoz rule.
- **VMs: none.** `o11y-triage` is read-only: SigNoz MCP tools, the o11y card
  tools and `slack-post`. It starts no VMs. VMs would come with a new kind of
  triage that reproduces or tests a fix.

So the work is three links, in order.

## Link 1: the alert on the canvas (a SigNoz source)

**An adapter, `bg-signoz`, speaks Battleground's protocol for SigNoz.**
SigNoz can't push to Battleground; its API is REST and must be polled. Every
other source is a service that speaks Battleground's protocol, and SigNoz is
someone else's product, so it won't. So a small program polls SigNoz and
writes Battleground's frames on its stdout. Battleground starts it through the
existing `command=` transport, kills it on quit, and restarts it with the
usual backoff:

```kdl
source "signoz" topic="signoz" command="bg-signoz --url https://<tenant>.us2.signoz.cloud --key-env SIGNOZ_API_KEY"
```

It lives in this workspace as its own crate, `crates/signoz`, built into a
binary beside `bgr`. Nothing in `crates/source`'s engine changes, so no
SigNoz code runs inside the app. Rejected: polling SigNoz from inside
`crates/source`. That would put one vendor's API, and its version churn, into
the engine every source shares.

**Records.** `signoz:alert/<rule id>` with `name`, `state` (firing, pending,
recovering; `inactive` once SigNoz stops listing it), `severity` (the rule's
`severity` label), `labels`, `description`, `since`, `ended_at` and `url`.
`since` and `ended_at` are when the adapter saw the rule appear in and leave
the list: SigNoz's list carries no start time. Polled every 30 s
(`--every`) from
`GET /api/v3/rules?states=firing&states=pending&states=recovering`, up to
five pages of 200. A record is pushed when it first appears, when anything
shown changes, and once more as `inactive` when it leaves the list. The
model keeps the last 100 recovered alerts. Read-only: silencing an alert
stays in SigNoz's UI, reached with **Open in SigNoz ↗**. The key is
`SIGNOZ-API-KEY` from a viewer-role service account. It is read from the
variable `--key-env` names, and a refusal names that variable, never the key.

**When SigNoz fails.** The join waits for the first poll. A refused key, or
no key, refuses the join with the reason. After that, a refused key, or
three failed polls in a row, ends the session with `phx_error` and the
reason: a connected source is never showing stale alerts. The client
restarts the adapter with its usual backoff, and `bgr source list` and the
app's Settings row show why.

**Where it is.** `command="bg-signoz …"` finds the adapter beside the app or
`bgr` first, then on PATH: the Nix packages ship it there.

**On the canvas: an alerts widget.** A fourth widget kind beside fleet, desk
and deploys (`WKind::Alerts` for topic `signoz`, `src/canvas/widgets.rs`).
Each alert is an item in the widget, one per firing or pending rule, firing
first, then by severity. An item shows a severity chip, the name, how long it
has been firing, and its labels. A recovered alert stays faint for 10 minutes.
"Nothing firing" shows only while the source is connected. As for the other
kinds:

- **Filter keys** (`wfilter.rs`): `state:`, `severity:`, and `label:key=value`
  for any of the rule's labels. So `severity:critical`, or an alerts widget
  on a project's canvas showing only that project's `service.name`.
- **Several widgets, any canvas.** ⌘K and the menus' "Add widget…" list the
  source once `WKind::of_topic` knows `signoz` (`src/canvas/choose.rs`), so
  nothing new is needed there.
- **Moving items** follows `docs/plans/widget-containers.md`: an alert
  dropped inside the frame is pinned there (`items`, keyed `alert/<rule id>`).
  An alert dropped outside it goes back to its slot until that plan's step 4
  makes loose items general. The layout function (`lay_alerts`) takes the
  pinned paths from the start, as `lay_fleet` will.

**`bgr`.** `bgr source list` (`2 firing, 1 pending`), `bgr read
signoz:alert/<id>`, `bgr wait signoz:alert/<id>` (until its state changes)
and `--ok` (until it recovers: `inactive`, or dropped by a rejoin's
snapshot). The adapter can't tell a recovered rule from a disabled or
deleted one, so `--ok` never fails for that. `bgr open signoz:alert/<id>`
flies the app to its card.

**Try it** without SigNoz: `bg-fake-source --signoz --play` serves what the
adapter would send (`docs/architecture/sources.md`, Demos). Against SigNoz
Cloud: `SIGNOZ_API_KEY=… bgr source list` with the config line above.

Considered: getting alerts from agent-ingress, which already receives each
one. It would give the link to the run for free. But agent-ingress sees only
the alerts that reach its webhook, and its own notes say it must not become
an alert store. SigNoz stays the source of truth.

## Link 2: the alert and its triage run, joined

The run has to name the rule. A change on the portal side:

1. **agent-ingress** copies the alert's rule id and `alertname` from the
   payload into its trusted metadata. It already validates labels this way
   (`TrustedLabel`). SigNoz puts `ruleId` in an alert's labels. Check that
   against a real payload.
2. **agent-console** adds those fields to the run's subject:
   `{"kind": "alert", "incident_key": …, "rule_id": "…", "alertname": "…"}`.
   The new fields are additive, so older clients ignore them.
3. **Battleground** reads `rule_id` from a run's subjects and draws a line
   from `signoz:alert/<rule id>` to the run, the way a deploy card is linked
   to its terminal. An alert item shows its triage's state: running, silent,
   or a card was made. `bgr read` on the alert names the run.

   With widgets, the two ends are items in two widgets: an alerts widget and
   a fleet widget (say, filtered to `o11y-triage`). A thing in two widgets is
   two nodes, so the line is drawn between each alert node and each node of
   its run or agent **on the same canvas**, and never across canvases. This
   is the first line between widget items; today's lines join a card to a
   terminal. The one canvas you described is a project canvas holding those
   two widgets. With pins you can arrange it, and it keeps its layout.

Until step 1 ships, the canvas shows the alert and the run side by side,
unlinked.

## Link 3: VMs a triage starts

Nothing to build until a triage agent starts VMs. When one does, the simplest
contract that fits the ones already here: the run reports each VM as a
subject, `{"kind": "vm", "id": …, "host": …, "state": …}`, or as a run event.
Battleground then draws the VM as an item of the fleet widget, next to its
run, and links it. Once loose items exist (widget-containers step 4), it can
also be dragged out and placed on its own. If a
VM runs herdr-core, its terminals are reachable like any other machine's.

The alternative is a source for `virtual-machine-agentd` that lists every
VM. That is more general, but it doesn't know which run a VM belongs to.

## Later, and only if wanted: health and dashboards

The first version of this note proposed service-health tiles (p99, error
rate and calls per second, with sparklines, from `POST /api/v5/query_range`)
and panels from saved dashboards (`GET /api/v2/dashboards/{id}`, each
panel's query re-run). Both fit the same adapter as more record kinds. They
are parked until you know what you want to see. The dashboards are in
`portal/tofu/observability-signoz-dashboards*.tf` (CMS Backend v2, Host
Metrics, deploy-control, CI Builders, …).

## Order

| Step | What | Where | Code |
|---|---|---|---|
| 0 | Point Battleground's Fleet source at agent-console and watch triage runs | your `config.kdl` | none |
| 1a | The adapter and the records: `crates/signoz`, topic `signoz`, `Alert` in `crates/source`, `bgr read`/`wait`, the fakes | this repo | new; no app code, so it can start now |
| 1b | The alerts widget: `WKind::Alerts`, `lay_alerts`, filter keys | this repo | built (`src/canvas/alerts.rs`) |
| 2 | Name the rule in a triage run's subject | `portal/clan` (agent-ingress), `portal/agent-console` | small; can run beside 1a |
| 2b | Draw the alert → run line between widget items | this repo | after 1b |
| 3 | VMs as run subjects, drawn beside the run | agent-console, then this repo | when a triage starts VMs |
| 4 | Service health, dashboard panels | this repo | parked |

**Why 1b waited.** Widget-containers step 1 rewrites how a widget is
hit-tested and sized (the frame becomes the node), and step 3 changes every
`lay_*` function to take pins. A fourth widget kind built before those steps
would be rewritten by them, and would conflict with them while both are in
flight. 1a touches none of that: the source crate, `bgr` and a new crate. Both
steps are on main now (#76, #104), so 1b builds on them.

## Unknowns

- `/api/v3/rules` reports state per rule, not per alert instance (one per
  label set). No documented endpoint lists instances. One node per rule is
  probably right for the canvas, but check it against a real alert.
- Whether SigNoz Cloud's webhook payload carries `ruleId` as a label (needed
  for link 2).
- The SigNoz UI's alert link format: the API returns none, so the adapter
  builds one from `--url`.

## Open for Nick

1. Should a critical alert go in ⌘J and raise a toast, or show on its row
   only? (Left open on 2027-01-01.)
2. Which dashboards, if any, belong on the canvas. (Not decided.)
