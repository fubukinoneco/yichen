use std::{
    collections::BTreeMap,
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use serde::Serialize;

const MAX_MODEL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_NODE_COUNT: usize = 1_024;
const MAX_MESH_COUNT: usize = 512;
const MAX_PRIMITIVE_COUNT: usize = 1_024;
const MAX_BUFFER_VIEW_COUNT: usize = 4_096;
const MAX_ACCESSOR_COUNT: usize = 4_096;
const MAX_MATERIAL_COUNT: usize = 256;
const MAX_TEXTURE_COUNT: usize = 256;
const MAX_SKIN_COUNT: usize = 64;
const MAX_SCENE_COUNT: usize = 16;
const MAX_ANIMATION_COUNT: usize = 256;
const MAX_VERTEX_COUNT: usize = 300_000;
const MAX_INDEX_COUNT: usize = 900_000;
const MAX_MORPH_DELTA_COUNT: usize = 1_200_000;
const MAX_TOTAL_SKIN_JOINTS: usize = 512;
const MAX_IMAGE_COUNT: usize = 64;
const MAX_IMAGE_DIMENSION: u32 = 4_096;
const MAX_TOTAL_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_ENCODED_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_ENCODED_IMAGE_BYTES: usize = 64 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
}

impl Vertex {
    pub const ATTRIBUTES: [wgpu::VertexAttribute; 2] =
        wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2];

    pub const fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBUTES,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Primitive {
    pub vertices: Vec<Vertex>,
    pub base_positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub material_index: usize,
    pub node_index: usize,
    pub mesh_index: usize,
    pub morph_targets: Vec<Vec<[f32; 3]>>,
    pub skin: Option<PrimitiveSkin>,
}

#[derive(Clone, Debug)]
pub struct PrimitiveSkin {
    pub joint_nodes: Vec<usize>,
    pub inverse_bind_matrices: Vec<Mat4>,
    pub joint_indices: Vec<[u16; 4]>,
    pub joint_weights: Vec<[f32; 4]>,
}

#[derive(Clone, Debug)]
pub struct NodePose {
    pub local_transform: Mat4,
    pub parent: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct AimConstraint {
    pub destination: usize,
    pub source: usize,
    pub axis: Vec3,
    pub weight: f32,
}

#[derive(Clone, Debug)]
pub struct MorphBinding {
    pub node_index: Option<usize>,
    pub mesh_index: Option<usize>,
    pub target_index: usize,
    pub weight: f32,
}

#[derive(Clone, Copy, Debug)]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
}

#[derive(Clone, Debug)]
pub struct Material {
    pub name: String,
    pub base_color_factor: [f32; 4],
    pub base_color_image: Option<usize>,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
}

#[derive(Clone, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelSummary {
    pub path: PathBuf,
    pub file_size_bytes: u64,
    pub vrm_version: String,
    pub extensions_used: Vec<String>,
    pub supported_extensions: Vec<String>,
    pub ignored_extensions: Vec<String>,
    pub node_count: usize,
    pub mesh_count: usize,
    pub primitive_count: usize,
    pub material_count: usize,
    pub image_count: usize,
    pub expression_count: usize,
    pub morph_target_count: usize,
    pub control_profile: String,
    pub fixed_mouth_expression: String,
    pub vertex_count: usize,
    pub index_count: usize,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

#[derive(Debug)]
pub struct Model {
    pub summary: ModelSummary,
    pub primitives: Vec<Primitive>,
    pub materials: Vec<Material>,
    pub images: Vec<Image>,
    pub expressions: BTreeMap<String, Vec<MorphBinding>>,
    pub nodes: Vec<NodePose>,
    pub humanoid_bones: BTreeMap<String, usize>,
    pub aim_constraints: Vec<AimConstraint>,
}

#[derive(Clone, Debug)]
struct LoadedSkin {
    joint_nodes: Vec<usize>,
    inverse_bind_matrices: Vec<Mat4>,
}

pub fn load(path: &Path) -> Result<Model, String> {
    let canonical_path = path
        .canonicalize()
        .map_err(|error| format!("cannot resolve model path {}: {error}", path.display()))?;
    let file = File::open(&canonical_path)
        .map_err(|error| format!("cannot open model {}: {error}", canonical_path.display()))?;
    let file_size_bytes = file
        .metadata()
        .map_err(|error| format!("cannot inspect model {}: {error}", canonical_path.display()))?
        .len();
    if file_size_bytes == 0 {
        return Err(format!("model {} is empty", canonical_path.display()));
    }
    if file_size_bytes > MAX_MODEL_BYTES {
        return Err(format!(
            "model {} exceeds the {} byte runtime budget",
            canonical_path.display(),
            MAX_MODEL_BYTES
        ));
    }

    let mut model_bytes = Vec::with_capacity(
        usize::try_from(file_size_bytes).map_err(|_| "vrm_container_budget_exceeded".to_owned())?,
    );
    file.take(MAX_MODEL_BYTES + 1)
        .read_to_end(&mut model_bytes)
        .map_err(|error| format!("cannot read model {}: {error}", canonical_path.display()))?;
    if model_bytes.len() as u64 > MAX_MODEL_BYTES {
        return Err("vrm_container_budget_exceeded".to_owned());
    }
    let vrm_json = preflight_glb(&model_bytes)?;
    let (document, buffers, imported_images) =
        gltf::import_slice(&model_bytes).map_err(|error| {
            format!(
                "cannot import VRM/glTF {}: {error}",
                canonical_path.display()
            )
        })?;
    let extensions_used: Vec<String> = document.extensions_used().map(str::to_owned).collect();
    let (supported_extensions, ignored_extensions) =
        classify_extensions(&vrm_json, &extensions_used)?;
    let vrm_version = if extensions_used.iter().any(|name| name == "VRMC_vrm") {
        "1.0"
    } else if extensions_used.iter().any(|name| name == "VRM") {
        "0.x"
    } else {
        return Err(format!(
            "{} is valid glTF but does not declare the VRM or VRMC_vrm extension",
            canonical_path.display()
        ));
    };

    let images: Vec<Image> = imported_images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            convert_image(image)
                .map_err(|error| format!("cannot convert embedded image #{index}: {error}"))
        })
        .collect::<Result<_, _>>()?;
    if images.len() > MAX_IMAGE_COUNT
        || images
            .iter()
            .any(|image| image.width > MAX_IMAGE_DIMENSION || image.height > MAX_IMAGE_DIMENSION)
        || images
            .iter()
            .try_fold(0_u64, |total, image| {
                total.checked_add(u64::from(image.width) * u64::from(image.height))
            })
            .is_none_or(|pixels| pixels > MAX_TOTAL_IMAGE_PIXELS)
    {
        return Err(format!(
            "{} exceeds the renderer texture budget",
            canonical_path.display()
        ));
    }
    let expressions = read_expression_bindings(&vrm_json);
    let humanoid_bones = read_humanoid_bones(&vrm_json);
    let aim_constraints = read_aim_constraints(&vrm_json)?;

    let mut materials: Vec<Material> = document
        .materials()
        .map(|material| {
            let pbr = material.pbr_metallic_roughness();
            let alpha_mode = match material.alpha_mode() {
                gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
                gltf::material::AlphaMode::Mask => AlphaMode::Mask,
                gltf::material::AlphaMode::Blend => AlphaMode::Blend,
            };
            Material {
                name: material.name().unwrap_or("unnamed").to_owned(),
                base_color_factor: pbr.base_color_factor(),
                base_color_image: pbr
                    .base_color_texture()
                    .map(|texture| texture.texture().source().index()),
                alpha_mode,
                alpha_cutoff: material.alpha_cutoff().unwrap_or(0.5),
            }
        })
        .collect();
    if materials.is_empty() {
        materials.push(Material {
            name: "default".to_owned(),
            base_color_factor: [1.0; 4],
            base_color_image: None,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
        });
    }

    let nodes = read_node_poses(&document)?;
    let node_world_transforms = bind_world_transforms(&nodes)?;
    let skins = read_skins(&document, &buffers)?;
    let mut primitives = Vec::new();
    let mut bounds_min = Vec3::splat(f32::INFINITY);
    let mut bounds_max = Vec3::splat(f32::NEG_INFINITY);
    let scene = document
        .default_scene()
        .or_else(|| document.scenes().next())
        .ok_or_else(|| format!("model {} has no scene", canonical_path.display()))?;
    for node in scene.nodes() {
        collect_node(
            node,
            &buffers,
            &node_world_transforms,
            &skins,
            materials.len(),
            &mut primitives,
            &mut bounds_min,
            &mut bounds_max,
        )?;
    }

    if primitives.is_empty() {
        return Err(format!(
            "model {} has no triangle primitives with POSITION data",
            canonical_path.display()
        ));
    }
    if !bounds_min.is_finite() || !bounds_max.is_finite() || bounds_min.cmpeq(bounds_max).all() {
        return Err(format!(
            "model {} produced invalid or empty geometry bounds",
            canonical_path.display()
        ));
    }
    let (vertex_count, index_count, _morph_delta_count) =
        validate_collected_geometry_budgets(&primitives)?;
    validate_expression_bindings(&primitives, &expressions)?;
    let fixed_mouth_expression = verify_standard_control_profile(&vrm_json, &expressions)?;
    verify_standard_bone_influences(&primitives, &humanoid_bones, nodes.len())?;

    let primitive_count = primitives.len();
    let morph_target_count = primitives
        .iter()
        .map(|primitive| primitive.morph_targets.len())
        .sum();
    let summary = ModelSummary {
        path: canonical_path,
        file_size_bytes,
        vrm_version: vrm_version.to_owned(),
        extensions_used,
        supported_extensions,
        ignored_extensions,
        node_count: document.nodes().count(),
        mesh_count: document.meshes().count(),
        primitive_count,
        material_count: materials.len(),
        image_count: images.len(),
        expression_count: expressions.len(),
        morph_target_count,
        control_profile: "vrm3d.standard".to_owned(),
        fixed_mouth_expression: fixed_mouth_expression.clone(),
        vertex_count,
        index_count,
        bounds_min: bounds_min.to_array(),
        bounds_max: bounds_max.to_array(),
    };

    Ok(Model {
        summary,
        primitives,
        materials,
        images,
        expressions,
        nodes,
        humanoid_bones,
        aim_constraints,
    })
}

fn validate_collected_geometry_budgets(
    primitives: &[Primitive],
) -> Result<(usize, usize, usize), String> {
    if primitives.len() > MAX_PRIMITIVE_COUNT {
        return Err("vrm_primitive_budget_exceeded".to_owned());
    }
    let mut vertices = 0_usize;
    let mut indices = 0_usize;
    let mut morph_deltas = 0_usize;
    for primitive in primitives {
        vertices = vertices
            .checked_add(primitive.vertices.len())
            .ok_or_else(|| "vrm_vertex_budget_exceeded".to_owned())?;
        indices = indices
            .checked_add(primitive.indices.len())
            .ok_or_else(|| "vrm_index_budget_exceeded".to_owned())?;
        morph_deltas = primitive
            .morph_targets
            .iter()
            .try_fold(morph_deltas, |total, target| {
                total
                    .checked_add(target.len())
                    .ok_or_else(|| "vrm_morph_budget_exceeded".to_owned())
            })?;
    }
    if vertices > MAX_VERTEX_COUNT {
        return Err("vrm_vertex_budget_exceeded".to_owned());
    }
    if indices > MAX_INDEX_COUNT {
        return Err("vrm_index_budget_exceeded".to_owned());
    }
    if morph_deltas > MAX_MORPH_DELTA_COUNT {
        return Err("vrm_morph_budget_exceeded".to_owned());
    }
    Ok((vertices, indices, morph_deltas))
}

fn verify_standard_bone_influences(
    primitives: &[Primitive],
    humanoid_bones: &BTreeMap<String, usize>,
    node_count: usize,
) -> Result<(), String> {
    for (name, node) in humanoid_bones {
        if *node >= node_count {
            return Err(format!("humanoid bone {name} references an invalid node"));
        }
    }
    for bone in [
        "neck",
        "head",
        "leftUpperArm",
        "leftLowerArm",
        "rightUpperArm",
        "rightLowerArm",
    ] {
        let node = humanoid_bones
            .get(bone)
            .ok_or_else(|| format!("vrm3d.standard humanoid bone {bone} is missing"))?;
        let influenced = primitives.iter().any(|primitive| {
            let Some(skin) = primitive.skin.as_ref() else {
                return false;
            };
            let Some(joint_slot) = skin
                .joint_nodes
                .iter()
                .position(|joint_node| joint_node == node)
            else {
                return false;
            };
            skin.joint_indices
                .iter()
                .zip(&skin.joint_weights)
                .any(|(indices, weights)| {
                    indices.iter().zip(weights).any(|(index, weight)| {
                        usize::from(*index) == joint_slot && weight.is_finite() && *weight > 0.0001
                    })
                })
        });
        if !influenced {
            return Err(format!(
                "VRM cannot use vrm3d.standard; humanoid bone {bone} has no skinned vertices"
            ));
        }
    }
    Ok(())
}

fn classify_extensions(
    root: &serde_json::Value,
    used: &[String],
) -> Result<(Vec<String>, Vec<String>), String> {
    const SUPPORTED: [&str; 3] = ["VRMC_vrm", "VRM", "KHR_materials_unlit"];
    let required = root
        .get("extensionsRequired")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>();
    let blocked = required
        .iter()
        .filter(|extension| !SUPPORTED.contains(extension))
        .copied()
        .collect::<Vec<_>>();
    if !blocked.is_empty() {
        return Err(format!(
            "VRM requires unsupported glTF extensions: {}",
            blocked.join(", ")
        ));
    }
    let mut supported = used
        .iter()
        .filter(|extension| SUPPORTED.contains(&extension.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let mut ignored = used
        .iter()
        .filter(|extension| !SUPPORTED.contains(&extension.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    supported.sort();
    supported.dedup();
    ignored.sort();
    ignored.dedup();
    Ok((supported, ignored))
}

fn validate_expression_bindings(
    primitives: &[Primitive],
    expressions: &BTreeMap<String, Vec<MorphBinding>>,
) -> Result<(), String> {
    for (name, bindings) in expressions {
        for binding in bindings {
            let target_exists = primitives.iter().any(|primitive| {
                binding
                    .node_index
                    .is_none_or(|node| node == primitive.node_index)
                    && binding
                        .mesh_index
                        .is_none_or(|mesh| mesh == primitive.mesh_index)
                    && binding.target_index < primitive.morph_targets.len()
            });
            if !target_exists {
                return Err(format!(
                    "VRM expression {name:?} references a missing morph target"
                ));
            }
        }
    }
    Ok(())
}

fn verify_standard_control_profile(
    root: &serde_json::Value,
    expressions: &BTreeMap<String, Vec<MorphBinding>>,
) -> Result<String, String> {
    const REQUIRED_BONES: [&str; 11] = [
        "hips",
        "spine",
        "chest",
        "neck",
        "head",
        "leftUpperArm",
        "leftLowerArm",
        "leftHand",
        "rightUpperArm",
        "rightLowerArm",
        "rightHand",
    ];
    let extensions = root
        .get("extensions")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "VRM extensions are missing".to_owned())?;
    let present = if let Some(vrm1) = extensions.get("VRMC_vrm") {
        let bones = vrm1
            .get("humanoid")
            .and_then(|humanoid| humanoid.get("humanBones"))
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| "VRM1 humanoid humanBones are missing".to_owned())?;
        REQUIRED_BONES
            .iter()
            .filter(|bone| {
                bones
                    .get(**bone)
                    .and_then(|value| value.get("node"))
                    .and_then(serde_json::Value::as_u64)
                    .is_some()
            })
            .copied()
            .collect::<Vec<_>>()
    } else if let Some(vrm0) = extensions.get("VRM") {
        let bones = vrm0
            .get("humanoid")
            .and_then(|humanoid| humanoid.get("humanBones"))
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "VRM0 humanoid humanBones are missing".to_owned())?;
        REQUIRED_BONES
            .iter()
            .filter(|required| {
                bones.iter().any(|bone| {
                    bone.get("bone").and_then(serde_json::Value::as_str) == Some(**required)
                        && bone
                            .get("node")
                            .and_then(serde_json::Value::as_u64)
                            .is_some()
                })
            })
            .copied()
            .collect::<Vec<_>>()
    } else {
        return Err("VRM metadata extension is missing".to_owned());
    };
    let missing = REQUIRED_BONES
        .iter()
        .filter(|required| !present.contains(required))
        .copied()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!(
            "VRM cannot use vrm3d.standard; required humanoid bones are missing: {}",
            missing.join(", ")
        ));
    }
    ["aa", "a"]
        .into_iter()
        .find(|name| expressions.contains_key(*name))
        .map(str::to_owned)
        .ok_or_else(|| {
            "VRM cannot use vrm3d.standard; an aa/a mouth expression is required".to_owned()
        })
}

#[allow(clippy::too_many_arguments)]
fn collect_node(
    node: gltf::Node<'_>,
    buffers: &[gltf::buffer::Data],
    node_world_transforms: &[Mat4],
    skins: &[LoadedSkin],
    material_count: usize,
    primitives: &mut Vec<Primitive>,
    bounds_min: &mut Vec3,
    bounds_max: &mut Vec3,
) -> Result<(), String> {
    let world_transform = *node_world_transforms
        .get(node.index())
        .ok_or_else(|| "mesh node transform is unavailable".to_owned())?;

    if let Some(mesh) = node.mesh() {
        for primitive in mesh.primitives() {
            if primitive.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            let reader = primitive.reader(|buffer| Some(&buffers[buffer.index()].0));
            let positions: Vec<[f32; 3]> = reader
                .read_positions()
                .ok_or_else(|| {
                    format!(
                        "mesh {} primitive is missing POSITION",
                        mesh.name().unwrap_or("unnamed")
                    )
                })?
                .collect();
            let uvs: Vec<[f32; 2]> = reader
                .read_tex_coords(0)
                .map(|coordinates| coordinates.into_f32().collect())
                .unwrap_or_else(|| vec![[0.0, 0.0]; positions.len()]);
            if uvs.len() != positions.len() {
                return Err(format!(
                    "mesh {} primitive has {} positions but {} texture coordinates",
                    mesh.name().unwrap_or("unnamed"),
                    positions.len(),
                    uvs.len()
                ));
            }

            let primitive_skin = if let Some(skin) = node.skin() {
                let skin_data = skins
                    .get(skin.index())
                    .ok_or_else(|| format!("skin {} is unavailable", skin.index()))?;
                let joint_indices = reader
                    .read_joints(0)
                    .ok_or_else(|| {
                        format!(
                            "skinned mesh {} is missing JOINTS_0",
                            mesh.name().unwrap_or("unnamed")
                        )
                    })?
                    .into_u16()
                    .collect::<Vec<_>>();
                let joint_weights = reader
                    .read_weights(0)
                    .ok_or_else(|| {
                        format!(
                            "skinned mesh {} is missing WEIGHTS_0",
                            mesh.name().unwrap_or("unnamed")
                        )
                    })?
                    .into_f32()
                    .collect::<Vec<_>>();
                if joint_indices.len() != positions.len()
                    || joint_weights.len() != positions.len()
                    || joint_indices
                        .iter()
                        .flatten()
                        .any(|joint| usize::from(*joint) >= skin_data.joint_nodes.len())
                {
                    return Err(format!(
                        "skinned mesh {} has invalid joint/weight data",
                        mesh.name().unwrap_or("unnamed")
                    ));
                }
                Some(PrimitiveSkin {
                    joint_nodes: skin_data.joint_nodes.clone(),
                    inverse_bind_matrices: skin_data.inverse_bind_matrices.clone(),
                    joint_indices,
                    joint_weights,
                })
            } else {
                None
            };
            let vertices: Vec<Vertex> = positions
                .iter()
                .copied()
                .zip(uvs)
                .enumerate()
                .map(|(index, (position, uv))| {
                    let transformed = if let Some(skin) = primitive_skin.as_ref() {
                        skinned_position(
                            position,
                            skin.joint_indices[index],
                            skin.joint_weights[index],
                            &skin.joint_nodes,
                            &skin.inverse_bind_matrices,
                            node_world_transforms,
                        )
                    } else {
                        world_transform.transform_point3(Vec3::from_array(position))
                    };
                    *bounds_min = bounds_min.min(transformed);
                    *bounds_max = bounds_max.max(transformed);
                    Vertex {
                        position: transformed.to_array(),
                        uv,
                    }
                })
                .collect();
            let morph_targets = reader
                .read_morph_targets()
                .map(|(positions, _, _)| {
                    positions
                        .map(Iterator::collect::<Vec<_>>)
                        .unwrap_or_else(|| vec![[0.0; 3]; vertices.len()])
                })
                .collect::<Vec<_>>();
            if morph_targets
                .iter()
                .any(|target| target.len() != vertices.len())
            {
                return Err(format!(
                    "mesh {} has a morph target with a mismatched vertex count",
                    mesh.name().unwrap_or("unnamed")
                ));
            }
            let indices: Vec<u32> = reader
                .read_indices()
                .map(|indices| indices.into_u32().collect())
                .unwrap_or_else(|| (0..vertices.len() as u32).collect());
            if !indices.len().is_multiple_of(3) {
                return Err(format!(
                    "mesh {} triangle primitive has a non-triangular index count {}",
                    mesh.name().unwrap_or("unnamed"),
                    indices.len()
                ));
            }
            let material_index = primitive
                .material()
                .index()
                .filter(|index| *index < material_count)
                .unwrap_or(0);
            primitives.push(Primitive {
                vertices,
                base_positions: positions,
                indices,
                material_index,
                node_index: node.index(),
                mesh_index: mesh.index(),
                morph_targets,
                skin: primitive_skin,
            });
        }
    }

    for child in node.children() {
        collect_node(
            child,
            buffers,
            node_world_transforms,
            skins,
            material_count,
            primitives,
            bounds_min,
            bounds_max,
        )?;
    }
    Ok(())
}

fn read_node_poses(document: &gltf::Document) -> Result<Vec<NodePose>, String> {
    let mut nodes = document
        .nodes()
        .map(|node| NodePose {
            local_transform: Mat4::from_cols_array_2d(&node.transform().matrix()),
            parent: None,
        })
        .collect::<Vec<_>>();
    for node in document.nodes() {
        for child in node.children() {
            let child_pose = nodes
                .get_mut(child.index())
                .ok_or_else(|| "child node index exceeds node table".to_owned())?;
            if child_pose.parent.replace(node.index()).is_some() {
                return Err("VRM node has more than one parent".to_owned());
            }
        }
    }
    Ok(nodes)
}

fn bind_world_transforms(nodes: &[NodePose]) -> Result<Vec<Mat4>, String> {
    fn resolve(
        index: usize,
        nodes: &[NodePose],
        output: &mut [Option<Mat4>],
        visiting: &mut [bool],
    ) -> Result<Mat4, String> {
        if let Some(value) = output[index] {
            return Ok(value);
        }
        if visiting[index] {
            return Err("VRM node hierarchy contains a cycle".to_owned());
        }
        visiting[index] = true;
        let parent = if let Some(parent) = nodes[index].parent {
            resolve(parent, nodes, output, visiting)?
        } else {
            Mat4::IDENTITY
        };
        let value = parent * nodes[index].local_transform;
        output[index] = Some(value);
        visiting[index] = false;
        Ok(value)
    }

    let mut output = vec![None; nodes.len()];
    let mut visiting = vec![false; nodes.len()];
    for index in 0..nodes.len() {
        let _ = resolve(index, nodes, &mut output, &mut visiting)?;
    }
    output
        .into_iter()
        .map(|value| value.ok_or_else(|| "VRM node transform is unavailable".to_owned()))
        .collect()
}

fn read_skins(
    document: &gltf::Document,
    buffers: &[gltf::buffer::Data],
) -> Result<Vec<LoadedSkin>, String> {
    document
        .skins()
        .map(|skin| {
            let joint_nodes = skin.joints().map(|joint| joint.index()).collect::<Vec<_>>();
            if joint_nodes.is_empty() || joint_nodes.len() > 512 {
                return Err(format!("skin {} has an invalid joint count", skin.index()));
            }
            let inverse_bind_matrices = skin
                .reader(|buffer| Some(&buffers[buffer.index()].0))
                .read_inverse_bind_matrices()
                .map(|matrices| {
                    matrices
                        .map(|matrix| Mat4::from_cols_array_2d(&matrix))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| vec![Mat4::IDENTITY; joint_nodes.len()]);
            if inverse_bind_matrices.len() != joint_nodes.len()
                || inverse_bind_matrices
                    .iter()
                    .any(|matrix| !matrix.is_finite())
            {
                return Err(format!(
                    "skin {} has invalid inverse bind matrices",
                    skin.index()
                ));
            }
            Ok(LoadedSkin {
                joint_nodes,
                inverse_bind_matrices,
            })
        })
        .collect()
}

fn skinned_position(
    position: [f32; 3],
    joint_indices: [u16; 4],
    joint_weights: [f32; 4],
    joint_nodes: &[usize],
    inverse_bind_matrices: &[Mat4],
    node_world_transforms: &[Mat4],
) -> Vec3 {
    let position = Vec3::from_array(position);
    let weight_sum = joint_weights
        .iter()
        .copied()
        .filter(|weight| weight.is_finite() && *weight > 0.0)
        .sum::<f32>();
    if weight_sum <= f32::EPSILON {
        return position;
    }
    joint_indices
        .into_iter()
        .zip(joint_weights)
        .filter(|(_, weight)| weight.is_finite() && *weight > 0.0)
        .fold(Vec3::ZERO, |result, (joint_index, weight)| {
            let index = usize::from(joint_index);
            let joint_node = joint_nodes[index];
            let matrix = node_world_transforms[joint_node] * inverse_bind_matrices[index];
            result + matrix.transform_point3(position) * (weight / weight_sum)
        })
}

fn read_humanoid_bones(root: &serde_json::Value) -> BTreeMap<String, usize> {
    let mut bones = BTreeMap::new();
    if let Some(human_bones) = root
        .get("extensions")
        .and_then(|extensions| extensions.get("VRMC_vrm"))
        .and_then(|vrm| vrm.get("humanoid"))
        .and_then(|humanoid| humanoid.get("humanBones"))
        .and_then(serde_json::Value::as_object)
    {
        for (name, value) in human_bones {
            if let Some(node) = value
                .get("node")
                .and_then(serde_json::Value::as_u64)
                .and_then(|node| usize::try_from(node).ok())
            {
                bones.insert(name.clone(), node);
            }
        }
    }
    if let Some(human_bones) = root
        .get("extensions")
        .and_then(|extensions| extensions.get("VRM"))
        .and_then(|vrm| vrm.get("humanoid"))
        .and_then(|humanoid| humanoid.get("humanBones"))
        .and_then(serde_json::Value::as_array)
    {
        for value in human_bones {
            if let (Some(name), Some(node)) = (
                value.get("bone").and_then(serde_json::Value::as_str),
                value
                    .get("node")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|node| usize::try_from(node).ok()),
            ) {
                bones.insert(name.to_owned(), node);
            }
        }
    }
    bones
}

fn read_aim_constraints(root: &serde_json::Value) -> Result<Vec<AimConstraint>, String> {
    let Some(nodes) = root.get("nodes").and_then(serde_json::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut constraints = Vec::new();
    for (destination, node) in nodes.iter().enumerate() {
        let Some(aim) = node
            .get("extensions")
            .and_then(|extensions| extensions.get("VRMC_node_constraint"))
            .and_then(|extension| extension.get("constraint"))
            .and_then(|constraint| constraint.get("aim"))
        else {
            continue;
        };
        let source = aim
            .get("source")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value < nodes.len() && *value != destination)
            .ok_or_else(|| "vrm_aim_constraint_source_invalid".to_owned())?;
        let axis = match aim.get("aimAxis").and_then(serde_json::Value::as_str) {
            Some("PositiveX") => Vec3::X,
            Some("NegativeX") => Vec3::NEG_X,
            Some("PositiveY") => Vec3::Y,
            Some("NegativeY") => Vec3::NEG_Y,
            Some("PositiveZ") => Vec3::Z,
            Some("NegativeZ") => Vec3::NEG_Z,
            _ => return Err("vrm_aim_constraint_axis_invalid".to_owned()),
        };
        let weight = aim
            .get("weight")
            .map_or(Some(1.0), serde_json::Value::as_f64)
            .map(|value| value as f32)
            .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
            .ok_or_else(|| "vrm_aim_constraint_weight_invalid".to_owned())?;
        constraints.push(AimConstraint {
            destination,
            source,
            axis,
            weight,
        });
    }
    Ok(constraints)
}

fn preflight_glb(bytes: &[u8]) -> Result<serde_json::Value, String> {
    const GLB_MAGIC: u32 = 0x4654_6c67;
    const GLB_JSON_CHUNK: u32 = 0x4e4f_534a;
    const GLB_BIN_CHUNK: u32 = 0x004e_4942;
    if bytes.len() < 20 || bytes.len() as u64 > MAX_MODEL_BYTES {
        return Err("vrm_container_budget_exceeded".to_owned());
    }
    let magic = read_u32(bytes, 0)?;
    let version = read_u32(bytes, 4)?;
    let declared_length = read_u32(bytes, 8)?;
    let json_length =
        usize::try_from(read_u32(bytes, 12)?).map_err(|_| "vrm_json_budget_exceeded".to_owned())?;
    let json_type = read_u32(bytes, 16)?;
    let json_end = 20_usize
        .checked_add(json_length)
        .ok_or_else(|| "vrm_container_invalid".to_owned())?;
    if magic != GLB_MAGIC
        || version != 2
        || usize::try_from(declared_length).ok() != Some(bytes.len())
        || json_type != GLB_JSON_CHUNK
        || json_length == 0
        || json_length > MAX_JSON_BYTES
        || json_end > bytes.len()
    {
        return Err("vrm_container_invalid".to_owned());
    }
    let mut json_bytes = &bytes[20..json_end];
    while json_bytes
        .last()
        .is_some_and(|byte| matches!(*byte, 0 | b' '))
    {
        json_bytes = &json_bytes[..json_bytes.len() - 1];
    }
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|_| "vrm_json_invalid".to_owned())?;
    let bin_header_end = json_end
        .checked_add(8)
        .ok_or_else(|| "vrm_container_invalid".to_owned())?;
    if bin_header_end > bytes.len() || read_u32(bytes, json_end + 4)? != GLB_BIN_CHUNK {
        return Err("vrm_self_contained_bin_required".to_owned());
    }
    let bin_length = usize::try_from(read_u32(bytes, json_end)?)
        .map_err(|_| "vrm_container_invalid".to_owned())?;
    let bin_end = bin_header_end
        .checked_add(bin_length)
        .ok_or_else(|| "vrm_container_invalid".to_owned())?;
    if bin_end > bytes.len() {
        return Err("vrm_container_invalid".to_owned());
    }
    validate_structure_budgets(&root)?;
    validate_self_contained_resources(&root, &bytes[bin_header_end..bin_end])?;
    Ok(root)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    bytes
        .get(offset..offset.saturating_add(4))
        .and_then(|value| value.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| "vrm_container_invalid".to_owned())
}

fn validate_self_contained_resources(root: &serde_json::Value, bin: &[u8]) -> Result<(), String> {
    let buffers = root
        .get("buffers")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "vrm_self_contained_buffer_required".to_owned())?;
    let [buffer] = buffers.as_slice() else {
        return Err("vrm_exactly_one_embedded_buffer_required".to_owned());
    };
    if buffer.get("uri").is_some() {
        return Err("vrm_external_buffer_uri_rejected".to_owned());
    }
    let declared_buffer_bytes = buffer
        .get("byteLength")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "vrm_buffer_length_invalid".to_owned())?;
    if declared_buffer_bytes > bin.len() {
        return Err("vrm_buffer_length_invalid".to_owned());
    }
    let views = root
        .get("bufferViews")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "vrm_buffer_views_required".to_owned())?;
    if views.len() > MAX_BUFFER_VIEW_COUNT {
        return Err("vrm_buffer_view_budget_exceeded".to_owned());
    }
    let mut ranges = Vec::with_capacity(views.len());
    for view in views {
        if view.get("buffer").and_then(serde_json::Value::as_u64) != Some(0) {
            return Err("vrm_external_buffer_view_rejected".to_owned());
        }
        let start = view
            .get("byteOffset")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let length = view
            .get("byteLength")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "vrm_buffer_view_invalid".to_owned())?;
        let start = usize::try_from(start).map_err(|_| "vrm_buffer_view_invalid".to_owned())?;
        let length = usize::try_from(length).map_err(|_| "vrm_buffer_view_invalid".to_owned())?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| "vrm_buffer_view_invalid".to_owned())?;
        if end > declared_buffer_bytes || end > bin.len() {
            return Err("vrm_buffer_view_invalid".to_owned());
        }
        ranges.push(start..end);
    }
    let images = root
        .get("images")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if images.len() > MAX_IMAGE_COUNT {
        return Err("vrm_image_count_budget_exceeded".to_owned());
    }
    let mut total_encoded = 0_usize;
    let mut total_pixels = 0_u64;
    for image in images {
        if image.get("uri").is_some() {
            return Err("vrm_external_image_uri_rejected".to_owned());
        }
        let view_index = image
            .get("bufferView")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| "vrm_embedded_image_buffer_view_required".to_owned())?;
        let range = ranges
            .get(view_index)
            .ok_or_else(|| "vrm_embedded_image_buffer_view_invalid".to_owned())?;
        let encoded = &bin[range.clone()];
        if encoded.is_empty() || encoded.len() > MAX_ENCODED_IMAGE_BYTES {
            return Err("vrm_encoded_image_budget_exceeded".to_owned());
        }
        total_encoded = total_encoded
            .checked_add(encoded.len())
            .ok_or_else(|| "vrm_encoded_image_budget_exceeded".to_owned())?;
        if total_encoded > MAX_TOTAL_ENCODED_IMAGE_BYTES {
            return Err("vrm_encoded_image_budget_exceeded".to_owned());
        }
        let format = match image.get("mimeType").and_then(serde_json::Value::as_str) {
            Some("image/png") => image::ImageFormat::Png,
            Some("image/jpeg") => image::ImageFormat::Jpeg,
            _ => return Err("vrm_image_mime_unsupported".to_owned()),
        };
        let (width, height) = image::ImageReader::with_format(Cursor::new(encoded), format)
            .into_dimensions()
            .map_err(|_| "vrm_image_header_invalid".to_owned())?;
        validate_image_dimensions(width, height, &mut total_pixels)?;
    }
    Ok(())
}

fn validate_image_dimensions(
    width: u32,
    height: u32,
    total_pixels: &mut u64,
) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err("vrm_image_dimensions_budget_exceeded".to_owned());
    }
    *total_pixels = total_pixels
        .checked_add(u64::from(width) * u64::from(height))
        .ok_or_else(|| "vrm_image_pixels_budget_exceeded".to_owned())?;
    if *total_pixels > MAX_TOTAL_IMAGE_PIXELS {
        return Err("vrm_image_pixels_budget_exceeded".to_owned());
    }
    Ok(())
}

fn validate_structure_budgets(root: &serde_json::Value) -> Result<(), String> {
    let array_len = |field: &str| {
        root.get(field)
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len)
    };
    for (field, limit, error) in [
        (
            "bufferViews",
            MAX_BUFFER_VIEW_COUNT,
            "vrm_buffer_view_budget_exceeded",
        ),
        (
            "accessors",
            MAX_ACCESSOR_COUNT,
            "vrm_accessor_budget_exceeded",
        ),
        (
            "materials",
            MAX_MATERIAL_COUNT,
            "vrm_material_budget_exceeded",
        ),
        ("textures", MAX_TEXTURE_COUNT, "vrm_texture_budget_exceeded"),
        ("skins", MAX_SKIN_COUNT, "vrm_skin_budget_exceeded"),
        ("scenes", MAX_SCENE_COUNT, "vrm_scene_budget_exceeded"),
        (
            "animations",
            MAX_ANIMATION_COUNT,
            "vrm_animation_budget_exceeded",
        ),
    ] {
        if array_len(field) > limit {
            return Err(error.to_owned());
        }
    }
    let nodes = root
        .get("nodes")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let meshes = root
        .get("meshes")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if nodes.len() > MAX_NODE_COUNT {
        return Err("vrm_node_budget_exceeded".to_owned());
    }
    if meshes.len() > MAX_MESH_COUNT {
        return Err("vrm_mesh_budget_exceeded".to_owned());
    }
    let accessors = root
        .get("accessors")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let accessor_count = |index: usize| -> Result<usize, String> {
        accessors
            .get(index)
            .and_then(|accessor| accessor.get("count"))
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| "vrm_accessor_count_invalid".to_owned())
    };
    let mut mesh_budgets = Vec::with_capacity(meshes.len());
    let mut primitive_count = 0_usize;
    for mesh in meshes {
        let mut mesh_vertices = 0_usize;
        let mut mesh_indices = 0_usize;
        let mut mesh_morphs = 0_usize;
        for primitive in mesh
            .get("primitives")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            if primitive
                .get("mode")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|mode| mode != 4)
            {
                continue;
            }
            primitive_count = primitive_count
                .checked_add(1)
                .ok_or_else(|| "vrm_primitive_budget_exceeded".to_owned())?;
            let position_accessor = primitive
                .get("attributes")
                .and_then(|value| value.get("POSITION"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| "vrm_position_accessor_required".to_owned())?;
            let vertices = accessor_count(position_accessor)?;
            let indices = primitive
                .get("indices")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .map(&accessor_count)
                .transpose()?
                .unwrap_or(vertices);
            let target_count = primitive
                .get("targets")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            mesh_vertices = mesh_vertices
                .checked_add(vertices)
                .ok_or_else(|| "vrm_vertex_budget_exceeded".to_owned())?;
            mesh_indices = mesh_indices
                .checked_add(indices)
                .ok_or_else(|| "vrm_index_budget_exceeded".to_owned())?;
            mesh_morphs = mesh_morphs
                .checked_add(
                    vertices
                        .checked_mul(target_count)
                        .ok_or_else(|| "vrm_morph_budget_exceeded".to_owned())?,
                )
                .ok_or_else(|| "vrm_morph_budget_exceeded".to_owned())?;
        }
        mesh_budgets.push((mesh_vertices, mesh_indices, mesh_morphs));
    }
    if primitive_count > MAX_PRIMITIVE_COUNT {
        return Err("vrm_primitive_budget_exceeded".to_owned());
    }
    let mut vertices = 0_usize;
    let mut indices = 0_usize;
    let mut morphs = 0_usize;
    for node in nodes {
        let Some(mesh_index) = node
            .get("mesh")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
        else {
            continue;
        };
        let (mesh_vertices, mesh_indices, mesh_morphs) = mesh_budgets
            .get(mesh_index)
            .ok_or_else(|| "vrm_mesh_reference_invalid".to_owned())?;
        vertices = vertices
            .checked_add(*mesh_vertices)
            .ok_or_else(|| "vrm_vertex_budget_exceeded".to_owned())?;
        indices = indices
            .checked_add(*mesh_indices)
            .ok_or_else(|| "vrm_index_budget_exceeded".to_owned())?;
        morphs = morphs
            .checked_add(*mesh_morphs)
            .ok_or_else(|| "vrm_morph_budget_exceeded".to_owned())?;
    }
    if vertices > MAX_VERTEX_COUNT {
        return Err("vrm_vertex_budget_exceeded".to_owned());
    }
    if indices > MAX_INDEX_COUNT {
        return Err("vrm_index_budget_exceeded".to_owned());
    }
    if morphs > MAX_MORPH_DELTA_COUNT {
        return Err("vrm_morph_budget_exceeded".to_owned());
    }
    let total_joints = root
        .get("skins")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .try_fold(0_usize, |total, skin| {
            total
                .checked_add(
                    skin.get("joints")
                        .and_then(serde_json::Value::as_array)
                        .map_or(0, Vec::len),
                )
                .ok_or_else(|| "vrm_skin_joint_budget_exceeded".to_owned())
        })?;
    if total_joints > MAX_TOTAL_SKIN_JOINTS {
        return Err("vrm_skin_joint_budget_exceeded".to_owned());
    }
    Ok(())
}

fn read_expression_bindings(root: &serde_json::Value) -> BTreeMap<String, Vec<MorphBinding>> {
    let mut result = BTreeMap::new();
    if let Some(vrm) = root
        .get("extensions")
        .and_then(|extensions| extensions.get("VRMC_vrm"))
        .and_then(serde_json::Value::as_object)
        && let Some(expressions) = vrm
            .get("expressions")
            .and_then(serde_json::Value::as_object)
    {
        for group_name in ["preset", "custom"] {
            let Some(group) = expressions
                .get(group_name)
                .and_then(serde_json::Value::as_object)
            else {
                continue;
            };
            for (name, expression) in group {
                let bindings = expression
                    .get("morphTargetBinds")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|binding| {
                        Some(MorphBinding {
                            node_index: binding
                                .get("node")
                                .and_then(serde_json::Value::as_u64)
                                .and_then(|value| usize::try_from(value).ok()),
                            mesh_index: None,
                            target_index: binding
                                .get("index")
                                .and_then(serde_json::Value::as_u64)
                                .and_then(|value| usize::try_from(value).ok())?,
                            weight: binding
                                .get("weight")
                                .and_then(serde_json::Value::as_f64)
                                .unwrap_or(1.0)
                                .clamp(0.0, 1.0) as f32,
                        })
                    })
                    .collect::<Vec<_>>();
                if !bindings.is_empty() {
                    result.insert(name.to_ascii_lowercase(), bindings);
                }
            }
        }
    }
    if let Some(groups) = root
        .get("extensions")
        .and_then(|extensions| extensions.get("VRM"))
        .and_then(|vrm| vrm.get("blendShapeMaster"))
        .and_then(|master| master.get("blendShapeGroups"))
        .and_then(serde_json::Value::as_array)
    {
        for group in groups {
            let Some(name) = group
                .get("presetName")
                .and_then(serde_json::Value::as_str)
                .or_else(|| group.get("name").and_then(serde_json::Value::as_str))
            else {
                continue;
            };
            let bindings = group
                .get("binds")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|binding| {
                    Some(MorphBinding {
                        node_index: None,
                        mesh_index: binding
                            .get("mesh")
                            .and_then(serde_json::Value::as_u64)
                            .and_then(|value| usize::try_from(value).ok()),
                        target_index: binding
                            .get("index")
                            .and_then(serde_json::Value::as_u64)
                            .and_then(|value| usize::try_from(value).ok())?,
                        weight: (binding
                            .get("weight")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(100.0)
                            / 100.0)
                            .clamp(0.0, 1.0) as f32,
                    })
                })
                .collect::<Vec<_>>();
            if !bindings.is_empty() {
                result.insert(name.to_ascii_lowercase(), bindings);
            }
        }
    }
    result
}

fn convert_image(image: &gltf::image::Data) -> Result<Image, String> {
    use gltf::image::Format;

    let pixel_count = image
        .width
        .checked_mul(image.height)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "image dimensions overflow addressable memory".to_owned())?;
    let mut rgba8 = Vec::with_capacity(pixel_count.saturating_mul(4));

    match image.format {
        Format::R8 => {
            for &value in &image.pixels {
                rgba8.extend_from_slice(&[value, value, value, 255]);
            }
        }
        Format::R8G8 => {
            for value in image.pixels.chunks_exact(2) {
                rgba8.extend_from_slice(&[value[0], value[0], value[0], value[1]]);
            }
        }
        Format::R8G8B8 => {
            for value in image.pixels.chunks_exact(3) {
                rgba8.extend_from_slice(&[value[0], value[1], value[2], 255]);
            }
        }
        Format::R8G8B8A8 => rgba8.extend_from_slice(&image.pixels),
        Format::R16 => convert_u16_pixels(&image.pixels, 1, &mut rgba8),
        Format::R16G16 => convert_u16_pixels(&image.pixels, 2, &mut rgba8),
        Format::R16G16B16 => convert_u16_pixels(&image.pixels, 3, &mut rgba8),
        Format::R16G16B16A16 => convert_u16_pixels(&image.pixels, 4, &mut rgba8),
        Format::R32G32B32FLOAT | Format::R32G32B32A32FLOAT => {
            let channels = if image.format == Format::R32G32B32FLOAT {
                3
            } else {
                4
            };
            convert_f32_pixels(&image.pixels, channels, &mut rgba8);
        }
    }

    let expected_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| "RGBA image size overflow".to_owned())?;
    if rgba8.len() != expected_len {
        return Err(format!(
            "decoded image length {} does not match {}x{} RGBA",
            rgba8.len(),
            image.width,
            image.height
        ));
    }
    Ok(Image {
        width: image.width,
        height: image.height,
        rgba8,
    })
}

fn convert_u16_pixels(source: &[u8], channels: usize, output: &mut Vec<u8>) {
    for pixel in source.chunks_exact(channels * 2) {
        let read = |channel: usize| {
            u16::from_ne_bytes([pixel[channel * 2], pixel[channel * 2 + 1]]).to_be_bytes()[0]
        };
        let red = read(0);
        let green = if channels >= 3 { read(1) } else { red };
        let blue = if channels >= 3 { read(2) } else { red };
        let alpha = if channels == 2 {
            read(1)
        } else if channels == 4 {
            read(3)
        } else {
            255
        };
        output.extend_from_slice(&[red, green, blue, alpha]);
    }
}

fn convert_f32_pixels(source: &[u8], channels: usize, output: &mut Vec<u8>) {
    for pixel in source.chunks_exact(channels * 4) {
        let read = |channel: usize| {
            let offset = channel * 4;
            let value = f32::from_ne_bytes([
                pixel[offset],
                pixel[offset + 1],
                pixel[offset + 2],
                pixel[offset + 3],
            ]);
            (value.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        let red = read(0);
        let green = read(1);
        let blue = read(2);
        let alpha = if channels == 4 { read(3) } else { 255 };
        output.extend_from_slice(&[red, green, blue, alpha]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_the_repository_default_vrm() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/ai-avatar/vrm/default/VRM1_Constraint_Twist_Sample.vrm");
        let model = load(&path).expect("default VRM should load");
        assert_eq!(model.summary.vrm_version, "1.0");
        assert!(
            model
                .summary
                .extensions_used
                .iter()
                .any(|item| item == "VRMC_vrm")
        );
        assert!(model.summary.primitive_count >= 1);
        assert!(model.summary.vertex_count > 1_000);
        assert!(model.summary.image_count >= 1);
        assert_eq!(model.primitives.len(), model.summary.primitive_count);
    }

    #[test]
    fn rejects_non_vrm_data() {
        let path = std::env::temp_dir().join(format!(
            "yichen-ai-avatar-invalid-{}.vrm",
            std::process::id()
        ));
        std::fs::write(&path, b"not a model").expect("write invalid fixture");
        let result = load(&path);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_external_and_data_uris_before_gltf_import() {
        for uri in [
            "../../outside.bin",
            "C:/outside.bin",
            "file:///C:/outside.bin",
            "data:application/octet-stream;base64,AAAA",
        ] {
            let root = serde_json::json!({
                "buffers": [{"byteLength": 1, "uri": uri}],
                "bufferViews": []
            });
            assert_eq!(
                validate_self_contained_resources(&root, &[0])
                    .expect_err("buffer URI must be rejected"),
                "vrm_external_buffer_uri_rejected"
            );
            let root = serde_json::json!({
                "buffers": [{"byteLength": 1}],
                "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 1}],
                "images": [{"uri": uri}]
            });
            assert_eq!(
                validate_self_contained_resources(&root, &[0])
                    .expect_err("image URI must be rejected"),
                "vrm_external_image_uri_rejected"
            );
        }
    }

    #[test]
    fn rejects_image_dimensions_and_accumulated_pixels_before_decode() {
        let mut pixels = 0;
        assert_eq!(
            validate_image_dimensions(MAX_IMAGE_DIMENSION + 1, 1, &mut pixels),
            Err("vrm_image_dimensions_budget_exceeded".to_owned())
        );
        pixels = MAX_TOTAL_IMAGE_PIXELS;
        assert_eq!(
            validate_image_dimensions(1, 1, &mut pixels),
            Err("vrm_image_pixels_budget_exceeded".to_owned())
        );
    }

    #[test]
    fn rejects_structure_counts_above_the_cpu_runtime_budget() {
        let root = serde_json::json!({
            "nodes": vec![serde_json::json!({}); MAX_NODE_COUNT + 1]
        });
        assert_eq!(
            validate_structure_budgets(&root),
            Err("vrm_node_budget_exceeded".to_owned())
        );
    }

    #[test]
    fn classifies_optional_vrm_extensions_and_blocks_required_unsupported_ones() {
        let used = [
            "VRMC_vrm",
            "KHR_materials_unlit",
            "VRMC_materials_mtoon",
            "VRMC_node_constraint",
            "VRMC_springBone",
        ]
        .map(str::to_owned);
        let root = serde_json::json!({
            "extensionsRequired": ["VRMC_vrm"]
        });
        let (supported, ignored) = classify_extensions(&root, &used).expect("optional extensions");
        assert_eq!(supported, ["KHR_materials_unlit", "VRMC_vrm"]);
        assert_eq!(
            ignored,
            [
                "VRMC_materials_mtoon",
                "VRMC_node_constraint",
                "VRMC_springBone"
            ]
        );

        let required = serde_json::json!({
            "extensionsRequired": ["VRMC_vrm", "VRMC_springBone"]
        });
        assert_eq!(
            classify_extensions(&required, &used)
                .expect_err("required unsupported extension must be blocked"),
            "VRM requires unsupported glTF extensions: VRMC_springBone"
        );
    }

    #[test]
    fn standard_profile_requires_both_arm_chains() {
        let mut root = serde_json::json!({
            "extensions": {
                "VRMC_vrm": {
                    "humanoid": {
                        "humanBones": {
                            "hips": {"node": 0},
                            "spine": {"node": 1},
                            "chest": {"node": 2},
                            "neck": {"node": 3},
                            "head": {"node": 4},
                            "leftUpperArm": {"node": 5},
                            "leftLowerArm": {"node": 6},
                            "leftHand": {"node": 7},
                            "rightUpperArm": {"node": 8},
                            "rightLowerArm": {"node": 9},
                            "rightHand": {"node": 10}
                        }
                    }
                }
            }
        });
        let expressions = BTreeMap::from([("aa".to_owned(), Vec::new())]);
        verify_standard_control_profile(&root, &expressions)
            .expect("complete bilateral humanoid profile");

        root["extensions"]["VRMC_vrm"]["humanoid"]["humanBones"]
            .as_object_mut()
            .expect("bones")
            .remove("rightLowerArm");
        assert!(
            verify_standard_control_profile(&root, &expressions)
                .expect_err("an incomplete right arm must not register the standard profile")
                .contains("rightLowerArm")
        );
    }

    #[test]
    fn accepts_a_bounded_embedded_jpeg_texture() {
        let mut encoded = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut encoded)
            .encode(&[255, 64, 32], 1, 1, image::ExtendedColorType::Rgb8)
            .expect("encode jpeg fixture");
        let root = serde_json::json!({
            "buffers": [{"byteLength": encoded.len()}],
            "bufferViews": [{
                "buffer": 0,
                "byteOffset": 0,
                "byteLength": encoded.len()
            }],
            "images": [{"bufferView": 0, "mimeType": "image/jpeg"}]
        });
        validate_self_contained_resources(&root, &encoded)
            .expect("bounded embedded JPEG should pass preflight");
    }
}
