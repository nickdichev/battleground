//! Screenshot scenes: the dashboard. Widgets saved per canvas, the HUD,
//! sources off and on, the menus that add widgets, the next start
//! (`widgets2`) and Settings' rows from `config.kdl` (`prefs`) are tests
//! now (`tests/dashboard.rs`). What stays needs herdr-core: a machine's
//! menu offers terminals and agents only when connected.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_dashboard(&mut self, scene: &str, step: usize, _viewport: Size<f32>, _cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // BG_SHOT_SCENE=widgets: this computer's menu in the sidebar:
            // New terminal here, Start agent here….
            ("widgets", 0) => {
                self.size_fleet_nodes();
                self.fleet_shot_camera(0.55, None);
                Some(("inbox", 1200))
            }
            ("widgets", 1) => {
                self.toggle_side_menu(sidemenu::SideItem::Machine(battleground_hcclient::Machine::Local), point(panels::SIDEBAR_W + 4., 120.), None);
                Some(("machine-menu", 800))
            }
            _ => None,
        }
    }
}
