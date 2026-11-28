//! Post-traitement « Bloom » d'Archonia (AgcmPostFX, `OP_Bloom` et `OP_BloomVal`, voir `post.wgsl` et
//! `docs/FORMATS.md`, « Bloom et post-traitements »).
//!
//! Mode 1 : `DownSample` → `BlurH` → `BlurV` → `BloomComp` ; mode 2 : `DownSample` → `BoxBlur1` →
//! `BoxBloomComp` ; autres valeurs : rien (FUN_14070f1a0). Sans bloom, la scène est dessinée directement dans
//! l'image de la fenêtre et aucune cible n'est gardée : l'option 0 ne coûte rien.

/// Alpha neutre de `g_txCurrentExposure` : ArchRust n'a pas la chaîne `Average` / `ControlExposure` /
/// `LightAdapt` qui le calcule. 4/7 donne un facteur 1 à `BloomComp` (0,7 × E + 0,6) et 1,4 à `BoxBloomComp`
/// (0,7 × E + 1, soit une scène à 0,7 × 1,4 = 0,98).
pub const NEUTRAL_EXPOSURE: f32 = 4.0 / 7.0;

/// Réglage de l'image : mode d'`OP_Bloom` et `GlowIntensity` (valeur de l'option × 0,01, FUN_14070f530).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BloomSettings {
    pub mode: u8,
    pub glow: f32,
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self { mode: 0, glow: 0.2 }
    }
}

impl BloomSettings {
    /// D'après les options vidéo : `bloom` (0 à 4) et `glow_intensity` (0 à 100).
    pub fn from_options(bloom: u8, glow_intensity: u8) -> Self {
        Self { mode: bloom, glow: glow_intensity as f32 * 0.01 }
    }

    /// Chaîne montée : seuls les modes 1 et 2 en ont une.
    pub fn active(&self) -> bool {
        matches!(self.mode, 1 | 2)
    }
}

/// Taille des cibles réduites : moitié de l'image, arrondie au-dessus.
pub fn half_size(width: u32, height: u32) -> (u32, u32) {
    (width.div_ceil(2).max(1), height.div_ceil(2).max(1))
}

/// Cibles d'une taille d'image : scène pleine résolution (format de la fenêtre, lue par une vue non sRGB),
/// deux cibles de demi-résolution et les liaisons de chaque passe.
struct Targets {
    size: (u32, u32),
    /// Vue de rendu de la scène (format de la fenêtre, celui des pipelines de la scène).
    scene_view: wgpu::TextureView,
    half_a: wgpu::TextureView,
    half_b: wgpu::TextureView,
    bg_down: wgpu::BindGroup,
    bg_h: wgpu::BindGroup,
    bg_v: wgpu::BindGroup,
    bg_box: wgpu::BindGroup,
    bg_comp_a: wgpu::BindGroup,
    bg_comp_b: wgpu::BindGroup,
}

pub struct PostRenderer {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    last_params: Option<[f32; 4]>,
    downsample: wgpu::RenderPipeline,
    blur_h: wgpu::RenderPipeline,
    blur_v: wgpu::RenderPipeline,
    box_blur: wgpu::RenderPipeline,
    bloom_comp: wgpu::RenderPipeline,
    box_bloom_comp: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
    targets: Option<Targets>,
}

const HALF_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

impl PostRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post"),
            source: wgpu::ShaderSource::Wgsl(include_str!("post.wgsl").into()),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post"),
            entries: &[
                texture_entry(0),
                texture_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = |entry: &str, target: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_full"), buffers: &[], compilation_options: Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState { format: target, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, cull_mode: None, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        // Bilinéaire et bornée, comme les échantillonneurs de `post.fx`.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("post"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("post params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        PostRenderer {
            downsample: pipeline("fs_downsample", HALF_FORMAT),
            blur_h: pipeline("fs_blur_h", HALF_FORMAT),
            blur_v: pipeline("fs_blur_v", HALF_FORMAT),
            box_blur: pipeline("fs_box_blur", HALF_FORMAT),
            bloom_comp: pipeline("fs_bloom_comp", format),
            box_bloom_comp: pipeline("fs_box_bloom_comp", format),
            layout,
            sampler,
            params,
            last_params: None,
            format,
            targets: None,
        }
    }

    /// Prépare l'image : cibles créées ou refaites à la taille de la fenêtre si le bloom est monté, libérées
    /// sinon (la scène va alors droit dans la fenêtre, voir [`Self::scene_target`]).
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, settings: BloomSettings, width: u32, height: u32) {
        if !settings.active() {
            self.targets = None;
            return;
        }
        let values = [settings.glow, NEUTRAL_EXPOSURE, 0.0, 0.0];
        if self.last_params != Some(values) {
            queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&values));
            self.last_params = Some(values);
        }
        let size = (width.max(1), height.max(1));
        if self.targets.as_ref().is_none_or(|t| t.size != size) {
            self.targets = Some(self.make_targets(device, size));
        }
    }

    /// Vue où dessiner la scène (format de la fenêtre) quand le bloom est monté.
    pub fn scene_target(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.scene_view)
    }

    fn make_targets(&self, device: &wgpu::Device, size: (u32, u32)) -> Targets {
        let linear = self.format.remove_srgb_suffix();
        let scene = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post scene"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: if linear != self.format { std::slice::from_ref(&linear) } else { &[] },
        });
        let scene_view = scene.create_view(&Default::default());
        // Lue en valeurs gamma, comme la scène de Direct3D 9.
        let scene_read = scene.create_view(&wgpu::TextureViewDescriptor { format: Some(linear), ..Default::default() });
        let (hw, hh) = half_size(size.0, size.1);
        let half = |label| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: hw, height: hh, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: HALF_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let (half_a, half_b) = (half("post half a"), half("post half b"));
        let bind = |src: &wgpu::TextureView, blur: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("post"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(blur) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: self.params.as_entire_binding() },
                ],
            })
        };
        Targets {
            size,
            bg_down: bind(&scene_read, &scene_read),
            bg_h: bind(&half_a, &scene_read),
            bg_v: bind(&half_b, &scene_read),
            bg_box: bind(&half_a, &scene_read),
            bg_comp_a: bind(&scene_read, &half_a),
            bg_comp_b: bind(&scene_read, &half_b),
            scene_view,
            half_a,
            half_b,
        }
    }

    /// Passes du bloom, de la scène vers `output` (image de la fenêtre). Sans cibles (mode 0), rien.
    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, settings: BloomSettings, output: &wgpu::TextureView) {
        let Some(t) = &self.targets else { return };
        let pass = |encoder: &mut wgpu::CommandEncoder, pipeline: &wgpu::RenderPipeline, bg: &wgpu::BindGroup, view: &wgpu::TextureView| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("post"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..3, 0..1);
        };
        pass(encoder, &self.downsample, &t.bg_down, &t.half_a);
        match settings.mode {
            1 => {
                pass(encoder, &self.blur_h, &t.bg_h, &t.half_b);
                pass(encoder, &self.blur_v, &t.bg_v, &t.half_a);
                pass(encoder, &self.bloom_comp, &t.bg_comp_a, output);
            }
            _ => {
                pass(encoder, &self.box_blur, &t.bg_box, &t.half_b);
                pass(encoder, &self.box_bloom_comp, &t.bg_comp_b, output);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shader du bloom valide (naga) et ses six points d'entrée de fragment présents.
    #[test]
    fn shader_post_valide() {
        let src = include_str!("post.wgsl");
        let module = wgpu::naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
        wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(), wgpu::naga::valid::Capabilities::default())
            .validate(&module)
            .unwrap_or_else(|e| panic!("{e:?}"));
        for entry in ["vs_full", "fs_downsample", "fs_blur_h", "fs_blur_v", "fs_box_blur", "fs_bloom_comp", "fs_box_bloom_comp"] {
            assert!(module.entry_points.iter().any(|e| e.name == entry), "{entry}");
        }
    }

    /// Modes montés, `GlowIntensity` × 0,01, demi-taille arrondie au-dessus, exposition neutre.
    #[test]
    fn reglages_bloom() {
        assert!(!BloomSettings::from_options(0, 20).active());
        assert!(BloomSettings::from_options(1, 20).active());
        assert!(BloomSettings::from_options(2, 20).active());
        assert!(!BloomSettings::from_options(3, 20).active());
        assert!(!BloomSettings::from_options(4, 20).active());
        assert!((BloomSettings::from_options(1, 20).glow - 0.2).abs() < 1e-6);
        assert!((BloomSettings::from_options(1, 100).glow - 1.0).abs() < 1e-6);
        assert_eq!(half_size(1024, 768), (512, 384));
        assert_eq!(half_size(1, 1), (1, 1));
        assert_eq!(half_size(1365, 767), (683, 384));
        assert!((0.7 * NEUTRAL_EXPOSURE + 0.6 - 1.0).abs() < 1e-6);
    }
}
