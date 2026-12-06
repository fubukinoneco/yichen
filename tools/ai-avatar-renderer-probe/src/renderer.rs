use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};
use serde::{Serialize, Serializer};
use wgpu::util::DeviceExt;
use winit::{dpi::PhysicalSize, window::Window};

use crate::{
    layered_window::LayeredWindow,
    model::{self, AlphaMode, Model},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestedMode {
    Cpu,
    Gpu,
}

impl RequestedMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AdapterSummary {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: String,
    pub backend: String,
    pub driver: String,
    pub driver_info: String,
}

impl From<wgpu::AdapterInfo> for AdapterSummary {
    fn from(info: wgpu::AdapterInfo) -> Self {
        Self {
            name: info.name,
            vendor: info.vendor,
            device: info.device,
            device_type: format!("{:?}", info.device_type),
            backend: format!("{:?}", info.backend),
            driver: info.driver,
            driver_info: info.driver_info,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ProbeReport {
    pub ok: bool,
    pub requested_mode: RequestedMode,
    pub selected_adapter: Option<AdapterSummary>,
    pub available_dx12_adapters: Vec<AdapterSummary>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeSummary {
    pub requested_mode: RequestedMode,
    pub selected_adapter: AdapterSummary,
    pub render_target_format: String,
    pub presentation: String,
    pub transparent_composition: bool,
    pub readback_bytes_per_frame: usize,
    pub frame_wait_timeout_ms: u64,
    pub primitive_count: usize,
    pub material_count: usize,
    pub texture_count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct CleanupReport {
    pub device_idle: bool,
    pub device_poll_error: Option<String>,
    pub released_primitives: usize,
    pub released_materials: usize,
    pub released_textures: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct FrameReport {
    pub width: u32,
    pub height: u32,
    pub nontransparent_pixels: usize,
    pub transparent_pixels: usize,
    #[serde(serialize_with = "serialize_checksum")]
    pub checksum_fnv1a64: u64,
    pub render_and_present_ms: f64,
}

fn serialize_checksum<S>(checksum: &u64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.collect_str(&format_args!("{checksum:016x}"))
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CameraUniform {
    view_projection: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MaterialUniform {
    base_color_factor: [f32; 4],
    alpha_cutoff: f32,
    alpha_mode: u32,
    padding: [u32; 2],
}

struct GpuPrimitive {
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    index_count: u32,
    material_index: usize,
    base_vertices: Vec<model::Vertex>,
    base_positions: Vec<[f32; 3]>,
    posed_vertices: Vec<model::Vertex>,
    posed_positions: Vec<Vec3>,
    morph_targets: Vec<Vec<[f32; 3]>>,
    node_index: usize,
    mesh_index: usize,
    skin: Option<model::PrimitiveSkin>,
}

struct GpuMaterial {
    bind_group: wgpu::BindGroup,
}

struct DepthTarget {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

struct FrameTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
    padded_bytes_per_row: u32,
    pixels: Vec<u8>,
    map_state: Arc<AtomicU8>,
    size: PhysicalSize<u32>,
}

pub struct Renderer {
    _instance: wgpu::Instance,
    _window: Arc<Window>,
    presenter: LayeredWindow,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    camera_buffer: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    primitives: Vec<GpuPrimitive>,
    materials: Vec<GpuMaterial>,
    textures: Vec<wgpu::Texture>,
    _sampler: wgpu::Sampler,
    frame: FrameTarget,
    depth: DepthTarget,
    frame_wait_timeout: Duration,
    bounds_min: Vec3,
    bounds_max: Vec3,
    expressions: std::collections::BTreeMap<String, Vec<model::MorphBinding>>,
    fixed_mouth_expression: String,
    nodes: Vec<model::NodePose>,
    humanoid_bones: std::collections::BTreeMap<String, usize>,
    aim_constraints: Vec<model::AimConstraint>,
    node_local_scratch: Vec<Mat4>,
    node_world_scratch: Vec<Mat4>,
    node_visit_state_scratch: Vec<u8>,
    model_scale: f32,
    summary: RuntimeSummary,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PoseFrame {
    pub body_bob: f32,
    pub body_tilt_radians: f32,
    pub head_nod_radians: f32,
    pub head_tilt_radians: f32,
    pub left_arm_raise_radians: f32,
    pub left_forearm_wave_radians: f32,
    pub open_arms_radians: f32,
    pub mouth_open: f32,
    pub happy: f32,
    pub relaxed: f32,
}

pub async fn probe(mode: RequestedMode) -> ProbeReport {
    let instance = create_instance();
    let available_dx12_adapters = instance
        .enumerate_adapters(wgpu::Backends::DX12)
        .into_iter()
        .map(|adapter| adapter.get_info().into())
        .collect();

    let adapter = match request_adapter(&instance, mode, None).await {
        Ok(adapter) => adapter,
        Err(error) => {
            return ProbeReport {
                ok: false,
                requested_mode: mode,
                selected_adapter: None,
                available_dx12_adapters,
                error: Some(error),
            };
        }
    };
    let info = adapter.get_info();
    if let Err(error) = verify_adapter(mode, &info) {
        return ProbeReport {
            ok: false,
            requested_mode: mode,
            selected_adapter: Some(info.into()),
            available_dx12_adapters,
            error: Some(error),
        };
    }
    if let Err(error) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
    {
        return ProbeReport {
            ok: false,
            requested_mode: mode,
            selected_adapter: Some(info.into()),
            available_dx12_adapters,
            error: Some(format!(
                "adapter was found but device creation failed: {error}"
            )),
        };
    }

    ProbeReport {
        ok: true,
        requested_mode: mode,
        selected_adapter: Some(info.into()),
        available_dx12_adapters,
        error: None,
    }
}

impl Renderer {
    pub async fn new(
        window: Arc<Window>,
        mode: RequestedMode,
        model: Model,
        model_scale: f32,
    ) -> Result<Self, String> {
        let size = nonzero_size(window.inner_size());
        let instance = create_instance();
        let adapter = request_adapter(&instance, mode, None).await?;
        let adapter_info = adapter.get_info();
        verify_adapter(mode, &adapter_info)?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Yichen AI avatar renderer"),
                ..Default::default()
            })
            .await
            .map_err(|error| format!("cannot create renderer device: {error}"))?;
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let presenter = LayeredWindow::new(&window, size)?;
        let frame_wait_timeout = match mode {
            RequestedMode::Cpu => Duration::from_secs(15),
            RequestedMode::Gpu => Duration::from_secs(3),
        };

        let camera_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("avatar camera layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("avatar material layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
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
            label: Some("avatar pipeline layout"),
            bind_group_layouts: &[&camera_layout, &material_layout],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("avatar shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("avatar.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("avatar pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[model::Vertex::layout()],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let bounds_min = Vec3::from_array(model.summary.bounds_min);
        let bounds_max = Vec3::from_array(model.summary.bounds_max);
        let model_scale = model_scale.clamp(0.25, 4.0);
        let camera_uniform = CameraUniform {
            view_projection: camera_matrix(bounds_min, bounds_max, size, model_scale)
                .to_cols_array_2d(),
        };
        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("avatar camera"),
            contents: bytemuck::bytes_of(&camera_uniform),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("avatar camera bind group"),
            layout: &camera_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("avatar base color sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let mut textures = Vec::with_capacity(model.images.len() + 1);
        let mut texture_views = Vec::with_capacity(model.images.len() + 1);
        for (index, image) in model.images.iter().enumerate() {
            let (texture, view) =
                upload_texture(&device, &queue, image, &format!("avatar texture #{index}"));
            textures.push(texture);
            texture_views.push(view);
        }
        let white_image = model::Image {
            width: 1,
            height: 1,
            rgba8: vec![255, 255, 255, 255],
        };
        let (white_texture, white_view) =
            upload_texture(&device, &queue, &white_image, "avatar white texture");
        let white_texture_index = textures.len();
        textures.push(white_texture);
        texture_views.push(white_view);

        let materials: Vec<GpuMaterial> = model
            .materials
            .iter()
            .enumerate()
            .map(|(index, material)| {
                let material_label = format!("avatar material #{index} {}", material.name);
                let texture_index = material
                    .base_color_image
                    .filter(|image_index| *image_index < model.images.len())
                    .unwrap_or(white_texture_index);
                let material_uniform = MaterialUniform {
                    base_color_factor: material.base_color_factor,
                    alpha_cutoff: material.alpha_cutoff,
                    alpha_mode: match material.alpha_mode {
                        AlphaMode::Opaque => 0,
                        AlphaMode::Mask => 1,
                        AlphaMode::Blend => 2,
                    },
                    padding: [0; 2],
                };
                let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(&material_label),
                    contents: bytemuck::bytes_of(&material_uniform),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(&material_label),
                    layout: &material_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(
                                &texture_views[texture_index],
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: uniform_buffer.as_entire_binding(),
                        },
                    ],
                });
                GpuMaterial { bind_group }
            })
            .collect();
        let primitives: Vec<GpuPrimitive> = model
            .primitives
            .iter()
            .enumerate()
            .map(|(index, primitive)| {
                let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(&format!("avatar vertices #{index}")),
                    contents: bytemuck::cast_slice(&primitive.vertices),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                });
                let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(&format!("avatar indices #{index}")),
                    contents: bytemuck::cast_slice(&primitive.indices),
                    usage: wgpu::BufferUsages::INDEX,
                });
                GpuPrimitive {
                    vertex_buffer,
                    index_buffer,
                    index_count: primitive.indices.len() as u32,
                    material_index: primitive.material_index,
                    base_vertices: primitive.vertices.clone(),
                    base_positions: primitive.base_positions.clone(),
                    posed_vertices: primitive.vertices.clone(),
                    posed_positions: primitive
                        .base_positions
                        .iter()
                        .copied()
                        .map(Vec3::from_array)
                        .collect(),
                    morph_targets: primitive.morph_targets.clone(),
                    node_index: primitive.node_index,
                    mesh_index: primitive.mesh_index,
                    skin: primitive.skin.clone(),
                }
            })
            .collect();
        let frame = create_frame_target(&device, size)?;
        let depth = create_depth_target(&device, size);
        let summary = RuntimeSummary {
            requested_mode: mode,
            selected_adapter: adapter_info.into(),
            render_target_format: format!("{format:?}"),
            presentation: "windows_update_layered_window".to_owned(),
            transparent_composition: true,
            readback_bytes_per_frame: frame.pixels.len(),
            frame_wait_timeout_ms: frame_wait_timeout.as_millis() as u64,
            primitive_count: primitives.len(),
            material_count: materials.len(),
            texture_count: textures.len(),
        };
        let node_count = model.nodes.len();

        Ok(Self {
            _instance: instance,
            _window: window,
            presenter,
            device,
            queue,
            pipeline,
            camera_buffer,
            camera_bind_group,
            primitives,
            materials,
            textures,
            _sampler: sampler,
            frame,
            depth,
            frame_wait_timeout,
            bounds_min,
            bounds_max,
            expressions: model.expressions,
            fixed_mouth_expression: model.summary.fixed_mouth_expression.clone(),
            nodes: model.nodes,
            humanoid_bones: model.humanoid_bones,
            aim_constraints: model.aim_constraints,
            node_local_scratch: vec![Mat4::IDENTITY; node_count],
            node_world_scratch: vec![Mat4::IDENTITY; node_count],
            node_visit_state_scratch: vec![0; node_count],
            model_scale,
            summary,
        })
    }

    pub const fn summary(&self) -> &RuntimeSummary {
        &self.summary
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) -> Result<(), String> {
        let size = nonzero_size(size);
        if size == self.frame.size {
            return Ok(());
        }
        self.presenter.resize(size)?;
        self.frame = create_frame_target(&self.device, size)?;
        self.depth = create_depth_target(&self.device, size);
        let camera_uniform = CameraUniform {
            view_projection: camera_matrix(
                self.bounds_min,
                self.bounds_max,
                size,
                self.model_scale,
            )
            .to_cols_array_2d(),
        };
        self.queue
            .write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&camera_uniform));
        self.summary.readback_bytes_per_frame = self.frame.pixels.len();
        Ok(())
    }

    pub fn render(&mut self, pose: PoseFrame) -> Result<FrameReport, String> {
        let started_at = Instant::now();
        self.update_pose(pose)?;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("avatar frame encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("avatar frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.frame.view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth.view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            for primitive in &self.primitives {
                let material = self
                    .materials
                    .get(primitive.material_index)
                    .or_else(|| self.materials.first())
                    .ok_or_else(|| "renderer has no material bind groups".to_owned())?;
                pass.set_bind_group(1, &material.bind_group, &[]);
                pass.set_vertex_buffer(0, primitive.vertex_buffer.slice(..));
                pass.set_index_buffer(primitive.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..primitive.index_count, 0, 0..1);
            }
        }
        encoder.copy_texture_to_buffer(
            self.frame.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.frame.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.frame.padded_bytes_per_row),
                    rows_per_image: Some(self.frame.size.height),
                },
            },
            wgpu::Extent3d {
                width: self.frame.size.width,
                height: self.frame.size.height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self.queue.submit([encoder.finish()]);
        read_frame(
            &self.device,
            &mut self.frame,
            submission,
            self.frame_wait_timeout,
        )?;
        let nontransparent_pixels = self
            .frame
            .pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[3] != 0)
            .count();
        if nontransparent_pixels == 0 {
            return Err("renderer produced a fully transparent frame".to_owned());
        }
        let pixel_count = usize::try_from(self.frame.size.width)
            .ok()
            .and_then(|width| {
                usize::try_from(self.frame.size.height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .ok_or_else(|| "frame pixel count overflow".to_owned())?;
        let transparent_pixels = pixel_count.saturating_sub(nontransparent_pixels);
        let checksum = self
            .frame
            .pixels
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
            });
        self.presenter.present(&self.frame.pixels)?;
        Ok(FrameReport {
            width: self.frame.size.width,
            height: self.frame.size.height,
            nontransparent_pixels,
            transparent_pixels,
            checksum_fnv1a64: checksum,
            render_and_present_ms: started_at.elapsed().as_secs_f64() * 1000.0,
        })
    }

    pub fn save_last_frame(&self, path: &Path) -> Result<(), String> {
        let mut rgba = Vec::with_capacity(self.frame.pixels.len());
        for pixel in self.frame.pixels.chunks_exact(4) {
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
        image::save_buffer_with_format(
            path,
            &rgba,
            self.frame.size.width,
            self.frame.size.height,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .map_err(|error| format!("cannot save diagnostic frame {}: {error}", path.display()))
    }

    pub fn verify_alpha_hit_test(&self) -> Result<(), String> {
        self.presenter.verify_alpha_hit_test()
    }

    fn update_pose(&mut self, pose: PoseFrame) -> Result<(), String> {
        let center = (self.bounds_min + self.bounds_max) * 0.5;
        let extent = (self.bounds_max - self.bounds_min).max(Vec3::splat(0.001));
        posed_world_transforms(
            &self.nodes,
            &self.humanoid_bones,
            &self.aim_constraints,
            pose,
            &mut self.node_local_scratch,
            &mut self.node_world_scratch,
            &mut self.node_visit_state_scratch,
        )?;
        let node_world_transforms = &self.node_world_scratch;
        let global_pose = Mat4::from_translation(Vec3::Y * pose.body_bob * extent.y)
            * Mat4::from_translation(center)
            * Mat4::from_rotation_z(pose.body_tilt_radians)
            * Mat4::from_translation(-center);
        let expression_weights = [
            (self.fixed_mouth_expression.as_str(), pose.mouth_open),
            ("happy", pose.happy),
            ("joy", pose.happy),
            ("relaxed", pose.relaxed),
            ("fun", pose.relaxed),
        ];
        for primitive in &mut self.primitives {
            let vertex_capacity = primitive.posed_vertices.capacity();
            let position_capacity = primitive.posed_positions.capacity();
            primitive
                .posed_vertices
                .copy_from_slice(&primitive.base_vertices);
            for (position, base) in primitive
                .posed_positions
                .iter_mut()
                .zip(&primitive.base_positions)
            {
                *position = Vec3::from_array(*base);
            }
            for (name, requested_weight) in expression_weights {
                if requested_weight <= 0.0 {
                    continue;
                }
                let Some(bindings) = self.expressions.get(name) else {
                    continue;
                };
                for binding in bindings {
                    if binding
                        .node_index
                        .is_some_and(|node| node != primitive.node_index)
                        || binding
                            .mesh_index
                            .is_some_and(|mesh| mesh != primitive.mesh_index)
                    {
                        continue;
                    }
                    let Some(target) = primitive.morph_targets.get(binding.target_index) else {
                        return Err(format!(
                            "expression {name:?} lost morph target {}",
                            binding.target_index
                        ));
                    };
                    let weight = (requested_weight * binding.weight).clamp(0.0, 1.0);
                    for (position, delta) in primitive.posed_positions.iter_mut().zip(target) {
                        *position += Vec3::from_array(*delta) * weight;
                    }
                }
            }
            for (index, vertex) in primitive.posed_vertices.iter_mut().enumerate() {
                let world = if let Some(skin) = primitive.skin.as_ref() {
                    skin_position(
                        primitive.posed_positions[index],
                        skin.joint_indices[index],
                        skin.joint_weights[index],
                        &skin.joint_nodes,
                        &skin.inverse_bind_matrices,
                        node_world_transforms,
                    )?
                } else {
                    node_world_transforms
                        .get(primitive.node_index)
                        .ok_or_else(|| "mesh node transform is unavailable".to_owned())?
                        .transform_point3(primitive.posed_positions[index])
                };
                vertex.position = global_pose.transform_point3(world).to_array();
            }
            debug_assert_eq!(primitive.posed_vertices.capacity(), vertex_capacity);
            debug_assert_eq!(primitive.posed_positions.capacity(), position_capacity);
            self.queue.write_buffer(
                &primitive.vertex_buffer,
                0,
                bytemuck::cast_slice(&primitive.posed_vertices),
            );
        }
        Ok(())
    }

    pub fn shutdown(self) -> CleanupReport {
        let released_primitives = self.primitives.len();
        let released_materials = self.materials.len();
        let released_textures = self.textures.len();
        let deadline = Instant::now() + Duration::from_millis(500);
        let (device_idle, device_poll_error) = loop {
            match self.device.poll(wgpu::PollType::Poll) {
                Ok(wgpu::PollStatus::QueueEmpty) => break (true, None),
                Ok(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(_) => {
                    break (
                        false,
                        Some("device queue did not become empty within 500 ms".to_owned()),
                    );
                }
                Err(error) => break (false, Some(error.to_string())),
            }
        };
        CleanupReport {
            device_idle,
            device_poll_error,
            released_primitives,
            released_materials,
            released_textures,
        }
    }
}

fn create_instance() -> wgpu::Instance {
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..Default::default()
    })
}

async fn request_adapter(
    instance: &wgpu::Instance,
    mode: RequestedMode,
    compatible_surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter, String> {
    instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: match mode {
                RequestedMode::Cpu => wgpu::PowerPreference::None,
                RequestedMode::Gpu => wgpu::PowerPreference::HighPerformance,
            },
            force_fallback_adapter: mode == RequestedMode::Cpu,
            compatible_surface,
        })
        .await
        .map_err(|error| format!("no matching Direct3D 12 {} adapter: {error}", mode.as_str()))
}

fn verify_adapter(mode: RequestedMode, info: &wgpu::AdapterInfo) -> Result<(), String> {
    verify_adapter_identity(mode, info.backend, info.device_type, &info.name)
}

fn verify_adapter_identity(
    mode: RequestedMode,
    backend: wgpu::Backend,
    device_type: wgpu::DeviceType,
    name: &str,
) -> Result<(), String> {
    if backend != wgpu::Backend::Dx12 {
        return Err(format!(
            "selected adapter uses {:?}; Direct3D 12 is required",
            backend
        ));
    }
    match mode {
        RequestedMode::Cpu if device_type != wgpu::DeviceType::Cpu => Err(format!(
            "CPU mode selected {:?} adapter {}; a WARP/software CPU adapter is required",
            device_type, name
        )),
        RequestedMode::Gpu if device_type == wgpu::DeviceType::Cpu => Err(format!(
            "GPU mode selected CPU adapter {}; hardware acceleration is required",
            name
        )),
        _ => Ok(()),
    }
}

fn create_frame_target(
    device: &wgpu::Device,
    size: PhysicalSize<u32>,
) -> Result<FrameTarget, String> {
    let size = nonzero_size(size);
    let unpadded_bytes_per_row = size
        .width
        .checked_mul(4)
        .ok_or_else(|| "frame row size overflow".to_owned())?;
    let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bytes_per_row = unpadded_bytes_per_row
        .checked_add(alignment - 1)
        .map(|value| value / alignment * alignment)
        .ok_or_else(|| "padded frame row size overflow".to_owned())?;
    let buffer_size = u64::from(padded_bytes_per_row)
        .checked_mul(u64::from(size.height))
        .ok_or_else(|| "frame readback buffer size overflow".to_owned())?;
    let pixel_len = usize::try_from(
        u64::from(unpadded_bytes_per_row)
            .checked_mul(u64::from(size.height))
            .ok_or_else(|| "frame pixel size overflow".to_owned())?,
    )
    .map_err(|_| "frame pixel size exceeds addressable memory".to_owned())?;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("avatar offscreen frame"),
        size: wgpu::Extent3d {
            width: size.width,
            height: size.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("avatar frame readback"),
        size: buffer_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    Ok(FrameTarget {
        texture,
        view,
        readback,
        padded_bytes_per_row,
        pixels: vec![0; pixel_len],
        map_state: Arc::new(AtomicU8::new(0)),
        size,
    })
}

fn read_frame(
    device: &wgpu::Device,
    frame: &mut FrameTarget,
    submission: wgpu::SubmissionIndex,
    timeout: Duration,
) -> Result<(), String> {
    let slice = frame.readback.slice(..);
    frame.map_state.store(0, Ordering::Release);
    let callback_state = Arc::clone(&frame.map_state);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        callback_state.store(if result.is_ok() { 1 } else { 2 }, Ordering::Release);
    });
    let deadline = Instant::now() + timeout;
    loop {
        device
            .poll(wgpu::PollType::Poll)
            .map_err(|error| format!("renderer frame poll failed: {error}"))?;
        match frame.map_state.load(Ordering::Acquire) {
            1 => break,
            2 => return Err("renderer readback mapping failed".to_owned()),
            0 if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            0 => {
                return Err(format!(
                    "renderer readback callback timed out after {} ms ({submission:?})",
                    timeout.as_millis(),
                ));
            }
            _ => return Err("renderer readback state is invalid".to_owned()),
        }
    }

    let data = slice.get_mapped_range();
    let source_stride = usize::try_from(frame.padded_bytes_per_row)
        .map_err(|_| "source frame stride exceeds usize".to_owned())?;
    let target_stride = usize::try_from(frame.size.width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| "target frame stride overflow".to_owned())?;
    for row in 0..usize::try_from(frame.size.height).map_err(|_| "frame height exceeds usize")? {
        let source_start = row
            .checked_mul(source_stride)
            .ok_or_else(|| "source frame offset overflow".to_owned())?;
        let target_start = row
            .checked_mul(target_stride)
            .ok_or_else(|| "target frame offset overflow".to_owned())?;
        frame.pixels[target_start..target_start + target_stride]
            .copy_from_slice(&data[source_start..source_start + target_stride]);
    }
    drop(data);
    frame.readback.unmap();
    Ok(())
}

fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    image: &model::Image,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width: image.width,
        height: image.height,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        &image.rgba8,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(image.width * 4),
            rows_per_image: Some(image.height),
        },
        size,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn create_depth_target(device: &wgpu::Device, size: PhysicalSize<u32>) -> DepthTarget {
    let size = nonzero_size(size);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("avatar depth"),
        size: wgpu::Extent3d {
            width: size.width,
            height: size.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    DepthTarget {
        _texture: texture,
        view,
    }
}

fn camera_matrix(
    bounds_min: Vec3,
    bounds_max: Vec3,
    size: PhysicalSize<u32>,
    model_scale: f32,
) -> Mat4 {
    let center = (bounds_min + bounds_max) * 0.5;
    let extent = (bounds_max - bounds_min).max(Vec3::splat(0.001));
    let aspect = (size.width as f32 / size.height.max(1) as f32).max(0.001);
    let fitted_half_height = (extent.y * 0.58).max(extent.x * 0.58 / aspect);
    let half_height = fitted_half_height / model_scale.clamp(0.25, 4.0);
    let half_width = half_height * aspect;
    let distance = extent.max_element() * 2.0 + 1.0;
    let eye = center + Vec3::Z * distance;
    let view = Mat4::look_at_rh(eye, center, Vec3::Y);
    let projection = Mat4::orthographic_rh(
        -half_width,
        half_width,
        -half_height,
        half_height,
        0.01,
        distance + extent.z + 1.0,
    );
    projection * view
}

fn posed_world_transforms(
    nodes: &[model::NodePose],
    humanoid_bones: &std::collections::BTreeMap<String, usize>,
    aim_constraints: &[model::AimConstraint],
    pose: PoseFrame,
    local: &mut [Mat4],
    output: &mut [Mat4],
    visit_state: &mut [u8],
) -> Result<(), String> {
    if local.len() != nodes.len() || output.len() != nodes.len() || visit_state.len() != nodes.len()
    {
        return Err("posed node scratch buffers have invalid dimensions".to_owned());
    }
    for (local_transform, node) in local.iter_mut().zip(nodes) {
        *local_transform = node.local_transform;
    }
    output.fill(Mat4::IDENTITY);
    visit_state.fill(0);
    let mut apply = |bone: &str, rotation: Mat4| -> Result<(), String> {
        let index = *humanoid_bones
            .get(bone)
            .ok_or_else(|| format!("vrm3d.standard humanoid bone {bone} is unavailable"))?;
        let transform = local
            .get_mut(index)
            .ok_or_else(|| format!("humanoid bone {bone} references an invalid node"))?;
        *transform *= rotation;
        Ok(())
    };
    apply(
        "neck",
        Mat4::from_rotation_x(pose.head_nod_radians * 0.35)
            * Mat4::from_rotation_z(pose.head_tilt_radians * 0.35),
    )?;
    apply(
        "head",
        Mat4::from_rotation_x(pose.head_nod_radians * 0.65)
            * Mat4::from_rotation_z(pose.head_tilt_radians * 0.65),
    )?;
    const RELAXED_UPPER_ARM_RADIANS: f32 = 1.05;
    const RELAXED_LOWER_ARM_RADIANS: f32 = 0.12;
    apply(
        "leftUpperArm",
        Mat4::from_rotation_z(
            -RELAXED_UPPER_ARM_RADIANS + pose.left_arm_raise_radians + pose.open_arms_radians,
        ),
    )?;
    apply(
        "leftLowerArm",
        Mat4::from_rotation_z(
            -RELAXED_LOWER_ARM_RADIANS
                + pose.left_forearm_wave_radians
                + pose.open_arms_radians * 0.25,
        ),
    )?;
    apply(
        "rightUpperArm",
        Mat4::from_rotation_z(RELAXED_UPPER_ARM_RADIANS - pose.open_arms_radians),
    )?;
    apply(
        "rightLowerArm",
        Mat4::from_rotation_z(RELAXED_LOWER_ARM_RADIANS - pose.open_arms_radians * 0.25),
    )?;

    fn resolve(
        index: usize,
        nodes: &[model::NodePose],
        local: &[Mat4],
        output: &mut [Mat4],
        visit_state: &mut [u8],
    ) -> Result<Mat4, String> {
        match visit_state[index] {
            2 => return Ok(output[index]),
            1 => return Err("VRM node hierarchy contains a cycle".to_owned()),
            _ => {}
        }
        visit_state[index] = 1;
        let parent = if let Some(parent) = nodes[index].parent {
            if parent >= nodes.len() {
                return Err("VRM node hierarchy references an invalid parent".to_owned());
            }
            resolve(parent, nodes, local, output, visit_state)?
        } else {
            Mat4::IDENTITY
        };
        let value = parent * local[index];
        output[index] = value;
        visit_state[index] = 2;
        Ok(value)
    }

    fn resolve_all(
        nodes: &[model::NodePose],
        local: &[Mat4],
        output: &mut [Mat4],
        visit_state: &mut [u8],
    ) -> Result<(), String> {
        output.fill(Mat4::IDENTITY);
        visit_state.fill(0);
        for index in 0..nodes.len() {
            let _ = resolve(index, nodes, local, output, visit_state)?;
        }
        Ok(())
    }

    resolve_all(nodes, local, output, visit_state)?;
    for constraint in aim_constraints {
        apply_aim_constraint(constraint, nodes, local, output)?;
        resolve_all(nodes, local, output, visit_state)?;
    }
    Ok(())
}

fn apply_aim_constraint(
    constraint: &model::AimConstraint,
    nodes: &[model::NodePose],
    local: &mut [Mat4],
    world: &[Mat4],
) -> Result<(), String> {
    let destination_node = nodes
        .get(constraint.destination)
        .ok_or_else(|| "aim constraint destination is unavailable".to_owned())?;
    let destination_world = world
        .get(constraint.destination)
        .ok_or_else(|| "aim constraint destination transform is unavailable".to_owned())?;
    let source_world = world
        .get(constraint.source)
        .ok_or_else(|| "aim constraint source transform is unavailable".to_owned())?;
    let parent_rotation = destination_node
        .parent
        .map(|parent| {
            world
                .get(parent)
                .map(|transform| transform.to_scale_rotation_translation().1)
                .ok_or_else(|| "aim constraint parent transform is unavailable".to_owned())
        })
        .transpose()?
        .unwrap_or(Quat::IDENTITY);
    let (rest_scale, rest_rotation, rest_translation) = destination_node
        .local_transform
        .to_scale_rotation_translation();
    let from = parent_rotation * (rest_rotation * constraint.axis);
    let target_direction =
        source_world.transform_point3(Vec3::ZERO) - destination_world.transform_point3(Vec3::ZERO);
    if !from.is_finite()
        || !target_direction.is_finite()
        || from.length_squared() <= f32::EPSILON
        || target_direction.length_squared() <= f32::EPSILON
    {
        return Err("aim constraint direction is invalid".to_owned());
    }
    let from_to = Quat::from_rotation_arc(from.normalize(), target_direction.normalize());
    let target_rotation = parent_rotation.inverse() * from_to * parent_rotation * rest_rotation;
    let constrained_rotation = rest_rotation
        .slerp(target_rotation, constraint.weight)
        .normalize();
    if !constrained_rotation.is_finite() {
        return Err("aim constraint rotation is invalid".to_owned());
    }
    *local
        .get_mut(constraint.destination)
        .ok_or_else(|| "aim constraint local transform is unavailable".to_owned())? =
        Mat4::from_scale_rotation_translation(rest_scale, constrained_rotation, rest_translation);
    Ok(())
}

fn skin_position(
    position: Vec3,
    joint_indices: [u16; 4],
    joint_weights: [f32; 4],
    joint_nodes: &[usize],
    inverse_bind_matrices: &[Mat4],
    node_world_transforms: &[Mat4],
) -> Result<Vec3, String> {
    let weight_sum = joint_weights
        .iter()
        .copied()
        .filter(|weight| weight.is_finite() && *weight > 0.0)
        .sum::<f32>();
    if weight_sum <= f32::EPSILON {
        return Ok(position);
    }
    let mut result = Vec3::ZERO;
    for (joint_index, weight) in joint_indices.into_iter().zip(joint_weights) {
        if !weight.is_finite() || weight <= 0.0 {
            continue;
        }
        let index = usize::from(joint_index);
        let joint_node = *joint_nodes
            .get(index)
            .ok_or_else(|| "skin joint index exceeds the joint table".to_owned())?;
        let joint_world = *node_world_transforms
            .get(joint_node)
            .ok_or_else(|| "skin joint node transform is unavailable".to_owned())?;
        let inverse_bind = *inverse_bind_matrices
            .get(index)
            .ok_or_else(|| "skin inverse bind matrix is unavailable".to_owned())?;
        result += (joint_world * inverse_bind).transform_point3(position) * (weight / weight_sum);
    }
    Ok(result)
}

const fn nonzero_size(size: PhysicalSize<u32>) -> PhysicalSize<u32> {
    PhysicalSize::new(
        if size.width == 0 { 1 } else { size.width },
        if size.height == 0 { 1 } else { size.height },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_model_scale_changes_projected_size_even_for_wide_models() {
        let bounds_min = Vec3::new(-0.7, 0.0, -0.2);
        let bounds_max = Vec3::new(0.7, 1.6, 0.2);
        let size = PhysicalSize::new(420, 720);
        let center = (bounds_min + bounds_max) * 0.5;
        let projected_width = |scale| {
            let camera = camera_matrix(bounds_min, bounds_max, size, scale);
            let left = camera.transform_point3(Vec3::new(bounds_min.x, center.y, center.z));
            let right = camera.transform_point3(Vec3::new(bounds_max.x, center.y, center.z));
            (right.x - left.x).abs()
        };

        let normal_width = projected_width(1.0);
        let doubled_width = projected_width(2.0);
        let halved_width = projected_width(0.5);

        assert!((doubled_width / normal_width - 2.0).abs() < 0.001);
        assert!((halved_width / normal_width - 0.5).abs() < 0.001);
    }

    #[test]
    fn explicit_backend_modes_reject_the_wrong_adapter_without_fallback() {
        assert!(
            verify_adapter_identity(
                RequestedMode::Cpu,
                wgpu::Backend::Dx12,
                wgpu::DeviceType::DiscreteGpu,
                "hardware"
            )
            .expect_err("CPU mode must not accept hardware")
            .contains("WARP/software CPU adapter")
        );
        assert!(
            verify_adapter_identity(
                RequestedMode::Gpu,
                wgpu::Backend::Dx12,
                wgpu::DeviceType::Cpu,
                "WARP"
            )
            .expect_err("GPU mode must not accept WARP")
            .contains("hardware acceleration is required")
        );
        assert!(
            verify_adapter_identity(
                RequestedMode::Gpu,
                wgpu::Backend::Vulkan,
                wgpu::DeviceType::DiscreteGpu,
                "hardware"
            )
            .expect_err("the production runtime is DX12-only")
            .contains("Direct3D 12 is required")
        );
    }

    #[test]
    fn posed_node_scratch_capacity_is_stable_across_many_frames() {
        let nodes = vec![
            model::NodePose {
                local_transform: Mat4::IDENTITY,
                parent: None,
            },
            model::NodePose {
                local_transform: Mat4::from_translation(Vec3::Y),
                parent: Some(0),
            },
            model::NodePose {
                local_transform: Mat4::from_translation(Vec3::X),
                parent: Some(1),
            },
            model::NodePose {
                local_transform: Mat4::from_translation(Vec3::X),
                parent: Some(2),
            },
            model::NodePose {
                local_transform: Mat4::from_translation(Vec3::NEG_X),
                parent: Some(1),
            },
            model::NodePose {
                local_transform: Mat4::from_translation(Vec3::NEG_X),
                parent: Some(4),
            },
        ];
        let humanoid_bones = [
            ("neck".to_owned(), 0),
            ("head".to_owned(), 1),
            ("leftUpperArm".to_owned(), 2),
            ("leftLowerArm".to_owned(), 3),
            ("rightUpperArm".to_owned(), 4),
            ("rightLowerArm".to_owned(), 5),
        ]
        .into_iter()
        .collect();
        let mut local = vec![Mat4::IDENTITY; nodes.len()];
        let mut world = vec![Mat4::IDENTITY; nodes.len()];
        let mut visit_state = vec![0; nodes.len()];
        let capacities = (local.capacity(), world.capacity(), visit_state.capacity());

        for frame in 0..1_000 {
            posed_world_transforms(
                &nodes,
                &humanoid_bones,
                &[],
                PoseFrame {
                    head_nod_radians: frame as f32 * 0.0001,
                    left_forearm_wave_radians: frame as f32 * 0.0002,
                    ..PoseFrame::default()
                },
                &mut local,
                &mut world,
                &mut visit_state,
            )
            .expect("pose");
            assert_eq!(
                (local.capacity(), world.capacity(), visit_state.capacity()),
                capacities,
            );
        }
        assert!(world.iter().all(|transform| transform.is_finite()));
    }
}
