//! A machine's canvas: what runs on it, across every project, and how busy
//! it is. Clicking a MACHINES row opens it (and sends ⌘T and new agents
//! there, as before); Esc, a project row or a card closes it. While it is
//! open only ⌘ keys that go elsewhere work ([`passes_board`]): ⌘W, ⌘V,
//! typing and the rest would act on the node hidden under it.
//!
//! - **The board**: every live terminal on the machine, grouped by the
//!   project whose canvas shows it, with its foreground program, folder,
//!   status, and the CPU and memory of its process tree. A card flies to
//!   the terminal on its own canvas. Nothing is moved or resized: the
//!   board only reads.
//! - **Resource use** comes over hc's `machine.exec` (no agent installed):
//!   every [`EVERY`], one `sh -c` script per usable machine (not its login
//!   shell, which may be fish or nu) reads `/proc` on
//!   Linux, `vm_stat`/`netstat`/`ps` on macOS, and `df` for the home
//!   folder's disk. CPU and network are rates, so they need two samples.
//!   The sidebar shows [`rings`] per machine: CPU, memory and disk.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::terminal::Mono as _;
use battleground_hcclient::{Machine, TerminalInfo};
use battleground_state::RegionKey;
use gpui::{AnyElement, Bounds, ClickEvent, Context, Hsla, MouseButton, MouseDownEvent, Window, canvas, div, fill, point, prelude::*, px, rgb, size};

use super::{CanvasView, STATUS_H, attention};
use crate::ui::chip::{Chip, Look};
use crate::ui::text::{TextSize, TextStyle as _};
use crate::{remote, theme};

/// How often each machine is sampled.
pub const EVERY: Duration = Duration::from_secs(3);
/// Samples kept for the sparklines (two minutes).
pub const HISTORY: usize = 40;
/// A sample that takes longer is given up (and its machine sampled again next round).
const EXEC_TIMEOUT_S: u64 = 10;

/// The POSIX `sh` script each machine runs: `@section` headers, then raw numbers
/// (parsed by [`parse`]). Linux's per-process lines are `pid ppid ticks
/// rss_pages`, with the command name (which may hold spaces) cut out.
const SCRIPT: &str = r#"export LC_ALL=C
os=$(uname -s)
echo "@os $os"
case "$os" in
Linux)
  echo "@ncpu $(getconf _NPROCESSORS_ONLN 2>/dev/null || nproc)"
  echo "@page $(getconf PAGESIZE)"
  echo @stat; head -n1 /proc/stat
  echo @mem; grep -E '^(MemTotal|MemAvailable):' /proc/meminfo
  echo "@phys $(for i in /sys/class/net/*; do [ -e "$i/device" ] && printf "%s " "${i##*/}"; done)"
  echo @net; tail -n +3 /proc/net/dev
  echo @disk; df -Pk "$HOME" | tail -n1
  echo @procs; sed 's/^\([0-9]*\) .*) /\1 /' /proc/[0-9]*/stat 2>/dev/null | awk '{print $1, $3, $13+$14, $23}'
  ;;
Darwin)
  echo "@ncpu $(sysctl -n hw.ncpu)"
  echo "@memsize $(sysctl -n hw.memsize)"
  echo @vm; vm_stat
  echo @netstat; netstat -ibn
  echo @disk; df -Pk "$HOME" | tail -n1
  echo @ps; ps -Ao pid=,ppid=,%cpu=,rss=
  ;;
esac
"#;

/// One process, as last sampled.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Proc {
    pub ppid: u64,
    /// Percent of one core.
    pub cpu: f32,
    /// Resident memory, bytes.
    pub rss: u64,
}

/// A machine's resource use, kept between samples.
#[derive(Default)]
pub struct Stats {
    /// Busy fraction of all cores, oldest first.
    pub cpu: VecDeque<f32>,
    /// Memory used, as a fraction.
    pub mem_hist: VecDeque<f32>,
    /// Bytes per second in and out, summed.
    pub net_hist: VecDeque<f64>,
    /// Used and total bytes.
    pub mem: Option<(u64, u64)>,
    /// The home folder's disk: used and (used + available) bytes, as `df`'s
    /// capacity counts them.
    pub disk: Option<(u64, u64)>,
    /// Bytes per second in, out.
    pub net: Option<(f64, f64)>,
    pub ncpu: u32,
    pub os: String,
    pub procs: HashMap<u64, Proc>,
    /// Why the last sample failed.
    pub error: Option<String>,
    /// A sample is running.
    pub busy: bool,
    prev: Option<Prev>,
}

/// What a rate needs from the sample before.
struct Prev {
    at: Instant,
    jiffies: Option<(u64, u64)>,
    net: Option<(u64, u64)>,
    ticks: HashMap<u64, u64>,
}

/// One process line, before rates.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RawCpu {
    /// Linux: user + system clock ticks since it started.
    Ticks(u64),
    /// macOS: `ps`'s percent of one core.
    Pct(f32),
}

#[derive(Debug, Default, PartialEq)]
pub struct Sample {
    os: String,
    ncpu: u32,
    /// Linux `/proc/stat`'s first line: busy and total jiffies (all cores).
    jiffies: Option<(u64, u64)>,
    mem: Option<(u64, u64)>,
    disk: Option<(u64, u64)>,
    /// Bytes in and out since boot, outside loopback and virtual links.
    net: Option<(u64, u64)>,
    procs: Vec<(u64, u64, RawCpu, u64)>,
}

/// Interfaces whose traffic is counted elsewhere too (loopback, VPN
/// tunnels, bridges, containers).
fn virtual_link(name: &str) -> bool {
    ["lo", "utun", "awdl", "llw", "bridge", "gif", "stf", "anpi", "ap", "veth", "docker", "br-", "virbr", "tailscale", "tun", "wg"].iter().any(|p| name.starts_with(p))
}

/// KiB as bytes, saturating: every number here comes from another machine.
fn kib(k: u64) -> u64 {
    k.saturating_mul(1024)
}

/// Read what [`SCRIPT`] printed. Its numbers come from another machine, so
/// the arithmetic saturates instead of overflowing.
pub fn parse(out: &str) -> Sample {
    let mut s = Sample::default();
    let mut section = "";
    let mut page: u64 = 4096;
    let mut memsize: Option<u64> = None;
    let mut phys: Vec<String> = Vec::new();
    let (mut vm_page, mut vm_used): (u64, u64) = (4096, 0);
    let (mut mem_total, mut mem_avail): (Option<u64>, Option<u64>) = (None, None);
    let mut net: Option<(u64, u64)> = None;
    let mut add_net = |rx: u64, tx: u64| {
        let (a, b) = net.unwrap_or((0, 0));
        net = Some((a.saturating_add(rx), b.saturating_add(tx)));
    };
    let num = |t: &str| t.trim_end_matches('.').parse::<u64>().ok();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix('@') {
            let (name, value) = rest.split_once(' ').unwrap_or((rest, ""));
            match name {
                "os" => s.os = value.trim().to_string(),
                "phys" => phys = value.split_whitespace().map(str::to_string).collect(),
                "ncpu" => s.ncpu = value.trim().parse().unwrap_or(0),
                "page" => page = value.trim().parse().unwrap_or(4096),
                "memsize" => memsize = value.trim().parse().ok(),
                _ => {}
            }
            section = match name {
                "stat" | "mem" | "net" | "disk" | "procs" | "vm" | "netstat" | "ps" => name,
                _ => "",
            };
            continue;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        match section {
            "stat" if f.first() == Some(&"cpu") => {
                let v: Vec<u64> = f[1..].iter().take(8).filter_map(|x| x.parse().ok()).collect();
                if v.len() >= 4 {
                    let total = v.iter().fold(0u64, |a, &x| a.saturating_add(x));
                    let idle = v[3].saturating_add(v.get(4).copied().unwrap_or(0));
                    s.jiffies = Some((total.saturating_sub(idle), total));
                }
            }
            "mem" if f.len() >= 2 => match f[0] {
                "MemTotal:" => mem_total = num(f[1]).map(kib),
                "MemAvailable:" => mem_avail = num(f[1]).map(kib),
                _ => {}
            },
            "net" => {
                let Some((name, rest)) = line.split_once(':') else { continue };
                let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                // Physical links when the machine says which; else not the known virtual ones.
                let name = name.trim();
                let counted = if phys.is_empty() { !virtual_link(name) } else { phys.iter().any(|p| p == name) };
                if counted && v.len() >= 9 {
                    add_net(v[0], v[8]);
                }
            }
            "netstat" => {
                // Name Mtu Network Address Ipkts Ierrs Ibytes Opkts Oerrs Obytes Coll; the
                // address can be empty, so count from the end. One <Link#> row per interface.
                if f.len() >= 8 && f[2].starts_with("<Link#") && !virtual_link(f[0]) {
                    let n = f.len();
                    if let (Some(rx), Some(tx)) = (num(f[n - 5]), num(f[n - 2])) {
                        add_net(rx, tx);
                    }
                }
            }
            "disk" if f.len() >= 4 => {
                if let (Some(used), Some(avail)) = (num(f[2]), num(f[3])) {
                    s.disk = Some((kib(used), kib(used.saturating_add(avail))));
                }
            }
            "vm" => {
                if let Some(p) = line.split("page size of ").nth(1).and_then(|r| r.split_whitespace().next()).and_then(num) {
                    vm_page = p;
                }
                let Some((k, v)) = line.split_once(':') else { continue };
                if matches!(k, "Pages active" | "Pages wired down" | "Pages occupied by compressor") {
                    vm_used = vm_used.saturating_add(num(v.trim()).unwrap_or(0));
                }
            }
            "procs" if f.len() >= 4 => {
                if let (Some(pid), Some(ppid), Some(t), Some(rss)) = (num(f[0]), num(f[1]), num(f[2]), num(f[3])) {
                    s.procs.push((pid, ppid, RawCpu::Ticks(t), rss.saturating_mul(page)));
                }
            }
            "ps" if f.len() >= 4 => {
                if let (Some(pid), Some(ppid), Ok(c), Some(rss)) = (num(f[0]), num(f[1]), f[2].parse::<f32>(), num(f[3])) {
                    s.procs.push((pid, ppid, RawCpu::Pct(c), kib(rss)));
                }
            }
            _ => {}
        }
    }
    s.net = net;
    s.mem = match (mem_total, mem_avail, memsize) {
        (Some(t), Some(a), _) => Some((t.saturating_sub(a), t)),
        (_, _, Some(t)) if vm_used > 0 => Some((vm_used.saturating_mul(vm_page).min(t), t)),
        _ => None,
    };
    s
}

fn push<T>(q: &mut VecDeque<T>, v: T) {
    if q.len() == HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

impl Stats {
    /// Take a sample: levels at once, rates against the one before.
    pub fn apply(&mut self, s: Sample, now: Instant) {
        self.error = None;
        self.os = s.os;
        self.ncpu = s.ncpu.max(1);
        self.mem = s.mem;
        self.disk = s.disk;
        if let Some((u, t)) = s.mem {
            push(&mut self.mem_hist, u as f32 / t.max(1) as f32);
        }
        let prev = self.prev.take();
        let secs = prev.as_ref().map(|p| now.duration_since(p.at).as_secs_f64()).filter(|&d| d > 0.2);
        // CPU: Linux's jiffies between samples; macOS's ps percents summed.
        let dj = match (s.jiffies, prev.as_ref().and_then(|p| p.jiffies)) {
            (Some((b, t)), Some((pb, pt))) if t > pt => Some((b.saturating_sub(pb), t - pt)),
            _ => None,
        };
        let pct_sum: f32 = s.procs.iter().filter_map(|p| if let RawCpu::Pct(c) = p.2 { Some(c) } else { None }).sum();
        let busy = match dj {
            Some((b, t)) => Some(b as f32 / t as f32),
            None if s.jiffies.is_none() && !s.procs.is_empty() => Some(pct_sum / (100. * self.ncpu as f32)),
            None => None,
        };
        if let Some(b) = busy {
            push(&mut self.cpu, b.clamp(0., 1.));
        }
        self.net = match (s.net, prev.as_ref().and_then(|p| p.net), secs) {
            (Some((rx, tx)), Some((prx, ptx)), Some(d)) => Some((rx.saturating_sub(prx) as f64 / d, tx.saturating_sub(ptx) as f64 / d)),
            _ => None,
        };
        if let Some((rx, tx)) = self.net {
            push(&mut self.net_hist, rx + tx);
        }
        // Processes: a core's worth of jiffies is (all cores' jiffies) / ncpu.
        let mut ticks = HashMap::new();
        self.procs = s
            .procs
            .iter()
            .map(|&(pid, ppid, cpu, rss)| {
                let cpu = match cpu {
                    RawCpu::Pct(c) => c,
                    RawCpu::Ticks(t) => {
                        ticks.insert(pid, t);
                        match (prev.as_ref().and_then(|p| p.ticks.get(&pid)), dj) {
                            (Some(&pt), Some((_, dt))) if dt > 0 => t.saturating_sub(pt) as f32 * self.ncpu as f32 * 100. / dt as f32,
                            _ => 0.,
                        }
                    }
                };
                (pid, Proc { ppid, cpu, rss })
            })
            .collect();
        self.prev = Some(Prev { at: now, jiffies: s.jiffies, net: s.net, ticks });
    }

    /// CPU (percent of one core) and memory of a process and everything under it.
    pub fn tree(&self, root: u64) -> Option<(f32, u64)> {
        self.procs.get(&root)?;
        let mut kids: HashMap<u64, Vec<u64>> = HashMap::new();
        for (&pid, p) in &self.procs {
            kids.entry(p.ppid).or_default().push(pid);
        }
        let (mut cpu, mut rss) = (0., 0u64);
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some(p) = self.procs.get(&pid) {
                cpu += p.cpu;
                rss = rss.saturating_add(p.rss);
            }
            stack.extend(kids.get(&pid).into_iter().flatten().copied());
        }
        Some((cpu, rss))
    }

    pub fn cpu_now(&self) -> Option<f32> {
        self.cpu.back().copied()
    }
}

/// The machine canvas's state.
#[derive(Default)]
pub struct Board {
    /// The machine whose canvas is on screen (over the project's).
    pub open: Option<Machine>,
    pub stats: HashMap<Machine, Stats>,
    started: bool,
}

pub fn bytes(n: f64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = n;
    let mut u = 0;
    while v >= 1000. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    if u == 0 || v >= 100. { format!("{v:.0}{}", UNITS[u]) } else { format!("{v:.1}{}", UNITS[u]) }
}

/// `/home/x/a` and `/Users/x/a` as `~/a` (whoever x is: it's that machine's user).
fn short_path(p: &str) -> String {
    for base in ["/home/", "/Users/"] {
        if let Some(rest) = p.strip_prefix(base) {
            return match rest.split_once('/') {
                Some((_, tail)) => format!("~/{tail}"),
                None => "~".into(),
            };
        }
    }
    if p == "/root" { "~".into() } else { p.to_string() }
}

/// A level's color: calm, then warn, then err.
fn level_color(f: f32) -> Hsla {
    let t = theme::t();
    theme::c(if f >= 0.9 {
        t.err
    } else if f >= 0.7 {
        t.warn
    } else {
        t.accent
    })
}

/// Bars, oldest at the left, each `v / max` high.
pub fn sparkline(values: Vec<f32>, max: f32, slots: usize, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |b: Bounds<gpui::Pixels>, _, window: &mut Window, _| {
            let (w, h): (f32, f32) = (b.size.width.into(), b.size.height.into());
            let slot = w / slots.max(1) as f32;
            let bar = (slot - 1.).max(1.);
            let skip = slots.saturating_sub(values.len());
            window.paint_quad(fill(Bounds::new(point(b.origin.x, b.origin.y + px(h - 1.)), size(px(w), px(1.))), color.opacity(0.18)));
            for (i, v) in values.iter().enumerate() {
                let f = if max > 0. { (v / max).clamp(0., 1.) } else { 0. };
                let bh = (f * h).max(1.);
                let x = b.origin.x + px((skip + i) as f32 * slot);
                window.paint_quad(fill(Bounds::new(point(x, b.origin.y + px(h - bh)), size(px(bar), px(bh))), color));
            }
        },
    )
    .size_full()
}

/// The sidebar's rings gauge, across.
pub const RINGS: f32 = 18.;

/// Concentric rings, outermost first, each a faint track with an arc from
/// twelve o'clock clockwise to its fraction, in its [`level_color`]. A
/// `None` (not measured) is the track alone.
pub fn rings(values: [Option<f32>; 3]) -> impl IntoElement {
    const STROKE: f32 = 2.;
    const PITCH: f32 = 2.75;
    canvas(
        |_, _, _| {},
        move |b: Bounds<gpui::Pixels>, _, window: &mut Window, _| {
            let (w, h): (f32, f32) = (b.size.width.into(), b.size.height.into());
            let (cx, cy): (f32, f32) = (f32::from(b.origin.x) + w / 2., f32::from(b.origin.y) + h / 2.);
            let at = |r: f32, turn: f32| {
                let a = turn * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                point(px(cx + r * a.cos()), px(cy + r * a.sin()))
            };
            let track = theme::c(theme::t().text_faint).opacity(0.22);
            for (i, v) in values.iter().enumerate() {
                let r = w.min(h) / 2. - STROKE / 2. - i as f32 * PITCH;
                if r <= STROKE / 2. {
                    break;
                }
                let circle: Vec<_> = (0..48).map(|k| at(r, k as f32 / 48.)).collect();
                let mut path = gpui::PathBuilder::stroke(px(STROKE));
                path.add_polygon(&circle, true);
                if let Ok(p) = path.build() {
                    window.paint_path(p, track);
                }
                let f = v.unwrap_or(0.).clamp(0., 1.);
                if f <= 0. {
                    continue;
                }
                // Long enough to be seen at 1%.
                let f = f.max(0.03);
                let steps = ((f * 48.).ceil() as usize).max(2);
                let arc: Vec<_> = (0..=steps).map(|k| at(r, f * k as f32 / steps as f32)).collect();
                let mut path = gpui::PathBuilder::stroke(px(STROKE));
                path.add_polygon(&arc, f >= 1.);
                if let Ok(p) = path.build() {
                    window.paint_path(p, level_color(f));
                }
            }
        },
    )
    .size_full()
}

/// Keys that work while the machine canvas covers the focused node and the
/// selection: only ⌘ keys that go somewhere else (⌘T, ⌘K, ⌘J, ⌘1–⌘9, ⌘\, ⌘/,
/// ⌘, ⌘Q, and the split keys ⌘D, ⌘⇧D, ⌘[, ⌘] and ⌘⇧W), without ⌃ or ⌥. The
/// rest (⌘W, ⌘V, ⌘M, ⌘↩, ⌘=, ⌘L, typing) would act on what can't be seen.
pub fn passes_board(ks: &gpui::Keystroke) -> bool {
    let m = &ks.modifiers;
    m.platform
        && !m.control
        && !m.alt
        && (matches!(ks.key.as_str(), "t" | "k" | "j" | "\\" | "/" | "," | "q" | "d")
            || matches!(ks.key.as_bytes(), [b'1'..=b'9'])
            || (matches!(ks.key.as_str(), "[" | "]") && !m.shift)
            || (ks.key == "w" && m.shift))
}

/// One terminal on the board.
struct Card {
    node: Option<usize>,
    name: String,
    role: Option<String>,
    running: String,
    cwd: String,
    detail: Option<String>,
    dot: Hsla,
    usage: Option<(f32, u64)>,
}

impl CanvasView {
    /// Start sampling every machine (once, when hc is connected).
    pub(super) fn start_stats(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.board.started, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |v, cx| v.sample_machines(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(EVERY).await;
            }
        })
        .detach();
    }

    /// The machines that can be sampled now: this one, and every usable one hc reaches.
    fn sampled_machines(&self) -> Vec<Machine> {
        std::iter::once(Machine::Local).chain(self.machines.iter().filter(|(_, r)| r.info.as_ref().is_some_and(|m| m.usable())).map(|(n, _)| Machine::named(n.clone()))).collect()
    }

    /// Why a machine isn't sampled at all (it would say "sampling…" forever).
    pub(super) fn unsampled_reason(&self, m: &Machine) -> Option<String> {
        self.unsampled_reason_when(m, self.hc.is_some())
    }

    /// [`Self::unsampled_reason`] for a given state of the connection.
    pub(super) fn unsampled_reason_when(&self, m: &Machine, connected: bool) -> Option<String> {
        if !connected {
            return Some("not connected to herdr-core".into());
        }
        if self.sampled_machines().contains(m) {
            return None;
        }
        let info = m.on().and_then(|n| self.machines.get(n)).and_then(|r| r.info.as_ref());
        Some(format!("not sampled: {}", remote::link_word(info).unwrap_or("unreachable")))
    }

    fn sample_machines(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else { return };
        let want = self.sampled_machines();
        self.board.stats.retain(|m, _| want.contains(m));
        for m in want {
            let st = self.board.stats.entry(m.clone()).or_default();
            if st.busy {
                continue;
            }
            st.busy = true;
            let c = c.clone();
            let on = m.clone();
            self.run(cx, async move { c.exec(&on, &["sh", "-c", SCRIPT], EXEC_TIMEOUT_S).await }, move |v, r, _| {
                let Some(st) = v.board.stats.get_mut(&m) else { return };
                st.busy = false;
                match r {
                    Ok(o) if o.timed_out => st.error = Some("sampling timed out".into()),
                    Ok(o) => {
                        let s = parse(&String::from_utf8_lossy(&o.stdout));
                        if s.os.is_empty() {
                            st.error = Some(remote::clean(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("no output")));
                        } else {
                            st.apply(s, Instant::now());
                        }
                    }
                    Err(e) => st.error = Some(remote::clean(&e.to_string())),
                }
            });
        }
    }

    /// A MACHINES row clicked: its canvas, and ⌘T and new agents go there.
    pub(super) fn open_machine(&mut self, m: Machine) {
        self.pick_machine(m.clone());
        self.status = format!("{}: what runs there · ⌘T opens a terminal there · Esc goes back", self.machine_label(&m));
        self.board.open = Some(m);
        // A ⌘L waiting for its second key would size the hidden selection.
        self.layout_keys = false;
    }

    /// Close the machine canvas; whether it was open.
    pub(super) fn close_machine(&mut self) -> bool {
        self.board.open.take().is_some()
    }

    /// Over the machine canvas (which takes the clicks and scrolls there).
    pub(super) fn over_board(&self, x: f32) -> bool {
        self.board.open.is_some() && x >= self.sidebar_width()
    }

    /// The sidebar's bit for a machine: [`rings`] for CPU (outside), memory
    /// and the home disk (inside), once a sample has come in.
    pub(super) fn machine_meter(&self, m: &Machine) -> Option<AnyElement> {
        Some(div().flex_none().size(px(RINGS)).child(rings(self.meter_fractions(m)?)).into_any_element())
    }

    /// What the rings show: CPU, memory and disk as fractions (`None`: no
    /// ring), or nothing at all before a sample has come in.
    pub(super) fn meter_fractions(&self, m: &Machine) -> Option<[Option<f32>; 3]> {
        let st = self.board.stats.get(m)?;
        if st.cpu.is_empty() && st.mem.is_none() {
            return None;
        }
        let frac = |v: Option<(u64, u64)>| v.map(|(u, t)| u as f32 / t.max(1) as f32);
        Some([st.cpu_now(), frac(st.mem), frac(st.disk)])
    }

    fn board_cards(&self, m: &Machine) -> Vec<(Option<Option<RegionKey>>, Card)> {
        let st = self.board.stats.get(m);
        let mut list: Vec<&TerminalInfo> = self.records.values().filter(|t| t.addr.machine == *m && t.is_live() && !self.killed.contains(&t.addr)).collect();
        list.sort_by_key(|t| t.addr.to_string());
        list.into_iter()
            .map(|t| {
                let node = self.nodes.iter().find(|n| n.addr.as_ref() == Some(&t.addr));
                let att = node.and_then(|n| self.attention_of(n));
                let fg = t.foreground.as_ref();
                let running = match fg {
                    Some(f) if !f.argv.is_empty() => f.argv.join(" "),
                    Some(f) => f.name.clone(),
                    None => t.argv.join(" "),
                };
                let cwd = fg.map(|f| f.cwd.as_str()).filter(|c| !c.is_empty()).unwrap_or(&t.cwd);
                let detail = att
                    .and_then(|x| {
                        let label = attention::state_label(x, |a| self.addr_name(a));
                        match (label, x.message.clone().filter(|m| !m.is_empty())) {
                            (Some(l), Some(msg)) => Some(format!("{l}: {msg}")),
                            (l, msg) => l.or(msg),
                        }
                    })
                    .map(|d| remote::clean(&d));
                let card = Card {
                    node: node.map(|n| n.id),
                    name: remote::clean(&node.and_then(|n| self.term_name(n)).or_else(|| t.name.clone()).unwrap_or_else(|| t.addr.to_string())),
                    role: node.and_then(|n| self.role_of(n)),
                    running: remote::clean(&running),
                    cwd: remote::clean(&short_path(cwd)),
                    detail,
                    dot: att.and_then(attention::state_color).unwrap_or_else(|| theme::c(theme::t().text_faint)),
                    usage: st.and_then(|s| t.pid.and_then(|p| s.tree(p))),
                };
                (node.map(|n| n.project.clone()), card)
            })
            .collect()
    }

    fn render_resource_tiles(&self, m: &Machine) -> AnyElement {
        let t = theme::t();
        let st = self.board.stats.get(m);
        let tile = |label: &str, value: String, sub: String, chart: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(180.))
                .max_w(px(320.))
                .p(px(12.))
                .rounded(px(6.))
                .bg(rgb(t.panel))
                .border_1()
                .border_color(rgb(t.border))
                .child(div().text_style(TextSize::Caption).text_color(rgb(t.text_faint)).child(label.to_string()))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(8.))
                        .child(div().text_size(px(18.)).text_color(rgb(t.text)).child(value))
                        .child(div().text_style(TextSize::Small).text_color(rgb(t.text_dim)).child(sub)),
                )
                .child(div().h(px(28.)).w_full().child(chart))
                .into_any_element()
        };
        let Some(st) = st.filter(|s| s.mem.is_some() || !s.cpu.is_empty()) else {
            let why = self.unsampled_reason(m).or_else(|| st.and_then(|s| s.error.clone())).unwrap_or_else(|| "sampling…".into());
            return div().text_style(TextSize::Body).text_color(rgb(t.text_faint)).child(why).into_any_element();
        };
        let cpu_now = st.cpu_now();
        let cpu = tile(
            "CPU",
            cpu_now.map(|f| format!("{:.0}%", f * 100.)).unwrap_or_else(|| "…".into()),
            format!("{} cores", st.ncpu),
            sparkline(st.cpu.iter().copied().collect(), 1., HISTORY, level_color(cpu_now.unwrap_or(0.))).into_any_element(),
        );
        let memf = st.mem.map(|(u, t)| u as f32 / t.max(1) as f32);
        let mem = tile(
            "MEMORY",
            memf.map(|f| format!("{:.0}%", f * 100.)).unwrap_or_else(|| "…".into()),
            st.mem.map(|(u, t)| format!("{} / {}", bytes(u as f64), bytes(t as f64))).unwrap_or_default(),
            sparkline(st.mem_hist.iter().copied().collect(), 1., HISTORY, level_color(memf.unwrap_or(0.))).into_any_element(),
        );
        let diskf = st.disk.map(|(u, t)| u as f32 / t.max(1) as f32);
        let disk_bar = {
            let f = diskf.unwrap_or(0.);
            div()
                .mt(px(10.))
                .h(px(8.))
                .w_full()
                .rounded(px(2.))
                .bg(rgb(t.surface_hi))
                .child(div().h_full().rounded(px(2.)).w(gpui::relative(f.clamp(0., 1.))).bg(level_color(f)))
                .into_any_element()
        };
        let disk = tile(
            "DISK (HOME)",
            diskf.map(|f| format!("{:.0}%", f * 100.)).unwrap_or_else(|| "…".into()),
            st.disk.map(|(u, t)| format!("{} / {}", bytes(u as f64), bytes(t as f64))).unwrap_or_default(),
            disk_bar,
        );
        let peak = st.net_hist.iter().copied().fold(0., f64::max).max(64. * 1024.);
        let net = tile(
            "NETWORK",
            st.net.map(|(rx, _)| format!("↓{}/s", bytes(rx))).unwrap_or_else(|| "…".into()),
            st.net.map(|(_, tx)| format!("↑{}/s", bytes(tx))).unwrap_or_default(),
            sparkline(st.net_hist.iter().map(|v| (*v / peak) as f32).collect(), 1., HISTORY, theme::c(t.info)).into_any_element(),
        );
        div().flex().flex_wrap().gap(px(12.)).child(cpu).child(mem).child(disk).child(net).into_any_element()
    }

    /// The machine canvas, over the project's (right of the sidebar, above the status bar).
    pub(super) fn render_board(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.board.open.clone()?;
        let t = theme::t();
        let left = self.sidebar_width();
        let label = self.machine_label(&m);
        let info = m.on().and_then(|n| self.machines.get(n)).and_then(|r| r.info.as_ref());
        let host = info.map(|i| remote::clean(&i.host)).filter(|h| !h.is_empty() && *h != label);
        let problem = m.on().and_then(|n| self.machines.get(n)).and_then(|r| r.problem.clone());
        let os = self.board.stats.get(&m).map(|s| s.os.clone()).filter(|o| !o.is_empty());
        let stale = self.board.stats.get(&m).and_then(|s| s.error.clone()).filter(|_| self.board.stats.get(&m).is_some_and(|s| !s.cpu.is_empty()));

        // Group the cards by canvas: the Inbox, the projects in sidebar order, then terminals on none.
        let cards = self.board_cards(&m);
        let total = cards.len();
        let mut order: Vec<Option<Option<RegionKey>>> = vec![Some(None)];
        order.extend(self.projects.iter().map(|(k, _)| Some(Some(k.clone()))));
        order.push(None);
        let mut groups: Vec<(String, Vec<Card>)> = Vec::new();
        let mut cards = cards;
        for g in order {
            let (mine, rest): (Vec<_>, Vec<_>) = cards.into_iter().partition(|(p, _)| *p == g);
            cards = rest;
            if mine.is_empty() {
                continue;
            }
            let name = match &g {
                Some(p) => self.project_name(p.as_ref()),
                None => "Not on a canvas".into(),
            };
            groups.push((name, mine.into_iter().map(|(_, c)| c).collect()));
        }
        // Projects not in the sidebar list yet.
        if !cards.is_empty() {
            groups.push(("(a project)".into(), cards.into_iter().map(|(_, c)| c).collect()));
        }

        let new_on = m.clone();
        let header = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(div().text_size(px(20.)).text_color(rgb(t.text)).child(label.clone()))
            .children(host.map(|h| div().text_style(TextSize::Body).text_color(rgb(t.text_faint)).child(h)))
            .children(os.map(|o| div().text_style(TextSize::Body).text_color(rgb(t.text_faint)).child(o)))
            .child(div().flex_1())
            .child(div().text_style(TextSize::Meta).text_color(rgb(t.text_faint)).child(format!("{total} terminal{} · new terminals go here", if total == 1 { "" } else { "s" })))
            .when(self.hc.is_some() && problem.is_none(), |d| {
                d.child(Chip::new("+ terminal", crate::theme::c(t.text_dim), Look::Framed).build().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.close_machine();
                        v.new_terminal_on(new_on.clone(), cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
            })
            .child(Chip::new("Esc", crate::theme::c(t.text_dim), Look::Framed).build().on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, _, cx| {
                    v.close_machine();
                    cx.stop_propagation();
                    cx.notify();
                }),
            ));

        let mut body: Vec<AnyElement> = vec![header.into_any_element()];
        if let Some(p) = problem {
            body.push(div().text_style(TextSize::Body).text_color(rgb(t.err)).child(p).into_any_element());
        }
        body.push(self.render_resource_tiles(&m));
        if let Some(e) = stale {
            body.push(div().text_style(TextSize::Small).text_color(rgb(t.warn)).child(format!("last sample failed: {e}")).into_any_element());
        }
        if groups.is_empty() {
            body.push(
                div().pt(px(12.)).text_style(TextSize::Body).text_color(rgb(t.text_faint)).child("Nothing running here. ⌘T opens a terminal on this machine.").into_any_element(),
            );
        }
        let mut cols: Vec<AnyElement> = Vec::new();
        for (gi, (name, items)) in groups.into_iter().enumerate() {
            let busy: f32 = items.iter().filter_map(|c| c.usage.map(|u| u.0)).sum();
            let rss: u64 = items.iter().filter_map(|c| c.usage.map(|u| u.1)).sum();
            let mut rows: Vec<AnyElement> = Vec::new();
            for (ci, c) in items.into_iter().enumerate() {
                let clickable = c.node.is_some();
                let nid = c.node;
                let usage = c.usage.map(|(cpu, rss)| format!("{cpu:.0}%  {}", bytes(rss as f64)));
                let hot = c.usage.is_some_and(|u| u.0 >= 80.);
                rows.push(
                    div()
                        .id(gpui::ElementId::Name(format!("board-{gi}-{ci}").into()))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(4.))
                        .when(clickable, |d| d.cursor_pointer().hover(|d| d.bg(rgb(t.surface_hi))))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(div().size(px(7.)).flex_none().rounded_full().bg(c.dot))
                                .child(div().flex_1().min_w_0().truncate().text_style(TextSize::Lead).text_color(rgb(t.text)).child(c.name))
                                .children(c.role.map(|r| div().flex_none().text_style(TextSize::Caption).text_color(super::hosts::role_color(&r)).child(r)))
                                .children(usage.map(|u| div().flex_none().text_style(TextSize::Small).mono().text_color(if hot { rgb(t.warn) } else { rgb(t.text_dim) }).child(u))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .pl(px(15.))
                                .text_style(TextSize::Small)
                                .child(div().flex_1().min_w_0().truncate().mono().text_color(rgb(t.text_dim)).child(c.running))
                                .child(div().flex_none().max_w(px(160.)).truncate().text_color(rgb(t.text_faint)).child(c.cwd)),
                        )
                        .children(c.detail.map(|d| div().pl(px(15.)).truncate().text_style(TextSize::Small).text_color(rgb(t.text_faint)).child(d)))
                        .when_some(nid, |d, nid| {
                            d.on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                                v.close_machine();
                                v.fly_to_node(nid, cx);
                                cx.notify();
                            }))
                        })
                        .into_any_element(),
                );
            }
            cols.push(
                div()
                    .flex()
                    .flex_col()
                    .w(px(380.))
                    .p(px(6.))
                    .rounded(px(6.))
                    .bg(rgb(t.panel))
                    .border_1()
                    .border_color(rgb(t.border))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .px(px(10.))
                            .pt(px(6.))
                            .pb(px(4.))
                            .text_style(TextSize::Caption)
                            .text_color(rgb(t.text_faint))
                            .child(name.to_uppercase())
                            .when(busy > 0. || rss > 0, |d| d.child(format!("{busy:.0}%  {}", bytes(rss as f64)))),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }
        body.push(div().flex().flex_wrap().items_start().gap(px(12.)).children(cols).into_any_element());

        Some(
            div()
                .id("machine-board")
                .absolute()
                .left(px(left))
                .top_0()
                .right_0()
                .bottom(px(STATUS_H))
                .bg(rgb(t.bg))
                .overflow_y_scroll()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(div().flex().flex_col().gap(px(16.)).p(px(24.)).children(body))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: &str = "@os Linux
@ncpu 4
@page 4096
@phys enp1s0
@stat
cpu  100 0 100 700 100 0 0 0 0 0
@mem
MemTotal:       16000000 kB
MemAvailable:    4000000 kB
@net
    lo: 999 1 0 0 0 0 0 0 999 1 0 0 0 0 0 0
enp1s0: 1000 10 0 0 0 0 0 0 500 5 0 0 0 0 0 0
docker0: 77 1 0 0 0 0 0 0 77 1 0 0 0 0 0 0
portal-microvm: 55 1 0 0 0 0 0 0 55 1 0 0 0 0 0 0
@disk
/dev/mapper/crypted  1000 400 600      40% /
@procs
1 0 50 100
10 1 20 10
11 10 30 10
";

    #[test]
    fn linux_levels_and_processes() {
        let s = parse(LINUX);
        assert_eq!(s.os, "Linux");
        assert_eq!(s.ncpu, 4);
        assert_eq!(s.jiffies, Some((200, 1000)));
        assert_eq!(s.mem, Some((12_000_000 * 1024, 16_000_000 * 1024)));
        assert_eq!(s.net, Some((1000, 500)), "only the physical link is counted");
        assert_eq!(s.disk, Some((400 * 1024, 1000 * 1024)));
        assert_eq!(s.procs[1], (10, 1, RawCpu::Ticks(20), 10 * 4096));
    }

    #[test]
    fn rates_need_two_samples() {
        let mut st = Stats::default();
        let t0 = Instant::now();
        st.apply(parse(LINUX), t0);
        assert!(st.cpu.is_empty() && st.net.is_none(), "one sample has no rates");
        assert_eq!(st.mem_hist.len(), 1);
        // 1000 more jiffies (4 cores: 250 each), 500 of them busy; pid 10 used 100 ticks.
        let next = LINUX.replace("cpu  100 0 100 700 100", "cpu  350 0 350 1100 200").replace("enp1s0: 1000", "enp1s0: 3000").replace("10 1 20 10", "10 1 120 10");
        st.apply(parse(&next), t0 + Duration::from_secs(2));
        assert_eq!(st.cpu_now(), Some(0.5));
        assert_eq!(st.net, Some((1000., 0.)));
        // 100 ticks of 250 per core = 40% of a core; its child stayed idle.
        let (cpu, rss) = st.tree(10).unwrap();
        assert!((cpu - 40.).abs() < 0.01, "{cpu}");
        assert_eq!(rss, 20 * 4096);
        assert_eq!(st.tree(1).unwrap().1, 120 * 4096);
        assert_eq!(st.tree(99), None);
    }

    #[test]
    fn macos_levels_and_processes() {
        let out = "@os Darwin
@ncpu 8
@memsize 17179869184
@vm
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                               10000.
Pages active:                            200000.
Pages inactive:                          190000.
Pages wired down:                        100000.
Pages occupied by compressor:             50000.
@netstat
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
lo0        16384 <Link#1>                        141837     0   88294609   141837     0   88294609     0
lo0        16384 127           127.0.0.1         141837     -   88294609   141837     -   88294609     -
en0        1500  <Link#11>   aa:bb:cc:dd:ee:ff  1000     0   5000000    900     0    300000     0
en0        1500  192.168.1     192.168.1.5        1000     -   5000000    900     -    300000     -
utun3      1280  <Link#20>                          10     0       999       10     0       999     0
@disk
/dev/disk3s5  1000 300 500    38%    /System/Volumes/Data
@ps
    1     0   1.5  24048
  354     1  50.0  56656
  355   354  30.0   5600
";
        let s = parse(out);
        assert_eq!(s.ncpu, 8);
        assert_eq!(s.mem, Some((350_000 * 16384, 17179869184)));
        assert_eq!(s.net, Some((5_000_000, 300_000)), "only en0's link row");
        assert_eq!(s.disk, Some((300 * 1024, 800 * 1024)));
        let mut st = Stats::default();
        st.apply(s, Instant::now());
        // macOS has a level for CPU at once: the ps percents over all cores.
        assert_eq!(st.cpu_now(), Some(81.5 / 800.));
        assert_eq!(st.tree(354), Some((80., (56656 + 5600) * 1024)));
    }

    #[test]
    fn absurd_numbers_saturate() {
        let max = u64::MAX;
        let out = format!(
            "@os Linux\n@ncpu 4\n@page {max}\n@stat\ncpu  {max} {max} {max} {max} {max} 0 0 0\n@mem\nMemTotal: {max} kB\nMemAvailable: 1 kB\n@net\neth0: {max} 0 0 0 0 0 0 0 {max} 0\neth1: {max} 0 0 0 0 0 0 0 {max} 0\n@disk\n/dev/x {max} {max} {max} 50% /\n@procs\n1 0 {max} {max}\n2 1 {max} {max}\n"
        );
        let mut st = Stats::default();
        st.apply(parse(&out), Instant::now());
        st.apply(parse(&out), Instant::now() + Duration::from_secs(3));
        assert_eq!(st.mem, Some((max - 1024, max)), "total less the 1 KiB available");
        assert_eq!(st.tree(1).map(|t| t.1), Some(max));
        let mac = format!(
            "@os Darwin\n@ncpu 8\n@memsize {max}\n@vm\nMach Virtual Memory Statistics: (page size of {max} bytes)\nPages active: {max}.\nPages wired down: {max}.\n@ps\n1 0 1.0 {max}\n"
        );
        assert_eq!(parse(&mac).mem, Some((max, max)));
    }

    #[test]
    fn only_keys_that_go_elsewhere_pass_the_board() {
        let k = |key: &str, platform: bool, shift: bool, alt: bool| gpui::Keystroke {
            key: key.into(),
            key_char: None,
            modifiers: gpui::Modifiers { platform, shift, alt, ..Default::default() },
        };
        for key in ["t", "k", "j", "1", "9", "\\", "/", ",", "q"] {
            assert!(passes_board(&k(key, true, false, false)), "⌘{key}");
        }
        // ⌘W closes, ⌘V pastes, ⌘M/⌘↩/⌘= /⌘L act on the hidden node or selection.
        for key in ["w", "v", "c", "m", "enter", "=", "-", "0", "l", "a"] {
            assert!(!passes_board(&k(key, true, false, false)), "⌘{key}");
        }
        assert!(!passes_board(&k("t", false, false, false)), "typing");
        assert!(!passes_board(&k("h", false, false, true)), "⌥h moves the hidden focus");
        assert!(!passes_board(&k("1", true, false, true)), "⌘⌥1");
        assert!(passes_board(&k("/", true, true, false)), "⌘? is ⌘⇧/");
        for key in ["d", "[", "]"] {
            assert!(passes_board(&k(key, true, false, false)), "⌘{key} (splits)");
        }
        assert!(passes_board(&k("w", true, true, false)), "⌘⇧W closes a split");
        // ⌘⇧[ and ⌘⇧] do nothing, so they don't pass.
        for key in ["[", "]"] {
            assert!(!passes_board(&k(key, true, true, false)), "⌘⇧{key}");
        }
    }

    #[test]
    fn paths_and_sizes() {
        assert_eq!(short_path("/home/nick/w/bg"), "~/w/bg");
        assert_eq!(short_path("/Users/nick"), "~");
        assert_eq!(short_path("/srv/app"), "/srv/app");
        assert_eq!(bytes(512.), "512B");
        assert_eq!(bytes(1536.), "1.5K");
        assert_eq!(bytes(2.5 * 1024. * 1024. * 1024.), "2.5G");
    }
}
