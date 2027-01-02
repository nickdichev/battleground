//! A stand-in for one core's `bg-sync` document: bytes with a version, written only by
//! compare-and-swap (herdr-core's `doc.set` at the version read), and the two things the plan
//! builds on it: the write loop and the relay.

use super::{Op, Replica};

/// One core's `bg-sync`.
#[derive(Clone, Debug)]
pub struct Core {
    /// The core's id, used as the library's peer id for every edit made on this core.
    pub peer: u64,
    pub version: u64,
    pub snap: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub struct Conflict;

impl Core {
    pub fn new<R: Replica>(peer: u64) -> Self {
        Core { peer, version: 1, snap: R::new(peer).save() }
    }
    pub fn read(&self) -> (u64, Vec<u8>) {
        (self.version, self.snap.clone())
    }
    /// `doc.set` at `at`: succeeds only if nobody wrote since.
    pub fn cas(&mut self, at: u64, snap: Vec<u8>) -> Result<u64, Conflict> {
        if at != self.version {
            return Err(Conflict);
        }
        self.version += 1;
        self.snap = snap;
        Ok(self.version)
    }
}

/// One attempt of the write loop: read, load as the core's peer, apply, save. The caller
/// does the compare-and-swap, so a test can interleave two writers.
pub fn prepare<R: Replica>(core: &Core, op: &Op) -> Result<(u64, Vec<u8>), String> {
    let (at, snap) = core.read();
    let mut r = R::load(core.peer, &snap)?;
    r.apply(op);
    Ok((at, r.save()))
}

/// Today's write loop with the new middle: retry from a fresh read on a conflict.
pub fn write<R: Replica>(core: &mut Core, op: &Op) -> Result<u64, String> {
    for _ in 0..100 {
        let (at, snap) = prepare::<R>(core, op)?;
        if let Ok(v) = core.cas(at, snap) {
            return Ok(v);
        }
    }
    Err("too many conflicts".into())
}

/// What the relay did.
#[derive(Debug, PartialEq, Default)]
pub struct Relayed {
    pub wrote_a: bool,
    pub wrote_b: bool,
}

/// The app's relay between two cores: load both copies into one document and write the
/// merged snapshot back to each side that lacked something, each at the version it read.
/// Makes no edits of its own. Refuses (an error, nothing written) when the two copies hold
/// different content under the same operation ids: a peer-id collision.
pub fn relay<R: Replica>(a: &mut Core, b: &mut Core) -> Result<Relayed, String> {
    if a.peer == b.peer {
        return Err(format!("peer id collision: two cores both use {}", a.peer));
    }
    let (va, sa) = a.read();
    let (vb, sb) = b.read();
    let merged = merge_checked::<R>(a.peer, &sa, &sb)?;
    let mut out = Relayed::default();
    let ra = R::load(a.peer, &sa)?;
    let rb = R::load(b.peer, &sb)?;
    let m = R::load(a.peer, &merged)?;
    if ra.clocks() != m.clocks() {
        out.wrote_a = a.cas(va, merged.clone()).is_ok();
    }
    if rb.clocks() != m.clocks() {
        out.wrote_b = b.cas(vb, merged).is_ok();
    }
    Ok(out)
}

/// Merge two snapshots both ways; if the results differ, the copies hold different operations
/// under the same ids (a peer-id collision), which a library resolves by silently keeping one.
pub fn merge_checked<R: Replica>(peer: u64, x: &[u8], y: &[u8]) -> Result<Vec<u8>, String> {
    let mut xy = R::load(peer, x)?;
    xy.import(y)?;
    let mut yx = R::load(peer, y)?;
    yx.import(x)?;
    if xy.view() != yx.view() || xy.clocks() != yx.clocks() {
        return Err("collision: the two copies hold different operations under the same ids".into());
    }
    Ok(xy.save())
}
