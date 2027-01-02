//! Screenshot scenes: what text looks like: glyphs (color schemes and text sizes are harness tests).

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_looks(&mut self, scene: &str, step: usize, _viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // BG_SHOT_SCENE=glyphs: a terminal printing Nerd Font icons,
            // powerline separators, emoji and CJK over a column ruler.
            ("glyphs", 0) => {
                let text = concat!(
                    "0123456789012345678901234567890123456789\n",
                    "\u{f115}\u{e0b0}\u{e0b2}\u{e725}\u{e7a8}\u{f179}\u{f00c}\u{f07b}\u{f1d3}\u{e5ff}|<- 10 icons\n",
                    "\u{f115} src   \u{e7a8} main.rs   \u{f07b} docs   \u{e60b} package.json\n",
                    "\x1b[30;44m \u{f115} ~/battleground \x1b[34;42m\u{e0b0}\x1b[30m \u{e725} main \x1b[0;32m\u{e0b0}\x1b[0m $\n",
                    "emoji \u{1f980}\u{1f980}| CJK \u{6f22}\u{5b57}| box \u{2500}\u{2502}\u{256d}\u{256e}| end\n",
                );
                let argv = vec!["/bin/sh".into(), "-c".into(), format!("printf '%s' '{text}'; exec cat")];
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                let spec = battleground_hcclient::Spec { machine: battleground_hcclient::Machine::Local, argv, ..Default::default() };
                self.create(Some(point(c.x - 300., c.y - 200.)), spec, cx);
                Some(("created", 2500))
            }
            ("glyphs", 1) => {
                self.show_sidebar = false;
                let n = self.nodes.iter().rev().find(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                self.camera = Camera { pos: point(n.pos.x - 20., n.pos.y - 20.), zoom: 1.6 };
                Some(("closeup", 600))
            }
            _ => None,
        }
    }
}
