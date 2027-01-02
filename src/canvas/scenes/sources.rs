//! Screenshot scenes: the sources: the fleet, its visuals,
//! deploys and SigNoz alerts (`ask` and `desk` are harness tests now), against fakes served in-process (the `*live` ones: the
//! configured sources).

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_sources(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            ("fleet", 0) => {
                // The fleet from the scene's source; a failed run glows (⌘J).
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("overview", 600))
            }
            ("fleet", 1) => {
                // A live update: the running run moves on.
                let src = self.fleet.scene.clone()?;
                if let Some(u) = fleet::scene_tick(&*src, 2) {
                    src.apply(u);
                }
                let run = battleground_source::Source::model(&*src).runs.values().find(|r| r.is_running())?.id.clone();
                src.apply(battleground_source::Update::Event {
                    run: run.clone(),
                    event: battleground_source::Event {
                        seq: Some(99),
                        at: None,
                        kind: "tool".into(),
                        turn: Some(5),
                        tool: Some("Edit".into()),
                        summary: "Edit".into(),
                        ..Default::default()
                    },
                });
                self.sync_fleet();
                let n = &self.nodes[self.nodes.iter().position(|n| matches!(&n.kind, NodeKind::Source { node } if node.path == "agent/o11y-triage"))?];
                self.camera = Camera { pos: point(n.pos.x - 300., n.pos.y - 60.), zoom: 1.0 };
                Some(("live", 500))
            }
            ("fleet", 2) => {
                // ⌘J: the failed run's node opens and the camera goes there
                // (focus marks it seen, so the shot is taken before that matters).
                self.jump_to_next_attention_now(cx);
                Some(("attention", 900))
            }
            ("fleet", 3) => {
                // Step in: the spec's host isn't one of hc's machines here, so
                // the run node shows its argv and waits for "Run here".
                let id = self.focused_node.filter(|id| self.node_index(*id).is_some_and(|i| self.source_node_of(&self.nodes[i]).is_some_and(|a| a.kind() == "run")))?;
                self.source_action(id, "step_in", cx);
                Some(("step-in", 1500))
            }
            ("fleet", 4) => {
                // "Run here": the spawn spec becomes a terminal below the run.
                self.answer_pending_spawn(true, cx);
                Some(("run-here", 3000))
            }
            ("fleet", 5) => {
                self.demo_fit_all(viewport);
                Some(("after", 800))
            }
            // BG_SHOT_SCENE=fleetviz: the roster fake (in-process, playing),
            // reached over a websocket: the zoom levels, the HUD and a toast,
            // run nodes.
            ("fleetviz", 0) => {
                // The agents panel off: the fleet gets the window.
                self.show_sidebar = false;
                self.sync_fleet();
                self.fleet_shot_camera(fleet::FAR - 0.2, None);
                Some(("far", 1500))
            }
            ("fleetviz", 1) => {
                self.fleet_shot_camera(0.9, None);
                Some(("mid", 1200))
            }
            ("fleetviz", 2) => {
                self.fleet_shot_camera(1.6, Some(0));
                Some(("near", 1200))
            }
            ("fleetviz", 3) => {
                self.fleet_shot_camera(1.6, Some(1));
                Some(("near-o11y", 1000))
            }
            ("fleetviz", 4) => {
                // A run that fails live: a toast, and the HUD counts it.
                let st = self.fleet.fake.as_ref()?.state.clone();
                std::thread::spawn(move || {
                    battleground_source::fake::play_live_run(
                        &st,
                        "pr-review-risk",
                        battleground_source::fake::Play {
                            outcome: "failed",
                            reason: Some("error_max_turns"),
                            secs: 2.5,
                            deadline: 60.0,
                            subject: serde_json::json!({"kind": "pr", "number": 812}),
                        },
                        99,
                    )
                });
                self.fleet_shot_camera(1.0, None);
                Some(("hud-toast", 5000))
            }
            ("fleetviz", 5) => {
                // A live run's node, streaming (start one that runs long enough).
                let st = self.fleet.fake.as_ref()?.state.clone();
                std::thread::spawn(move || {
                    battleground_source::fake::play_live_run(
                        &st,
                        "o11y-triage",
                        battleground_source::fake::Play {
                            outcome: "succeeded",
                            reason: None,
                            secs: 40.0,
                            deadline: 60.0,
                            subject: serde_json::json!({"kind": "alert", "name": "HighErrorRate cms-web"}),
                        },
                        5,
                    )
                });
                Some(("starting", 6000))
            }
            ("fleetviz", 6) => {
                let m = self.fleet_model("portal")?;
                let r = m.runs.values().filter(|r| r.is_running() && r.agent == "o11y-triage").max_by(|a, b| a.started().total_cmp(&b.started()))?.id.clone();
                self.open_run_and_fly(&battleground_source::NodeAddr::new("portal", r), cx);
                Some(("run-live", 2500))
            }
            ("fleetviz", 7) => {
                // The toast's failed run: Open run (the finished trace, needs-you).
                let run = self
                    .fleet_model("portal")?
                    .runs
                    .values()
                    .filter(|r| r.agent == "pr-review-risk" && !r.is_running())
                    .max_by(|a, b| a.started().total_cmp(&b.started()))?
                    .id
                    .clone();
                self.open_run_and_fly(&battleground_source::NodeAddr::new("portal", run), cx);
                Some(("run-failed", 1500))
            }
            ("fleetviz", 8) => {
                // `bgr open` as the app sees it: bg-view's `open` written on
                // the core (here by the app itself), for an old run known only
                // from the history (opened through a run:<id> join).
                let m = self.fleet_model("portal")?;
                let old = m.history_of("o11y-observer").into_iter().find(|h| !m.runs.contains_key(&h.path()))?.path();
                let s = self.state.clone()?;
                let ms = (fleet::now_secs() * 1000.) as u64;
                self.run(cx, async move { s.set_view("open", serde_json::json!({"node": format!("portal:{old}"), "ms": ms})).await }, |_, _, _| {});
                Some(("bgr-open", 2500))
            }
            ("fleetviz", 9) => {
                self.fleet_shot_camera(fleet::FAR - 0.25, None);
                Some(("far-after", 800))
            }
            // BG_SHOT_SCENE=deploys: a fake deploy-control (in-process): the
            // target cards and deployment nodes, ⌘J, a push that raises a toast.
            ("deploys", 0) => {
                self.show_sidebar = false;
                Some(("connect", 1500))
            }
            ("deploys", 1) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("overview", 600))
            }
            ("deploys", 2) => {
                self.deploys_shot_camera(0.8);
                Some(("cards", 600))
            }
            ("deploys", 3) => {
                // ⌘J: the held deployment or the promotion awaiting a passkey.
                self.jump_to_next_attention_now(cx);
                Some(("attention", 1800))
            }
            ("deploys", 4) => {
                // A staging request refused live: a toast.
                use battleground_source::{DeployRecord, Request};
                if let Some(f) = &self.fleet.fake {
                    let now = fleet::now_secs() as u64;
                    f.state.push_deploy(DeployRecord::Request(Request {
                        id: "request/staging/0193f0b9-0000-7000-8000-000000000001".into(),
                        record_id: "0193f0b9-0000-7000-8000-000000000001".into(),
                        request_kind: "staging".into(),
                        target: "brand-builder-staging".into(),
                        state: "refused".into(),
                        refusal: Some("would_move_backward".into()),
                        commit_sha: Some("1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b".into()),
                        requested_by_id: Some("nick@example.com".into()),
                        inserted_at: Some(now.into()),
                        attention: Some(battleground_source::model::AttentionInfo { reason: "refused".into(), text: "refused: would_move_backward".into(), ..Default::default() }),
                        ..Request::default()
                    }));
                }
                self.deploys_shot_camera(0.8);
                Some(("toast", 1500))
            }
            ("deploys", 5) => {
                // A first press arms Start release (it is never pressed twice
                // here: that would run the real deployctl).
                self.sync_fleet();
                self.deploys_shot_camera(0.8);
                let prod = battleground_source::NodeAddr::new("deploy", "target/cms-production");
                self.press_deploy(prod, "release_start", serde_json::json!({}), "start a release of cms-production".into(), cx);
                Some(("armed", 600))
            }
            ("deploys", 6) => {
                // Cancel on the staging deployment, pressed twice: the fake
                // answers and pushes it cancelling.
                self.deploy_acts.armed = None;
                let dep = battleground_source::NodeAddr::new("deploy", battleground_source::fakedeploys::STAGING_DEPLOYMENT);
                let label = "cancel this staging deployment".to_string();
                self.press_deploy(dep.clone(), "cancel", serde_json::json!({}), label.clone(), cx);
                self.press_deploy(dep, "cancel", serde_json::json!({}), label, cx);
                Some(("cancelled", 1500))
            }
            ("deploys", 7) => {
                self.sync_fleet();
                self.deploys_shot_camera(0.8);
                Some(("later", 3000))
            }
            // BG_SHOT_SCENE=signoz: a fake bg-signoz (in-process): the alerts
            // widget, the pending rule firing, the warning recovering (faint).
            ("signoz", 0) => {
                self.show_sidebar = false;
                Some(("connect", 1500))
            }
            ("signoz", 1) => {
                self.sync_fleet();
                self.widget_shot_camera(widgets::WKind::Alerts, 0.8);
                Some(("cards", 600))
            }
            ("signoz", 2) => {
                self.push_scene_alert("0199a1f4-auth-errors", "firing");
                self.widget_shot_camera(widgets::WKind::Alerts, 0.8);
                Some(("fired", 1200))
            }
            ("signoz", 3) => {
                self.push_scene_alert("0199a1f3-email-ingest", "inactive");
                self.widget_shot_camera(widgets::WKind::Alerts, 0.8);
                Some(("recovered", 1200))
            }
            // BG_SHOT_SCENE=fleetvizlive: the fleet visuals of the configured
            // sources (the real console's demo).
            ("fleetvizlive", 0) => {
                self.show_sidebar = false;
                Some(("connect", 4000))
            }
            ("fleetvizlive", 1) => {
                self.sync_fleet();
                self.fleet_shot_camera(fleet::FAR - 0.2, None);
                Some(("far", 800))
            }
            ("fleetvizlive", 2) => {
                self.fleet_shot_camera(0.9, None);
                Some(("mid", 800))
            }
            ("fleetvizlive", 3) => {
                self.fleet_shot_camera(1.6, Some(0));
                Some(("near", 800))
            }
            ("fleetvizlive", 4) => {
                let src = self.fleet.sources.first()?.name().to_string();
                let m = self.fleet_model(&src)?;
                let r = m
                    .runs
                    .values()
                    .filter(|r| r.is_running())
                    .max_by(|a, b| a.started().total_cmp(&b.started()))
                    .or_else(|| m.runs.values().max_by(|a, b| a.started().total_cmp(&b.started())))?
                    .id
                    .clone();
                self.open_run_and_fly(&battleground_source::NodeAddr::new(src, r), cx);
                Some(("run", 5000))
            }
            ("fleetvizlive", 5) => {
                self.fleet_shot_camera(1.0, None);
                Some(("later", 6000))
            }
            // BG_SHOT_SCENE=fleetlive: the configured sources (a real console),
            // not the scene's fake one. Wait for the snapshot, then two shots.
            ("fleetlive", 0) => Some(("connect", 3000)),
            ("fleetlive", 1) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("real", 800))
            }
            ("fleetlive", 2) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("real-later", 6000))
            }
            _ => None,
        }
    }

    /// Point the camera at the first Deploys widget at `zoom`.
    fn deploys_shot_camera(&mut self, zoom: f32) {
        self.widget_shot_camera(widgets::WKind::Deploys, zoom);
    }

    /// The signoz scene's fake: rule `rule` changes to `state`, pushed as bg-signoz would.
    fn push_scene_alert(&mut self, rule: &str, state: &str) {
        let Some(f) = &self.fleet.fake else { return };
        let Some(mut a) = f.state.model().alerts.get(&battleground_source::signoz::alert_path(rule)).cloned() else { return };
        if state == "inactive" {
            a.ended_at = Some((fleet::now_secs() as u64).into());
        }
        a.state = state.into();
        f.state.push_alert(a);
    }

    /// Point the camera at the first widget of `kind` at `zoom`.
    fn widget_shot_camera(&mut self, kind: widgets::WKind, zoom: f32) {
        self.flight = None;
        let Some((pos, _)) = self.first_widget_rect(kind) else { return };
        self.camera = Camera { pos: point(pos.x - 30. / zoom - self.sidebar_width() / zoom, pos.y - 70. / zoom), zoom };
    }
}
