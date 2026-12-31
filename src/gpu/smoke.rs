// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! hyprimate's fluid solver on wgpu: the seven passes (`smoke::PASSES`,
//! compiled at build time from the package's GLSL), their textures in
//! the package's formats, and the order it runs them in: Velocity →
//! Divergence → 22 Pressure iterations → Project → Advect (two
//! targets) → Dye (two targets), then the Composite over the overlay.
//! The grid is the package's: 320 cells on the long side of the fluid
//! domain, never more. One uniform block serves every pass: the model's
//! twenty-two vec4s and the host's two.

use std::sync::Arc;

use super::{Gpu, SmokeUniforms};
use crate::smoke;

/// What a frame asks of the solver.
pub const STEP_PRIME: u8 = 0;
pub const STEP_RUN: u8 = 1;
pub const STEP_KEEP: u8 = 2;

/// One solver texture and its view.
struct Tex {
    _texture: Arc<wgpu::Texture>,
    view: Arc<wgpu::TextureView>,
}

/// A field the solver ping-pongs: `current` is what is read.
struct Field {
    pair: [Tex; 2],
    current: usize,
}

impl Field {
    fn new(gpu: &Gpu, format: wgpu::TextureFormat, width: u32, height: u32) -> Field {
        Field { pair: [target(gpu, format, width, height), target(gpu, format, width, height)], current: 0 }
    }
    fn cur(&self) -> &Tex {
        &self.pair[self.current]
    }
    fn other(&self) -> &Tex {
        &self.pair[1 - self.current]
    }
}

fn target(gpu: &Gpu, format: wgpu::TextureFormat, width: u32, height: u32) -> Tex {
    let texture = Arc::new(gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hypreffectsd-smoke-field"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
    }));
    let view = Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
    Tex { _texture: texture, view }
}

/// One pass, ready to run.
struct Pass {
    layout: wgpu::BindGroupLayout,
    pipe: wgpu::RenderPipeline,
}

/// The solver's state for one smoke: its textures at one grid size.
pub struct Sim {
    width: u32,
    height: u32,
    velocity: Field,
    pressure: Field,
    dye: Field,
    age: Field,
    divergence: Tex,
    predicted: Tex,
    predicted_age: Tex,
    noise: (Arc<wgpu::Texture>, Arc<wgpu::TextureView>),
    uniform: wgpu::Buffer,
    clamp: wgpu::Sampler,
    repeat: wgpu::Sampler,
    /// Seven, in the package's order; the last is the composite.
    passes: Vec<Pass>,
}

/// The package's noise volume: the xorshift32 stream of
/// `SmokeMaterial::initialize` / `stage.py`, byte for byte.
fn noise_volume() -> Vec<u8> {
    let mut state: u32 = 0x91e1_0da5;
    let mut noise = Vec::with_capacity(32 * 32 * 32);
    for _ in 0..32 * 32 * 32 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        noise.push((state >> 24) as u8);
    }
    noise
}

const VELOCITY: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
const SCALAR: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;
const DYE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

impl Sim {
    fn new(gpu: &Gpu, width: u32, height: u32) -> Sim {
        let device = &gpu.device;
        // The noise volume.
        let noise = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hypreffectsd-smoke-noise"),
            size: wgpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 32 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D3),
        }));
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &noise,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &noise_volume(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(32),
                rows_per_image: Some(32),
            },
            wgpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 32 },
        );
        let noise_view = Arc::new(noise.create_view(&wgpu::TextureViewDescriptor::default()));
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hypreffectsd-smoke-uniforms"),
            size: smoke::UNIFORM_BYTES as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let clamp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hypreffectsd-smoke-clamp"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let repeat = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hypreffectsd-smoke-repeat"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            ..Default::default()
        });

        // One layout and one pipeline per pass, after its textures.
        let mut passes = Vec::new();
        for pass in smoke::PASSES.iter() {
            let mut entries = vec![wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(smoke::UNIFORM_BYTES as u64),
                },
                count: None,
            }];
            let n = pass.textures.len();
            for (i, (_, is_3d)) in pass.textures.iter().enumerate() {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 1 + i as u32,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: if *is_3d { wgpu::TextureViewDimension::D3 } else { wgpu::TextureViewDimension::D2 },
                        multisampled: false,
                    },
                    count: None,
                });
            }
            for i in 0..n {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 1 + n as u32 + i as u32,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                });
            }
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(&format!("hypreffectsd-smoke-{}-layout", pass.name)),
                entries: &entries,
            });
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&format!("hypreffectsd-smoke-{}", pass.name)),
                source: wgpu::ShaderSource::Wgsl(pass.wgsl.into()),
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("hypreffectsd-smoke-{}-pipeline-layout", pass.name)),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            let targets: Vec<Option<wgpu::ColorTargetState>> = match pass.name {
                "velocity" | "project" => vec![target_state(VELOCITY)],
                "divergence" | "pressure" => vec![target_state(SCALAR)],
                "advect" => vec![target_state(DYE), target_state(SCALAR)],
                "dye" => vec![target_state(DYE), target_state(SCALAR)],
                // The composite lands on the overlay, premultiplied (its
                // output already is).
                _ => vec![Some(wgpu::ColorTargetState {
                    format: gpu.format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            };
            debug_assert_eq!(targets.len(), pass.targets, "{}: target count", pass.name);
            let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(&format!("hypreffectsd-smoke-{}", pass.name)),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &targets,
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
            passes.push(Pass { layout, pipe });
        }

        Sim {
            width,
            height,
            velocity: Field::new(gpu, VELOCITY, width, height),
            pressure: Field::new(gpu, SCALAR, width, height),
            dye: Field::new(gpu, DYE, width, height),
            age: Field::new(gpu, SCALAR, width, height),
            divergence: target(gpu, SCALAR, width, height),
            predicted: target(gpu, DYE, width, height),
            predicted_age: target(gpu, SCALAR, width, height),
            noise: (noise, noise_view),
            uniform,
            clamp,
            repeat,
            passes,
        }
    }

    fn bind(
        &self,
        gpu: &Gpu,
        pass: usize,
        textures: &[&Arc<wgpu::TextureView>],
        samplers: &[&wgpu::Sampler],
    ) -> wgpu::BindGroup {
        let n = textures.len();
        let mut entries = vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &self.uniform,
                offset: 0,
                size: wgpu::BufferSize::new(smoke::UNIFORM_BYTES as u64),
            }),
        }];
        for (i, t) in textures.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry { binding: 1 + i as u32, resource: wgpu::BindingResource::TextureView(t) });
        }
        for (i, s) in samplers.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry { binding: 1 + n as u32 + i as u32, resource: wgpu::BindingResource::Sampler(s) });
        }
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hypreffectsd-smoke-bind"),
            layout: &self.passes[pass].layout,
            entries: &entries,
        })
    }

    /// Record one pass into `targets`.
    fn run(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pass: usize,
        bind: &wgpu::BindGroup,
        targets: &[&Arc<wgpu::TextureView>],
    ) {
        let attachments: Vec<Option<wgpu::RenderPassColorAttachment>> = targets
            .iter()
            .map(|view| {
                Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })
            })
            .collect();
        let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hypreffectsd-smoke-pass"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            ..Default::default()
        });
        rp.set_pipeline(&self.passes[pass].pipe);
        rp.set_bind_group(0, bind, &[]);
        rp.draw(0..3, 0..1);
    }

    /// Clear every field: the first frame of a smoke.
    fn prime(&self, encoder: &mut wgpu::CommandEncoder) {
        let all: Vec<&Arc<wgpu::TextureView>> = [
            &self.velocity.pair[0].view,
            &self.velocity.pair[1].view,
            &self.pressure.pair[0].view,
            &self.pressure.pair[1].view,
            &self.dye.pair[0].view,
            &self.dye.pair[1].view,
            &self.age.pair[0].view,
            &self.age.pair[1].view,
            &self.divergence.view,
            &self.predicted.view,
            &self.predicted_age.view,
        ]
        .into_iter()
        .collect();
        for view in all {
            let attachment = wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            };
            let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hypreffectsd-smoke-prime"),
                color_attachments: &[Some(attachment)],
                depth_stencil_attachment: None,
                ..Default::default()
            });
        }
    }

    /// The package's order: Velocity → Divergence → Pressure × 22 →
    /// Project → Advect → Dye.
    fn step(&mut self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, window: &Arc<wgpu::TextureView>) {
        let (noise, clamp, repeat) = (&self.noise.1, &self.clamp, &self.repeat);
        let v = &self.velocity;
        let d = &self.dye;
        let a = &self.age;
        let p = &self.pressure;
        let new_velocity = v.other().view.clone();

        let bg = self.bind(gpu, 0, &[noise, &v.cur().view, &d.cur().view, &a.cur().view], &[repeat, clamp, clamp, clamp]);
        self.run(encoder, 0, &bg, &[&new_velocity]);
        let bg = self.bind(gpu, 1, &[&new_velocity], &[clamp]);
        self.run(encoder, 1, &bg, &[&self.divergence.view]);
        let mut pressure = p.cur().view.clone();
        let bgs = [
            self.bind(gpu, 2, &[&p.pair[0].view, &self.divergence.view], &[clamp, clamp]),
            self.bind(gpu, 2, &[&p.pair[1].view, &self.divergence.view], &[clamp, clamp]),
        ];
        let mut slot = p.current;
        for _ in 0..crate::anim::smoke::model::PRESSURE_ITERATIONS {
            let into = 1 - slot;
            self.run(encoder, 2, &bgs[slot], &[&p.pair[into].view]);
            slot = into;
            pressure = p.pair[slot].view.clone();
        }
        debug_assert_eq!(slot, p.current, "{} iterations end where they began", crate::anim::smoke::model::PRESSURE_ITERATIONS);
        let _ = pressure;
        // Project writes the incompressible velocity back into the slot
        // the advection emptied.
        let bg = self.bind(gpu, 3, &[&new_velocity, &p.pair[p.current].view], &[clamp, clamp]);
        self.run(encoder, 3, &bg, &[&v.cur().view]);
        let velocity = v.cur().view.clone();
        let bg = self.bind(gpu, 4, &[noise, &velocity, &d.cur().view, &a.cur().view], &[repeat, clamp, clamp, clamp]);
        self.run(encoder, 4, &bg, &[&self.predicted.view, &self.predicted_age.view]);
        let bg = self.bind(
            gpu,
            5,
            &[noise, &velocity, &d.cur().view, window, &self.predicted.view, &a.cur().view, &self.predicted_age.view],
            &[repeat, clamp, clamp, clamp, clamp, clamp, clamp],
        );
        self.run(encoder, 5, &bg, &[&d.other().view, &a.other().view]);
        self.dye.current = 1 - self.dye.current;
        self.age.current = 1 - self.age.current;
    }

    /// The composite's bind group, for the overlay's own pass.
    fn composite(&self, gpu: &Gpu, window: &Arc<wgpu::TextureView>) -> wgpu::BindGroup {
        self.bind(
            gpu,
            6,
            &[&self.noise.1, window, &self.dye.cur().view, &self.velocity.cur().view, &self.age.cur().view],
            &[&self.repeat, &self.clamp, &self.clamp, &self.clamp, &self.clamp],
        )
    }
}

fn target_state(format: wgpu::TextureFormat) -> Option<wgpu::ColorTargetState> {
    Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })
}

/// A smoke frame for the solver, gathered from the frame's ops.
pub struct Frame<'a> {
    pub texture: &'a wgpu::Texture,
    pub uniforms: &'a SmokeUniforms,
    pub width: u32,
    pub height: u32,
    pub step: u8,
}

impl Gpu {
    /// Run the solver for a smoke frame, before the overlay's pass.
    pub(super) fn smoke_step(&mut self, encoder: &mut wgpu::CommandEncoder, frame: &Frame<'_>) {
        if self.smoke.as_ref().is_none_or(|s| s.width != frame.width || s.height != frame.height) {
            log::info!("smoke: {}×{} grid", frame.width, frame.height);
            self.smoke = Some(Sim::new(self, frame.width, frame.height));
        }
        let uniform = self.smoke.as_ref().expect("sim present").uniform.clone();
        self.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(frame.uniforms));
        let mut sim = self.smoke.take().expect("sim present");
        match frame.step {
            STEP_PRIME => sim.prime(encoder),
            STEP_RUN => {
                let window = Arc::new(frame.texture.create_view(&wgpu::TextureViewDescriptor::default()));
                sim.step(self, encoder, &window);
            }
            _ => {}
        }
        self.smoke = Some(sim);
    }

    /// Draw a smoke frame's composite, in the overlay's pass.
    pub(super) fn smoke_composite(&self, pass: &mut wgpu::RenderPass<'_>, frame: &Frame<'_>) {
        let Some(sim) = self.smoke.as_ref() else { return };
        let window = Arc::new(frame.texture.create_view(&wgpu::TextureViewDescriptor::default()));
        let bind = sim.composite(self, &window);
        pass.set_pipeline(&sim.passes[smoke::PASSES.len() - 1].pipe);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
}
