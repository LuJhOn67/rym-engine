//! A small app on the engine, with nothing of the player: a glass panel over some shapes and
//! words (which it bends), with a button, a text field and rain.
//!
//! `cargo run -p rym-engine --example glass`
//! اختبار ويلاند: `env -u DISPLAY cargo run -p rym-engine --example glass -- --wayland-smoke`

use rym_engine::cosmic_text::FontSystem;
use rym_engine::glass::{self, Glass};
use rym_engine::{drops, gpu, ui, wgpu};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

struct App {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    glass: Glass,
    ui: ui::Ui,
    fonts: FontSystem,
    drops: drops::Drops,
    mouse: [f32; 2],
    modifiers: ModifiersState,
    name: String,
    presses: u32,
    rain: bool,
    last: Instant,
}

impl App {
    fn new(el: &ActiveEventLoop) -> App {
        let window = Arc::new(el.create_window(Window::default_attributes().with_title("RyM Engine · glass").with_inner_size(winit::dpi::LogicalSize::new(900.0, 600.0))).unwrap());
        let size = window.inner_size();
        let gpu::Opened { surface, device, queue, config, .. } = gpu::open(window.clone(), size.width, size.height);
        surface.configure(&device, &config);
        // This app has no pictures of its own: the background's colour comes from `tint`.
        let blank = || glass::texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let glass = Glass::new(&device, &queue, config.format, [config.width, config.height], [blank(), blank(), blank(), blank()]);
        let ui = ui::Ui::new(&device, config.format, &glass.views[2]);
        App {
            window,
            surface,
            device,
            queue,
            config,
            glass,
            ui,
            fonts: FontSystem::new(),
            drops: Default::default(),
            mouse: [-9999.0; 2],
            modifiers: Default::default(),
            name: String::new(),
            presses: 0,
            rain: false,
            last: Instant::now(),
        }
    }

    fn draw(&mut self) -> bool {
        let dt = self.last.elapsed().as_secs_f32().min(1.0 / 30.0);
        self.last = Instant::now();
        let k = self.window.scale_factor() as f32;
        let (sw, sh) = (self.config.width as f32, self.config.height as f32);
        let panel = [(sw - 520.0 * k) / 2.0, (sh - 300.0 * k) / 2.0, 520.0 * k, 300.0 * k];

        let (ui, fonts) = (&mut self.ui, &mut self.fonts);
        ui.begin(k);
        // Behind the glass, so it bends them.
        ui.layer = ui::CONTENT;
        for (x, y, r, color) in [(0.22, 0.30, 90.0, [0.95, 0.35, 0.45, 1.0]), (0.74, 0.68, 120.0, [0.25, 0.75, 0.95, 1.0]), (0.66, 0.24, 60.0, [0.98, 0.80, 0.30, 1.0])] {
            ui.rect([sw * x - r * k, sh * y - r * k, 2.0 * r * k, 2.0 * r * k], r * k, color);
        }
        ui.text(fonts, "زجاج سائل · liquid glass · زجاج سائل · liquid glass", 24.0 * k, sh * 0.5, 34.0, [1.0, 1.0, 1.0, 0.8], f32::MAX);
        // On the glass.
        ui.layer = ui::OVER;
        let [x, y, w, _] = panel;
        ui.text(fonts, "محرك ريم", x + 40.0 * k, y + 34.0 * k, 28.0, [1.0; 4], f32::MAX);
        ui.field(fonts, 1, [x + 40.0 * k, y + 100.0 * k, w - 80.0 * k, 46.0 * k], &mut self.name, "اكتب اسمك…");
        let hello = if self.name.is_empty() { format!("ضغطات: {}", self.presses) } else { format!("هلو {} · ضغطات: {}", self.name, self.presses) };
        ui.text(fonts, &hello, x + 40.0 * k, y + 168.0 * k, 18.0, [1.0, 1.0, 1.0, 0.85], w - 80.0 * k);
        if ui.button(fonts, [x + 40.0 * k, y + 220.0 * k, 160.0 * k, 46.0 * k], if self.rain { "وقّف المطر" } else { "مطر" }) {
            self.rain = !self.rain;
            self.presses += 1;
            self.window.request_redraw();
        }
        ui.consumed();

        if self.rain {
            let mut shapes: Vec<drops::Shape> = vec![(panel, 36.0 * k)];
            shapes.extend(ui.obstacles.iter().filter(|(r, _)| r[2] * r[3] < sw * sh * 0.6));
            self.drops.update(dt, 30.0, [sw, sh], k, &shapes, self.mouse);
        } else {
            self.drops = Default::default();
        }

        let mut u = glass::Uniforms { screen: [sw, sh], mouse: self.mouse, bend: 34.0 * k, band: 34.0 * k, merge: 40.0 * k, k, tint: glass::rgb([70, 90, 200]), cap: [0.0, 0.0, 0.0, glass::flags(self.config.format.is_srgb(), true, false)], ..Default::default() };
        u.rect[0] = panel;
        u.info[0] = [36.0 * k, 0.0, 0.0, 0.0];
        self.glass.write(&self.queue, &u, &self.drops.instances(k));
        // The glass and its shadow, gone 110 px out.
        let areas = glass::Areas { glass0: [panel[0] - 120.0, panel[1] - 120.0, panel[0] + panel[2] + 120.0, panel[1] + panel[3] + 120.0], ..Default::default() };

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                self.window.request_redraw();
                return false;
            }
            // Minimized or busy: Windows asks again when it shows.
            _ => return false,
        };
        let view = frame.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        self.glass.behind(&self.device, &self.queue, &mut enc, &mut self.ui, &areas);
        self.glass.onto(&self.device, &self.queue, &mut enc, &mut self.ui, &areas, &view);
        self.ui.end();
        self.queue.submit([enc.finish()]);
        self.queue.present(frame);
        true
    }

    fn key(&mut self, key: &winit::event::KeyEvent) {
        let ctrl = self.modifiers.control_key();
        let ui = &mut self.ui;
        ui.shift_key = self.modifiers.shift_key();
        match &key.logical_key {
            Key::Named(NamedKey::Backspace) => ui.backspace = true,
            Key::Named(NamedKey::Delete) => ui.delete = true,
            Key::Named(NamedKey::Enter) => ui.enter = true,
            Key::Named(NamedKey::ArrowLeft) => ui.key_left = true,
            Key::Named(NamedKey::ArrowRight) => ui.key_right = true,
            Key::Named(NamedKey::Home) => ui.key_home = true,
            Key::Named(NamedKey::End) => ui.key_end = true,
            Key::Character(c) if ctrl => match c.to_ascii_lowercase().as_str() {
                "a" => ui.select_all = true,
                "c" => ui.copy = true,
                "x" => ui.cut = true,
                "v" => ui.paste = true,
                _ => {}
            },
            _ => {
                if let Some(t) = key.text.as_ref().filter(|t| !ctrl && !t.chars().any(char::is_control)) {
                    ui.typed.push_str(t);
                }
            }
        }
    }
}

struct Example {
    app: Option<App>,
    wayland_smoke: bool,
    presented: bool,
}

impl ApplicationHandler for Example {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.app.is_none() {
            let app = App::new(el);
            if self.wayland_smoke {
                assert!(matches!(app.window.window_handle().unwrap().as_raw(), RawWindowHandle::Wayland(_)));
                app.window.request_redraw();
            }
            self.app = Some(app);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(app) = &mut self.app else { return };
        match event {
            WindowEvent::CloseRequested => return el.exit(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                (app.config.width, app.config.height) = (size.width, size.height);
                app.surface.configure(&app.device, &app.config);
                app.glass.fit(&app.device, size.width, size.height);
            }
            WindowEvent::CursorMoved { position, .. } => {
                app.mouse = [position.x as f32, position.y as f32];
                app.ui.mouse = app.mouse;
            }
            WindowEvent::CursorLeft { .. } => {
                app.mouse = [-9999.0; 2];
                app.ui.mouse = app.mouse;
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let down = state == ElementState::Pressed;
                app.ui.down = down;
                if down {
                    app.ui.pressed = true;
                } else {
                    app.ui.released = true;
                }
            }
            WindowEvent::ModifiersChanged(m) => app.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => app.key(&event),
            WindowEvent::RedrawRequested => {
                if app.draw() && self.wayland_smoke {
                    self.presented = true;
                    el.exit();
                }
                return;
            }
            _ => {}
        }
        app.window.request_redraw();
    }

    // Only rain moves by itself: 60 frames a second while it falls, nothing otherwise.
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(app) = &mut self.app else { return };
        if !app.rain {
            return el.set_control_flow(ControlFlow::Wait);
        }
        let next = app.last + Duration::from_millis(16);
        if Instant::now() >= next {
            app.window.request_redraw();
            el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16)));
        } else {
            el.set_control_flow(ControlFlow::WaitUntil(next));
        }
    }
}

fn main() {
    let wayland_smoke = std::env::args_os().any(|arg| arg == "--wayland-smoke");
    let mut example = Example { app: None, wayland_smoke, presented: false };
    EventLoop::new().unwrap().run_app(&mut example).unwrap();
    if wayland_smoke {
        assert!(example.presented);
    }
}
