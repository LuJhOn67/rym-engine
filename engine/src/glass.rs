//! The glass (`glass.wgsl`): the numbers it reads, its textures, its passes and the drops over
//! them. The app owns the window and the surface, and draws its widgets with [`crate::ui::Ui`].
//!
//! A frame: [`Glass::write`], then [`Glass::behind`], then [`Glass::onto`] the surface's picture,
//! then [`crate::ui::Ui::end`].

use crate::{drops, ui};

/// How many glass shapes the shader reads. The last one is the context menu's pane.
pub const SHAPES: usize = 8;

/// The numbers `glass.wgsl` reads every frame, in its order (`struct U`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Uniforms {
    /// The window, in pixels.
    pub screen: [f32; 2],
    /// The background picture, in pixels.
    pub bg: [f32; 2],
    pub mouse: [f32; 2],
    /// Blur radius, in pixels.
    pub blur: f32,
    /// How far the edge pulls in what's behind, in pixels.
    pub bend: f32,
    /// Dispersion: red and blue bend this much more and less.
    pub disp: f32,
    /// Width of the curved edge, in pixels.
    pub band: f32,
    /// Liquid glass: the bass that moves the background's light, 0 (off) to 1.
    /// Expressive: the window's colour, see [`rgb`].
    pub surface: f32,
    /// How far apart two shapes start to flow together, in pixels. Above 0.
    pub merge: f32,
    /// 0 to 1: moves the background's glows, and the line on the song bar.
    pub progress: f32,
    /// The window's scale (physical pixels per logical one).
    pub k: f32,
    /// 0 liquid glass, 1 frosted, 2 solid, 3 solid in the tint, 4 expressive; +10 for a see-through window.
    pub style: f32,
    /// The app's colour, see [`rgb`].
    pub tint: f32,
    /// The screen behind the window: the window's corner in the monitor's pixels (x, y),
    /// 1 when a picture is in (see `capture`), and [`flags`].
    pub cap: [f32; 4],
    /// x, y, width, height in pixels.
    pub rect: [[f32; 4]; SHAPES],
    /// Corner radius, layer (0 or 1; 2 the menu; -1 unused), icon (0 none, 1 back, 2 play,
    /// 3 pause, 4 next), glow (0 to 1).
    pub info: [[f32; 4]; SHAPES],
    /// A colour theme's extras: the pane's colour and the line's (see [`rgb`]), how far its
    /// pattern has fallen (logical pixels), and [`FLAT`], [`HARD_SHADOW`], [`VIGNETTE`], [`HEARTBEAT`].
    pub deco: [f32; 4],
}

/// In `Uniforms::deco[3]`: panes are solid with an edge in the line colour, not glass.
pub const FLAT: f32 = 1.0;
/// Their shadow is a second pane in the line colour, down and to the right, unsoftened.
pub const HARD_SHADOW: f32 = 2.0;
/// The themed background's edges darken.
pub const VIGNETTE: f32 = 4.0;
/// A glow of the line colour in the middle, `Uniforms::surface` strong.
pub const HEARTBEAT: f32 = 8.0;
/// The themed background is NieR's: a fine grid and a sight, drawn in the line colour.
pub const HUD: f32 = 16.0;

/// Liquid glass, no shapes: set what the app needs over this.
impl Default for Uniforms {
    fn default() -> Self {
        Uniforms {
            screen: [1.0; 2],
            bg: [1.0; 2],
            mouse: [-9999.0; 2],
            blur: 6.0,
            bend: 34.0,
            disp: 0.08,
            band: 34.0,
            surface: 0.0,
            merge: 40.0,
            progress: 0.0,
            k: 1.0,
            style: 0.0,
            tint: 0.0,
            cap: [0.0; 4],
            rect: [[0.0; 4]; SHAPES],
            info: [[0.0, -1.0, 0.0, 0.0]; SHAPES],
            deco: [0.0; 4],
        }
    }
}

/// A colour as the shader takes it in one number.
pub fn rgb([r, g, b]: [u8; 3]) -> f32 {
    u32::from_be_bytes([0, r, g, b]) as f32
}

/// Added to [`flags`]: the window has edges of its own, a bevel like the capsules'.
pub const EDGES: f32 = 8.0;

/// Added to [`flags`]: the background is a chosen theme's, sent in `Uniforms::tint`.
pub const THEMED: f32 = 16.0;
/// The compositor draws the desktop behind this surface.
pub const COMPOSITOR_DESKTOP: f32 = 32.0;
/// Hyprland's glass compositor is active for this window.
pub const HYPRLAND_GLASS: f32 = 64.0;

/// `Uniforms::cap[3]`: 1 = sRGB surface, 2 = no colour in the background, 4 = light background
/// (and [`EDGES`]).
pub fn flags(srgb: bool, colour: bool, light: bool) -> f32 {
    ((srgb as u32) | (!colour as u32) << 1 | (light as u32) << 2) as f32
}

fn uses_hypr_clear(u: &Uniforms) -> bool {
    let flags = (u.cap[3] + 0.5) as u32;
    u.style >= 9.5 && u.style < 10.5 && u.cap[2] <= 0.5
        && flags & (32 | 64 | 4) == (32 | 64) && ((u.deco[3] + 0.5) as u32 & 1) == 0
}

/// Where each pass may change a pixel this frame: x0, y0, x1, y1 in pixels, all zero for not drawn.
#[derive(Default, Clone, Copy, PartialEq)]
pub struct Areas {
    /// The first layer of glass, with its shadow (gone 110 px out).
    pub glass0: [f32; 4],
    /// The song on a player bar (shape 1), under the second layer.
    pub bar: [f32; 4],
    /// The second layer of glass, with its shadow.
    pub glass1: [f32; 4],
    /// The text on a panel (shape 0).
    pub text: [f32; 4],
}

#[derive(Clone, Copy, PartialEq)]
struct Layers {
    u: Uniforms,
    areas: Areas,
    offscreen: bool,
    capture: usize,
}

impl Layers {
    // Only song glow and aurora use progress in fs_scene. The bar keeps the real value.
    fn scene(self) -> Uniforms {
        let mut u = self.u;
        u.mouse = [0.; 2];
        u.rect = [[0.; 4]; SHAPES];
        u.info = [[0.; 4]; SHAPES];
        let flags = u.cap[3] as u32;
        if (u.style >= 9.5 && u.cap[2] > 0.5) || u.style == 4.0 || flags & 6 != 0 || (u.style == 0.0 && flags & 16 != 0) {
            u.progress = 0.;
        }
        u
    }

    fn reuse(self, old: Option<Self>, unchanged: bool) -> (bool, bool) {
        let Some(old) = old.filter(|o| unchanged && o.capture == self.capture) else { return (false, false) };
        // Offscreen composition overwrites target 0 with the finished frame.
        (!old.offscreen && old.scene() == self.scene(), old == self)
    }
}

/// The glass's textures and pipelines on one device.
pub struct Glass {
    current: Uniforms,
    cached: Option<Layers>,
    /// 0 the background, 1 the panel's text, 2 the cover (for [`ui::Ui::new`]), 3 a 1x1
    /// stand-in, 4 the song bar's text. Write into their textures; don't replace them.
    pub views: [wgpu::TextureView; 6],
    /// The screen behind the window, one texture per place of the capture ring (see `capture`).
    pub desk_tex: Vec<wgpu::Texture>,
    pub desk_idx: Option<usize>,
    format: wgpu::TextureFormat,
    uniforms: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    // What each pass reads as "under": nothing, the scene, the scene with the first glass layer.
    binds: [wgpu::BindGroup; 3],
    // The scene, and the scene with the first glass layer; their size (at least the window's).
    targets: [wgpu::TextureView; 2],
    room: [u32; 2],
    scene: wgpu::RenderPipeline,
    copy: wgpu::RenderPipeline,
    glass: wgpu::RenderPipeline,
    glass_hypr: wgpu::RenderPipeline,
    text: wgpu::RenderPipeline,
    bar: wgpu::RenderPipeline,
    /// The visible drops: one quad each.
    bead: wgpu::RenderPipeline,
    bead_buf: wgpu::Buffer,
    /// The context menu's pane of glass, and the first half of its blur.
    menu: wgpu::RenderPipeline,
    menu_blur: wgpu::RenderPipeline,
    desk_view: wgpu::TextureView,
    desk_dummy: wgpu::TextureView,
    // This frame, from `write`: the window, the drops, the menu's pane and how far its blur reads.
    screen: [f32; 2],
    drop_count: u32,
    menu_rect: Option<[f32; 4]>,
    reach: f32,
}

impl Glass {
    /// For a surface of `format` and `size` pixels. The pictures: the background, the panel's
    /// text, the cover and the song bar's text (a 1x1 [`texture`] for what the app doesn't have).
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, size: [u32; 2], [background, text, cover, bar_text]: [wgpu::TextureView; 4]) -> Glass {
        let stand_in = texture(device, queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let views = [background, text, cover, stand_in.clone(), bar_text, stand_in];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::MirrorRepeat,
            address_mode_v: wgpu::AddressMode::MirrorRepeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: size_of::<Uniforms>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let layout = glass_layout(device);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(include_str!("glass.wgsl").into()) });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = |fs: &str, blend| screen_pipeline(device, &pl, &shader, format, fs, blend);
        let over = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let (scene, copy, glass, text) = (pipeline("fs_scene", None), pipeline("fs_copy", None), pipeline("fs_glass", over), pipeline("fs_text", over));
        let glass_hypr = pipeline("fs_glass", None);
        let bar = pipeline("fs_bar", over);
        let (menu_blur, menu) = (pipeline("fs_menu_blur", None), pipeline("fs_menu", over));
        let bead = bead_pipeline(device, &pl, &shader, format);
        let bead_buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (drops::MAX_INSTANCES * 16) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let desk_dummy = views[3].clone();
        // Until `fit` makes the in-between textures, every pass reads the stand-in.
        let first = make_bind((device, &layout, &uniforms, &sampler, &views, &desk_dummy), &views[3]);
        let mut g = Glass {
            current: Uniforms::default(),
            cached: None,
            binds: [first.clone(), first.clone(), first],
            targets: [views[3].clone(), views[3].clone()],
            room: [0, 0],
            views,
            desk_tex: Vec::new(),
            desk_idx: None,
            format,
            uniforms,
            layout,
            sampler,
            scene,
            copy,
            glass,
            glass_hypr,
            text,
            bar,
            bead,
            bead_buf,
            menu,
            menu_blur,
            desk_view: desk_dummy.clone(),
            desk_dummy,
            screen: [0.0; 2],
            drop_count: 0,
            menu_rect: None,
            reach: 0.0,
        };
        g.fit(device, size[0], size[1]);
        g
    }

    /// The window's size changed: the in-between textures are remade only when it outgrows them
    /// or shrinks well below them (in 256 px steps).
    pub fn fit(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let (w, h) = (width.max(1), height.max(1));
        let [rw, rh] = self.room;
        if w <= rw && h <= rh && w * 2 > rw && h * 2 > rh {
            return;
        }
        self.room = [w.div_ceil(256) * 256, h.div_ceil(256) * 256];
        let target = || {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d { width: self.room[0], height: self.room[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: self.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        self.targets = [target(), target()];
        self.rebind(device);
    }

    /// The theme's pattern, tiled over its background (`None`: a plain one).
    pub fn set_pattern(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, tile: Option<(u32, u32, &[u8])>) {
        let format = if self.format.is_srgb() { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
        let (w, h, px) = tile.unwrap_or((1, 1, &[0; 4]));
        self.views[5] = texture(device, queue, w, h, format, px);
        self.rebind(device);
    }

    /// The glass reads the newest picture of the screen behind the window (or a 1x1 stand-in).
    pub fn set_desk(&mut self, device: &wgpu::Device, idx: Option<usize>) {
        self.desk_idx = idx;
        self.desk_view = match idx.and_then(|i| self.desk_tex.get(i)) {
            Some(t) => t.create_view(&Default::default()),
            None => self.desk_dummy.clone(),
        };
        self.rebind(device);
    }

    fn rebind(&mut self, device: &wgpu::Device) {
        self.invalidate_layers();
        let parts = (device, &self.layout, &self.uniforms, &self.sampler, &self.views, &self.desk_view);
        self.binds = [make_bind(parts, &self.views[3]), make_bind(parts, &self.targets[0]), make_bind(parts, &self.targets[1])];
    }

    /// This frame's numbers and drops (see [`drops::Drops::instances`]).
    pub fn write(&mut self, queue: &wgpu::Queue, u: &Uniforms, drops: &[[f32; 4]]) {
        let drops = &drops[..drops.len().min(drops::MAX_INSTANCES)];
        self.current = *u;
        self.screen = u.screen;
        self.drop_count = drops.len() as u32;
        self.menu_rect = (u.info[SHAPES - 1][1] == 2.0).then(|| u.rect[SHAPES - 1]);
        self.reach = u.bend + 24.0 * u.k;
        queue.write_buffer(&self.bead_buf, 0, bytemuck::cast_slice(drops));
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(u));
    }

    /// A drop shows what is under it, and the menu's glass what is under the menu (buttons and
    /// covers included): with either, the frame is put together in the first in-between texture;
    /// without, straight onto the window.
    fn offscreen(&self) -> bool {
        self.drop_count > 0 || self.menu_rect.is_some()
    }

    fn pass(&self, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, bind: &wgpu::BindGroup, draws: &[(&wgpu::RenderPipeline, u32, [f32; 4])]) {
        let [sw, sh] = self.screen;
        let mut pass = begin(enc, target);
        pass.set_bind_group(0, bind, &[]);
        for (p, layer, [x0, y0, x1, y1]) in draws {
            let (x0, y0) = (x0.max(0.0) as u32, y0.max(0.0) as u32);
            let (x1, y1) = (x1.min(sw).ceil() as u32, y1.min(sh).ceil() as u32);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
            pass.set_pipeline(p);
            pass.draw(0..3, *layer..*layer + 1);
        }
    }

    /// The last pass over the glass: the second layer and the panel's text.
    fn front(&self, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, areas: &Areas) {
        let whole = [0.0, 0.0, self.screen[0], self.screen[1]];
        let glass = if self.hypr_clear() { &self.glass_hypr } else { &self.glass };
        self.pass(enc, target, &self.binds[2], &[(&self.copy, 0, whole), (glass, 1, areas.glass1), (&self.text, 0, areas.text)]);
    }

    fn hypr_clear(&self) -> bool {
        uses_hypr_clear(&self.current)
    }

    /// Call after in-place writes to the public background, cover or text textures.
    pub fn invalidate_layers(&mut self) {
        self.cached = None;
    }

    /// Use with one persistent Ui and submit each encoded frame in order.
    /// Capture serial distinguishes updates reusing the same desktop ring slot.
    pub fn behind_cached(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, ui: &mut ui::Ui, areas: &Areas, capture: usize) {
        let next = Layers { u: self.current, areas: *areas, offscreen: self.offscreen(), capture };
        let (scene, all) = next.reuse(self.cached, ui.layers_unchanged(next.offscreen));
        if !all {
            if !scene {
                self.scene(device, queue, enc, ui);
            }
            self.compose(device, queue, enc, ui, areas);
        }
        self.cached = Some(next);
    }

    /// The first half of a frame: the background, the app's content (which the glass bends),
    /// and the glass.
    pub fn behind(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, ui: &mut ui::Ui, areas: &Areas) {
        self.invalidate_layers();
        self.scene(device, queue, enc, ui);
        self.compose(device, queue, enc, ui, areas);
    }

    fn scene(&self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, ui: &mut ui::Ui) {
        let whole = [0.0, 0.0, self.screen[0], self.screen[1]];
        let room = [self.room[0] as f32, self.room[1] as f32];
        self.pass(enc, &self.targets[0], &self.binds[0], &[(&self.scene, 0, whole)]);
        ui.render(device, queue, enc, &self.targets[0], room, ui::CONTENT);
    }

    fn compose(&self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, ui: &mut ui::Ui, areas: &Areas) {
        let whole = [0.0, 0.0, self.screen[0], self.screen[1]];
        let room = [self.room[0] as f32, self.room[1] as f32];
        let glass = if self.hypr_clear() { &self.glass_hypr } else { &self.glass };
        self.pass(enc, &self.targets[1], &self.binds[1], &[(&self.copy, 0, whole), (glass, 0, areas.glass0), (&self.bar, 0, areas.bar)]);
        if !self.offscreen() {
            return;
        }
        self.front(enc, &self.targets[0], areas);
        ui.render(device, queue, enc, &self.targets[0], room, ui::OVER);
        // The menu's blur across, into the second texture (nothing reads it after this).
        if let Some([x, y, w, h]) = self.menu_rect {
            let m = self.reach;
            self.pass(enc, &self.targets[1], &self.binds[1], &[(&self.menu_blur, 0, [x - m, y - m, x + w + m, y + h + m])]);
        }
    }

    /// The rest of the frame, onto `target` (the surface's picture, or another of the same format
    /// and size, for a screenshot).
    pub fn onto(&self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, ui: &mut ui::Ui, areas: &Areas, target: &wgpu::TextureView) {
        if self.offscreen() {
            // The frame, the drops on it, the menu's pane (over the drops, which would show
            // what's under it sharp).
            let mut pass = begin(enc, target);
            pass.set_bind_group(0, &self.binds[1], &[]);
            pass.set_pipeline(&self.copy);
            pass.draw(0..3, 0..1);
            if self.drop_count > 0 {
                pass.set_pipeline(&self.bead);
                pass.set_vertex_buffer(0, self.bead_buf.slice(..));
                pass.draw(0..6, 0..self.drop_count);
            }
            if self.menu_rect.is_some() {
                pass.set_bind_group(0, &self.binds[2], &[]);
                pass.set_pipeline(&self.menu);
                pass.draw(0..3, 0..1);
            }
        } else {
            self.front(enc, target, areas);
            ui.render(device, queue, enc, target, self.screen, ui::OVER);
        }
        ui.render(device, queue, enc, target, self.screen, ui::MENU);
    }
}

/// A render pass over `target`, cleared to see-through.
fn begin<'e>(enc: &'e mut wgpu::CommandEncoder, target: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
        })],
        ..Default::default()
    })
}

pub(crate) fn make_bind(g: (&wgpu::Device, &wgpu::BindGroupLayout, &wgpu::Buffer, &wgpu::Sampler, &[wgpu::TextureView; 6], &wgpu::TextureView), under: &wgpu::TextureView) -> wgpu::BindGroup {
    let (device, layout, uniforms, sampler, views, desk) = g;
    let view = |binding, v| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
            view(1, &views[0]),
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            view(3, &views[1]),
            view(4, &views[2]),
            view(5, under),
            view(6, &views[4]),
            view(7, desk),
            view(8, &views[5]),
        ],
    })
}

/// What every pass of `glass.wgsl` binds: the numbers, the pictures and the sampler.
pub(crate) fn glass_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
    let texture = wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            // The drops' corners need the window's size, so the vertex stage reads the numbers too.
            wgpu::BindGroupLayoutEntry { visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ..entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }) },
            entry(1, texture),
            entry(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            entry(3, texture),
            entry(4, texture),
            entry(5, texture),
            entry(6, texture),
            entry(7, texture),
            entry(8, texture),
        ],
    })
}

/// The visible drops: one instance (x, y, radius, stretch) each, drawn over what is there.
pub(crate) fn bead_pipeline(device: &wgpu::Device, pl: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(pl),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_bead"),
            buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 16, step_mode: wgpu::VertexStepMode::Instance, attributes: &wgpu::vertex_attr_array![0 => Float32x4] })],
            compilation_options: Default::default(),
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_bead"),
            targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// A pipeline that shades the window with `fs` (one triangle covering it).
fn screen_pipeline(device: &wgpu::Device, pl: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, format: wgpu::TextureFormat, fs: &str, blend: Option<wgpu::BlendState>) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(pl),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs),
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// A picture as a texture the shader reads (`data` is `w * h` pixels of 4 bytes).
pub fn texture(device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, format: wgpu::TextureFormat, data: &[u8]) -> wgpu::TextureView {
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        data,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    t.create_view(&Default::default())
}

#[cfg(test)]
mod tests {
    #[test]
    fn transparent_hypr_pipeline_is_selected_only_for_its_supported_mode() {
        let mut u = Uniforms { style: 10.0, cap: [0.4, 0.0, 0.0, 32.0 + 64.0], ..Default::default() };
        assert!(uses_hypr_clear(&u));
        u.cap[3] -= 64.0;
        assert!(!uses_hypr_clear(&u));
        u.cap[3] = 64.0;
        assert!(!uses_hypr_clear(&u));
        u.cap[3] = 32.0;
        u.cap[3] += 64.0 + 4.0;
        assert!(!uses_hypr_clear(&u));
        u.cap[3] -= 4.0;
        u.style = 14.0;
        assert!(!uses_hypr_clear(&u));
        u.style = 10.0;
        u.deco[3] = FLAT;
        assert!(!uses_hypr_clear(&u));
        u.deco[3] = 0.0;
        u.cap[2] = 1.0;
        assert!(!uses_hypr_clear(&u));
    }
    use super::*;

    #[test]
    fn static_layers_follow_the_inputs_of_each_pass() {
        let a = Layers { u: Uniforms { style: 4., ..Default::default() }, areas: Areas::default(), offscreen: false, capture: 7 };
        let full = (false, false);
        assert_eq!(a.reuse(None, true), full);
        assert_eq!(a.reuse(Some(a), true), (true, true));
        assert_eq!(a.reuse(Some(a), false), full);
        assert_eq!(Layers { capture: 8, ..a }.reuse(Some(a), true), full);
        let mut b = a;
        b.u.mouse[0] += 3.;
        assert_eq!(b.reuse(Some(a), true), (true, false));
        b.u.screen[0] += 1.;
        assert_eq!(b.reuse(Some(a), true), full);
        let composed = Layers { offscreen: true, ..a };
        assert_eq!(composed.reuse(Some(composed), true), (false, true));
        assert_eq!(a.reuse(Some(composed), true), full);
        let mut glow = a;
        glow.u.style = 0.;
        glow.u.cap = [0.; 4];
        let mut next = glow;
        next.u.progress += 0.1;
        assert_eq!(next.reuse(Some(glow), true), full);
    }

    #[test]
    fn the_numbers_are_the_size_and_order_the_shader_reads() {
        assert_eq!(size_of::<Uniforms>(), 352);
        assert_eq!(std::mem::offset_of!(Uniforms, cap), 64);
        assert_eq!(std::mem::offset_of!(Uniforms, rect), 80);
        assert_eq!(std::mem::offset_of!(Uniforms, info), 208);
        assert!(Uniforms::default().info.iter().all(|i| i[1] == -1.0), "unused shapes are on no layer");
        assert_eq!(rgb([1, 2, 3]), 66051.0);
    }

    #[test]
    fn shader_flags_carry_srgb_and_song_colour_independently() {
        assert_eq!(flags(false, true, false), 0.0);
        assert_eq!(flags(true, true, false), 1.0);
        assert_eq!(flags(false, false, false), 2.0);
        assert_eq!(flags(true, false, false), 3.0);
        assert_eq!(flags(false, false, true), 6.0);
        assert_eq!(flags(true, false, true), 7.0);
    }

    /// How long a frame takes with and without reusing the layers, on this computer's card.
    /// `cargo test --release bench_frames -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_frames() {
        const W: u32 = 2560;
        const H: u32 = 1440;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let options = wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() };
        let adapter = pollster::block_on(instance.request_adapter(&options)).expect("a graphics card");
        println!("{} ({:?}), {W}x{H}", adapter.get_info().name, adapter.get_info().backend);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let blank = || texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[90, 60, 140, 255]);
        let mut glass = Glass::new(&device, &queue, format, [W, H], [blank(), blank(), blank(), blank()]);
        glass.fit(&device, W, H);
        let mut ui = ui::Ui::new(&device, format, &glass.views[2]);
        let mut u = Uniforms { screen: [W as f32, H as f32], bg: [1.0, 1.0], k: 1.0, band: 24.0, bend: 40.0, blur: 6.0, cap: [0.0, 0.0, 0.0, flags(true, true, false)], ..Default::default() };
        (u.rect[0], u.info[0]) = ([80.0, 80.0, 900.0, 1200.0], [28.0, 0.0, 0.0, 0.0]);
        (u.rect[1], u.info[1]) = ([1040.0, 1240.0, 1440.0, 140.0], [70.0, 0.0, 0.0, 0.0]);
        let whole = [0.0, 0.0, W as f32, H as f32];
        let areas = Areas { glass0: whole, bar: u.rect[1], ..Default::default() };
        let size = wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 };
        let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[] });
        let view = target.create_view(&Default::default());
        let mut run = |name: &str, cached: bool, change: &dyn Fn(&mut Uniforms, u32)| {
            let mut frame = |i: u32| {
                change(&mut u, i);
                ui.begin(1.0);
                for row in 0..14 {
                    ui.rect([120.0, 140.0 + row as f32 * 76.0, 800.0, 64.0], 16.0, [1.0, 1.0, 1.0, 0.08]);
                }
                glass.write(&queue, &u, &[]);
                let mut enc = device.create_command_encoder(&Default::default());
                if cached {
                    glass.behind_cached(&device, &queue, &mut enc, &mut ui, &areas, 0);
                } else {
                    glass.behind(&device, &queue, &mut enc, &mut ui, &areas);
                }
                glass.onto(&device, &queue, &mut enc, &mut ui, &areas, &view);
                ui.end();
                queue.submit([enc.finish()]);
                device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            };
            (0..30).for_each(&mut frame);
            let t = std::time::Instant::now();
            (30..330).for_each(&mut frame);
            println!("{name:<34} {:.3} ms", t.elapsed().as_secs_f64() * 1000.0 / 300.0);
        };
        run("old: every pass every frame", false, &|_, _| {});
        run("new: nothing changed", true, &|_, _| {});
        run("new: the mouse moves", true, &|u, i| u.mouse = [i as f32 * 3.0, 700.0]);
        run("new: song plays (scene moves)", true, &|u, i| u.progress = i as f32 / 1000.0);
    }

    /// A chosen theme's background is what the window is painted with, in its own colour.
    #[test]
    fn a_theme_paints_its_background() {
        let u = Uniforms { screen: [256.0, 128.0], k: 1.0, tint: rgb([0xda, 0xd4, 0xbb]), cap: [0.0, 0.0, 0.0, flags(true, true, false) + THEMED], ..Default::default() };
        let Some(img) = over_desk(u, Some(0)) else { return };
        let p = img.get_pixel(128, 64).0;
        for (got, want) in p.iter().zip([0xdau8, 0xd4, 0xbb]) {
            assert!(got.abs_diff(want) <= 3, "painted {p:?}");
        }
    }

    /// A square theme's frame: a solid pane with an inked edge and a hard shadow, over a
    /// background that carries the theme's pattern. Skipped where there is no graphics card.
    #[test]
    fn a_flat_theme_draws_solid_panes_hard_shadows_and_its_pattern() {
        const W: u32 = 256;
        const H: u32 = 192;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let blank = || texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let mut glass = Glass::new(&device, &queue, format, [W, H], [blank(), blank(), blank(), blank()]);
        let mut ui = ui::Ui::new(&device, format, &glass.views[2]);
        let (bg, panel, ink) = ([0xd1u8, 0xcd, 0xb7], [0xdcu8, 0xd8, 0xc0], [0x45u8, 0x41, 0x38]);
        let mut u = Uniforms { screen: [W as f32, H as f32], tint: rgb(bg), cap: [0.0, 0.0, 0.0, flags(true, true, false) + THEMED], deco: [rgb(panel), rgb(ink), 0.0, FLAT + HARD_SHADOW], ..Default::default() };
        (u.rect[0], u.info[0]) = ([60.0, 50.0, 100.0, 60.0], [0.0, 0.0, 0.0, 0.0]);
        let areas = Areas { glass0: [0.0, 0.0, W as f32, H as f32], ..Default::default() };
        let mut shoot = |glass: &mut Glass, cached: bool| {
            ui.begin(1.0);
            glass.write(&queue, &u, &[]);
            let size = wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 };
            let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
            let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (W * H * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let view = target.create_view(&Default::default());
            let mut enc = device.create_command_encoder(&Default::default());
            if cached {
                glass.behind_cached(&device, &queue, &mut enc, &mut ui, &areas, 0);
            } else {
                glass.behind(&device, &queue, &mut enc, &mut ui, &areas);
            }
            glass.onto(&device, &queue, &mut enc, &mut ui, &areas, &view);
            ui.end();
            enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &read, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: None } }, size);
            queue.submit([enc.finish()]);
            read.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let px = read.slice(..).get_mapped_range().unwrap().to_vec();
            image::RgbaImage::from_raw(W, H, px).unwrap()
        };
        let near = |p: &image::RgbaImage, x: u32, y: u32, want: [u8; 3]| {
            let got = p.get_pixel(x, y).0;
            assert!((0..3).all(|i| got[i].abs_diff(want[i]) <= 4), "at {x},{y}: {got:?} is not {want:?}");
        };
        let flat = shoot(&mut glass, false);
        assert_eq!(flat, shoot(&mut glass, true));
        assert_eq!(flat, shoot(&mut glass, true));
        near(&flat, 110, 80, panel);
        near(&flat, 61, 80, ink);
        near(&flat, 20, 80, bg);
        assert!(flat.get_pixel(163, 112).0[0] < bg[0] - 30, "a hard shadow below and to the right: {:?}", flat.get_pixel(163, 112).0);
        near(&flat, 169, 119, bg);
        glass.set_pattern(&device, &queue, Some((2, 2, &[200, 30, 30, 255].repeat(4))));
        near(&shoot(&mut glass, true), 20, 80, [200, 30, 30]);
        glass.set_pattern(&device, &queue, None);
        near(&shoot(&mut glass, true), 20, 80, bg);
    }

    /// NieR's background: paper with a fine grid, sighting rings and a red square at their
    /// centre. `HUD_PREVIEW=out.png` keeps the picture. Skipped without a graphics card.
    #[test]
    fn niers_background_has_its_sighting_rings() {
        const W: u32 = 1280;
        const H: u32 = 720;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let blank = || texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let mut glass = Glass::new(&device, &queue, format, [W, H], [blank(), blank(), blank(), blank()]);
        let mut ui = ui::Ui::new(&device, format, &glass.views[2]);
        let areas = Areas { glass0: [0.0, 0.0, W as f32, H as f32], ..Default::default() };
        let mut shoot = |bg: [u8; 3], ink: [u8; 3]| {
            let u = Uniforms { screen: [W as f32, H as f32], tint: rgb(bg), cap: [0.0, 0.0, 0.0, flags(true, true, false) + THEMED], deco: [rgb(bg), rgb(ink), 0.0, FLAT + HUD], ..Default::default() };
            ui.begin(1.0);
            glass.write(&queue, &u, &[]);
            let size = wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 };
            let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
            let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (W * H * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let view = target.create_view(&Default::default());
            let mut enc = device.create_command_encoder(&Default::default());
            glass.behind(&device, &queue, &mut enc, &mut ui, &areas);
            glass.onto(&device, &queue, &mut enc, &mut ui, &areas, &view);
            ui.end();
            enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &read, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: None } }, size);
            queue.submit([enc.finish()]);
            read.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let px = read.slice(..).get_mapped_range().unwrap().to_vec();
            image::RgbaImage::from_raw(W, H, px).unwrap()
        };
        let paper = shoot([0xd1, 0xcd, 0xb7], [0x45, 0x41, 0x38]);
        let night = shoot([0x14, 0x13, 0x10], [0xd1, 0xcd, 0xb7]);
        if let Ok(path) = std::env::var("HUD_PREVIEW") {
            paper.save(&path).unwrap();
            night.save(path.replace(".png", "-night.png")).unwrap();
        }
        // The rings' centre: three quarters across, half way down.
        let centre = ((W as f32 * 0.734) as u32, H / 2);
        for (picture, plain) in [(&paper, 0xd1u8), (&night, 0x14)] {
            let red = picture.get_pixel(centre.0, centre.1).0;
            assert!(red[0] > 150 && red[1] < 130 && red[2] < 110, "the red square: {red:?}");
            // Between the grid's lines, away from the rings: close to the theme's own colour.
            let open = picture.get_pixel(W / 4 + 3, H / 4 + 3).0;
            assert!(open[0].abs_diff(plain) < 24, "paper: {open:?}");
            // The crosshair above the centre is drawn in the line colour.
            let line = picture.get_pixel(centre.0, H / 5).0;
            let beside = picture.get_pixel(centre.0 + 3, H / 5 + 3).0;
            assert!(line[0].abs_diff(beside[0]) > 8, "a line: {line:?} beside {beside:?}");
        }
    }

    #[test]
    fn hypr_glass_preserves_background_alpha_and_blurs_content() {
        const W: u32 = 256;
        const H: u32 = 128;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else { return };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&Default::default())) else { return };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let blank = || texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let mut glass = Glass::new(&device, &queue, format, [W, H], [blank(), blank(), blank(), blank()]);
        let mut ui = ui::Ui::new(&device, format, &glass.views[2]);
        let size = wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 };
        let areas = Areas { glass0: [0.0, 0.0, W as f32, H as f32], glass1: [0.0, 0.0, W as f32, H as f32], ..Default::default() };
        let mut shoot = |hypr: bool, line: bool, drop: bool| {
            ui.begin(1.0);
            ui.layer = ui::CONTENT;
            if line { ui.rect([128.0, 35.0, 2.0, 58.0], 0.0, [1.0; 4]); }
            let mut u = Uniforms { screen: [W as f32, H as f32], style: 10.0, blur: 8.0, bend: 0.0,
                cap: [0.4, 0.0, 0.0, flags(true, true, false) + 32.0 + if hypr { 64.0 } else { 0.0 }], ..Default::default() };
            (u.rect[0], u.info[0]) = ([32.0, 16.0, 192.0, 96.0], [8.0, 0.0, 0.0, 0.0]);
            (u.rect[1], u.info[1]) = ([170.0, 24.0, 36.0, 36.0], [8.0, 1.0, 0.0, 0.0]);
            let drops: &[[f32; 4]] = if drop { &[[10.0, 10.0, 5.0, 1.0]] } else { &[] };
            glass.write(&queue, &u, drops);
            let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
            let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (W * H * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&Default::default());
            glass.behind(&device, &queue, &mut enc, &mut ui, &areas);
            glass.onto(&device, &queue, &mut enc, &mut ui, &areas, &target.create_view(&Default::default()));
            ui.end();
            enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &read, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: None } }, size);
            queue.submit([enc.finish()]);
            read.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            image::RgbaImage::from_raw(W, H, read.slice(..).get_mapped_range().unwrap().to_vec()).unwrap()
        };
        let clear = shoot(true, false, false);
        let line = shoot(true, true, false);
        let original = shoot(false, false, false);
        let offscreen = shoot(true, false, true);
        assert!((98..=106).contains(&clear.get_pixel(70, 64).0[3]), "transparent center: {:?}", clear.get_pixel(70, 64));
        assert!((98..=106).contains(&clear.get_pixel(188, 42).0[3]), "second pane alpha: {:?}", clear.get_pixel(188, 42));
        assert!(clear.get_pixel(166, 42).0[3] > clear.get_pixel(70, 64).0[3], "second pane shadow is missing");
        assert!(original.get_pixel(70, 64).0[3] > 220, "original branch remains opaque");
        assert!(line.get_pixel(128, 64).0[3] < 240, "a sharp line leaked through the blurred pane");
        assert!(line.get_pixel(128, 64).0[3] > clear.get_pixel(128, 64).0[3], "test line was not drawn");
        assert_eq!(clear.get_pixel(70, 64), offscreen.get_pixel(70, 64), "the offscreen path changed the pane");
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{error:?}");
    }

    /// A whole frame with no window: a panel of glass, then the same with one drop in a corner,
    /// which takes the other path (put together off screen first). `GLASS_PREVIEW=out.png` keeps
    /// the picture. Skipped where the machine has no graphics card.
    #[test]
    fn a_frame_is_the_same_put_together_on_or_off_screen() {
        const W: u32 = 512; // a multiple of 64, so the rows read back without padding
        const H: u32 = 320;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let blank = || texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let mut glass = Glass::new(&device, &queue, format, [W, H], [blank(), blank(), blank(), blank()]);
        let mut ui = ui::Ui::new(&device, format, &glass.views[2]);
        let panel = [100.0, 80.0, 300.0, 160.0];
        let mut u = Uniforms { screen: [W as f32, H as f32], tint: rgb([70, 90, 200]), cap: [0.0, 0.0, 0.0, flags(true, true, false)], ..Default::default() };
        (u.rect[0], u.info[0]) = (panel, [36.0, 0.0, 0.0, 0.0]);
        let areas = Areas { glass0: [0.0, 0.0, W as f32, H as f32], ..Default::default() };

        let mut shoot = |drops: &[[f32; 4]]| {
            ui.begin(1.0);
            ui.layer = ui::CONTENT;
            ui.rect([60.0, 60.0, 120.0, 120.0], 60.0, [0.95, 0.35, 0.45, 1.0]);
            ui.layer = ui::OVER;
            ui.rect([200.0, 140.0, 100.0, 40.0], 10.0, [1.0, 1.0, 1.0, 0.5]);
            glass.write(&queue, &u, drops);
            let size = wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 };
            let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
            let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (W * H * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let view = target.create_view(&Default::default());
            let mut enc = device.create_command_encoder(&Default::default());
            glass.behind(&device, &queue, &mut enc, &mut ui, &areas);
            glass.onto(&device, &queue, &mut enc, &mut ui, &areas, &view);
            ui.end();
            enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &read, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: Some(H) } }, size);
            queue.submit([enc.finish()]);
            read.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            image::RgbaImage::from_raw(W, H, read.slice(..).get_mapped_range().unwrap().to_vec()).unwrap()
        };
        let direct = shoot(&[]);
        let composed = shoot(&[[20.0, 20.0, 6.0, 1.0]]);
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{error:?}");
        if let Some(out) = std::env::var_os("GLASS_PREVIEW") {
            composed.save(out).unwrap();
        }

        assert!(direct.pixels().all(|p| p.0[3] == 255), "an opaque window");
        assert_ne!(direct.get_pixel(250, 100), direct.get_pixel(470, 100), "the glass looks like the bare background");
        assert_ne!(direct.get_pixel(20, 20), composed.get_pixel(20, 20), "the drop is not drawn");
        let away = |img: &image::RgbaImage| image::imageops::crop_imm(img, 50, 0, W - 50, H).to_image();
        let differ = away(&direct).iter().zip(away(&composed).iter()).filter(|(a, b)| a.abs_diff(**b) > 1).count();
        assert_eq!(differ, 0, "the two paths draw different frames");
    }

    /// The glass context menu, drawn off screen over rows of white words. Nothing sharp may come
    /// through it, and it stays dark enough for its own white words (light enough in Light Mode).
    /// `MENU_PREVIEW=out.png cargo test --release glass_menu` saves a picture of it.
    #[test]
    fn a_glass_menu_hides_what_is_under_it() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else { return };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&Default::default())) else { return };
        let (w, h, format) = (640u32, 768u32, wgpu::TextureFormat::Rgba8UnormSrgb);
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
        let tex = || device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, view_formats: &[] });
        let (frame, across, out) = (tex(), tex(), tex());
        let (frame_view, across_view, out_view) = (frame.create_view(&Default::default()), across.create_view(&Default::default()), out.create_view(&Default::default()));
        let read = |t: &wgpu::Texture| {
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (w * h * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_texture_to_buffer(t.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) } }, size);
            queue.submit([enc.finish()]);
            buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            image::RgbaImage::from_raw(w, h, buf.slice(..).get_mapped_range().unwrap().to_vec()).unwrap()
        };
        let dummy = texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let mut ui = ui::Ui::new(&device, format, &dummy);
        let mut fonts = cosmic_text::FontSystem::new();
        ui.begin(1.5);
        ui.layer = ui::CONTENT;
        for i in 0..20 {
            ui.text(&mut fonts, "أغنية عنوانها طويل — A SONG WITH A LONG TITLE 1234567890", 12.0, 8.0 + 38.0 * i as f32, 24.0, [1.0; 4], 620.0);
        }
        let items = ["تشغيل الآن", "تشغيل تالي (انتظار)", "بدء راديو", "إعجاب ♥", "مشاهدة الفيديو", "صفحة الفنان", "صفحة الألبوم", "تنزيل للأوفلاين", "نسخ الاسم", "Recommend more", "Don't recommend"];
        ui.menu(&mut fonts, [90.0, 60.0], [w as f32, h as f32], &items, true);
        let card = ui.menu_card.expect("a glass menu says where its pane goes");

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 352, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let layout = glass_layout(&device);
        let views = std::array::from_fn(|_| dummy.clone());
        let [bind, bind_across] = [&frame_view, &across_view].map(|under| make_bind((&device, &layout, &uniforms, &sampler, &views, &dummy), under));
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(include_str!("glass.wgsl").into()) });
        let copy = screen_pipeline(&device, &pl, &shader, format, "fs_copy", None);
        let blur = screen_pipeline(&device, &pl, &shader, format, "fs_menu_blur", None);
        let glass = screen_pipeline(&device, &pl, &shader, format, "fs_menu", Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING));
        let draw = |enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, clear: wgpu::Color, pipelines: &[(&wgpu::RenderPipeline, &wgpu::BindGroup)]| {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store } })],
                ..Default::default()
            });
            for (p, bind) in pipelines {
                pass.set_bind_group(0, *bind, &[]);
                pass.set_pipeline(p);
                pass.draw(0..3, 0..1);
            }
        };
        // The dark window with its words.
        let mut enc = device.create_command_encoder(&Default::default());
        draw(&mut enc, &frame_view, wgpu::Color { r: 0.01, g: 0.012, b: 0.02, a: 1.0 }, &[]);
        ui.render(&device, &queue, &mut enc, &frame_view, [w as f32, h as f32], ui::CONTENT);
        queue.submit([enc.finish()]);
        let behind = read(&frame);
        // Inside the pane, away from its rim.
        let inside = |img: &image::RgbaImage| {
            let (x0, y0) = ((card[0] + 30.0) as u32, (card[1] + 30.0) as u32);
            let (x1, y1) = ((card[0] + card[2] - 30.0) as u32, (card[1] + card[3] - 30.0) as u32);
            let lum: Vec<(u32, u32)> = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| {
                let p = img.get_pixel(x, y).0;
                (((p[0] as u32 * 2 + p[1] as u32 * 5 + p[2] as u32) / 8), p[3] as u32)
            }).collect();
            let min = lum.iter().map(|l| l.0).min().unwrap();
            let max = lum.iter().map(|l| l.0).max().unwrap();
            let mean = lum.iter().map(|l| l.0).sum::<u32>() / lum.len() as u32;
            (min, max, mean, lum.iter().map(|l| l.1).min().unwrap())
        };
        let (min, max, ..) = inside(&behind);
        assert!(max - min > 150, "the words behind are bright on dark ({min}..{max})");
        for (flags, light) in [(0.0f32, false), (4.0, true)] {
            let mut u = [0.0f32; 88];
            (u[0], u[1], u[2], u[3], u[4], u[5]) = (w as f32, h as f32, 1.0, 1.0, -1000.0, -1000.0);
            (u[6], u[7], u[13], u[14], u[19]) = (1.83, 17.0, 1.5, 10.0, flags);
            u[20 + 7 * 4..20 + 8 * 4].copy_from_slice(&card);
            u[52 + 7 * 4..52 + 7 * 4 + 2].copy_from_slice(&[27.0, 2.0]);
            queue.write_buffer(&uniforms, 0, bytemuck::cast_slice(&u));
            let mut enc = device.create_command_encoder(&Default::default());
            draw(&mut enc, &across_view, wgpu::Color::TRANSPARENT, &[(&blur, &bind)]);
            draw(&mut enc, &out_view, wgpu::Color::TRANSPARENT, &[(&copy, &bind), (&glass, &bind_across)]);
            queue.submit([enc.finish()]);
            let pane = read(&out);
            let (min, max, mean, alpha) = inside(&pane);
            assert_eq!(alpha, 255, "nothing shows through sharp");
            assert!(max - min < 48, "the words behind are only a soft shade ({min}..{max}, light {light})");
            assert!(if light { mean > 200 } else { mean < 90 }, "the pane suits its words (mean {mean}, light {light})");
            assert_eq!(pane.get_pixel(w - 2, h - 2), behind.get_pixel(w - 2, h - 2), "far from the menu nothing changes");
            // The finished menu, words and all, to look at.
            if let Some(path) = std::env::var_os("MENU_PREVIEW").filter(|_| !light) {
                let mut enc = device.create_command_encoder(&Default::default());
                ui.render(&device, &queue, &mut enc, &out_view, [w as f32, h as f32], ui::MENU);
                queue.submit([enc.finish()]);
                read(&out).save(path).unwrap();
            }
        }
    }
    /// The window over a desktop of coloured checks (or one flat grey), as the live screen: a frame for given numbers.
    /// `None` where there is no graphics card.
    fn over_desk(u: Uniforms, flat: Option<u8>) -> Option<image::RgbaImage> {
        let [w, h] = [u.screen[0] as u32, u.screen[1] as u32]; // a width that is a multiple of 64
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).ok()?;
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let blank = || texture(&device, &queue, 1, 1, wgpu::TextureFormat::Rgba8Unorm, &[0; 4]);
        let mut glass = Glass::new(&device, &queue, format, [w, h], [blank(), blank(), blank(), blank()]);
        let mut ui = ui::Ui::new(&device, format, &glass.views[2]);
        let checks: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| if let Some(v) = flat { [v, v, v, 255] } else { [if (x / 24) % 2 == 0 { 235 } else { 30 }, if (y / 24) % 2 == 0 { 200 } else { 40 }, 120, 255] }))
            .collect();
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let desk = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] });
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) };
        queue.write_texture(desk.as_image_copy(), &checks, layout, size);
        glass.desk_tex = vec![desk];
        glass.set_desk(&device, Some(0));
        ui.begin(1.0);
        glass.write(&queue, &u, &[]);
        let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
        let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (w * h * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let view = target.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        let areas = Areas { glass0: [0.0, 0.0, w as f32, h as f32], ..Default::default() };
        glass.behind(&device, &queue, &mut enc, &mut ui, &areas);
        glass.onto(&device, &queue, &mut enc, &mut ui, &areas, &view);
        ui.end();
        enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &read, layout }, size);
        queue.submit([enc.finish()]);
        read.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        image::RgbaImage::from_raw(w, h, read.slice(..).get_mapped_range().unwrap().to_vec())
    }

    /// How many pixels of `[x, y, width, height]` differ plainly between two frames.
    fn moved(a: &image::RgbaImage, b: &image::RgbaImage, [x, y, w, h]: [u32; 4]) -> u32 {
        (x..x + w).flat_map(|i| (y..y + h).map(move |j| (i, j))).filter(|&(i, j)| (0..3).any(|c| a.get_pixel(i, j).0[c].abs_diff(b.get_pixel(i, j).0[c]) > 12)).count() as u32
    }

    fn live(bend: f32, more: f32) -> Uniforms {
        Uniforms { screen: [768.0, 256.0], k: 1.5, blur: 2.3, bend, disp: 0.19, band: 51.0, style: 10.0, cap: [0.0, 0.0, 1.0, flags(true, true, false) + more], ..Default::default() }
    }

    /// Expressive over the live screen: the desktop shows through, tinted with the scheme's surface.
    #[test]
    fn expressive_lets_the_desktop_through() {
        let u = Uniforms { style: 14.0, surface: rgb([20, 20, 90]), ..live(0.0, 0.0) };
        let (Some(dark), Some(lit)) = (over_desk(u, Some(0)), over_desk(u, Some(255))) else { return };
        let (d, l) = (dark.get_pixel(384, 128).0, lit.get_pixel(384, 128).0);
        assert!(l[0] > d[0] + 40, "the desktop shows: {d:?} {l:?}");
        assert!(d[2] > d[0] + 10, "the surface tints it: {d:?}");
    }

    /// Over the live screen, the Refraction slider has to show in the middle of a capsule, not only
    /// along its rim: that is most of what there is to look at.
    #[test]
    fn the_refraction_slider_bends_the_middle_of_a_capsule_too() {
        // The player's bottom capsule at 150%.
        let capsule = |bend| {
            let mut u = live(bend, 0.0);
            (u.rect[0], u.info[0]) = ([60.0, 70.0, 648.0, 105.0], [52.5, 0.0, 0.0, 0.0]);
            over_desk(u, None)
        };
        let (Some(flat), Some(bent)) = (capsule(0.0), capsule(120.0)) else { return };
        // The capsule's middle, well inside the rim.
        let changed = moved(&flat, &bent, [150, 112, 468, 22]);
        assert!(changed > 468 * 22 / 4, "only {changed} of {} pixels in the middle moved", 468 * 22);
    }

    /// The window's edges are a bevel like the capsules': they bend the screen behind, and the
    /// middle of the window is left alone. Off (maximized, full screen) there is no edge at all.
    /// `EDGE_PREVIEW=out.png` keeps the picture.
    #[test]
    fn the_window_edges_bend_the_screen_behind() {
        // `straight` has the edge's light and clearness but no bending, so only the bend tells them apart.
        let (Some(off), Some(straight), Some(on)) = (over_desk(live(80.0, 0.0), None), over_desk(live(0.0, EDGES), None), over_desk(live(20.0, EDGES), None)) else { return };
        if let Some(out) = std::env::var_os("EDGE_PREVIEW") {
            on.save(out).unwrap();
        }
        for side in [[0, 40, 12, 176], [756, 40, 12, 176], [40, 0, 688, 12], [40, 244, 688, 12]] {
            let changed = moved(&straight, &on, side);
            assert!(changed > side[2] * side[3] / 4, "only {changed} pixels moved along {side:?}");
        }
        assert_eq!(moved(&off, &on, [60, 60, 648, 136]), 0, "the middle of the window changed");
        // Round corners: outside them the window isn't there.
        assert_eq!((on.get_pixel(1, 1).0[3], off.get_pixel(1, 1).0[3]), (0, 255), "the corner");
        // The title bar's white text sits on the bevel: over a white window it must stay readable.
        let title = |img: image::RgbaImage| (100..668).map(|x| (15..27).map(|y| img.get_pixel(x, y).0[1] as u32).sum::<u32>()).sum::<u32>() / (568 * 12);
        let (plain, edged) = (title(over_desk(live(20.0, 0.0), Some(255)).unwrap()), title(over_desk(live(20.0, EDGES), Some(255)).unwrap()));
        assert!(edged < plain + 20, "behind the title: {plain} without edges, {edged} with");
        // Over a dark window the edges must not turn into a white frame.
        let dark = over_desk(live(20.0, EDGES), Some(0)).unwrap();
        let brightest = (0..25).flat_map(|d| [dark.get_pixel(d, 128), dark.get_pixel(767 - d, 128), dark.get_pixel(384, d), dark.get_pixel(384, 255 - d)]).map(|p| p.0[1]).max().unwrap();
        assert!(brightest < 70, "the edge over black is {brightest} of 255");
    }
}
