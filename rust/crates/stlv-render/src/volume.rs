//! GPU volume rendering of medical scans: the scan is uploaded as a 3D texture and ray
//! marched in a fragment shader (composite with a transfer function, maximum intensity
//! projection, or a shaded threshold surface).

use std::sync::Arc;

use egui::mutex::RwLock;
use stlv_core::volume::VolumeData;

use crate::camera::{Camera, ViewPreset};
use crate::gpu::COLOR_FORMAT;
use crate::viewport::{
    DragMode, apply_drag, background_color, drag_mode, wheel_dolly_factor, wheel_notches,
};

/// Largest volume uploaded to the GPU (voxels; 2 bytes each). Bigger scans are halved.
const MAX_VOXELS: usize = 128 << 20;
/// WebGPU's guaranteed `max_texture_dimension_3d`.
const MAX_DIM: usize = 2048;
/// Ray-march step, in voxels.
const STEP_VOXELS: f64 = 0.5;
const MAX_STEPS: f64 = 4096.0;
/// Bytes written to the texture per `write_texture` call.
const UPLOAD_CHUNK: usize = 32 << 20;

/// How the volume is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VolumeMode {
    /// Semi-transparent, glowing tissue (front-to-back compositing).
    #[default]
    Volume,
    /// Maximum intensity projection (like an X-ray of the brightest structures).
    Mip,
    /// Shaded surface at the window's low value (like an isosurface).
    Surface,
}

impl VolumeMode {
    pub const ALL: [Self; 3] = [Self::Volume, Self::Mip, Self::Surface];

    pub fn label(self) -> &'static str {
        match self {
            Self::Volume => "Volume",
            Self::Mip => "MIP",
            Self::Surface => "Surface",
        }
    }

    fn shader_index(self) -> f32 {
        match self {
            Self::Volume => 0.0,
            Self::Mip => 1.0,
            Self::Surface => 2.0,
        }
    }
}

/// Window presets: CT presets use fixed Hounsfield ranges, `Auto` comes from the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumePreset {
    Bone,
    SoftTissue,
    Skin,
    Auto,
}

impl VolumePreset {
    pub const CT: [Self; 4] = [Self::Bone, Self::SoftTissue, Self::Skin, Self::Auto];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bone => "Bone",
            Self::SoftTissue => "Soft tissue",
            Self::Skin => "Skin",
            Self::Auto => "Auto",
        }
    }
}

/// A volume converted for the GPU (built off the UI thread with [`PreparedVolume::new`]).
pub struct PreparedVolume {
    /// Texture size (after any downsampling).
    pub dims: [u32; 3],
    /// Voxel size in mm (after any downsampling).
    pub spacing: [f64; 3],
    /// Size of the source volume.
    pub source_dims: [usize; 3],
    /// f16 values, normalised so `range` maps to 0..1.
    texels: Vec<u16>,
    /// Data values mapped to 0 and 1.
    pub range: (f32, f32),
    pub hounsfield: bool,
    pub y_up: bool,
    pub description: String,
    /// Window for [`VolumePreset::Auto`] (data units).
    auto_window: (f32, f32),
    /// Default window of the 2D slice view (data units).
    slice_window: (f32, f32),
}

impl PreparedVolume {
    pub fn new(volume: VolumeData) -> Self {
        let source_dims = volume.dims;
        let mut v = volume.downsampled_to(MAX_VOXELS);
        while v.dims.iter().any(|&d| d > MAX_DIM) {
            let half = v.dims.iter().product::<usize>() / 2;
            v = v.downsampled_to(half);
        }
        let range = if v.hounsfield {
            (-1024.0, v.quantile(0.9999).clamp(400.0, 3071.0))
        } else {
            let (lo, hi) = (v.quantile(0.0005), v.quantile(0.9995));
            if hi > lo { (lo, hi) } else { v.range() }
        };
        let auto_window = {
            // From a third of the way between the background and the brightest tissue.
            let (bg, hi) = (v.quantile(0.02), v.quantile(0.999));
            if hi > bg {
                (bg + (hi - bg) * 0.3, hi)
            } else {
                range
            }
        };
        // CT: the usual soft-tissue window (W 400, L 40); otherwise 0.5..99.5 percentiles.
        let slice_window = if v.hounsfield {
            (-160.0, 240.0)
        } else {
            let (lo, hi) = (v.quantile(0.005), v.quantile(0.995));
            if hi > lo { (lo, hi) } else { range }
        };
        let scale = 1.0 / (range.1 - range.0).max(1e-12);
        let texels = v
            .values
            .iter()
            .map(|&x| {
                f16_bits(if x.is_finite() {
                    (x - range.0) * scale
                } else {
                    0.0
                })
            })
            .collect();
        Self {
            dims: v.dims.map(|d| d as u32),
            spacing: v.spacing,
            source_dims,
            texels,
            range,
            hounsfield: v.hounsfield,
            y_up: v.y_up,
            description: v.description,
            auto_window,
            slice_window,
        }
    }

    /// World extent of the voxel centers (mm).
    pub fn bounds(&self) -> [[f64; 2]; 3] {
        [0, 1, 2].map(|i| [0.0, box_len(self.dims[i], self.spacing[i])])
    }

    /// The preset's window in data units.
    pub fn preset_window(&self, preset: VolumePreset) -> (f32, f32) {
        match preset {
            VolumePreset::Bone if self.hounsfield => (250.0, 1300.0),
            VolumePreset::SoftTissue if self.hounsfield => (-20.0, 350.0),
            VolumePreset::Skin if self.hounsfield => (-500.0, 300.0),
            _ => self.auto_window,
        }
    }
}

/// Box length along one axis; a single slice still gets one voxel of thickness.
fn box_len(n: u32, spacing: f64) -> f64 {
    (f64::from(n.max(2)) - 1.0) * spacing
}

/// IEEE half-float bits of `v` in 0..1 (round to nearest; tiny values flush to 0).
fn f16_bits(v: f32) -> u16 {
    let v = v.clamp(0.0, 1.0);
    if v < 6.2e-5 {
        return 0;
    }
    let b = v.to_bits();
    let exp = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let mant = b & 0x7f_ffff;
    let mut h = ((exp as u32) << 10) | (mant >> 13);
    if mant & 0x1000 != 0 {
        h += 1;
    }
    h as u16
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    cam_pos: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    fwd: [f32; 4],
    box_size: [f32; 4],
    tex_scale: [f32; 4],
    tex_offset: [f32; 4],
    window: [f32; 4],
    bg_top: [f32; 4],
    bg_bottom: [f32; 4],
    texel: [f32; 4],
}

struct GpuVolume {
    bind_group: wgpu::BindGroup,
    info: VolumeInfo,
}

/// What is shown, for labels and controls.
#[derive(Clone, Debug)]
pub struct VolumeInfo {
    pub dims: [u32; 3],
    pub spacing: [f64; 3],
    pub source_dims: [usize; 3],
    pub range: (f32, f32),
    pub hounsfield: bool,
    pub y_up: bool,
    pub description: String,
    auto_window: (f32, f32),
    slice_window: (f32, f32),
}

impl VolumeInfo {
    /// Number of z slices.
    pub fn slices(&self) -> u32 {
        self.dims[2].max(1)
    }

    fn bounds(&self) -> [[f64; 2]; 3] {
        [0, 1, 2].map(|i| [0.0, box_len(self.dims[i], self.spacing[i])])
    }

    pub fn preset_window(&self, preset: VolumePreset) -> (f32, f32) {
        match preset {
            VolumePreset::Bone if self.hounsfield => (250.0, 1300.0),
            VolumePreset::SoftTissue if self.hounsfield => (-20.0, 350.0),
            VolumePreset::Skin if self.hounsfield => (-500.0, 300.0),
            _ => self.auto_window,
        }
    }

    /// Presets offered for this volume (only "Auto" without Hounsfield units).
    pub fn presets(&self) -> &'static [VolumePreset] {
        if self.hounsfield {
            &VolumePreset::CT
        } else {
            &VolumePreset::CT[3..]
        }
    }
}

/// Interactive volume view (same mouse bindings as [`crate::Viewport3D`]).
pub struct VolumeView {
    device: wgpu::Device,
    queue: wgpu::Queue,
    egui_renderer: Arc<RwLock<egui_wgpu::Renderer>>,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,
    target: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    texture_id: Option<egui::TextureId>,
    volume: Option<GpuVolume>,
    camera: Camera,
    drag: Option<DragMode>,
    pub mode: VolumeMode,
    pub preset: VolumePreset,
    /// Window in data units: low..high maps to transparent..opaque (MIP: black..white;
    /// Surface: low is the threshold).
    pub window: (f32, f32),
    /// Opacity per sample at the top of the window (Volume mode).
    pub opacity: f32,
    pub shading: bool,
    /// Show one z slice in 2D instead of the 3D rendering.
    pub slice_mode: bool,
    /// The 2D view's slice (0-based z index).
    pub slice: u32,
    /// The 2D view's window in data units (black..white).
    pub slice_window: (f32, f32),
    /// Wheel notches not yet turned into whole slices.
    slice_scroll: f32,
    dirty: bool,
    last: Option<Uniforms>,
}

impl VolumeView {
    pub fn new(render_state: &egui_wgpu::RenderState) -> Self {
        let device = render_state.device.clone();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stlv volume"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/volume.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("stlv volume"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("stlv volume"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("stlv volume"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(COLOR_FORMAT.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("stlv volume uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("stlv volume"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            queue: render_state.queue.clone(),
            egui_renderer: render_state.renderer.clone(),
            pipeline,
            layout,
            uniforms,
            sampler,
            target: None,
            texture_id: None,
            volume: None,
            camera: Camera::default(),
            drag: None,
            mode: VolumeMode::Volume,
            preset: VolumePreset::Auto,
            window: (0.0, 1.0),
            opacity: 0.12,
            shading: true,
            slice_mode: false,
            slice: 0,
            slice_window: (0.0, 1.0),
            slice_scroll: 0.0,
            dirty: true,
            last: None,
            device,
        }
    }

    /// Upload `volume` and reset the view (front view, the first preset).
    pub fn set_volume(&mut self, volume: PreparedVolume) {
        let [w, h, d] = volume.dims;
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: d,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("stlv volume"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::R16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let slice_bytes = (w * h * 2) as usize;
        let per_chunk = (UPLOAD_CHUNK / slice_bytes.max(1)).max(1) as u32;
        let bytes: &[u8] = bytemuck::cast_slice(&volume.texels);
        let mut z = 0;
        while z < d {
            let n = per_chunk.min(d - z);
            let start = z as usize * slice_bytes;
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z },
                    aspect: wgpu::TextureAspect::All,
                },
                &bytes[start..start + n as usize * slice_bytes],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 2),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    depth_or_array_layers: n,
                    ..size
                },
            );
            z += n;
        }
        let view = texture.create_view(&Default::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("stlv volume"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let info = VolumeInfo {
            dims: volume.dims,
            spacing: volume.spacing,
            source_dims: volume.source_dims,
            range: volume.range,
            hounsfield: volume.hounsfield,
            y_up: volume.y_up,
            description: volume.description,
            auto_window: volume.auto_window,
            slice_window: volume.slice_window,
        };
        self.slice = info.slices() / 2;
        self.slice_window = info.slice_window;
        self.slice_scroll = 0.0;
        self.camera = Camera::for_preset(&info.bounds(), ViewPreset::Front);
        self.preset = info.presets()[0];
        self.window = info.preset_window(self.preset);
        self.mode = VolumeMode::Volume;
        self.volume = Some(GpuVolume { bind_group, info });
        self.dirty = true;
    }

    pub fn clear(&mut self) {
        self.volume = None;
        self.dirty = true;
    }

    pub fn info(&self) -> Option<&VolumeInfo> {
        self.volume.as_ref().map(|v| &v.info)
    }

    pub fn set_preset(&mut self, preset: VolumePreset) {
        self.preset = preset;
        if let Some(info) = self.info() {
            self.window = info.preset_window(preset);
        }
        self.dirty = true;
    }

    /// Look at the whole volume from `preset`'s side.
    pub fn set_view(&mut self, preset: ViewPreset) {
        if let Some(info) = self.info() {
            self.camera = Camera::for_preset(&info.bounds(), preset);
            self.dirty = true;
        }
    }

    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// Fill the available space with the rendering and handle mouse input.
    pub fn show(&mut self, ui: &mut egui::Ui) -> egui::Response {
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        let ppp = ui.ctx().pixels_per_point();
        let rect = egui::emath::GuiRounding::round_to_pixels(rect, ppp);
        let (w_px, h_px) = ((rect.width() * ppp).round(), (rect.height() * ppp).round());
        let max_dim = self.device.limits().max_texture_dimension_2d as f32;
        if !(w_px >= 1.0 && h_px >= 1.0) || w_px > max_dim || h_px > max_dim {
            ui.painter().rect_filled(rect, 0.0, background_color());
            return response;
        }
        self.handle_input(ui, &response, rect);
        self.ensure_target((w_px as u32, h_px as u32));
        self.render();
        if let Some(id) = self.texture_id {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(id, rect, uv, egui::Color32::WHITE);
        }
        if self.volume.is_some() && !self.slice_mode {
            crate::marker::paint(ui.painter(), rect, &self.camera, ppp);
        }
        response
    }

    fn ensure_target(&mut self, size: (u32, u32)) {
        if self.target.as_ref().is_some_and(|t| t.2 == size) {
            return;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("stlv volume color"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let mut renderer = self.egui_renderer.write();
        let filter = wgpu::FilterMode::Nearest;
        match self.texture_id {
            Some(id) => {
                renderer.update_egui_texture_from_wgpu_texture(&self.device, &view, filter, id)
            }
            None => {
                self.texture_id =
                    Some(renderer.register_native_texture(&self.device, &view, filter))
            }
        }
        self.target = Some((texture, view, size));
        self.dirty = true;
    }

    fn uniforms(&self, size: (u32, u32)) -> Uniforms {
        let info = self.info();
        let (right, up, back) = self.camera.basis();
        let tan = (self.camera.view_angle_deg.to_radians() / 2.0).tan();
        let aspect = f64::from(size.0) / f64::from(size.1.max(1));
        let v4 = |v: glam::DVec3, w: f64| [v.x as f32, v.y as f32, v.z as f32, w as f32];
        let rgb = |c: [f32; 3]| [c[0], c[1], c[2], 1.0];
        let top = rgb(stlv_core::palette::VIEWPORT_BG_TOP);
        let bottom = rgb(stlv_core::palette::VIEWPORT_BG_BOTTOM);
        let empty = Uniforms {
            cam_pos: [0.0, 0.0, -1.0, 0.0],
            right: [1.0, 0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0, 1.0],
            fwd: [0.0, 0.0, 1.0, 1.0],
            box_size: [0.0; 4],
            tex_scale: [1.0; 4],
            tex_offset: [0.0; 4],
            window: [0.0, 1.0, 0.0, 0.0],
            bg_top: top,
            bg_bottom: bottom,
            texel: [0.0; 4],
        };
        let Some(info) = info else {
            return empty;
        };
        let n = info.dims.map(|d| f64::from(d.max(1)));
        let bounds = info.bounds();
        let size_mm = bounds.map(|[_, hi]| hi);
        let min_spacing = info.spacing.iter().copied().fold(f64::INFINITY, f64::min);
        let step = (min_spacing * STEP_VOXELS).max(1e-6);
        let diag = size_mm.iter().map(|s| s * s).sum::<f64>().sqrt();
        let steps = (diag / step).ceil().min(MAX_STEPS);
        // Single-slice axes: the box is one voxel thick and samples the middle.
        let scale = |i: usize| {
            if info.dims[i] < 2 {
                0.0
            } else {
                (n[i] - 1.0) / n[i]
            }
        };
        let (r0, r1) = info.range;
        let norm = |v: f32| ((v - r0) / (r1 - r0).max(1e-12)).clamp(-1.0, 2.0);
        if self.slice_mode {
            // Fit the slice (in mm) into the view; uv = 0.5 + ndc * k.
            let w_mm = n[0] * info.spacing[0];
            let h_mm = n[1] * info.spacing[1];
            let (vw, vh) = (f64::from(size.0), f64::from(size.1));
            let s = (vw / w_mm).min(vh / h_mm) * 0.98;
            let kx = vw / (2.0 * s * w_mm);
            let ky = vh / (2.0 * s * h_mm) * if info.y_up { -1.0 } else { 1.0 };
            let z = (f64::from(self.slice.min(info.slices() - 1)) + 0.5) / n[2];
            let (lo, hi) = self.slice_window;
            return Uniforms {
                right: [kx as f32, ky as f32, z as f32, 0.0],
                box_size: [1.0, 1.0, 1.0, 3.0],
                window: [norm(lo), norm(hi.max(lo)), 0.0, 0.0],
                ..empty
            };
        }
        let (lo, hi) = (norm(self.window.0), norm(self.window.1.max(self.window.0)));
        Uniforms {
            cam_pos: v4(self.camera.position, 0.0),
            right: v4(right, tan * aspect),
            up: v4(up, tan),
            fwd: v4(-back, step),
            box_size: [
                size_mm[0] as f32,
                size_mm[1] as f32,
                size_mm[2] as f32,
                self.mode.shader_index(),
            ],
            tex_scale: [
                scale(0) as f32,
                scale(1) as f32,
                scale(2) as f32,
                self.opacity,
            ],
            tex_offset: [
                (0.5 / n[0]) as f32,
                (0.5 / n[1]) as f32,
                (0.5 / n[2]) as f32,
                steps as f32,
            ],
            window: [lo, hi, if self.shading { 1.0 } else { 0.0 }, 0.0],
            bg_top: top,
            bg_bottom: bottom,
            texel: [
                (1.0 / n[0]) as f32,
                (1.0 / n[1]) as f32,
                (1.0 / n[2]) as f32,
                0.0,
            ],
        }
    }

    fn render(&mut self) {
        let Some((_, view, size)) = &self.target else {
            return;
        };
        let u = self.uniforms(*size);
        // Settings changed through the pub fields are noticed here.
        if !self.dirty
            && self
                .last
                .is_some_and(|l| bytemuck::bytes_of(&l) == bytemuck::bytes_of(&u))
        {
            return;
        }
        self.queue
            .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("stlv volume"),
            });
        {
            let bg = background_color().to_normalized_gamma_f32();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("stlv volume"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(bg[0]),
                            g: f64::from(bg[1]),
                            b: f64::from(bg[2]),
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(vol) = &self.volume {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &vol.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.last = Some(u);
        self.dirty = false;
    }

    fn handle_input(&mut self, ui: &egui::Ui, response: &egui::Response, rect: egui::Rect) {
        if self.slice_mode {
            // The wheel steps through the slices (forward = next).
            if response.hovered()
                && let Some(n) = self.info().map(VolumeInfo::slices)
            {
                self.slice_scroll += ui.input(|i| wheel_notches(&i.events));
                let whole = self.slice_scroll.trunc();
                if whole != 0.0 {
                    self.slice_scroll -= whole;
                    let s = i64::from(self.slice) + whole as i64;
                    self.slice = s.clamp(0, i64::from(n) - 1) as u32;
                }
            }
            return;
        }
        if response.drag_started() {
            let modifiers = ui.input(|i| i.modifiers);
            self.drag = [
                egui::PointerButton::Primary,
                egui::PointerButton::Middle,
                egui::PointerButton::Secondary,
            ]
            .into_iter()
            .find(|&b| response.drag_started_by(b))
            .and_then(|b| drag_mode(b, modifiers));
        }
        if response.dragged()
            && let Some(mode) = self.drag
            && let Some(pos) = response.interact_pointer_pos()
        {
            let delta = response.drag_delta();
            if delta != egui::Vec2::ZERO {
                apply_drag(&mut self.camera, mode, delta, pos, rect);
            }
        }
        if response.drag_stopped() {
            self.drag = None;
        }
        if response.hovered() {
            let notches = ui.input(|i| wheel_notches(&i.events));
            if notches != 0.0 && notches.is_finite() {
                self.camera.dolly(wheel_dolly_factor(notches));
            }
        }
    }
}

impl Drop for VolumeView {
    fn drop(&mut self) {
        if let Some(id) = self.texture_id.take() {
            self.egui_renderer.write().free_texture(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        assert_eq!(f16_bits(0.0), 0);
        assert_eq!(f16_bits(1.0), 0x3C00);
        assert_eq!(f16_bits(0.5), 0x3800);
        assert_eq!(f16_bits(2.0), 0x3C00);
        assert_eq!(f16_bits(-1.0), 0);
        // 0.1 is 0x2E66 in half precision.
        assert_eq!(f16_bits(0.1), 0x2E66);
    }

    #[test]
    fn prepared_ct_uses_hounsfield_range() {
        let n = 8 * 8 * 8;
        let values: Vec<f32> = (0..n)
            .map(|i| if i % 3 == 0 { -1000.0 } else { 1000.0 })
            .collect();
        let v = VolumeData {
            dims: [8, 8, 8],
            spacing: [0.5, 0.5, 1.0],
            values,
            hounsfield: true,
            y_up: false,
            description: String::new(),
        };
        let p = PreparedVolume::new(v);
        assert_eq!(p.range.0, -1024.0);
        assert_eq!(p.bounds(), [[0.0, 3.5], [0.0, 3.5], [0.0, 7.0]]);
        assert_eq!(p.preset_window(VolumePreset::Bone), (250.0, 1300.0));
        assert_eq!(p.texels.len(), n);
    }
}
