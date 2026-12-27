//! The UI layer: rounded rectangles and letters, drawn in one pass over everything else, and
//! the widgets made of them (buttons, sliders, text fields). Immediate mode: each frame the
//! app says what is on screen, and the widgets answer whether they were used.
//!
//! Letters come from cosmic-text (shaping, Arabic, right to left) and are cut once into a
//! glyph atlas: one texture holding every letter drawn so far.

use cosmic_text::{Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap};
use std::collections::HashMap;

/// The atlas's side, in pixels. When it fills up it is emptied and letters are cut again.
const ATLAS: u32 = 2048;

/// One quad: rect, uv, color, extra, clip (see ui.wgsl).
type Quad = [f32; 20];

/// The small covers' atlas: `THUMBS` x `THUMBS` tiles of `THUMB` pixels.
pub const THUMB: u32 = 128;
const THUMBS: u32 = 16;
const _: () = assert!(THUMB * THUMBS == 2048, "the covers' atlas is 2048 pixels wide");

/// No clip: the whole window and more.
const NO_CLIP: [f32; 4] = [-1e9, -1e9, 2e9, 2e9];

/// Where a letter sits in the atlas (uv), and its offset and size from the pen.
#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    left: f32,
    top: f32,
    w: f32,
    h: f32,
}

/// What's drawn under the glass (so the glass bends it), what's drawn over it, and the context
/// menu, over everything (its pane of glass is drawn between the last two).
pub const CONTENT: usize = 0;
pub const OVER: usize = 1;
pub const MENU: usize = 2;

pub struct Ui {
    pipeline: wgpu::RenderPipeline,
    /// Per layer: its bind group, screen size buffer, quad buffer and its room, its quads.
    bind: [wgpu::BindGroup; 3],
    screen: [wgpu::Buffer; 3],
    atlas: wgpu::Texture,
    /// The songs' small covers, one tile each; which song is in which tile, and the next
    /// tile to fill (round and round: the oldest goes first).
    thumbs: wgpu::Texture,
    thumb_of: HashMap<String, u32>,
    next_thumb: u32,
    buf: [wgpu::Buffer; 3],
    cap: [usize; 3],
    quads: [Vec<Quad>; 3],
    saved: [Vec<Quad>; 2],
    images_changed: bool,
    /// The layer being built, and a shift and fade applied to what's added (page transitions).
    pub layer: usize,
    /// A context menu is open: nothing but the menu hovers or takes the click.
    pub modal: bool,
    /// Where the context menu's pane of glass goes this frame (`None`: no menu, or a solid one).
    pub menu_card: Option<[f32; 4]>,
    /// The mouse is on a floating panel (volume, search): the page under it doesn't react.
    pub shield: bool,
    pub shift: [f32; 2],
    pub fade: f32,
    /// The theme's corners: 1 as the layout draws them, 0 sharp. A record stays round.
    pub round: f32,
    /// A theme that frames in one colour (the song's): every border takes it.
    pub frame: Option<[f32; 3]>,
    /// Covers lose most of their colour.
    pub muted: bool,
    /// When true (Light Mode on pure white background), neutral white ink/surfaces flip to dark slate
    /// and dark frosted popups flip to light frosted white; covers and vivid accents stay untouched.
    pub light: bool,
    /// A theme that inverts what is chosen: the mark's colour and the ink of what is written on it.
    pub invert: Option<[[f32; 3]; 2]>,
    /// This frame's inverted marks, by layer, in window pixels.
    marked: Vec<(usize, [f32; 4])>,
    /// The font words are set in ([`Ui::set_font`]).
    font: &'static str,
    /// A chosen theme's inks, put onto the white-on-dark drawing as it is pushed; before `light`.
    pub colors: Option<Colors>,
    /// What [`Ui::accent_rect`] paints with; `None`: white, like the rest.
    pub accent: Option<[f32; 3]>,
    /// What's added from now is cut to this rectangle (x, y, width, height, in window
    /// pixels, not shifted). `None`: not cut.
    pub clip: Option<[f32; 4]>,
    /// Covers and buttons drawn this frame, in window pixels, with their corner radius: the rain lands on them.
    pub obstacles: Vec<([f32; 4], f32)>,
    glyphs: HashMap<CacheKey, Option<Glyph>>,
    /// Icons cut into the atlas: (which icon, its size in pixels) to its uv.
    icons: HashMap<(usize, u32), Option<[f32; 4]>>,
    /// Letters cut this frame, not yet in the atlas: place and pixels.
    uploads: Vec<([u32; 4], Vec<u8>)>,
    /// The atlas fills in rows: the next free x, the row's top, the row's height.
    shelf: [u32; 3],
    /// True if the atlas ran out of room mid-frame; cleared at the start of the next frame.
    pub atlas_full: bool,
    swash: SwashCache,
    layouts: HashMap<(String, u32, bool), Buffer>,
    /// Text drawn and measured while this is set is bold.
    pub bold: bool,
    /// The widgets' rectangles last frame: a click there is the UI's, not the scene's.
    last_rects: Vec<[f32; 4]>,
    rects: Vec<[f32; 4]>,
    active: Option<u64>,
    /// The window's scale, so sizes are given in logical pixels.
    pub k: f32,
    pub mouse: [f32; 2],
    pub down: bool,
    /// The button went down or up since the last frame.
    pub pressed: bool,
    pub released: bool,
    /// The text field that takes typing, its caret/selection (byte indices), and keyboard actions.
    pub focus: Option<u64>,
    pub caret: usize,
    pub anchor: usize,
    pub typed: String,
    pub backspace: bool,
    pub delete: bool,
    pub enter: bool,
    pub key_left: bool,
    pub key_right: bool,
    pub key_home: bool,
    pub key_end: bool,
    pub select_all: bool,
    pub copy: bool,
    pub cut: bool,
    pub paste: bool,
    pub shift_key: bool,
}

impl Ui {
    /// `picture`: the cover, for [`Ui::picture`].
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, picture: &wgpu::TextureView) -> Ui {
        let atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d { width: ATLAS, height: ATLAS, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let screen = [(); 3].map(|_| device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }));
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                entry(3, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(4, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
            ],
        });
        let thumbs = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("small covers"),
            size: wgpu::Extent3d { width: THUMB * THUMBS, height: THUMB * THUMBS, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let thumbs_view = thumbs.create_view(&Default::default());
        let view = atlas.create_view(&Default::default());
        let bind = [0, 1, 2].map(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: screen[i].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(picture) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&thumbs_view) },
                ],
            })
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(include_str!("ui.wgsl").into()) });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let attrs = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 80, step_mode: wgpu::VertexStepMode::Instance, attributes: &attrs })],
                compilation_options: Default::default(),
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let cap = [1024; 3];
        let buf = cap.map(|c| quad_buffer(device, c));
        Ui {
            pipeline,
            bind,
            screen,
            atlas,
            thumbs,
            thumb_of: HashMap::new(),
            next_thumb: 0,
            buf,
            cap,
            quads: [Vec::new(), Vec::new(), Vec::new()],
            saved: Default::default(),
            images_changed: true,
            layer: OVER,
            modal: false,
            menu_card: None,
            shield: false,
            shift: [0.0; 2],
            fade: 1.0,
            light: false, colors: None, accent: None, round: 1.0, frame: None, muted: false, invert: None, marked: Vec::new(), font: "Segoe UI",
            clip: None,
            obstacles: Vec::new(),
            glyphs: HashMap::new(),
            icons: HashMap::new(),
            uploads: Vec::new(),
            shelf: [0, 0, 0],
            atlas_full: false,
            swash: SwashCache::new(),
            layouts: HashMap::new(),
            bold: false,
            last_rects: Vec::new(),
            rects: Vec::new(),
            active: None,
            k: 1.0,
            mouse: [0.0; 2],
            down: false,
            pressed: false,
            released: false,
            focus: None,
            caret: 0,
            anchor: 0,
            typed: String::new(),
            backspace: false,
            delete: false,
            enter: false,
            key_left: false,
            key_right: false,
            key_home: false,
            key_end: false,
            select_all: false,
            copy: false,
            cut: false,
            paste: false,
            shift_key: false,
        }
    }

    /// A new frame: nothing on screen yet.
    pub fn begin(&mut self, k: f32) {
        self.k = k;
        if self.atlas_full || self.shelf[1] > ATLAS * 7 / 8 {
            self.glyphs.clear();
            self.icons.clear();
            self.uploads.clear();
            self.shelf = [0, 0, 0];
            self.atlas_full = false;
        }
        self.quads.iter_mut().for_each(Vec::clear);
        self.rects.clear();
        self.obstacles.clear();
        (self.modal, self.shield, self.menu_card) = (false, false, None);
        (self.layer, self.shift, self.fade, self.light, self.clip, self.round) = (OVER, [0.0; 2], 1.0, false, None, 1.0);
        self.invert = None;
        (self.frame, self.muted) = (None, false);
        self.marked.clear();
    }

    /// Whether `p` is on a widget (as of the last frame drawn).
    pub fn covers(&self, p: [f32; 2]) -> bool {
        self.last_rects.iter().any(|r| inside(*r, p))
    }

    /// Adds a quad to the current layer, shifted and faded.
    /// Snaps glyph/icon quads (kind 1) to exact physical pixels so text never blurs across texels.
    fn push(&mut self, r: [f32; 4], uv: [f32; 4], color: [f32; 4], extra: [f32; 4]) {
        self.push_at(r, uv, color, extra, extra[1] > 0.5 && extra[1] < 1.5);
    }

    fn push_at(&mut self, r: [f32; 4], uv: [f32; 4], color: [f32; 4], extra: [f32; 4], snap: bool) {
        let (mut x, mut y) = (r[0] + self.shift[0], r[1] + self.shift[1]);
        if snap {
            x = x.round();
            y = y.round();
        }
        // A coloured word or icon (the liked heart) keeps its colour on a mark. Asked of what was
        // drawn, not of the theme's ink: a pale ink is not neutral itself.
        let neutral = color[..3].iter().fold(0.0f32, |m, v| m.max((v - color[0]).abs())) < 0.14;
        let mut color = match self.colors {
            Some(p) => adapt_palette(color, extra[1], &p),
            None if self.light => adapt_light_color(color, extra[1]),
            None => color,
        };
        if let Some([_, ink]) = self.invert {
            let at = [x + r[2] / 2.0, y + r[3] / 2.0];
            // A letter or an icon on a mark.
            let letter = extra[1] > 0.5 && extra[1] < 1.5 && neutral;
            if letter && self.marked.iter().any(|(l, m)| *l == self.layer && inside(*m, at)) {
                color = [ink[0], ink[1], ink[2], color[3].max(0.85)];
            }
            // Something solid and taller drawn over a mark (a card, a popover) has it no more.
            if extra[1] < 0.5 && extra[2] == 0.0 && color[3] >= 0.7 {
                self.marked.retain(|(l, m)| !(*l == self.layer && r[3] > m[3] && x < m[0] + m[2] && m[0] < x + r[2] && y < m[1] + m[3] && m[1] < y + r[3]));
            }
        }
        let c = self.clip.unwrap_or(NO_CLIP);
        self.quads[self.layer].push([x, y, r[2], r[3], uv[0], uv[1], uv[2], uv[3], color[0], color[1], color[2], color[3] * self.fade, extra[0], extra[1], extra[2], extra[3], c[0], c[1], c[2], c[3]]);
    }

    pub fn rect(&mut self, r: [f32; 4], radius: f32, color: [f32; 4]) {
        self.push(r, [0.0; 4], color, [radius * self.round, 0.0, 0.0, 0.0]);
    }

    /// The mark on the chosen tab or row. With [`Ui::invert`] it is solid and what is written
    /// on it from now turns to the other ink; else a plain [`Ui::rect`] of `color`.
    pub fn chosen(&mut self, r: [f32; 4], radius: f32, color: [f32; 4]) {
        let Some([[red, green, blue], _]) = self.invert else { return self.rect(r, radius, color) };
        self.as_is(|ui| ui.rect(r, radius, [red, green, blue, 1.0]));
        self.marked.push((self.layer, [r[0] + self.shift[0], r[1] + self.shift[1], r[2], r[3]]));
    }

    /// What `draw` draws keeps its colours, theme or not: a pair that already reads.
    pub fn as_is(&mut self, draw: impl FnOnce(&mut Self)) {
        let (colors, light) = (self.colors.take(), std::mem::take(&mut self.light));
        draw(self);
        (self.colors, self.light) = (colors, light);
    }

    /// Words from now on are set in `font` (the system's own if it isn't installed).
    pub fn set_font(&mut self, font: &'static str) {
        if self.font != font {
            self.font = font;
            self.layouts.clear();
        }
    }

    /// A [`Ui::rect`] in the accent colour (a bar's filled part), at opacity `a`. The accent is
    /// kept as it is: a dark one must not be taken for a popup.
    pub fn accent_rect(&mut self, r: [f32; 4], radius: f32, a: f32) {
        let Some([red, green, blue]) = self.accent else { return self.rect(r, radius, [1.0, 1.0, 1.0, a]) };
        let (colors, light) = (self.colors.take(), std::mem::take(&mut self.light));
        self.rect(r, radius, [red, green, blue, a]);
        (self.colors, self.light) = (colors, light);
    }

    /// The cover in a rounded rectangle, its middle cropped to fill it. `size`: the cover's
    /// pixels.
    pub fn picture(&mut self, r: [f32; 4], radius: f32, size: [f32; 2]) {
        // Crop the longer side so the picture fills `r` without stretching.
        let (fx, fy) = ((r[2] / r[3]) / (size[0] / size[1]), (r[3] / r[2]) / (size[1] / size[0]));
        let (w, h) = if fx < 1.0 { (fx, 1.0) } else { (1.0, fy) };
        let radius = radius * self.round;
        self.push(r, [(1.0 - w) / 2.0, (1.0 - h) / 2.0, (1.0 + w) / 2.0, (1.0 + h) / 2.0], [1.0; 4], [radius, 2.0, 0.0, f32::from(self.muted)]);
        self.solid(r, radius);
    }

    /// A square picture cut round and turned by `angle` radians: a record.
    pub fn record(&mut self, r: [f32; 4], angle: f32) {
        self.push(r, [0.0, 0.0, 1.0, 1.0], [1.0; 4], [r[2] / 2.0, 2.0, angle, f32::from(self.muted)]);
        self.solid(r, r[2] / 2.0);
    }

    /// Notes something the rain can land on: what is seen of `r`, if it is big enough to hold water.
    fn solid(&mut self, r: [f32; 4], radius: f32) {
        let (x, y) = (r[0] + self.shift[0], r[1] + self.shift[1]);
        let c = self.clip.unwrap_or(NO_CLIP);
        let (x0, y0) = (x.max(c[0]), y.max(c[1]));
        let (w, h) = ((x + r[2]).min(c[0] + c[2]) - x0, (y + r[3]).min(c[1] + c[3]) - y0);
        if self.fade > 0.1 && w >= 20.0 * self.k && h >= 18.0 * self.k {
            self.obstacles.push(([x0, y0, w, h], radius.min(w.min(h) / 2.0)));
        }
    }

    /// Whether song `id`'s small cover is in the atlas.
    pub fn has_thumb(&self, id: &str) -> bool {
        self.thumb_of.contains_key(id)
    }

    /// Puts song `id`'s small cover (`THUMB` x `THUMB`, RGBA) into the next tile, in place
    /// of the oldest one; returns the song whose cover that was, if any.
    pub fn put_thumb(&mut self, queue: &wgpu::Queue, id: String, px: &[u8]) -> Option<String> {
        self.images_changed = true;
        let tile = self.next_thumb;
        self.next_thumb = (tile + 1) % (THUMBS * THUMBS);
        let gone = self.thumb_of.iter().find(|(_, t)| **t == tile).map(|(id, _)| id.clone());
        if let Some(g) = &gone {
            self.thumb_of.remove(g);
        }
        let (x, y) = (tile % THUMBS * THUMB, tile / THUMBS * THUMB);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.thumbs, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(THUMB * 4), rows_per_image: Some(THUMB) },
            wgpu::Extent3d { width: THUMB, height: THUMB, depth_or_array_layers: 1 },
        );
        self.thumb_of.insert(id, tile);
        gone
    }

    /// Song `id`'s small cover in a rounded rectangle; nothing if it isn't in yet.
    pub fn thumb(&mut self, r: [f32; 4], radius: f32, id: &str) {
        let Some(&tile) = self.thumb_of.get(id) else { return };
        let n = THUMBS as f32;
        let (u, v) = ((tile % THUMBS) as f32 / n, (tile / THUMBS) as f32 / n);
        // Half a pixel in from the tile's edge, so the neighbours don't bleed in.
        let e = 0.5 / (THUMB * THUMBS) as f32;
        let radius = radius * self.round;
        self.push(r, [u + e, v + e, u + 1.0 / n - e, v + 1.0 / n - e], [1.0; 4], [radius, 3.0, 0.0, f32::from(self.muted)]);
        self.solid(r, radius);
    }

    pub fn border(&mut self, r: [f32; 4], radius: f32, width: f32, color: [f32; 4]) {
        let extra = [radius * self.round, 0.0, width, 0.0];
        let Some([red, green, blue]) = self.frame else { return self.push(r, [0.0; 4], color, extra) };
        // The frame's colour as it is, and strong enough to be seen where the layout's was faint.
        let (colors, light) = (self.colors.take(), std::mem::take(&mut self.light));
        self.push(r, [0.0; 4], [red, green, blue, (color[3] * 3.0).min(0.85)], extra);
        (self.colors, self.light) = (colors, light);
    }

    /// `text` laid out once at `size` (logical pixels) and kept; at most 512 kept.
    fn layout(&mut self, fonts: &mut FontSystem, text: &str, size: f32) -> &Buffer {
        let px = size * self.k;
        let key = (text.to_string(), px.to_bits(), self.bold);
        if !self.layouts.contains_key(&key) {
            if self.layouts.len() > 512 {
                self.layouts.clear();
            }
            let mut buf = Buffer::new(fonts, Metrics::new(px, px * 1.3));
            buf.set_wrap(Wrap::None);
            buf.set_size(None, None);
            let weight = if self.bold { Weight::BOLD } else { Weight::NORMAL };
            buf.set_text(text, &Attrs::new().family(Family::Name(self.font)).weight(weight), Shaping::Advanced, None);
            buf.shape_until_scroll(fonts, false);
            self.layouts.insert(key.clone(), buf);
        }
        &self.layouts[&key]
    }

    /// The width and height `text` takes at `size`, in physical pixels.
    pub fn measure(&mut self, fonts: &mut FontSystem, text: &str, size: f32) -> [f32; 2] {
        let buf = self.layout(fonts, text, size);
        let w = buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        let h = buf.layout_runs().map(|r| r.line_top + r.line_height).fold(0.0, f32::max);
        [w, h]
    }

    /// `text` with its top-left at (x, y) in physical pixels. Letters past `max_w` are left out.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, fonts: &mut FontSystem, text: &str, x: f32, y: f32, size: f32, color: [f32; 4], max_w: f32) {
        self.text_scaled(fonts, text, x, y, size, 1.0, color, max_w);
    }

    /// `text` with its letters cut at `size` and drawn `scale` times that. At 1 they sit on whole
    /// pixels; otherwise the line is placed as one piece and unrounded, so it can grow smoothly.
    #[allow(clippy::too_many_arguments)]
    pub fn text_scaled(&mut self, fonts: &mut FontSystem, text: &str, x: f32, y: f32, size: f32, scale: f32, color: [f32; 4], max_w: f32) {
        let whole = scale == 1.0;
        let (ox, oy) = if whole { (x, y) } else { (0.0, 0.0) };
        let max_w = max_w / scale;
        let mut pens = Vec::new();
        for run in self.layout(fonts, text, size).layout_runs() {
            // A right-to-left line starts on the right, so a too-long one keeps its right end.
            let off = if run.rtl { (max_w - run.line_w).min(0.0) } else { 0.0 };
            for g in run.glyphs {
                if !fits(g.x + off, g.w, max_w) {
                    continue;
                }
                let p = g.physical((ox + off, oy), 1.0);
                pens.push((p.cache_key, p.x as f32, p.y as f32 + run.line_y));
            }
        }
        for (key, px, py) in pens {
            let Some(g) = self.glyph(fonts, key) else { continue };
            let [qx, qy, qw, qh] = [px + g.left, py - g.top, g.w, g.h];
            let quad = if whole { [qx, qy, qw, qh] } else { [x + qx * scale, y + qy * scale, qw * scale, qh * scale] };
            self.push_at(quad, g.uv, color, [0.0, 1.0, 0.0, 0.0], whole);
        }
    }

    /// A letter's place in the atlas, cut the first time it's drawn.
    fn glyph(&mut self, fonts: &mut FontSystem, key: CacheKey) -> Option<Glyph> {
        if let Some(g) = self.glyphs.get(&key) {
            return *g;
        }
        let img = self.swash.get_image_uncached(fonts, key)?;
        let (w, h) = (img.placement.width, img.placement.height);
        // Colour letters (emoji) come as RGBA: their alpha is kept as the mask.
        let mask: Vec<u8> = match img.content {
            SwashContent::Mask => img.data,
            SwashContent::Color => img.data.as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
            SwashContent::SubpixelMask => img.data.as_chunks::<4>().0.iter().map(|p| p[1]).collect(),
        };
        let g = (w > 0 && h > 0).then(|| Glyph { uv: self.place(w, h, mask), left: img.placement.left as f32, top: img.placement.top as f32, w: w as f32, h: h as f32 });
        self.glyphs.insert(key, g);
        g
    }

    /// Puts a `w` x `h` alpha mask into the atlas; its uv.
    fn place(&mut self, w: u32, h: u32, mask: Vec<u8>) -> [f32; 4] {
        if self.shelf[0] + w + 1 > ATLAS {
            self.shelf = [0, self.shelf[1] + self.shelf[2] + 1, 0];
        }
        if self.shelf[1] + h + 1 > ATLAS {
            // Defer clearing until the start of the next frame so quads already emitted this
            // frame keep valid UVs in the atlas.
            self.atlas_full = true;
            return [0.0; 4];
        }
        let [x, y, row] = self.shelf;
        self.shelf = [x + w + 1, y, row.max(h)];
        self.uploads.push(([x, y, w, h], mask));
        let a = ATLAS as f32;
        [x as f32 / a, y as f32 / a, (x + w) as f32 / a, (y + h) as f32 / a]
    }

    /// An SVG icon in `r` (square), in `color`. Cut once per size into the atlas.
    pub fn icon(&mut self, svg: &'static str, r: [f32; 4], color: [f32; 4]) {
        let px = r[2].round().clamp(1.0, 256.0) as u32;
        let key = (svg.as_ptr() as usize, px);
        let uv = match self.icons.get(&key) {
            Some(uv) => *uv,
            None => {
                let uv = rasterize(svg, px).map(|mask| self.place(px, px, mask));
                self.icons.insert(key, uv);
                uv
            }
        };
        if let Some(uv) = uv {
            self.push([r[0], r[1], px as f32, px as f32], uv, color, [0.0, 1.0, 0.0, 0.0]);
        }
    }

    pub fn hovered(&self, r: [f32; 4]) -> bool {
        !self.modal
            && !(self.shield && self.layer == CONTENT)
            && self.clip.is_none_or(|c| inside(c, self.mouse))
            && inside([r[0] + self.shift[0], r[1] + self.shift[1], r[2], r[3]], self.mouse)
    }

    /// `r` takes clicks: the scene behind it doesn't get them.
    pub fn claim(&mut self, r: [f32; 4]) {
        let mut rect = [r[0] + self.shift[0], r[1] + self.shift[1], r[2], r[3]];
        if let Some(c) = self.clip {
            let x0 = rect[0].max(c[0]);
            let y0 = rect[1].max(c[1]);
            let x1 = (rect[0] + rect[2]).min(c[0] + c[2]);
            let y1 = (rect[1] + rect[3]).min(c[1] + c[3]);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            rect = [x0, y0, x1 - x0, y1 - y0];
        }
        self.rects.push(rect);
    }

    /// A rounded button with `label` in its middle; true when it was pressed this frame.
    pub fn button(&mut self, fonts: &mut FontSystem, r: [f32; 4], label: &str) -> bool {
        self.claim(r);
        let hover = self.hovered(r);
        let shade = if hover && self.down { 0.30 } else if hover { 0.22 } else { 0.14 };
        self.rect(r, 10.0 * self.k, [1.0, 1.0, 1.0, shade]);
        self.solid(r, 10.0 * self.k);
        self.border(r, 10.0 * self.k, 1.0 * self.k, [1.0, 1.0, 1.0, 0.18]);
        let [w, h] = self.measure(fonts, label, 15.0);
        self.text(fonts, label, r[0] + (r[2] - w) / 2.0, r[1] + (r[3] - h) / 2.0, 15.0, [1.0; 4], f32::MAX);
        hover && self.pressed
    }

    pub fn is_active(&self, id: u64) -> bool {
        self.active == Some(id)
    }

    /// Clears pressed/drag state when the window loses focus so a drag released outside never sticks.
    pub fn cancel_drag(&mut self) {
        self.down = false;
        self.active = None;
    }

    /// Click or drag a horizontal bar (e.g. seek bar) without drawing a slider knob; true only when `value` changes.
    pub fn drag_bar(&mut self, id: u64, hit: [f32; 4], bar_x: f32, bar_w: f32, value: &mut f32) -> bool {
        self.claim(hit);
        if self.hovered(hit) && self.pressed {
            self.active = Some(id);
        }
        step_slider(id, &mut self.active, self.down, self.pressed, self.mouse[0], bar_x + self.shift[0], bar_w, value)
    }

    /// A slider from 0 to 1; true while it's being moved. Click or drag anywhere on it (including the knob).
    pub fn slider(&mut self, id: u64, r: [f32; 4], value: &mut f32) -> bool {
        let k = self.k;
        let hit = slider_hit(r, k);
        let moved = self.drag_bar(id, hit, r[0], r[2], value);
        let track = [r[0], r[1] + r[3] / 2.0 - 2.0 * k, r[2], 4.0 * k];
        self.rect(track, 2.0 * k, [0.0, 0.0, 0.0, 0.35]);
        self.rect(track, 2.0 * k, [1.0, 1.0, 1.0, 0.22]);
        self.accent_rect([track[0], track[1], track[2] * *value, track[3]], 2.0 * k, 0.90);
        let knob = 14.0 * k * if self.active == Some(id) { 1.2 } else { 1.0 };
        let kx = r[0] + r[2] * *value - knob / 2.0;
        let ky = r[1] + r[3] / 2.0 - knob / 2.0;
        self.rect([kx - 1.0 * k, ky - 1.0 * k, knob + 2.0 * k, knob + 2.0 * k], (knob + 2.0 * k) / 2.0, [0.0, 0.0, 0.0, 0.38]);
        self.rect([kx, ky, knob, knob], knob / 2.0, [1.0; 4]);
        moved
    }

    /// A one-line text field with cursor movement, selection and clipboard copy/cut/paste;
    /// true when Enter was pressed in it. A click on it takes the keyboard; a click elsewhere
    /// gives it back.
    pub fn field(&mut self, fonts: &mut FontSystem, id: u64, r: [f32; 4], text: &mut String, hint: &str) -> bool {
        self.field_of(fonts, id, r, text, hint, false)
    }

    /// A [`Ui::field`] for a key or a password: dots on screen, and no copy or cut.
    pub fn secret_field(&mut self, fonts: &mut FontSystem, id: u64, r: [f32; 4], text: &mut String, hint: &str) -> bool {
        self.field_of(fonts, id, r, text, hint, true)
    }

    fn field_of(&mut self, fonts: &mut FontSystem, id: u64, r: [f32; 4], text: &mut String, hint: &str, secret: bool) -> bool {
        self.claim(r);
        let hover = self.hovered(r);
        if self.pressed {
            if hover {
                if self.focus != Some(id) {
                    self.focus = Some(id);
                    self.caret = text.len();
                    self.anchor = text.len();
                } else {
                    self.caret = text.len();
                    self.anchor = text.len();
                }
            } else if self.focus == Some(id) {
                self.focus = None;
            }
        }
        let focused = self.focus == Some(id);
        let mut entered = false;
        if focused {
            let mut input = FieldInput {
                typed: &self.typed,
                backspace: self.backspace,
                delete: self.delete,
                left: self.key_left,
                right: self.key_right,
                home: self.key_home,
                end: self.key_end,
                select_all: self.select_all,
                copy: self.copy,
                cut: self.cut,
                paste: self.paste,
                shift: self.shift_key,
                secret,
            };
            let pasted = if input.paste { paste_text() } else { None };
            if let Some(copied) = apply_field_edit(text, &mut self.caret, &mut self.anchor, &mut input, pasted.as_deref()) {
                copy_text(&copied);
            }
            entered = self.enter;
        }
        let k = self.k;
        self.rect(r, 10.0 * k, [0.0, 0.0, 0.0, if focused { 0.45 } else { 0.30 }]);
        self.border(r, 10.0 * k, 1.0 * k, [1.0, 1.0, 1.0, if focused { 0.5 } else { 0.18 }]);
        let (line, color) = if text.is_empty() { (hint.to_string(), [1.0, 1.0, 1.0, 0.45]) } else { (shown(text, secret).into_owned(), [1.0; 4]) };
        let [_, h] = self.measure(fonts, &line, 15.0);
        let pad = 12.0 * k;
        let max_w = (r[2] - 2.0 * pad).max(1.0);
        let y = r[1] + (r[3] - h) / 2.0;
        if focused && !text.is_empty() {
            let (s0, s1) = sel_range(self.caret, self.anchor, text);
            if s0 < s1 {
                let x0 = self.measure(fonts, &shown(&text[..s0], secret), 15.0)[0].min(max_w);
                let x1 = self.measure(fonts, &shown(&text[..s1], secret), 15.0)[0].min(max_w);
                if x1 > x0 {
                    self.rect([r[0] + pad + x0, y, x1 - x0, h], 3.0 * k, [0.35, 0.62, 1.0, 0.45]);
                }
            }
        }
        self.text(fonts, &line, r[0] + pad, y, 15.0, color, max_w);
        if focused {
            let cx = clamp_char(text, self.caret);
            let w = if text.is_empty() { 0.0 } else { self.measure(fonts, &shown(&text[..cx], secret), 15.0)[0] };
            let x = (r[0] + pad + w).min(r[0] + r[2] - pad);
            self.rect([x, y, 1.5 * k, h], 0.0, [1.0; 4]);
        }
        entered
    }

    /// A popup menu drawn over everything at `pos`, kept inside `bounds` (`[sw, sh]`).
    /// Returns the index of the clicked item, if any.
    pub fn menu(&mut self, fonts: &mut FontSystem, pos: [f32; 2], bounds: [f32; 2], items: &[&str], glass: bool) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        // Nothing under the menu turns the menu's own words.
        self.marked.clear();
        // The menu is what the rest is standing still for.
        self.modal = false;
        let k = self.k;
        let pad = 6.0 * k;
        let item_h = 34.0 * k;
        let text_w = items.iter().map(|s| self.measure(fonts, s, 15.0)[0]).fold(0.0f32, f32::max);
        let w = (text_w + 32.0 * k).max(160.0 * k);
        let h = pad * 2.0 + items.len() as f32 * item_h;
        let x = pos[0].clamp(8.0 * k, (bounds[0] - w - 8.0 * k).max(8.0 * k));
        let y = pos[1].clamp(8.0 * k, (bounds[1] - h - 8.0 * k).max(8.0 * k));
        let card = [x, y, w, h];
        self.claim(card);
        let layer = std::mem::replace(&mut self.layer, MENU);
        if glass {
            // The glass shader draws the pane, under these words.
            self.menu_card = Some([x + self.shift[0], y + self.shift[1], w, h]);
        } else {
            // Nearly solid: blending is linear, so even 6% of a white title behind reads as text.
            self.rect(card, 12.0 * k, [0.10, 0.10, 0.12, 0.99]);
            self.border(card, 12.0 * k, 1.0 * k, [1.0, 1.0, 1.0, 0.18]);
        }
        let mut picked = None;
        for (i, label) in items.iter().enumerate() {
            let ir = [x + pad, y + pad + i as f32 * item_h, w - 2.0 * pad, item_h];
            let hover = self.hovered(ir);
            if hover {
                self.rect(ir, 8.0 * k, [1.0, 1.0, 1.0, 0.14]);
            }
            let th = self.measure(fonts, label, 15.0)[1];
            self.text(fonts, label, ir[0] + 12.0 * k, ir[1] + (item_h - th) / 2.0, 15.0, [1.0; 4], ir[2] - 24.0 * k);
            if hover && self.pressed {
                picked = Some(i);
            }
        }
        self.layer = layer;
        picked
    }

    // Atlas writes can change pixels even if all draw commands match.
    pub(crate) fn layers_unchanged(&mut self, over: bool) -> bool {
        let mut same = !std::mem::take(&mut self.images_changed) && self.uploads.is_empty();
        for i in CONTENT..=if over { OVER } else { CONTENT } {
            if self.saved[i] != self.quads[i] {
                self.saved[i].clone_from(&self.quads[i]);
                same = false;
            }
        }
        same
    }

    /// Draws `layer`'s quads onto `target` (`size` pixels), over what's there. Letters cut this
    /// frame go into the atlas first.
    pub fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, size: [f32; 2], layer: usize) {
        for ([x, y, w, h], px) in self.uploads.drain(..) {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.atlas, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                &px,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        }
        let quads = &self.quads[layer];
        if quads.is_empty() {
            return;
        }
        queue.write_buffer(&self.screen[layer], 0, bytemuck::cast_slice(&[size[0], size[1], 0.0, 0.0]));
        if quads.len() > self.cap[layer] {
            self.cap[layer] = quads.len().next_power_of_two();
            self.buf[layer] = quad_buffer(device, self.cap[layer]);
        }
        queue.write_buffer(&self.buf[layer], 0, bytemuck::cast_slice(quads));
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ui"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind[layer], &[]);
        pass.set_vertex_buffer(0, self.buf[layer].slice(..));
        pass.draw(0..6, 0..quads.len() as u32);
    }

    /// The frame is drawn: its widgets now take the clicks.
    pub fn end(&mut self) {
        self.last_rects = std::mem::take(&mut self.rects);
    }

    /// The widgets have taken this frame's input: clear it (also when the frame isn't drawn,
    /// so a letter or a press isn't taken twice).
    pub fn consumed(&mut self) {
        self.pressed = false;
        self.released = false;
        self.typed.clear();
        self.backspace = false;
        self.delete = false;
        self.enter = false;
        self.key_left = false;
        self.key_right = false;
        self.key_home = false;
        self.key_end = false;
        self.select_all = false;
        self.copy = false;
        self.cut = false;
        self.paste = false;
    }
}

struct FieldInput<'a> {
    typed: &'a str,
    backspace: bool,
    delete: bool,
    left: bool,
    right: bool,
    home: bool,
    end: bool,
    select_all: bool,
    copy: bool,
    cut: bool,
    paste: bool,
    shift: bool,
    /// A secret (an API key): nothing of it may leave through copy or cut.
    secret: bool,
}

/// `s` as a field draws it: a secret one as a dot for each character.
fn shown(s: &str, secret: bool) -> std::borrow::Cow<'_, str> {
    if secret { "•".repeat(s.chars().count()).into() } else { s.into() }
}

fn clamp_char(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn prev_char(s: &str, idx: usize) -> usize {
    let i = clamp_char(s, idx);
    s[..i].char_indices().next_back().map_or(0, |(p, _)| p)
}

fn next_char(s: &str, idx: usize) -> usize {
    let i = clamp_char(s, idx);
    s[i..].chars().next().map_or(s.len(), |c| i + c.len_utf8())
}

fn sel_range(caret: usize, anchor: usize, s: &str) -> (usize, usize) {
    let a = clamp_char(s, caret);
    let b = clamp_char(s, anchor);
    if a <= b { (a, b) } else { (b, a) }
}

/// Applies cursor movement, selection and edits to `text`. Returns text to copy if Copy/Cut ran.
fn apply_field_edit(text: &mut String, caret: &mut usize, anchor: &mut usize, input: &mut FieldInput<'_>, pasted: Option<&str>) -> Option<String> {
    *caret = clamp_char(text, *caret);
    *anchor = clamp_char(text, *anchor);
    let mut copied = None;
    if input.secret {
        (input.copy, input.cut) = (false, false);
    }

    if input.select_all {
        *anchor = 0;
        *caret = text.len();
    }
    if input.copy {
        let (a, b) = sel_range(*caret, *anchor, text);
        if a < b {
            copied = Some(text[a..b].to_string());
        }
    }
    if input.cut {
        let (a, b) = sel_range(*caret, *anchor, text);
        if a < b {
            copied = Some(text[a..b].to_string());
            text.replace_range(a..b, "");
            *caret = a;
            *anchor = a;
        }
    }
    if let Some(clip) = pasted {
        let clean: String = clip.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        if !clean.is_empty() {
            let (a, b) = sel_range(*caret, *anchor, text);
            text.replace_range(a..b, &clean);
            *caret = a + clean.len();
            *anchor = *caret;
        }
    }
    if !input.typed.is_empty() {
        let (a, b) = sel_range(*caret, *anchor, text);
        text.replace_range(a..b, input.typed);
        *caret = a + input.typed.len();
        *anchor = *caret;
    }
    if input.backspace {
        let (a, b) = sel_range(*caret, *anchor, text);
        if a < b {
            text.replace_range(a..b, "");
            *caret = a;
            *anchor = a;
        } else if *caret > 0 {
            let p = prev_char(text, *caret);
            text.replace_range(p..*caret, "");
            *caret = p;
            *anchor = p;
        }
    }
    if input.delete {
        let (a, b) = sel_range(*caret, *anchor, text);
        if a < b {
            text.replace_range(a..b, "");
            *caret = a;
            *anchor = a;
        } else if *caret < text.len() {
            let n = next_char(text, *caret);
            text.replace_range(*caret..n, "");
            *anchor = *caret;
        }
    }
    if input.left {
        let (a, b) = sel_range(*caret, *anchor, text);
        if !input.shift && a < b {
            *caret = a;
            *anchor = a;
        } else {
            *caret = prev_char(text, *caret);
            if !input.shift {
                *anchor = *caret;
            }
        }
    }
    if input.right {
        let (a, b) = sel_range(*caret, *anchor, text);
        if !input.shift && a < b {
            *caret = b;
            *anchor = b;
        } else {
            *caret = next_char(text, *caret);
            if !input.shift {
                *anchor = *caret;
            }
        }
    }
    if input.home {
        *caret = 0;
        if !input.shift {
            *anchor = 0;
        }
    }
    if input.end {
        *caret = text.len();
        if !input.shift {
            *anchor = text.len();
        }
    }
    copied
}

#[cfg(windows)]
pub fn copy_text(s: &str) {
    crate::win::copy_text_to_clipboard(s);
}

#[cfg(windows)]
pub fn paste_text() -> Option<String> {
    crate::win::paste_text_from_clipboard()
}

#[cfg(not(windows))]
pub fn copy_text(_s: &str) {}

#[cfg(not(windows))]
pub fn paste_text() -> Option<String> {
    None
}

/// `svg` drawn `px` square; its alpha as a mask.
fn rasterize(svg: &str, px: u32) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_str(svg, &Default::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px)?;
    let s = px as f32 / tree.size().width().max(tree.size().height());
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(s, s), &mut pixmap.as_mut());
    Some(pixmap.data().as_chunks::<4>().0.iter().map(|p| p[3]).collect())
}

fn quad_buffer(device: &wgpu::Device, quads: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (quads * 80) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
}

fn inside(r: [f32; 4], p: [f32; 2]) -> bool {
    p[0] >= r[0] && p[1] >= r[1] && p[0] <= r[0] + r[2] && p[1] <= r[1] + r[3]
}

fn slider_hit(r: [f32; 4], k: f32) -> [f32; 4] {
    [r[0] - 10.0 * k, r[1] - 4.0 * k, r[2] + 20.0 * k, r[3] + 8.0 * k]
}

#[allow(clippy::too_many_arguments)] // one slider's whole state, kept pure for its test
fn step_slider(id: u64, active: &mut Option<u64>, down: bool, pressed: bool, mouse_x: f32, left: f32, width: f32, value: &mut f32) -> bool {
    if *active != Some(id) {
        return false;
    }
    let mut moved = false;
    if down || pressed {
        let next = ((mouse_x - left) / width.max(1.0)).clamp(0.0, 1.0);
        if (next - *value).abs() > 1e-4 {
            *value = next;
            moved = true;
        }
    }
    if !down {
        *active = None;
    }
    moved
}

/// The inks of a colour theme. Its background is painted by the glass, its accent by [`Ui::accent_rect`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub text: [f32; 3],
    /// Faint words (artists, notes).
    pub dim: [f32; 3],
    /// Popups and menus.
    pub raised: [f32; 3],
}

/// Like [`adapt_light_color`], into a theme's colours: white drawing takes its ink, dark popups and
/// dark words on light buttons take its raised colour; covers and vivid colours stay.
fn adapt_palette(c: [f32; 4], kind: f32, p: &Colors) -> [f32; 4] {
    let max = c[0].max(c[1]).max(c[2]);
    let min = c[0].min(c[1]).min(c[2]);
    if kind >= 1.5 || max - min >= 0.14 {
        return c;
    }
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let paint = |[r, g, b]: [f32; 3], a: f32| [r, g, b, a];
    if kind > 0.5 {
        // Words and icons. Faint white slides to the dim colour, which is already soft by itself.
        if luma > 0.45 {
            let t = ((c[3] - 0.45) / 0.45).clamp(0.0, 1.0);
            // Faintness is the dim ink's job: the word itself is solid unless it is fading away.
            paint(std::array::from_fn(|i| p.dim[i] + (p.text[i] - p.dim[i]) * t), (c[3] * 3.0).min(1.0))
        } else if c[3] > 0.65 {
            paint(p.raised, c[3])
        } else {
            c
        }
    } else if luma > 0.65 {
        paint(p.text, c[3])
    } else if luma < 0.25 && c[3] > 0.65 {
        paint(p.raised, c[3])
    } else {
        c
    }
}

/// Maps dark-theme neutral quads to crisp dark-on-light equivalents for Light Mode while leaving
/// album art (`kind >= 1.5`) and saturated accents (liked heart, etc.) unchanged.
fn adapt_light_color(c: [f32; 4], kind: f32) -> [f32; 4] {
    if kind >= 1.5 {
        return c;
    }
    let max = c[0].max(c[1]).max(c[2]);
    let min = c[0].min(c[1]).min(c[2]);
    if max - min >= 0.14 {
        return c;
    }
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    if kind > 0.5 {
        // Glyphs & SVG icons: white/light text -> charcoal ink; dark drop shadows -> soft tint.
        if luma > 0.45 {
            [0.08, 0.09, 0.12, (c[3] * 1.15).clamp(0.0, 1.0)]
        } else {
            [0.0, 0.0, 0.0, c[3] * 0.16]
        }
    } else if luma < 0.25 && c[3] > 0.65 {
        // Opaque dark popups (search, volume, toast, context menu, mini-player) -> frosted white.
        [0.97, 0.975, 0.99, c[3]]
    } else if luma > 0.65 {
        // Translucent white cards, buttons, borders, and active slider fills -> cool slate ink.
        [0.07, 0.08, 0.12, (c[3] * 1.15).min(0.92)]
    } else if luma < 0.25 {
        // Subtle dark overlays (slider troughs, hover shadows) -> lighter neutral trough.
        [0.0, 0.0, 0.0, c[3] * 0.45]
    } else {
        c
    }
}

/// The letter at `x`, `w` wide, is inside a line of `max_w`. Half a pixel is allowed: places are
/// sums, and the last letter of a right-to-left line may add up to a hair under 0.
fn fits(x: f32, w: f32, max_w: f32) -> bool {
    x >= -0.5 && x + w <= max_w + 0.5
}

#[cfg(test)]
mod tests {
    /// Arabic ends at 0, which adds up to a hair under it at some sizes: that letter still shows.
    #[test]
    fn arabic_keeps_its_last_letter() {
        use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping};
        let mut fonts = FontSystem::new();
        let mut lost = Vec::new();
        for text in ["نسم علينا الهوى", "زيديني عشقاً", "أم كلثوم", "كاظم الساهر", "ألف ليلة وليلة"] {
            for size in 20..=120 {
                let px = size as f32 * 0.5;
                let mut buf = Buffer::new(&mut fonts, Metrics::new(px, px * 1.3));
                buf.set_size(None, None);
                buf.set_text(text, &Attrs::new().family(Family::Name("Segoe UI")), Shaping::Advanced, None);
                buf.shape_until_scroll(&mut fonts, false);
                for run in buf.layout_runs() {
                    let gone = run.glyphs.iter().filter(|g| !super::fits(g.x, g.w, run.line_w)).count();
                    if gone > 0 {
                        lost.push(format!("{text} at {px}: {gone}"));
                    }
                }
            }
        }
        assert!(lost.is_empty(), "{} cut, like {:?}", lost.len(), &lost[..lost.len().min(3)]);
        assert!(!super::fits(-3.0, 8.0, 100.0) && !super::fits(95.0, 8.0, 100.0), "a letter really outside is left out");
    }

    #[test]
    fn a_theme_recolours_white_drawing_and_leaves_pictures_and_colours() {
        let p = super::Colors { text: [0.3, 0.29, 0.26], dim: [0.42, 0.4, 0.36], raised: [0.8, 0.78, 0.69] };
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        // Solid words take the text colour, faint ones the dim colour, at least as visible as before.
        assert_eq!(super::adapt_palette(white(1.0), 1.0, &p), [0.3, 0.29, 0.26, 1.0]);
        let faint = super::adapt_palette(white(0.4), 1.0, &p);
        assert_eq!(faint[..3], p.dim);
        assert!(faint[3] >= 0.4);
        // Dark words on a light button now sit on an ink fill: they take the raised colour.
        assert_eq!(super::adapt_palette([0.0, 0.0, 0.0, 0.9], 1.0, &p), [0.8, 0.78, 0.69, 0.9]);
        // Cards: white film becomes ink film, a dark popup the raised colour, a shadow stays.
        assert_eq!(super::adapt_palette(white(0.2), 0.0, &p), [0.3, 0.29, 0.26, 0.2]);
        assert_eq!(super::adapt_palette([0.05, 0.05, 0.08, 0.9], 0.0, &p), [0.8, 0.78, 0.69, 0.9]);
        assert_eq!(super::adapt_palette([0.0, 0.0, 0.0, 0.3], 0.0, &p), [0.0, 0.0, 0.0, 0.3]);
        // A cover and a red heart are left alone.
        assert_eq!(super::adapt_palette(white(1.0), 2.0, &p), white(1.0));
        assert_eq!(super::adapt_palette([0.9, 0.2, 0.3, 1.0], 1.0, &p), [0.9, 0.2, 0.3, 1.0]);
    }

    #[test]
    fn slider_handles_quick_click_knob_edges_and_shift() {
        let r = [100.0, 50.0, 200.0, 24.0];
        let hit = super::slider_hit(r, 1.0);
        // Clicking the left edge of the knob at value = 0 still hits.
        assert!(super::inside(hit, [92.0, 62.0]));
        // Quick click (pressed=true, down=false in the same frame) updates value and releases active.
        let mut active = Some(10);
        let mut val = 0.0;
        assert!(super::step_slider(10, &mut active, false, true, 300.0, r[0] + 150.0, r[2], &mut val));
        assert!((val - 0.25).abs() < 1e-4);
        assert_eq!(active, None);
        // Holding still at the same position does not re-fire moved (no seek/save spam).
        active = Some(10);
        assert!(!super::step_slider(10, &mut active, true, false, 300.0, r[0] + 150.0, r[2], &mut val));
        assert_eq!(active, Some(10));
    }
    #[test]
    fn what_is_under_a_menu_or_panel_stays_still() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, _)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let picture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let mut ui = super::Ui::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb, &picture.create_view(&Default::default()));
        let mut fonts = cosmic_text::FontSystem::new();
        let card = [0.0, 0.0, 200.0, 200.0];
        ui.mouse = [50.0, 40.0];
        ui.begin(1.0);
        assert!(ui.hovered(card));

        ui.shield = true;
        ui.layer = super::CONTENT;
        assert!(!ui.hovered(card), "the page under a panel must not react");
        ui.layer = super::OVER;
        assert!(ui.hovered(card), "the panel's own widgets still do");

        ui.begin(1.0);
        ui.modal = true;
        assert!(!ui.hovered(card), "nothing under an open menu may react");
        ui.pressed = true;
        assert_eq!(ui.menu(&mut fonts, [10.0, 10.0], [800.0, 600.0], &["a", "b"], false), Some(0), "the menu itself still works");
    }

    #[test]
    fn a_scaled_line_is_the_same_line_around_its_own_corner() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, _)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let picture = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8UnormSrgb, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[] });
        let mut ui = super::Ui::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb, &picture.create_view(&Default::default()));
        let mut fonts = cosmic_text::FontSystem::new();
        // The box of the letters drawn: left, top, right, bottom.
        let mut drawn = |scale: f32| {
            ui.begin(1.0);
            ui.text_scaled(&mut fonts, "Cigarettes out the window", 100.0, 50.0, 60.0, scale, [1.0; 4], 2000.0);
            ui.quads[ui.layer].iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, q| [b[0].min(q[0]), b[1].min(q[1]), b[2].max(q[0] + q[2]), b[3].max(q[1] + q[3])])
        };
        let (full, half) = (drawn(1.0), drawn(0.5));
        for (i, corner) in [100.0, 50.0, 100.0, 50.0].into_iter().enumerate() {
            let want = corner + (full[i] - corner) * 0.5;
            assert!((half[i] - want).abs() <= 1.0, "side {i}: {} not {want}", half[i]);
        }
    }

    /// A theme with sharp corners: everything the layout rounds goes square, a record stays round.
    #[test]
    fn a_themes_corners_round_everything_but_a_record() {
        use super::Ui;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, _)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let picture = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[] }).create_view(&Default::default());
        let mut ui = Ui::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb, &picture);
        ui.begin(1.0);
        ui.round = 0.0;
        let r = [10.0, 10.0, 100.0, 100.0];
        ui.rect(r, 20.0, [1.0; 4]);
        ui.border(r, 20.0, 2.0, [1.0; 4]);
        ui.picture(r, 20.0, [1.0, 1.0]);
        ui.record(r, 0.3);
        // A quad is rect, uv, colour, then the corner radius.
        let radii: Vec<f32> = ui.quads[ui.layer].iter().map(|q| q[12]).collect();
        assert_eq!(radii, [0.0, 0.0, 0.0, 50.0]);
        ui.begin(1.0);
        ui.rect(r, 20.0, [1.0; 4]);
        assert_eq!(ui.quads[ui.layer][0][12], 20.0, "a new frame starts round again");
    }

    /// A painted theme's quiet words are its dim ink at full strength, not a ghost of it.
    #[test]
    fn quiet_words_keep_their_ink_on_a_painted_theme() {
        let p = super::Colors { text: [0.1; 3], dim: [0.2; 3], raised: [0.8; 3] };
        assert_eq!(super::adapt_palette([1.0, 1.0, 1.0, 0.5], 1.0, &p)[3], 1.0);
        assert!(super::adapt_palette([1.0, 1.0, 1.0, 0.05], 1.0, &p)[3] < 0.2, "a word fading out still fades");
    }

    /// A theme can frame covers in the song's colour and fade them.
    #[test]
    fn a_theme_frames_in_its_colour_and_fades_covers() {
        use super::Ui;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, _)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let picture = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[] }).create_view(&Default::default());
        let mut ui = Ui::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb, &picture);
        ui.begin(1.0);
        (ui.frame, ui.muted) = (Some([1.0, 0.0, 0.0]), true);
        let r = [10.0, 10.0, 100.0, 100.0];
        ui.border(r, 20.0, 2.0, [1.0, 1.0, 1.0, 0.2]);
        ui.picture(r, 20.0, [1.0, 1.0]);
        ui.record(r, 0.3);
        let q = &ui.quads[ui.layer];
        assert_eq!(q[0][8..11], [1.0, 0.0, 0.0]);
        assert!((q[0][11] - 0.6).abs() < 1e-6, "a faint border shows: {}", q[0][11]);
        assert_eq!([q[0][15], q[1][15], q[2][15]], [0.0, 1.0, 1.0], "only the covers fade");
        ui.begin(1.0);
        ui.border(r, 20.0, 2.0, [1.0, 1.0, 1.0, 0.2]);
        ui.picture(r, 20.0, [1.0, 1.0]);
        let q = &ui.quads[ui.layer];
        assert_eq!((q[0][8..12].to_vec(), q[1][15]), (vec![1.0, 1.0, 1.0, 0.2], 0.0), "a new frame starts plain");
    }

    /// A theme that inverts its chosen row: solid mark, the words on it in the other ink.
    #[test]
    fn words_on_the_chosen_row_turn_to_the_other_ink() {
        use super::Ui;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, _)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let picture = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[] }).create_view(&Default::default());
        let mut ui = Ui::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb, &picture);
        ui.begin(1.0);
        ui.invert = Some([[0.2; 3], [0.9; 3]]);
        let letter = |ui: &mut Ui, y: f32| ui.push([10.0, y, 8.0, 8.0], [0.0; 4], [1.0; 4], [0.0, 1.0, 0.0, 0.0]);
        let last = |ui: &Ui| ui.quads[ui.layer].last().unwrap()[8];
        ui.chosen([0.0, 0.0, 100.0, 20.0], 4.0, [1.0, 1.0, 1.0, 0.1]);
        assert_eq!(last(&ui), 0.2, "a solid mark");
        letter(&mut ui, 5.0);
        assert_eq!(last(&ui), 0.9, "on the row");
        letter(&mut ui, 50.0);
        assert_eq!(last(&ui), 1.0, "off the row");
        // A card drawn over the row has the row no more.
        ui.rect([0.0, 0.0, 200.0, 100.0], 8.0, [0.1, 0.1, 0.1, 0.96]);
        letter(&mut ui, 5.0);
        assert_eq!(last(&ui), 1.0);
        // A pale ink (night NieR's) is still a word, not a coloured mark like the liked heart.
        ui.colors = Some(super::Colors { text: [0.637, 0.611, 0.474], dim: [0.39, 0.37, 0.29], raised: [0.013, 0.012, 0.009] });
        ui.chosen([0.0, 0.0, 100.0, 20.0], 4.0, [1.0, 1.0, 1.0, 0.1]);
        letter(&mut ui, 5.0);
        assert_eq!(last(&ui), 0.9, "the mark's own ink, not the pale dim or text");
    }

    #[test]
    fn a_stand_ins_colours_are_kept_as_given() {
        use super::Ui;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return };
        let Ok((device, _)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { return };
        let picture = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[] }).create_view(&Default::default());
        let mut ui = Ui::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb, &picture);
        ui.begin(1.0);
        ui.colors = Some(super::Colors { text: [0.637, 0.611, 0.474], dim: [0.39, 0.37, 0.29], raised: [0.013, 0.012, 0.009] });
        let red = |ui: &Ui| ui.quads[ui.layer].last().unwrap()[8];
        ui.as_is(|ui| {
            ui.rect([0.0, 0.0, 8.0, 8.0], 0.0, [0.8, 0.8, 0.75, 1.0]);
            assert_eq!(red(ui), 0.8);
        });
        // And the theme is back afterwards.
        ui.rect([0.0, 0.0, 8.0, 8.0], 0.0, [0.8, 0.8, 0.75, 1.0]);
        assert_eq!(red(&ui), 0.637);
    }

    #[test]
    fn inside_includes_edges() {
        assert!(super::inside([10.0, 10.0, 5.0, 5.0], [15.0, 10.0]));
        assert!(!super::inside([10.0, 10.0, 5.0, 5.0], [15.1, 10.0]));
    }

    #[test]
    fn an_icon_becomes_a_mask() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M6 4l14 8-14 8z"/></svg>"#;
        let mask = super::rasterize(svg, 32).unwrap();
        assert_eq!(mask.len(), 32 * 32);
        // The triangle fills the middle, not the corner.
        assert!(mask[16 * 32 + 16] > 200 && mask[0] == 0);
    }

    #[test]
    fn a_secret_field_gives_nothing_to_the_clipboard_and_shows_dots() {
        let mut text = "sk-مفتاح".to_string();
        let (mut caret, mut anchor) = (text.len(), 0);
        for (copy, cut) in [(true, false), (false, true)] {
            let mut inp = super::FieldInput {
                typed: "",
                backspace: false,
                delete: false,
                left: false,
                right: false,
                home: false,
                end: false,
                select_all: false,
                copy,
                cut,
                paste: false,
                shift: false,
                secret: true,
            };
            assert_eq!(super::apply_field_edit(&mut text, &mut caret, &mut anchor, &mut inp, None), None);
            assert_eq!(text, "sk-مفتاح");
        }
        assert_eq!(super::shown("a€ب", true), "•••");
        assert_eq!(super::shown("a€ب", false), "a€ب");
    }

    #[test]
    fn field_selection_and_clipboard_edit() {
        let mut text = "مرحبا world".to_string();
        let (mut caret, mut anchor) = (text.len(), text.len());
        let empty = || super::FieldInput {
            typed: "",
            backspace: false,
            delete: false,
            left: false,
            right: false,
            home: false,
            end: false,
            select_all: false,
            copy: false,
            cut: false,
            paste: false,
            shift: false,
            secret: false,
        };
        // Select all & copy.
        let mut inp = super::FieldInput { select_all: true, copy: true, ..empty() };
        let copied = super::apply_field_edit(&mut text, &mut caret, &mut anchor, &mut inp, None);
        assert_eq!(copied.as_deref(), Some("مرحبا world"));
        assert_eq!((anchor, caret), (0, text.len()));

        // Paste replaces selection and strips newlines.
        let mut inp = super::FieldInput { paste: true, ..empty() };
        super::apply_field_edit(&mut text, &mut caret, &mut anchor, &mut inp, Some("فيروز\r\n"));
        assert_eq!(text, "فيروز");
        assert_eq!(caret, text.len());

        // Shift+Left selects last Arabic char, Cut removes and returns it.
        let mut inp = super::FieldInput { left: true, shift: true, ..empty() };
        super::apply_field_edit(&mut text, &mut caret, &mut anchor, &mut inp, None);
        let mut inp = super::FieldInput { cut: true, ..empty() };
        let cut = super::apply_field_edit(&mut text, &mut caret, &mut anchor, &mut inp, None);
        assert_eq!(cut.as_deref(), Some("ز"));
        assert_eq!(text, "فيرو");
    }

    #[test]
    fn light_mode_inverts_neutrals_and_keeps_art_and_accents() {
        // White text turns dark charcoal ink.
        let ink = super::adapt_light_color([1.0, 1.0, 1.0, 1.0], 1.0);
        assert!(ink[0] < 0.15 && ink[3] == 1.0);
        // Pink liked heart stays pink.
        let heart = [1.0, 0.45, 0.60, 1.0];
        assert_eq!(super::adapt_light_color(heart, 1.0), heart);
        // Album covers (kind 2.0 / 3.0) stay untouched.
        assert_eq!(super::adapt_light_color([1.0; 4], 2.0), [1.0; 4]);
        assert_eq!(super::adapt_light_color([1.0; 4], 3.0), [1.0; 4]);
        // Dark opaque popup flips to frosted white.
        let pop = super::adapt_light_color([0.07, 0.08, 0.11, 0.94], 0.0);
        assert!(pop[0] > 0.9 && pop[3] == 0.94);
        // White translucent card flips to subtle dark slate.
        let card = super::adapt_light_color([1.0, 1.0, 1.0, 0.08], 0.0);
        assert!(card[0] < 0.15 && card[3] > 0.08 && card[3] < 0.15);
    }
}
