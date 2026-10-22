mod camera;
mod canvas;
mod terminal;

use gpui::{App, Bounds, Focusable, WindowBounds, WindowOptions, prelude::*, px, size};

use canvas::CanvasView;

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let view = cx.new(CanvasView::new);
                    window.focus(&view.focus_handle(cx), cx);
                    view
                },
            )
            .unwrap();
        cx.activate(true);

        #[cfg(feature = "screenshot")]
        if let Ok(dir) = std::env::var("BG_SHOT_DIR") {
            screenshot::run_demo(window, dir.into(), cx);
        }
        let _ = window;
    });
}

#[cfg(feature = "screenshot")]
mod screenshot {
    use std::{path::PathBuf, time::Duration};

    use gpui::{App, WindowHandle, size};

    use crate::canvas::CanvasView;

    pub fn run_demo(window: WindowHandle<CanvasView>, dir: PathBuf, cx: &mut App) {
        std::fs::create_dir_all(&dir).unwrap();
        cx.spawn(async move |cx| {
            let executor = cx.background_executor().clone();
            let shots = [(2500, "01-initial"), (1200, "02-typed-moved-zoomed-out"), (600, "03-recalled-f1"), (600, "04-zoomed-in")];
            for (step, (delay, name)) in shots.into_iter().enumerate() {
                if step > 0 {
                    window
                        .update(cx, |view, window, cx| {
                            let vp = window.viewport_size();
                            view.demo_step(step, size(vp.width.into(), vp.height.into()), cx)
                        })
                        .unwrap();
                }
                executor.timer(Duration::from_millis(delay)).await;
                window
                    .update(cx, |_, window, _| {
                        let img = window.render_to_image().expect("render_to_image");
                        let path = dir.join(format!("{name}.png"));
                        img.save(&path).unwrap();
                        eprintln!("saved {}", path.display());
                    })
                    .unwrap();
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}
