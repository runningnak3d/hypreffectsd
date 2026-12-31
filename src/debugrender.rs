// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless effect renderer — the shader look-dev rig.
//!
//! Renders one frame of any effect style to an image file with an
//! offscreen wgpu device: no daemon, no overlay surface, no windows,
//! no focus, no risk to the live desktop. This exists because close
//! effects kill the focused window by design, so shader iteration on
//! the live machine is dangerous — render offline, look, tweak, ship.
//!
//! Usage (via the CLI):
//!   hypreffectsd debugrender <style> <progress> <time_s> <duration> <out.ppm>
//! PPM output: trivially written here, convert with ImageMagick.

use std::path::Path;
use std::time::Duration;

use wgpu::util::DeviceExt;

use crate::anim::effect::{EffectAnim, Subject};
use crate::anim::tornado::{TornadoAnim, TornadoParams};
use crate::anim::Animation;
use crate::gpu::UNIFORM_SLOT;
use crate::gpu::{
    build_storm_mesh, LAVA_SHADER, MORPH_SHADER, STORM_VBL, StormUniforms, TIDAL_SHADER,
    TORNADO_SHADER,
};

const W: u32 = 1920;
const H: u32 = 1200;

pub fn run(style: &str, progress: f32, t: f32, duration: f32, out: &Path) -> i32 {
    if !(0.0..=1.0).contains(&progress) {
        eprintln!("debugrender: progress must be 0..1");
        return 2;
    }
    // Library effects (the Burn-My-Windows port) have their own path
    // below: the real EffectAnim fills the block, the module comes from
    // the build-time table. Seed 0 — BMW's own test mode.
    let library = crate::bmw::id_of(style);
    let shader_source = match (style, library) {
        (_, Some(_)) => TORNADO_SHADER, // unused; the effect brings its module
        ("lava" | "lava-only", None) => LAVA_SHADER,
        ("tidal", None) => TIDAL_SHADER,
        ("morph-cloth", None) => MORPH_SHADER,
        ("genie" | "cloth", None) => TORNADO_SHADER,
        (other, None) => {
            eprintln!(
                "debugrender: unknown style {other:?} (lava|lava-only|tidal|<library effect>|genie)"
            );
            return 2;
        }
    };

    // ---- headless wgpu init (no surface) ------------------------------
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        ..Default::default()
    }))
    .expect("debugrender: no wgpu adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hypreffectsd-debugrender"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        default_queue: wgpu::QueueDescriptor { label: Some("hypreffectsd-debugrender") },
        ..Default::default()
    }))
    .expect("debugrender: wgpu device request failed");

    // ---- storm mesh + buffers -----------------------------------------
    let (verts, idx, pieces) = build_storm_mesh();
    let vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::cast_slice(&verts),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::cast_slice(&idx),
        usage: wgpu::BufferUsages::INDEX,
    });

    // ---- the tornado bind group layout (mirror of gpu.rs) -------------
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("hypreffectsd-debugrender-bind-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    // The whole ring slot, as the live layout: a library
                    // effect's block is larger than the storm's.
                    min_binding_size: wgpu::BufferSize::new(UNIFORM_SLOT as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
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
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });

    // ---- capture texture: procedural "dark terminal" window -----------
    // Dark background with bright fastfetch-ish content, so shrink /
    // refraction / dissolve reads clearly against it.
    let (cw, ch) = (1896u32, 1116u32);
    let mut pixels = vec![0u8; (cw * ch * 4) as usize];
    for y in 0..ch {
        for x in 0..cw {
            let i = ((y * cw + x) * 4) as usize;
            pixels[i] = 0x10; // B
            pixels[i + 1] = 0x10; // G
            pixels[i + 2] = 0x14; // R
            pixels[i + 3] = 0xff; // A
            // a bright block in the upper left (the "text")
            if x > 60 && x < 900 && y > 100 && y < 420 && (y / 14) % 2 == 0 && x % 5 != 0 {
                pixels[i] = 0xd0;
                pixels[i + 1] = 0xd0;
                pixels[i + 2] = 0xd8;
            }
            // a bright logo shape
            if x > 100 && x < 380 && y > 460 && y < 760 && ((x / 40 + y / 40) % 2 == 0) {
                pixels[i] = 0xe0;
                pixels[i + 1] = 0x30;
                pixels[i + 2] = 0x30;
            }
        }
    }
    let capture = device.create_texture_with_data(
        &queue,
        &wgpu::TextureDescriptor {
            label: Some("hypreffectsd-debugrender-capture"),
            size: wgpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Bgra8Unorm, as the live upload: the procedural pixels below
            // are written B-first (the wl_shm Argb8888/Xrgb8888 byte
            // order), so this keeps window content true to what they
            // describe. (The target below is Bgra8Unorm for the PPM
            // writer's sake — that one is what kept shader colours true.)
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &pixels,
    );
    let capture_view = capture.create_view(&wgpu::TextureViewDescriptor::default());

    // ---- uniforms + cloth + bind group --------------------------------
    // The same construction and the same uniform computation the live
    // overlay uses for this style (TornadoAnim::uniforms), so a frame
    // here carries the live geometry and dials — geom included. The rig
    // used to pass geom = 0 and placeholder dials, which put the lava
    // pool at the origin and made every lava frame meaningless.
    let rect_px = [12.0, 42.0, 1896.0, 1116.0];
    let buffer_px = [W as f32, H as f32];
    let dur = Duration::from_secs_f32(duration.max(0.001));
    let new = || TornadoParams::default();
    let anim = match style {
        "lava" | "lava-only" => TornadoAnim::lava(capture.clone(), rect_px, buffer_px, new(), dur),
        "tidal" => TornadoAnim::tidal(capture.clone(), rect_px, buffer_px, new(), dur),
        _ => TornadoAnim::genie(capture.clone(), rect_px, buffer_px, new(), dur),
    };
    let mut uniforms: StormUniforms = anim.uniforms(t, progress);
    // The cloth morph, look-dev: a window travelling from the left half
    // of the screen to the right half.
    if style == "morph-cloth" {
        uniforms.rect = [12.0, 42.0, 941.0, 1116.0];
        uniforms.geom = [967.0, 42.0, 941.0, 1116.0];
        uniforms.params = [0.45, 70.0, 12.0, 0.0];
    }
    // A whole ring slot, zero-padded: the layout binds UNIFORM_SLOT for
    // every style, so a library effect's larger block validates too.
    let mut slot_bytes = [0u8; UNIFORM_SLOT];
    if let Some(effect) = library {
        let subject = Subject { rect: rect_px, buffer: buffer_px, fullscreen: false, pointer: None, scale: 1.0 };
        let name = crate::bmw::effect(effect).expect("ported effect").0;
        let mut effect_anim: Box<dyn Animation> = Box::new(
            EffectAnim::port(name, capture.clone(), subject, Some(dur))
                .unwrap_or_else(|| panic!("{name} is ported but has no defaults")),
        );
        let mut ops = Vec::new();
        if effect_anim.frame(&mut ops, Duration::from_secs_f32(t)) {
            if let Some(crate::gpu::DrawOp::Effect { uniforms, .. }) = ops.first() {
                slot_bytes[..UNIFORM_SLOT].copy_from_slice(bytemuck::bytes_of(*uniforms));
            }
        }
    } else {
        slot_bytes[..std::mem::size_of::<StormUniforms>()]
            .copy_from_slice(bytemuck::bytes_of(&uniforms));
    }
    let uniforms_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: &slot_bytes,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    let cloth_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hypreffectsd-debugrender-cloth"),
        size: (29 * 21 * 16) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    // A library effect's own image (font atlas, brush…), or the capture
    // texture standing in for an unused binding 4.
    let effect_image = match library.and_then(|e| {
        let (name, _, _, image) = crate::bmw::effect(e).expect("ported effect");
        image.and_then(|_| crate::anim::bmw_textures::decode(name))
    }) {
        Some(Ok((rgba, [w, h]))) => Some(device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("hypreffectsd-debugrender-effect-image"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &rgba,
        )),
        Some(Err(e)) => panic!("{e}"),
        None => None,
    };
    let effect_image_view = match &effect_image {
        Some(t) => t.create_view(&wgpu::TextureViewDescriptor::default()),
        None => capture.create_view(&wgpu::TextureViewDescriptor::default()),
    };
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("hypreffectsd-debugrender-bind"),
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniforms_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(UNIFORM_SLOT as u64),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&capture_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &cloth_buf,
                    offset: 0,
                    size: None,
                }),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&effect_image_view),
            },
        ],
    });

    // ---- pipeline ------------------------------------------------------
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("hypreffectsd-debugrender-shader"),
        source: wgpu::ShaderSource::Wgsl(shader_source.into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("hypreffectsd-debugrender-pipe-layout"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let make_pipe = |module: &wgpu::ShaderModule, label: &str| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(STORM_VBL)],
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    // Bgra8Unorm, the live overlay's surface format — and
                    // the byte order the PPM writer below assumes when it
                    // emits R,G,B. See the note on the capture texture.
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    };
    let pipeline = make_pipe(&shader, "hypreffectsd-debugrender-pipe");
    // A library effect brings its own module from the build-time table.
    let mut library_pipe = None;
    if let Some(effect) = library {
        let (name, source, _, _) = crate::bmw::effect(effect).expect("ported effect");
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(std::format!("hypreffectsd-debugrender-bmw-{name}").leak()),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        library_pipe = Some(make_pipe(&module, std::format!("hypreffectsd-debugrender-bmw-{name}-pipe").leak()));
    }

    // ---- offscreen target + draw --------------------------------------
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hypreffectsd-debugrender-target"),
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // Bgra8Unorm: the live overlay's surface format, and the byte
        // order the PPM writer assumes. With Rgba8Unorm here the writer
        // swapped R and B in every frame the shader coloured itself —
        // orange lava flames read blue. (Window content was correct only
        // by a second, opposite swap in the capture texture.)
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

    // piece ranges: the array order matches build_storm_mesh's return
    let names = ["w", "d", "t", "s", "pc", "g", "pool", "lsh", "fl", "tsh", "tsp", "ldr"];
    let piece = |name: &str| -> (u32, u32) {
        let i = names.iter().position(|n| *n == name).expect("piece name");
        (pieces[i].first_index, pieces[i].first_index + pieces[i].count)
    };

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hypreffectsd-debugrender-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hypreffectsd-debugrender-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.008, g: 0.008, b: 0.012, a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        pass.set_vertex_buffer(0, vertex_buf.slice(..));
        pass.set_index_buffer(index_buf.slice(..), wgpu::IndexFormat::Uint32);
        pass.set_bind_group(0, &bind_group, &[0]);
        if let Some(pipe) = &library_pipe {
            // A library effect: the window grid through its pipeline.
            let (a, b) = piece("tsh");
            pass.set_pipeline(pipe);
            pass.draw_indexed(a..b, 0, 0..1);
        } else {
            pass.set_pipeline(&pipeline);
            match style {
                // mirror gpu.rs painter's order per style
                "lava" => {
                    for name in ["lsh", "pool", "fl", "ldr"] {
                        let (a, b) = piece(name);
                        pass.draw_indexed(a..b, 0, 0..1);
                    }
                }
                "lava-only" => {
                    let (a, b) = piece("pool");
                    pass.draw_indexed(a..b, 0, 0..1);
                }
                "morph-cloth" => {
                    let (a, b) = piece("tsh");
                    pass.draw_indexed(a..b, 0, 0..1);
                }
                "tidal" => {
                    for name in ["tsh", "tsp"] {
                        let (a, b) = piece(name);
                        pass.draw_indexed(a..b, 0, 0..1);
                    }
                }
                _ => {
                    let (a, b) = piece("g");
                    pass.draw_indexed(a..b, 0, 0..1);
                }
            }
        }
    }

    // ---- read back + write PPM ----------------------------------------
    let bytes_per_row = ((W * 4 + 255) / 256) * 256;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hypreffectsd-debugrender-readback"),
        size: (bytes_per_row * H) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    queue.submit(Some(encoder.finish()));

    let (tx, rx) = std::sync::mpsc::channel();
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        tx.send(result).expect("debugrender: map notify");
    });
    device.poll(wgpu::PollType::wait_indefinitely()).expect("debugrender: poll failed");
    rx.recv().expect("debugrender: map recv").expect("debugrender: map failed");

    let data = readback.get_mapped_range(..).expect("debugrender: range failed").to_vec();
    readback.unmap();

    let mut ppm = format!("P6\n{} {}\n255\n", W, H).into_bytes();
    let mut alpha_ppm = format!("P6\n{} {}\n255\n", W, H).into_bytes();
    for y in 0..H {
        let row = &data[(y * bytes_per_row) as usize..];
        for x in 0..W {
            let i = (x * 4) as usize;
            ppm.push(row[i + 2]); // R
            ppm.push(row[i + 1]); // G
            ppm.push(row[i]);     // B
            alpha_ppm.push(row[i + 3]);
            alpha_ppm.push(row[i + 3]);
            alpha_ppm.push(row[i + 3]);
        }
    }
    std::fs::write(out, &ppm).expect("debugrender: write failed");
    let alpha_out = out.with_extension("alpha.ppm");
    std::fs::write(&alpha_out, &alpha_ppm).expect("debugrender: alpha write failed");
    println!("debugrender: wrote {} ({} {} at p={:.2}, t={:.2}s, d={:.1}s)", out.display(), style, style, progress, t, duration);
    0
}
