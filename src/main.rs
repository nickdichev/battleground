mod camera;
mod canvas;
#[cfg(any(test, feature = "screenshot"))]
mod isolation;
mod kitty;
mod pty;
mod remote;
mod settings;
mod terminal;
mod theme;
mod ui;

use gpui::{App, Bounds, Focusable, KeyBinding, WindowBounds, WindowOptions, actions, prelude::*, px, size};

actions!(battleground, [Quit]);

use canvas::CanvasView;

fn main() {
    // Every panic is logged; one on a background thread is told in the
    // app's note box (`canvas/panics.rs`) and the app keeps running.
    battleground_config::panics::install("app");
    // Screenshots run a named scene (or the stress test): refuse before
    // anything starts rather than open a window that does nothing.
    #[cfg(feature = "screenshot")]
    if std::env::var_os("BG_SHOT_DIR").is_some() && std::env::var_os("BG_SHOT_SCENE").is_none() && std::env::var_os("BG_STRESS").is_none() {
        eprintln!("BG_SHOT_DIR is set but BG_SHOT_SCENE is not: name a scene (the arms of `scene_step` in src/canvas.rs), or set BG_STRESS=N");
        std::process::exit(2);
    }
    // A scene (or the stress run) works on the core it reaches: refuse one
    // that isn't isolated, before anything connects (src/isolation.rs).
    #[cfg(feature = "screenshot")]
    if std::env::var_os("BG_SHOT_DIR").is_some()
        && let Err(why) = isolation::check(|k| std::env::var_os(k), &isolation::temp_dirs())
    {
        eprintln!(
            "refusing to run a screenshot scene: {why}. Scenes create and delete real projects and terminals, so they run only against a core of their own: use `just shot <scene>`, or the isolation block in AGENTS.md"
        );
        std::process::exit(2);
    }
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
        // open_window is async in gpui 0.3: the handle arrives when the task resolves.
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // gpui 0.3 caps an inactive window at 30 fps by default. A canvas full of
                // busy terminals must stay at the display rate while another app has focus.
                // low_power_frame_interval stays at gpui's default (30 fps in Low Power Mode).
                inactive_frame_interval: None,
                // Screenshots: a pop-up window, which tiling window managers
                // leave at its size (the shots are 1200 × 800).
                #[cfg(feature = "screenshot")]
                kind: if std::env::var_os("BG_SHOT_DIR").is_some() { gpui::WindowKind::PopUp } else { gpui::WindowKind::Normal },
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(CanvasView::new);
                window.focus(&view.focus_handle(cx), cx);
                // The close button waits for the last writes, like ⌘Q.
                let v = view.downgrade();
                window.on_window_should_close(cx, move |_, cx| v.update(cx, |v, cx| v.request_quit(cx)).unwrap_or(true));
                view
            },
        );
        cx.activate(true);

        // Cmd-Q quits once the last writes are saved (again: at once);
        // closing the window quits too.
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.spawn(async move |cx| {
            let window = opening.await.unwrap();
            cx.update(|cx| {
                cx.on_action(move |_: &Quit, cx| {
                    if window.update(cx, |v, _, cx| v.request_quit(cx)).unwrap_or(true) {
                        cx.quit();
                    }
                });
                #[cfg(feature = "screenshot")]
                if let Ok(dir) = std::env::var("BG_SHOT_DIR") {
                    if let Ok(scene) = std::env::var("BG_SHOT_SCENE") {
                        screenshot::run_scene(window, dir.into(), scene, cx);
                    } else if std::env::var("BG_STRESS").is_ok() {
                        screenshot::run_stress(window, dir.into(), cx);
                    }
                }
                let _ = (window, cx);
            })
        })
        .detach();
    });
}

#[cfg(feature = "screenshot")]
mod screenshot {
    use std::{path::PathBuf, time::Duration};

    use gpui::{App, AppContext, ExternalPaths, FileDropEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, WindowHandle, point, px, size};

    use crate::canvas::CanvasView;

    /// BG_SHOT_SCENE=name: let the canvas settle, then run the scene's steps
    /// (`CanvasView::scene_step`), saving a frame after each. Steps run until
    /// `scene_step` returns None.
    pub fn run_scene(window: WindowHandle<CanvasView>, dir: PathBuf, scene: String, cx: &mut App) {
        std::fs::create_dir_all(&dir).unwrap();
        cx.spawn(async move |cx| {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(2500)).await;
            for step in 0.. {
                let shot = window
                    .update(cx, |view, window, cx| {
                        let vp = window.viewport_size();
                        view.scene_step(&scene, step, size(vp.width.into(), vp.height.into()), cx)
                    })
                    .unwrap();
                // A drag the scene asked for: down, a few moves, up.
                if let Ok(Some((from, to))) = window.update(cx, |v, _, _| v.scene_drag.take()) {
                    let at = |t: f32| point(px(from.x + (to.x - from.x) * t), px(from.y + (to.y - from.y) * t));
                    let mut events = vec![PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: at(0.),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    })];
                    events.extend((1..=8).map(|i| {
                        PlatformInput::MouseMove(MouseMoveEvent { position: at(i as f32 / 8.), pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() })
                    }));
                    events.push(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: at(1.), modifiers: Modifiers::default(), click_count: 1 }));
                    for e in events {
                        let _ = cx.update_window(window.into(), |_, window, cx| {
                            window.dispatch_event(e, cx);
                            window.draw(cx).clear(cx);
                        });
                        executor.timer(Duration::from_millis(30)).await;
                    }
                }
                // Files the scene asked to be dropped: as a drag from Finder arrives.
                if let Ok(Some((at, paths))) = window.update(cx, |v, _, _| v.scene_drop.take()) {
                    let position = point(px(at.x), px(at.y));
                    let events = [
                        FileDropEvent::Entered { position, paths: ExternalPaths(paths.into_iter().collect()) },
                        FileDropEvent::Pending { position },
                        FileDropEvent::Submit { position },
                    ];
                    for e in events {
                        let _ = cx.update_window(window.into(), |_, window, cx| {
                            window.dispatch_event(PlatformInput::FileDrop(e), cx);
                            window.draw(cx).clear(cx);
                        });
                        executor.timer(Duration::from_millis(30)).await;
                    }
                }
                let Some((name, wait_ms)) = shot else {
                    // Quit as ⌘Q does: after the last writes.
                    let _ = window.update(cx, |v, _, cx| {
                        if v.request_quit(cx) {
                            cx.quit();
                        }
                    });
                    return;
                };
                executor.timer(Duration::from_millis(wait_ms)).await;
                // Draw now: with the display asleep no frame comes by itself.
                let _ = cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx));
                window
                    .update(cx, |view, window, _| {
                        let img = window.render_to_image().expect("render_to_image");
                        let path = dir.join(format!("{scene}-{step}-{name}.png"));
                        img.save(&path).unwrap();
                        eprintln!("saved {} ({})", path.display(), view.status_line());
                    })
                    .unwrap();
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// BG_STRESS=N: measure frame timing with N busy terminals at a few camera positions.
    pub fn run_stress(window: WindowHandle<CanvasView>, dir: PathBuf, cx: &mut App) {
        std::fs::create_dir_all(&dir).unwrap();
        cx.spawn(async move |cx| {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(2500)).await;
            for (name, fit, pos, zoom) in [
                ("stress-fit-all", true, gpui::point(0., 0.), 1.0),
                ("stress-zoom-1x", false, gpui::point(1150., -20.), 1.0),
                ("stress-zoom-0.5x", false, gpui::point(1150., -20.), 0.5),
                // Every busy terminal off screen: what hidden output costs.
                ("stress-away", false, gpui::point(-6000., -6000.), 1.0),
            ] {
                window
                    .update(cx, |view, window, cx| {
                        let vp = window.viewport_size();
                        if fit {
                            view.demo_fit_all(size(vp.width.into(), vp.height.into()));
                        } else {
                            view.demo_set_camera(pos, zoom);
                        }
                        view.frame_stats.reset();
                        cx.notify();
                    })
                    .unwrap();
                if std::env::var_os("BG_FORCE_DRAW").is_some() {
                    // No frames come by themselves (display asleep or session
                    // locked): draw every 16 ms, to measure what a frame costs.
                    let end = std::time::Instant::now() + Duration::from_secs(5);
                    while std::time::Instant::now() < end {
                        let _ = cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx));
                        executor.timer(Duration::from_millis(16)).await;
                    }
                } else {
                    executor.timer(Duration::from_secs(5)).await;
                }
                window
                    .update(cx, |view, window, _| {
                        let active = window.is_window_active();
                        eprintln!("{name}: {}", view.frame_stats.summary(5.0, active));
                        let img = window.render_to_image().expect("render_to_image");
                        img.save(dir.join(format!("{name}.png"))).unwrap();
                    })
                    .unwrap();
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}
