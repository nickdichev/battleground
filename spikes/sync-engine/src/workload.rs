//! Realistic edits: mostly drags and resizes, some moves between workspaces, terminals that come
//! and go, now and then a new workspace or project. Deterministic from a seed.

use super::{LAYOUT_FIELDS, Op, RegionField, Replica, Val};

/// splitmix64: small, deterministic, no dependency.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
    pub fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next_u64() % (hi - lo).max(1) as u64) as i64
    }
    pub fn word(&mut self, min: usize, max: usize) -> String {
        let n = min + self.below(max - min + 1);
        (0..n).map(|_| char::from(b'a' + (self.below(26) as u8))).collect()
    }
    pub fn b36(&mut self, n: usize) -> String {
        (0..n).map(|_| char::from_digit(self.below(36) as u32, 36).unwrap_or('0')).collect()
    }
    pub fn hex(&mut self, n: usize) -> String {
        (0..n).map(|_| char::from_digit(self.below(16) as u32, 16).unwrap_or('0')).collect()
    }
}

/// Generates operations as one core would, knowing the ids it has seen.
#[derive(Clone)]
pub struct Gen {
    pub rng: Rng,
    pub core: String,
    pub projects: Vec<String>,
    pub regions: Vec<String>,
    pub nodes: Vec<String>,
    next_term: u64,
    clock: i64,
    /// Locality: edits favor recent terminals and come in bursts on one terminal.
    pub hot: bool,
    last: Option<String>,
}

impl Gen {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let core = rng.hex(32);
        Gen { rng, core, projects: vec![], regions: vec![], nodes: vec![], next_term: 1, clock: 1_767_225_600_000, hot: false, last: None }
    }

    /// Another core's generator that knows the same ids (as after a sync).
    pub fn fork(&self, seed: u64) -> Self {
        let mut g = self.clone();
        g.rng = Rng::new(seed);
        g.core = g.rng.hex(32);
        g.next_term = 1;
        g
    }

    fn now(&mut self) -> i64 {
        self.clock += self.rng.range(1, 5_000);
        self.clock
    }

    fn new_node(&mut self) -> String {
        let n = format!("t/{}/t{}", self.core, b36(self.next_term));
        self.next_term += 1;
        self.nodes.push(n.clone());
        n
    }

    pub fn new_project(&mut self) -> Op {
        let id = self.rng.b36(8);
        self.projects.push(id.clone());
        let name = self.rng.word(4, 14);
        let at = self.now();
        Op::CreateProject { id, name, at }
    }

    pub fn new_region(&mut self) -> Op {
        let id = self.rng.b36(8);
        let project = {
            let i = self.rng.below(self.projects.len());
            self.projects.get(i).cloned()
        }
        .unwrap_or_default();
        self.regions.push(id.clone());
        let name = self.rng.word(3, 20);
        let rect = [self.rng.range(-5000, 5000), self.rng.range(-5000, 5000), self.rng.range(400, 3000), self.rng.range(300, 2000)];
        let at = self.now();
        Op::CreateRegion { id, project, name, rect, at }
    }

    fn place_new(&mut self) -> Op {
        let node = self.new_node();
        let r = {
            let i = self.rng.below(self.regions.len());
            self.regions.get(i).cloned()
        };
        Op::Place { node, r, x: self.rng.range(0, 2000), y: self.rng.range(0, 1500) }
    }

    /// A starting canvas: `p` projects, `r` workspaces, `n` placed terminals with some layout.
    pub fn setup(&mut self, p: usize, r: usize, n: usize) -> Vec<Op> {
        let mut ops: Vec<Op> = (0..p).map(|_| self.new_project()).collect();
        ops.extend((0..r).map(|_| self.new_region()));
        for _ in 0..n {
            let place = self.place_new();
            let node = match &place {
                Op::Place { node, .. } => node.clone(),
                _ => unreachable!(),
            };
            ops.push(place);
            ops.push(Op::SetLayout { node: node.clone(), field: 0, value: Val::Int(self.rng.range(60, 240)) });
            ops.push(Op::SetLayout { node, field: 1, value: Val::Int(self.rng.range(20, 80)) });
        }
        ops
    }

    fn pick(&mut self, v: usize) -> usize {
        self.rng.below(v)
    }

    /// Uniform, or with `hot`: half the time the last terminal again, else mostly one of the
    /// 50 newest.
    fn pick_node(&mut self) -> String {
        let n = self.nodes.len();
        if self.hot {
            if let Some(last) = self.last.clone().filter(|l| self.nodes.contains(l))
                && self.rng.below(2) == 0
            {
                return last;
            }
            let i = if self.rng.below(5) == 0 { self.pick(n) } else { n - 1 - self.pick(n.min(50)) };
            self.last = Some(self.nodes[i].clone());
            return self.nodes[i].clone();
        }
        let i = self.pick(n);
        self.nodes[i].clone()
    }

    /// A layout change, weighted the way terminals are used: mostly a resize.
    fn layout(&mut self, node: String) -> Op {
        let roll = self.rng.below(100);
        let (field, value) = match roll {
            0..=34 => (0, Val::Int(self.rng.range(60, 240))),
            35..=69 => (1, Val::Int(self.rng.range(20, 80))),
            70..=81 => (5, Val::Int(self.rng.range(8, 24))),
            82..=91 => (2, Val::Bool(self.rng.below(2) == 0)),
            92..=95 => (6, Val::Str(self.rng.word(4, 24))),
            96..=97 => (3, Val::Bool(self.rng.below(2) == 0)),
            _ => (4, Val::Bool(self.rng.below(2) == 0)),
        };
        debug_assert!(field < LAYOUT_FIELDS.len());
        Op::SetLayout { node, field, value }
    }

    /// One realistic edit.
    pub fn next_op(&mut self) -> Op {
        let roll = self.rng.below(1000);
        if self.nodes.is_empty() || self.regions.is_empty() || self.projects.is_empty() {
            return match (self.projects.is_empty(), self.regions.is_empty()) {
                (true, _) => self.new_project(),
                (_, true) => self.new_region(),
                _ => self.place_new(),
            };
        }
        let node = self.pick_node();
        match roll {
            // A drag inside the same workspace: a new x, y (and the same r, which the caller
            // does not know here; a drag rewrites the whole place value anyway).
            0..=549 => {
                let r = {
                    let i = self.pick(self.regions.len() / 4 + 1);
                    self.regions.get(i).cloned()
                };
                Op::Place { node, r, x: self.rng.range(0, 2000), y: self.rng.range(0, 1500) }
            }
            // A move to another workspace, or to the Inbox.
            550..=669 => {
                let r = if self.rng.below(10) == 0 {
                    None
                } else {
                    {
                        let i = self.pick(self.regions.len());
                        self.regions.get(i).cloned()
                    }
                };
                Op::Place { node, r, x: self.rng.range(0, 2000), y: self.rng.range(0, 1500) }
            }
            // A resize or a layout setting.
            670..=819 => self.layout(node),
            // A workspace moved, resized, renamed or recolored.
            820..=889 => {
                let id = {
                    let i = self.pick(self.regions.len());
                    self.regions[i].clone()
                };
                match self.rng.below(4) {
                    0 => Op::SetRegion { id, field: RegionField::Name, value: Val::Str(self.rng.word(3, 20)) },
                    1 => Op::SetRegion { id, field: RegionField::Color, value: Val::Str(format!("#{}", self.rng.hex(6))) },
                    _ => Op::SetRegion {
                        id,
                        field: RegionField::Rect,
                        value: Val::Rect([self.rng.range(-5000, 5000), self.rng.range(-5000, 5000), self.rng.range(400, 3000), self.rng.range(300, 2000)]),
                    },
                }
            }
            // A terminal that ended (proved gone) or a new one.
            890..=939 => {
                let i = self.pick(self.nodes.len());
                let node = self.nodes.swap_remove(i);
                Op::Forget { node }
            }
            940..=989 => self.place_new(),
            // A workspace made, moved to another project, or deleted.
            990..=994 => self.new_region(),
            995..=996 => {
                let id = {
                    let i = self.pick(self.regions.len());
                    self.regions[i].clone()
                };
                let p = {
                    let i = self.pick(self.projects.len());
                    self.projects[i].clone()
                };
                Op::SetRegion { id, field: RegionField::Project, value: Val::Str(p) }
            }
            997 => {
                let id = {
                    let i = self.pick(self.regions.len());
                    self.regions[i].clone()
                };
                let at = self.now();
                Op::DeleteRegion { id, at }
            }
            // A project made, renamed or deleted.
            998 => self.new_project(),
            _ => {
                let id = {
                    let i = self.pick(self.projects.len());
                    self.projects[i].clone()
                };
                if self.rng.below(3) == 0 {
                    let at = self.now();
                    Op::DeleteProject { id, at }
                } else {
                    Op::RenameProject { id, name: self.rng.word(4, 14) }
                }
            }
        }
    }
}

/// The compatibility fixture: three cores (peers 11, 22, 33) edit, partly in sync, then merge.
/// Returns the merged snapshot. The same script runs in every library release under test.
pub fn golden<R: Replica>() -> Vec<u8> {
    let mut g = Gen::new(7);
    let setup = g.setup(3, 12, 60);
    let mut a = R::new(11);
    for op in &setup {
        a.apply(op);
    }
    let base = a.save();
    let mut b = R::load(22, &base).expect("load base");
    let mut c = R::load(33, &base).expect("load base");
    let (mut ga, mut gb, mut gc) = (g.fork(1), g.fork(2), g.fork(3));
    for i in 0..600 {
        a.apply(&ga.next_op());
        b.apply(&gb.next_op());
        if i % 3 == 0 {
            c.apply(&gc.next_op());
        }
        if i % 100 == 99 {
            let d = b.delta_since(&a.version()).expect("delta");
            a.import(&d).expect("import");
        }
    }
    let d = c.save();
    a.import(&d).expect("import c");
    let d = b.save();
    a.import(&d).expect("import b");
    a.save()
}

/// What a newer copy adds to the fixture before it goes back to an older release.
pub fn golden_more<R: Replica>(r: &mut R) {
    let mut g = Gen::new(99).fork(5);
    g.projects.push("p-golden".into());
    for _ in 0..200 {
        r.apply(&g.next_op());
    }
    r.apply(&Op::RenameProject { id: "p-golden".into(), name: "renamed by a newer release".into() });
}

/// A terminal id as herdr-core writes them (`t3b`).
fn b36(mut n: u64) -> String {
    let mut s = Vec::new();
    loop {
        s.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    s.iter().rev().collect()
}
