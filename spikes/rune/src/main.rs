//! Rune spike (plan T8): libghostty-vt terminals drawn with Rune's `grid()` on a pannable,
//! zoomable canvas, one Kitty image, and a 24-terminal stress mode.
//!
//! Windowed:   cargo run --release                     one shell, pan (scroll), pinch / ⌘-scroll zoom
//!             SPIKE_STRESS=24 cargo run --release     24 busy terminals, timed scenarios, then quits
//! Headless:   target/release/rune-spike --snap out.png --scene <name> --size 1272x700 --scale 2
//!             (canned terminal content instead of PTYs; scenes listed in SCENES)

mod term;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use rune::{
    App, AppSpec, Color, Cx, El, Family, Live, MagnifyEvent, TextStyle, Tx, WheelEvent, el, grid,
    text,
};

use term::Term;

/// Same geometry as the gpui app's defaults: Menlo 13, line height 1.3, padding 6, header 28.
pub const FONT: f32 = 13.0;
pub const CELL_W: f32 = 13.0 * 0.6021; // Menlo advance (1233/2048 em)
pub const CELL_H: f32 = 13.0 * 1.3;
pub const PAD: f32 = 6.0;
pub const HEADER: f32 = 28.0;
pub const COLS: u16 = 90;
pub const ROWS: u16 = 26;
/// The gpui probe's window.
const WIN: (f32, f32) = (1272.0, 700.0);

pub fn style() -> TextStyle {
    TextStyle::new(FONT, 400.0).family(Family::intern("Menlo")).lh(CELL_H)
}

fn node_size() -> (f32, f32) {
    (COLS as f32 * CELL_W + 2.0 * PAD, ROWS as f32 * CELL_H + 2.0 * PAD + HEADER)
}

/// The gpui app's stress script, verbatim.
const BUSY: &str = r#"i=0; while :; do i=$((i+1)); printf '\033[3%dm%06d \033[1mbusy agent output\033[0m \033[4%dm  \033[0m %s\n' $((i%7+1)) $i $((i%7+1)) "$(date +%T)"; done"#;

#[derive(Clone, Copy)]
struct Camera {
    pos: [f32; 2],
    zoom: f32,
}

impl Camera {
    fn zoom_at(&mut self, anchor: [f32; 2], factor: f32) {
        let before = [anchor[0] / self.zoom + self.pos[0], anchor[1] / self.zoom + self.pos[1]];
        self.zoom = (self.zoom * factor).clamp(0.1, 4.0);
        let after = [anchor[0] / self.zoom + self.pos[0], anchor[1] / self.zoom + self.pos[1]];
        self.pos[0] += before[0] - after[0];
        self.pos[1] += before[1] - after[1];
    }
}

pub struct Node {
    pub title: String,
    pub pos: [f32; 2],
    pub term: Term,
}

#[derive(Default)]
struct Stats {
    last_start: Option<Instant>,
    interval: Vec<f64>,
    update: Vec<f64>,
    encode: Vec<f64>,
    feed: Vec<f64>,
    rows: Vec<f64>,
    frames: usize,
}

impl Stats {
    fn reset(&mut self) {
        *self = Stats::default();
    }
    fn summary(&mut self) -> String {
        fn pct(v: &mut [f64], p: f64) -> f64 {
            if v.is_empty() {
                return f64::NAN;
            }
            v.sort_by(|a, b| a.total_cmp(b));
            v[((v.len() - 1) as f64 * p).round() as usize]
        }
        let n = self.frames;
        format!(
            "frames {n}, interval p50 {:.2} p95 {:.2} ms | update p50 {:.2} p95 {:.2} | encode p50 {:.2} p95 {:.2} | (in update) vt feed p50 {:.2}, grid rows p50 {:.2} p95 {:.2}",
            pct(&mut self.interval, 0.5),
            pct(&mut self.interval, 0.95),
            pct(&mut self.update, 0.5),
            pct(&mut self.update, 0.95),
            pct(&mut self.encode, 0.5),
            pct(&mut self.encode, 0.95),
            pct(&mut self.feed, 0.5),
            pct(&mut self.rows, 0.5),
            pct(&mut self.rows, 0.95),
        )
    }
}

struct Scenario {
    name: &'static str,
    fit: bool,
    cam: Camera,
}

struct Script {
    t0: f64,
    step: Option<usize>,
    scenarios: Vec<Scenario>,
}

pub struct State {
    nodes: Vec<Node>,
    cam: Camera,
    offset: Live<[f32; 2]>,
    scale: Live<f32>,
    /// Re-shape text at `font × zoom` every frame instead of scaling (the gpui app's approach).
    rescale: bool,
    stats: Rc<RefCell<Stats>>,
    script: Option<Script>,
}

impl State {
    fn apply_camera(&mut self) {
        if self.rescale {
            self.offset.set([0.0, 0.0]);
            self.scale.set(1.0);
        } else {
            self.offset.set([-self.cam.pos[0] * self.cam.zoom, -self.cam.pos[1] * self.cam.zoom]);
            self.scale.set(self.cam.zoom);
        }
    }

    fn fit_all(&mut self) {
        let (w, h) = node_size();
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for n in &self.nodes {
            x0 = x0.min(n.pos[0]);
            y0 = y0.min(n.pos[1]);
            x1 = x1.max(n.pos[0] + w);
            y1 = y1.max(n.pos[1] + h);
        }
        let zoom = (WIN.0 / (x1 - x0)).min(WIN.1 / (y1 - y0)) * 0.95;
        self.cam = Camera { pos: [x0 - 20.0, y0 - 20.0], zoom };
    }

    fn visible(&self) -> usize {
        let (w, h) = node_size();
        let (vw, vh) = (WIN.0 / self.cam.zoom, WIN.1 / self.cam.zoom);
        let [cx, cy] = self.cam.pos;
        self.nodes
            .iter()
            .filter(|n| n.pos[0] < cx + vw && n.pos[0] + w > cx && n.pos[1] < cy + vh && n.pos[1] + h > cy)
            .count()
    }
}

fn init() -> State {
    let stress: usize = std::env::var("SPIKE_STRESS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let rescale = std::env::var_os("SPIKE_RESCALE").is_some();
    let canned = rune::is_headless() && std::env::var_os("SPIKE_LIVE").is_none();
    let mut nodes = Vec::new();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    if canned {
        nodes.push(Node { title: "canned · demo".into(), pos: [80.0, 260.0], term: Term::canned(0) });
    } else {
        nodes.push(Node { title: format!("zsh · {shell}"), pos: [80.0, 260.0], term: Term::spawn(&shell, &["-l"]) });
        if std::env::var_os("SPIKE_KITTY").is_some() || stress == 0 {
            nodes[0].term.demo_image();
        }
    }
    for k in 0..stress {
        let pos = [1200.0 + (k % 6) as f32 * 780.0, (k / 6) as f32 * 520.0];
        let term = if canned { Term::canned(k + 1) } else { Term::spawn("/bin/sh", &["-c", BUSY]) };
        nodes.push(Node { title: format!("stress {k}"), pos, term });
    }
    let script = (stress > 0 && !canned).then(|| Script {
        t0: f64::NAN,
        step: None,
        scenarios: vec![
            Scenario { name: "stress-fit-all", fit: true, cam: Camera { pos: [0.0, 0.0], zoom: 1.0 } },
            Scenario { name: "stress-zoom-1x", fit: false, cam: Camera { pos: [1150.0, -20.0], zoom: 1.0 } },
            Scenario { name: "stress-zoom-0.5x", fit: false, cam: Camera { pos: [1150.0, -20.0], zoom: 0.5 } },
            // Zoom sweeps 1x -> 0.25x -> 1x about the window centre, every frame (a long pinch).
            Scenario { name: "stress-zooming", fit: false, cam: Camera { pos: [1150.0, -20.0], zoom: 1.0 } },
        ],
    });
    let mut s = State {
        nodes,
        cam: Camera { pos: [0.0, 0.0], zoom: 1.0 },
        offset: Live::new([0.0, 0.0]),
        scale: Live::new(1.0),
        rescale,
        stats: Rc::new(RefCell::new(Stats::default())),
        script,
    };
    for n in &mut s.nodes {
        n.term.refresh();
    }
    s.apply_camera();
    s
}

fn setup(s: &mut State, waker: rune::Waker) {
    for n in &mut s.nodes {
        n.term.start_reader(waker.clone());
    }
}

fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    term::WAKE_PENDING.store(false, std::sync::atomic::Ordering::Release);
    let mut changed = false;
    let t = Instant::now();
    for n in &mut s.nodes {
        changed |= n.term.drain();
    }
    let fed = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    for n in &mut s.nodes {
        n.term.refresh();
    }
    let rows = t.elapsed().as_secs_f64() * 1000.0;
    {
        let mut st = s.stats.borrow_mut();
        st.feed.push(fed);
        st.rows.push(rows);
    }

    let visible = s.visible();
    if std::env::var_os("SPIKE_DEBUG").is_some() {
        thread_local! { static LAST: std::cell::Cell<f64> = const { std::cell::Cell::new(-1.0) }; }
        if LAST.with(|l| now - l.get() >= 1.0) {
            LAST.with(|l| l.set(now));
            let st = s.stats.borrow();
            eprintln!("poll now {now:.2} changed {changed} frames {} update {}", st.frames, st.update.len());
        }
    }
    if let Some(script) = &mut s.script {
        if script.t0.is_nan() {
            script.t0 = now + 2.5; // warm-up, as the gpui probe
        }
        let k = ((now - script.t0) / 5.0).floor();
        if k >= 0.0 && script.step != Some(k as usize) {
            let k = k as usize;
            if let Some(prev) = script.step {
                let name = script.scenarios[prev].name;
                let summary = s.stats.borrow_mut().summary();
                eprintln!("{name}: zoom {:.3}, {} visible: {summary}", s.cam.zoom, visible);
            }
            if k >= script.scenarios.len() {
                s.script = None;
                for n in &mut s.nodes {
                    n.term.kill();
                }
                tx.quit();
                return changed;
            }
            script.step = Some(k);
            let sc = &script.scenarios[k];
            let (fit, cam) = (sc.fit, sc.cam);
            if fit {
                s.fit_all();
            } else {
                s.cam = cam;
            }
            s.apply_camera();
            s.stats.borrow_mut().reset();
            changed = true;
        }
        if let (Some(k), Some(script)) = (script_step(&s.script), &s.script)
            && script.scenarios[k].name == "stress-zooming"
        {
            let t = ((now - script.t0) / 5.0).fract() as f32; // 0..1 over the scenario
            let tri = 1.0 - (2.0 * t - 1.0).abs(); // 0 -> 1 -> 0
            let target = (0.25f32).powf(tri);
            let factor = target / s.cam.zoom;
            s.cam.zoom_at([WIN.0 / 2.0, WIN.1 / 2.0], factor);
            s.apply_camera();
            if s.rescale {
                changed = true;
            }
        }
    }
    changed
}

fn script_step(script: &Option<Script>) -> Option<usize> {
    script.as_ref().and_then(|s| s.step)
}

fn node_el(n: &Node, i: usize, cam: Camera, rescale: bool) -> El {
    let (w, h) = node_size();
    let t = &n.term;
    let z = if rescale { cam.zoom } else { 1.0 };
    let (x, y) = if rescale {
        ((n.pos[0] - cam.pos[0]) * z, (n.pos[1] - cam.pos[1]) * z)
    } else {
        (n.pos[0], n.pos[1])
    };
    let rows = if rescale { t.rows_at(z) } else { t.rows.clone() };
    let mut g = grid(COLS, CELL_W * z, CELL_H * z, rows).absolute(PAD * z, (HEADER + PAD) * z).color(t.fg);
    if let Some((c, r)) = t.cursor {
        g = g.grid_caret(c, r).grid_caret_color(t.fg.alpha(0.7));
    }
    let mut body = el()
        .key(format!("node/{i}"))
        .absolute(x, y)
        .size(w * z, h * z)
        .radius(6.0 * z)
        .fill(t.bg)
        .border(1.0, Color::srgb(0x3a3f4b))
        .clip_soft(0.0)
        .child(
            text(n.title.as_str())
                .font(TextStyle::new(12.0 * z, 500.0))
                .color(Color::srgb(0xa0a8b8))
                .absolute(10.0 * z, 7.0 * z),
        )
        .child(g);
    for img in &t.images {
        let k = CELL_W / img.cell_px.0;
        let ky = CELL_H / img.cell_px.1;
        let ix = PAD + img.col as f32 * CELL_W + img.offset.0 as f32 * k;
        let iy = HEADER + PAD + img.row as f32 * CELL_H + img.offset.1 as f32 * ky;
        body = body.child(
            el().absolute(ix * z, iy * z)
                .size(img.size.0 as f32 * k * z, img.size.1 as f32 * ky * z)
                .pixels(&img.pixels),
        );
    }
    body
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let world = el()
        .key("world")
        .absolute(0.0, 0.0)
        .size(6000.0, 2400.0)
        .origin(0.0, 0.0)
        .live_offset(&s.offset)
        .live_scale(&s.scale)
        .children(s.nodes.iter().enumerate().map(|(i, n)| node_el(n, i, s.cam, s.rescale)));
    el()
        .key("canvas")
        .w_full()
        .h_full()
        .fill(Color::srgb(0x16181d))
        .clip_soft(0.0)
        .on_wheel(|s: &mut State, e: WheelEvent, tx: &mut Tx| {
            if e.mods.cmd {
                s.cam.zoom_at([e.x, e.y], (1.0 + e.dy / 200.0).max(0.1));
            } else {
                s.cam.pos[0] -= e.dx / s.cam.zoom;
                s.cam.pos[1] -= e.dy / s.cam.zoom;
            }
            s.apply_camera();
            if !s.rescale {
                tx.live_only();
            }
            true
        })
        .on_magnify(|s: &mut State, e: MagnifyEvent, tx: &mut Tx| {
            s.cam.zoom_at([e.x, e.y], 1.0 + e.delta);
            s.apply_camera();
            if !s.rescale {
                tx.live_only();
            }
            true
        })
        .child(world)
}

/// Headless scenes over canned content.
const SCENES: &[(&str, fn(&mut State))] = &[
    ("one", |s| {
        s.cam = Camera { pos: [60.0, 240.0], zoom: 1.0 };
        s.apply_camera();
    }),
    ("panned", |s| {
        s.cam = Camera { pos: [300.0, 400.0], zoom: 1.0 };
        s.apply_camera();
    }),
    ("zoom-2.2", |s| {
        s.cam = Camera { pos: [80.0, 280.0], zoom: 2.2 };
        s.apply_camera();
    }),
    ("zoom-0.5", |s| {
        s.cam = Camera { pos: [0.0, 100.0], zoom: 0.5 };
        s.apply_camera();
    }),
    ("fit-all", |s| {
        s.fit_all();
        s.apply_camera();
    }),
    ("zoom-1x-stress", |s| {
        s.cam = Camera { pos: [1150.0, -20.0], zoom: 1.0 };
        s.apply_camera();
    }),
    ("zoom-0.5x-stress", |s| {
        s.cam = Camera { pos: [1150.0, -20.0], zoom: 0.5 };
        s.apply_camera();
    }),
];

fn main() {
    let state = init();
    let stats = state.stats.clone();
    let spec = AppSpec::<State> {
        scenes: SCENES,
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::without_init("Rune spike", WIN, view)
    };
    App::new(spec)
        .with_state(state)
        .on_frame_encoded(move |f| {
            if f.outcome() != rune::FrameOutcome::Drawn {
                return;
            }
            let mut st = stats.borrow_mut();
            st.frames += 1;
            if let Some(start) = f.started() {
                if let Some(last) = st.last_start {
                    st.interval.push((start - last).as_secs_f64() * 1000.0);
                }
                st.last_start = Some(start);
            }
            if let Some(u) = f.update_ms() {
                st.update.push(u);
            }
            if let Some(e) = f.encode_ms() {
                st.encode.push(e);
            }
        })
        .run();
}
