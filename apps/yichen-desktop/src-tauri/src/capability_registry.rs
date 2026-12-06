use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ComponentCatalogSnapshot,
    YICHEN_CAPABILITY_REGISTRY_SCHEMA_VERSION, YichenCapabilityAvailability,
    YichenCapabilityExposureUpdateRequest, YichenCapabilityKind, YichenCapabilityPromptPreview,
    YichenCapabilityRegistryEntry, YichenCapabilityRegistryRefreshRequest,
    YichenCapabilityRegistrySnapshot, YichenCapabilityRegistrySnapshotRequest,
    YichenCapabilitySourceState, YichenCapabilitySourceStatus, YichenCapabilityWorkspaceScope,
    YichenToolPackage,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::agent_bridge::DesktopVisionControlState;
use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::component_host::DesktopComponentState;
use crate::ipc::{random_hex, unix_time_ms};
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::workbench_tools::CAPABILITY_REGISTRY_PROVIDER_MODULE;
use crate::workspace_page::personal_fixed_module_descriptors;

/// Capability-only modules that are exposed to Beichen through the registry
/// without becoming workspace pages (ai-avatar, LLM workbench, vision control).
struct CapabilityModuleDescriptor {
    module_id: &'static str,
    display_name: &'static str,
    summary: &'static str,
    availability: YichenCapabilityAvailability,
    workspace_scope: YichenCapabilityWorkspaceScope,
    provider_modules: &'static [&'static str],
}

const CAPABILITY_ONLY_MODULE_CATALOG: [CapabilityModuleDescriptor; 4] = [
    CapabilityModuleDescriptor {
        module_id: "system.capability_registry",
        display_name: "能力注册表",
        summary: "只读查询当前身份已授权并对北辰开放的能力。",
        availability: YichenCapabilityAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &[CAPABILITY_REGISTRY_PROVIDER_MODULE],
    },
    CapabilityModuleDescriptor {
        module_id: "system.ai_avatar",
        display_name: "AI 形象",
        summary: "读取 AI 形象（Live2D / VRM 3D / 桌面宠物）的当前配置与运行状态；开关须经过北辰核心 system.settings 硬权限，模式与模型仍由用户设置决定。",
        availability: YichenCapabilityAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.ai_avatar"],
    },
    CapabilityModuleDescriptor {
        module_id: "system.llm_workbench",
        display_name: "LLM 工作台",
        summary: "分派子智能体外包任务并按工作台标准接口等待回信；渠道由工作台自行调度。",
        availability: YichenCapabilityAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.llm_workbench"],
    },
    CapabilityModuleDescriptor {
        module_id: "system.vision_control",
        display_name: "视觉模块",
        summary: "仅在用户开启后提供已选目标的重拍；控制模式另开放绑定目标的有界键鼠输入，不接受模型另选目标。",
        availability: YichenCapabilityAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.vision_control"],
    },
];

pub const CAPABILITY_REGISTRY_SNAPSHOT_COMMAND: &str = "capability.registry_snapshot";
pub const CAPABILITY_REGISTRY_REFRESH_COMMAND: &str = "capability.registry_refresh";
pub const CAPABILITY_REGISTRY_EXPOSURE_UPDATE_COMMAND: &str = "capability.registry_exposure_update";
pub const CAPABILITY_REGISTRY_SAVE_COMMAND: &str = "capability.registry_save";
pub const CAPABILITY_PROMPT_PREVIEW_COMMAND: &str = "capability.prompt_preview";
pub const CAPABILITY_REGISTRY_PROMPT_FILE: &str = "capability-registry.prompt.txt";
pub const CAPABILITY_REGISTRY_PROMPT_OPERATION: &str = "yichen.capability_registry.prompt";

const PERSISTED_SCHEMA_VERSION: u16 = 1;
const STORE_FILE_NAME: &str = "capability-registry.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CapabilityRegistryPromptAvailability {
    Available,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopedCapabilityRegistryPromptSnapshot {
    pub person_id: String,
    pub workspace_id: String,
    pub generation: u64,
    pub catalog_hash: String,
    pub availability: CapabilityRegistryPromptAvailability,
    pub content: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapabilityRegistryPromptProjection {
    person_id: String,
    generation: u64,
    catalog_hash: String,
    availability: CapabilityRegistryPromptAvailability,
    content: Option<String>,
    module_commands: BTreeMap<String, Vec<String>>,
    vision_exposed: bool,
    vision_control: DesktopVisionControlState,
}

impl CapabilityRegistryPromptProjection {
    fn from_snapshot(person_id: &str, snapshot: &YichenCapabilityRegistrySnapshot) -> Self {
        let available = snapshot.refreshed_at_unix_ms.is_some();
        let module_commands = snapshot
            .entries
            .iter()
            .filter(|entry| {
                entry.kind == YichenCapabilityKind::Module
                    && available_to_beichen(entry)
                    && entry.source_id != "system.vision_control"
            })
            .map(|entry| {
                (
                    entry.source_id.clone(),
                    quick_commands(&entry.source_id)
                        .unwrap_or_default()
                        .iter()
                        .map(|command| (*command).to_owned())
                        .collect(),
                )
            })
            .collect();
        Self {
            person_id: person_id.to_owned(),
            generation: snapshot.generation,
            catalog_hash: snapshot.catalog_hash.clone(),
            availability: if available {
                CapabilityRegistryPromptAvailability::Available
            } else {
                CapabilityRegistryPromptAvailability::Unavailable
            },
            content: available.then(|| render_saved_prompt(snapshot)),
            module_commands,
            vision_exposed: snapshot.entries.iter().any(|entry| {
                entry.source_id == "system.vision_control" && available_to_beichen(entry)
            }),
            vision_control: DesktopVisionControlState::default(),
        }
    }

    pub(crate) fn unavailable(mut self) -> Self {
        self.availability = CapabilityRegistryPromptAvailability::Unavailable;
        self.content = None;
        self.module_commands.clear();
        self.vision_exposed = false;
        self
    }

    pub(crate) fn with_vision_control(mut self, state: DesktopVisionControlState) -> Self {
        self.vision_control = state;
        self
    }

    pub(crate) fn scoped(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ScopedCapabilityRegistryPromptSnapshot, &'static str> {
        if person_id.is_empty() || workspace_id.is_empty() || self.person_id != person_id {
            return Err("yichen.capability_registry_scope_mismatch");
        }
        let mut content = self.content.clone();
        if self.vision_exposed {
            if let Ok(Some(session)) = self.vision_control.session_for(person_id, workspace_id) {
                if let Some(content) = content.as_mut() {
                    append_vision_prompt(content, &session.mode_name);
                }
            }
        }
        Ok(ScopedCapabilityRegistryPromptSnapshot {
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            generation: self.generation,
            catalog_hash: self.catalog_hash.clone(),
            availability: self.availability,
            content,
        })
    }

    pub(crate) fn module_commands(
        &self,
        person_id: &str,
        workspace_id: &str,
        module_id: &str,
    ) -> Result<Vec<String>, &'static str> {
        if self.person_id != person_id {
            return Err("yichen.capability_registry_scope_mismatch");
        }
        if self.availability != CapabilityRegistryPromptAvailability::Available {
            return Err("yichen.capability_registry_unavailable");
        }
        if module_id == "system.vision_control" {
            let session = self
                .vision_control
                .session_for(person_id, workspace_id)?
                .filter(|_| self.vision_exposed)
                .ok_or("yichen.capability_registry.module_not_found")?;
            return Ok(vision_commands(&session.mode_name));
        }
        self.module_commands
            .get(module_id)
            .cloned()
            .ok_or("yichen.capability_registry.module_not_found")
    }

    #[cfg(test)]
    pub(crate) fn test_available(
        person_id: &str,
        generation: u64,
        catalog_hash: &str,
        content: &str,
    ) -> Self {
        Self {
            person_id: person_id.to_owned(),
            generation,
            catalog_hash: catalog_hash.to_owned(),
            availability: CapabilityRegistryPromptAvailability::Available,
            content: Some(content.to_owned()),
            module_commands: BTreeMap::new(),
            vision_exposed: false,
            vision_control: DesktopVisionControlState::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedPersonRegistry {
    snapshot: YichenCapabilityRegistrySnapshot,
    #[serde(default)]
    exposure_preferences: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedRegistryStore {
    schema_version: u16,
    people: BTreeMap<String, PersistedPersonRegistry>,
}

impl Default for PersistedRegistryStore {
    fn default() -> Self {
        Self {
            schema_version: PERSISTED_SCHEMA_VERSION,
            people: BTreeMap::new(),
        }
    }
}

pub struct DesktopCapabilityRegistryState {
    path: PathBuf,
    store: Mutex<PersistedRegistryStore>,
}

impl DesktopCapabilityRegistryState {
    pub fn new(data_root: &DataRootLayout) -> Result<Self, &'static str> {
        let path = data_root
            .directory(DataDirectory::System)
            .join(STORE_FILE_NAME);
        let store = load_store(&path)?;
        Ok(Self {
            path,
            store: Mutex::new(store),
        })
    }

    pub fn snapshot(
        &self,
        person_id: &str,
    ) -> Result<YichenCapabilityRegistrySnapshot, &'static str> {
        let store = self
            .store
            .lock()
            .map_err(|_| "capability.registry_state_unavailable")?;
        Ok(store
            .people
            .get(person_id)
            .map_or_else(empty_snapshot, |person| person.snapshot.clone()))
    }

    pub(crate) fn try_snapshot(
        &self,
        person_id: &str,
    ) -> Result<YichenCapabilityRegistrySnapshot, &'static str> {
        let store = self.store.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "system_job_status.capability_registry_busy",
            TryLockError::Poisoned(_) => "capability.registry_state_unavailable",
        })?;
        Ok(store
            .people
            .get(person_id)
            .map_or_else(empty_snapshot, |person| person.snapshot.clone()))
    }

    pub fn refresh(
        &self,
        person_id: &str,
        components: Result<ComponentCatalogSnapshot, &'static str>,
        workbench_available: bool,
        browser_available: bool,
        now_unix_ms: u64,
    ) -> Result<YichenCapabilityRegistrySnapshot, &'static str> {
        if now_unix_ms == 0 {
            return Err("capability.registry_clock_unavailable");
        }
        let packages = installed_tool_packages()?;
        let package_index = package_index(&packages);
        let mut store = self
            .store
            .lock()
            .map_err(|_| "capability.registry_state_unavailable")?;
        let previous = store.people.get(person_id).cloned();
        let preferences = previous
            .as_ref()
            .map_or_else(BTreeMap::new, |value| value.exposure_preferences.clone());

        let mut entries = module_entries(
            &package_index,
            &preferences,
            workbench_available,
            browser_available,
        );
        let mut sources = vec![fresh_source(YichenCapabilityKind::Module)];

        match components {
            Ok(catalog) => {
                entries.extend(component_entries(&catalog, &package_index, &preferences));
                sources.push(fresh_source(YichenCapabilityKind::Component));
            }
            Err(_) => {
                entries.extend(previous_entries(
                    previous.as_ref(),
                    YichenCapabilityKind::Component,
                ));
                sources.push(stale_source(
                    YichenCapabilityKind::Component,
                    "capability.component_unavailable",
                    previous.is_some(),
                ));
            }
        }

        entries.sort_by(|left, right| {
            (left.kind, left.entry_id.as_str()).cmp(&(right.kind, right.entry_id.as_str()))
        });
        let generation = previous
            .as_ref()
            .map_or(1, |value| value.snapshot.generation.saturating_add(1));
        let snapshot = build_snapshot(generation, Some(now_unix_ms), sources, entries)?;
        let mut next_store = store.clone();
        next_store.people.insert(
            person_id.to_owned(),
            PersistedPersonRegistry {
                snapshot: snapshot.clone(),
                exposure_preferences: preferences,
            },
        );
        persist_store(&self.path, &next_store)?;
        *store = next_store;
        Ok(snapshot)
    }

    pub fn update_exposure(
        &self,
        person_id: &str,
        request: &YichenCapabilityExposureUpdateRequest,
    ) -> Result<YichenCapabilityRegistrySnapshot, &'static str> {
        request
            .validate()
            .map_err(|_| "capability.registry_request_invalid")?;
        let mut store = self
            .store
            .lock()
            .map_err(|_| "capability.registry_state_unavailable")?;
        let mut next_store = store.clone();
        let person = next_store
            .people
            .get_mut(person_id)
            .ok_or("capability.registry_refresh_required")?;
        if person.snapshot.generation != request.expected_generation {
            return Err("capability.registry_stale");
        }
        let entry = person
            .snapshot
            .entries
            .iter_mut()
            .find(|entry| entry.entry_id == request.entry_id)
            .ok_or("capability.registry_entry_unknown")?;
        if !entry.exposure_configurable {
            return Err("capability.registry_entry_not_callable");
        }
        if entry.exposed_to_beichen == request.exposed_to_beichen {
            return Ok(person.snapshot.clone());
        }
        entry.exposed_to_beichen = request.exposed_to_beichen;
        person
            .exposure_preferences
            .insert(entry.entry_id.clone(), request.exposed_to_beichen);
        person.snapshot.generation = person.snapshot.generation.saturating_add(1);
        person.snapshot.catalog_hash =
            catalog_hash(&person.snapshot.sources, &person.snapshot.entries)?;
        person
            .snapshot
            .validate()
            .map_err(|_| "capability.registry_snapshot_invalid")?;
        let snapshot = person.snapshot.clone();
        persist_store(&self.path, &next_store)?;
        *store = next_store;
        Ok(snapshot)
    }
}

pub fn snapshot(
    identity: &DesktopIdentityState,
    registry: &DesktopCapabilityRegistryState,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    let trace = validate_request(&request, CAPABILITY_REGISTRY_SNAPSHOT_COMMAND)?;
    let person_id = authenticated_person(identity)?;
    let snapshot = registry.snapshot(&person_id)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn refresh(
    identity: &DesktopIdentityState,
    registry: &DesktopCapabilityRegistryState,
    components: &DesktopComponentState,
    beichen: &DesktopBeichenState,
    workbench: &DesktopLlmWorkbenchState,
    browser_available: bool,
    request: CommandEnvelope<YichenCapabilityRegistryRefreshRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    let trace = validate_request(&request, CAPABILITY_REGISTRY_REFRESH_COMMAND)?;
    let person_id = authenticated_person(identity)?;
    let workbench_trace = trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let snapshot = registry.refresh(
        &person_id,
        components.catalog_snapshot(),
        workbench
            .control_snapshot(&person_id, workbench_trace)
            .is_ok(),
        browser_available,
        unix_time_ms()?,
    )?;
    apply_if_current(registry, beichen, &person_id, &snapshot)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn prompt_preview(
    identity: &DesktopIdentityState,
    registry: &DesktopCapabilityRegistryState,
    beichen: &DesktopBeichenState,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityPromptPreview>, &'static str> {
    let trace = validate_request(&request, CAPABILITY_PROMPT_PREVIEW_COMMAND)?;
    let person_id = authenticated_person(identity)?;
    let snapshot = registry.snapshot(&person_id)?;
    if snapshot.refreshed_at_unix_ms.is_none() {
        return Err("capability.registry_refresh_required");
    }
    let (_, workspace_id) = identity
        .authenticated_component_context()?
        .ok_or("identity.authentication_required")?;
    let content = CapabilityRegistryPromptProjection::from_snapshot(&person_id, &snapshot)
        .with_vision_control(beichen.vision_control())
        .scoped(&person_id, &workspace_id)?
        .content
        .ok_or("yichen.capability_registry_unavailable")?;
    let preview = YichenCapabilityPromptPreview {
        estimated_tokens: estimate_provider_neutral_tokens(&content),
        token_estimate_method: "utf8_bytes_div_3_ceiling".to_owned(),
        content,
        generation: snapshot.generation,
        refreshed_at_unix_ms: snapshot.refreshed_at_unix_ms,
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, preview)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn estimate_provider_neutral_tokens(content: &str) -> u64 {
    (content.len() as u64).div_ceil(3)
}

pub fn update_exposure(
    identity: &DesktopIdentityState,
    registry: &DesktopCapabilityRegistryState,
    beichen: &DesktopBeichenState,
    request: CommandEnvelope<YichenCapabilityExposureUpdateRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    let trace = validate_request(&request, CAPABILITY_REGISTRY_EXPOSURE_UPDATE_COMMAND)?;
    let person_id = authenticated_person(identity)?;
    let snapshot = registry.update_exposure(&person_id, &request.payload)?;
    apply_if_current(registry, beichen, &person_id, &snapshot)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn save(
    identity: &DesktopIdentityState,
    registry: &DesktopCapabilityRegistryState,
    beichen: &DesktopBeichenState,
    data_root: &DataRootLayout,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    let trace = validate_request(&request, CAPABILITY_REGISTRY_SAVE_COMMAND)?;
    let person_id = authenticated_person(identity)?;
    let snapshot = registry.snapshot(&person_id)?;
    if snapshot.refreshed_at_unix_ms.is_none() {
        return Err("capability.registry_refresh_required");
    }
    let content = render_saved_prompt(&snapshot);
    persist_prompt(data_root, &content)?;
    apply_if_current(registry, beichen, &person_id, &snapshot)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn parent_temporary_path(path: &std::path::Path) -> Result<std::path::PathBuf, &'static str> {
    let parent = path
        .parent()
        .ok_or("capability.registry_store_unavailable")?;
    Ok(parent.join(format!(".{}.tmp", random_hex(8)?)))
}

fn sync_file(path: &std::path::Path) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.sync_all()
}

fn persist_prompt(data_root: &DataRootLayout, content: &str) -> Result<(), &'static str> {
    let path = data_root
        .directory(DataDirectory::System)
        .join(CAPABILITY_REGISTRY_PROMPT_FILE);
    fs::create_dir_all(
        path.parent()
            .ok_or("capability.registry_store_unavailable")?,
    )
    .map_err(|_| "capability.registry_store_unavailable")?;
    let temporary = parent_temporary_path(&path)?;
    fs::write(&temporary, content.as_bytes())
        .and_then(|()| sync_file(&temporary))
        .map_err(|_| "capability.registry_store_unavailable")?;
    if path.exists() {
        fs::remove_file(&path).map_err(|_| "capability.registry_store_unavailable")?;
    }
    fs::rename(&temporary, &path).map_err(|_| "capability.registry_store_unavailable")
}

fn available_to_beichen(entry: &YichenCapabilityRegistryEntry) -> bool {
    !is_passive_room_module(&entry.source_id)
        && entry.exposed_to_beichen
        && entry.availability == YichenCapabilityAvailability::Available
}

fn visible_provider_modules_for_snapshot(
    snapshot: &YichenCapabilityRegistrySnapshot,
) -> BTreeSet<String> {
    snapshot
        .entries
        .iter()
        .filter(|entry| available_to_beichen(entry))
        .flat_map(|entry| entry.provider_modules.iter().cloned())
        .collect()
}

fn render_saved_prompt(snapshot: &YichenCapabilityRegistrySnapshot) -> String {
    let mut lines = vec!["当前可用能力".to_owned(), String::new()];
    let mut modules = snapshot
        .entries
        .iter()
        .filter(|entry| {
            entry.kind == YichenCapabilityKind::Module
                && available_to_beichen(entry)
                && entry.source_id != "system.vision_control"
        })
        .collect::<Vec<_>>();
    modules.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    for entry in modules {
        lines.push(format!(
            "- {}（{}）：{}",
            entry.display_name, entry.source_id, entry.summary
        ));
        if let Some(commands) = quick_commands(entry.source_id.as_str()) {
            for command in commands {
                lines.push(format!("  - 快捷指令：{command}"));
            }
        }
    }
    let components = snapshot
        .entries
        .iter()
        .filter(|entry| {
            entry.kind == YichenCapabilityKind::Component && available_to_beichen(entry)
        })
        .collect::<Vec<_>>();
    if !components.is_empty() {
        lines.push(String::new());
        lines.push("可控组件：".to_owned());
        for entry in components {
            lines.push(format!(
                "- {}（{}）：{}",
                entry.display_name, entry.source_id, entry.summary
            ));
        }
    }
    if snapshot.entries.iter().any(|entry| {
        entry.kind == YichenCapabilityKind::Module
            && entry.source_id == "system.llm_workbench"
            && available_to_beichen(entry)
    }) {
        lines.push(String::new());
        lines.push(
            "LLM 工作台：一次提交完整目标与验收条件，由工作台自主执行；模型、渠道和内部调度均由工作台管理。".to_owned(),
        );
    }
    if snapshot.entries.iter().any(available_to_beichen) {
        lines.push(
            "调用易辰能力时先复用当前有效定义和授权；目标不明才用 yichen_search_tools 搜索，缺少目标定义、参数或授权已失效时用 yichen_describe_tool 精读，条件齐备后用 yichen_invoke_tool 调用。这里明确列出的快捷能力仍以当前回执的 ready 状态和实际 schema 为准，目录文字不授予执行权限。"
                .to_owned(),
        );
        lines.push(
            "易辰框架接口的 yichen.agent_control.page_capture 用于获取易辰主前端当前页面图像，不是电脑或视觉目标截图；结构化读取不足时按需调用，不自动截图。"
                .to_owned(),
        );
    }
    lines.join("\n")
}

fn quick_commands(module_id: &str) -> Option<&'static [&'static str]> {
    Some(match module_id {
        "system.planning" => &[
            "检查日历里的计划信息：搜索并描述 yichen.planning.inspect，按用户指定的日期范围读取日程、任务与进度摘要；需要完整内容或更多结果时，再按需展开 yichen.planning.catalog.expand 的 calendar 分支；此快捷指令只查询，不修改计划",
        ],
        "system.llm_workbench" => &[
            "快速调派：本次 yichen_current_capabilities 回执中 task_submit 的 shortcuts.status=ready 时，下一轮直接 yichen_invoke_tool({\"call\":{\"tool_id\":\"yichen.workbench.task_submit\",\"arguments\":{\"goal\":\"完整目标\",\"acceptance_contract\":{\"summary\":\"验收摘要\",\"criteria\":[\"验收条件\"]}}}})，参数以实际提供的目标 schema 为准，无需再次搜索或描述；unavailable 或授权过期时不可直接执行。正式包装先登记北辰任务再发送工作台，不另建任务；一次提供完整目标、验收条件、上下文和受管目标引用",
            "详细展开：仅在需要细节控制时，且本次回执中 module_commands 的 shortcuts.status=ready，下一轮直接 yichen_invoke_tool({\"call\":{\"tool_id\":\"yichen.capability_registry.module_commands\",\"arguments\":{\"module_id\":\"system.llm_workbench\"}}})，读取真实任务提交/取消 schema；展开不替代其他目标工具的描述授权",
            "不填写模型、渠道、预算或内部执行标识",
            "取消：搜索并描述 yichen.workbench.task_cancel，使用北辰本地任务 ID；取消请求不等于真实终态",
            "提交判定：用户明确要求委派且快捷目标就绪时可直接提交；活跃列表不是提交前置条件。终态会异步交付，父对话无需轮询等待",
        ],
        "system.ai_avatar" => &[
            "{{yichen.dynamic.ai_avatar.current_model_control}}",
            "开关：搜索并描述 yichen.ai_avatar.enable / disable；开关仅修改当前身份已配置形象的 enabled，不切换模式或模型；当前状态读取注册表回执中的 ai_avatar_control。开启与关闭都须在实际提交时通过北辰核心 system.settings 当前硬权限；旧描述授权、用户管理员身份或自动审批不能绕过该权限。配置提交回执不是渲染器就绪或性能认证，状态未知或仍在切换时不要声称形象已正常运行。",
        ],
        "system.component_catalog" => &["组件：列出可控组件实例并读取状态（按需查询全量指令）"],
        "system.vision_control" => &[
            "未看清时调用 yichen.vision_control.capture 重拍用户已选目标，使用当前分辨率；无参数，不可另选窗口、屏幕、区域或路径",
            "控制模式开放 yichen.vision_control.pointer_click / pointer_move / scroll / text_input / hotkey；使用最近截图尺寸或 1000x1000 坐标，目标变化先重拍；绑定窗口只前置一次，执行中失焦或会话结束立即停止，不自动重试部分执行",
        ],
        "system.browser" => &[
            "浏览网页：搜索 browser.service 后按需描述并调用所需工具",
            "用户要求在当前本机会话的侧栏展示公网网页时，申请浏览器时明确选择 surface=conversation_sidebar；省略会走桌面浏览器。临时工具页会随租约关闭，不要把打开成功说成已保留给用户。",
            "典型流程：browser.service.browser_acquire -> browser.service.browser_open -> browser.service.browser_observe / browser.service.browser_find / browser.service.browser_act；完成、失败或取消都调用 browser.service.browser_release",
            "需要把已就绪的公网网页交给当前本机对话用户时，在释放侧栏租约之前调用 browser.service.browser_present。它只生成待打开的网页交付，不代替用户打开，也不用于普通后台查阅。",
        ],
        "system.job_center" => &["系统作业状态：查看排队任务与运行状态"],
        "system.resource_manager" => {
            &["资源管理器：读取资源凭证、文件事实与有界预览（按需查询全量指令）"]
        }
        _ => return None,
    })
}

fn vision_commands(mode_name: &str) -> Vec<String> {
    quick_commands("system.vision_control")
        .unwrap_or_default()
        .iter()
        .take(if mode_name == "full_control" { 2 } else { 1 })
        .map(|command| (*command).to_owned())
        .collect()
}

fn append_vision_prompt(content: &mut String, mode_name: &str) {
    content.push_str("\n- 视觉模块（system.vision_control）：");
    content.push_str(if mode_name == "full_control" {
        "用户已开启控制模式。"
    } else {
        "用户已开启仅视觉模式。"
    });
    for command in vision_commands(mode_name) {
        content.push_str("\n  - ");
        content.push_str(&command);
    }
}

pub(crate) fn apply_person_snapshot(
    registry: &DesktopCapabilityRegistryState,
    beichen: &DesktopBeichenState,
    person_id: &str,
) -> Result<(), &'static str> {
    let snapshot = registry.snapshot(person_id)?;
    apply_if_current(registry, beichen, person_id, &snapshot).map(|_| ())
}

pub(crate) fn apply_if_current(
    registry: &DesktopCapabilityRegistryState,
    beichen: &DesktopBeichenState,
    person_id: &str,
    snapshot: &YichenCapabilityRegistrySnapshot,
) -> Result<bool, &'static str> {
    let store = registry
        .store
        .lock()
        .map_err(|_| "capability.registry_state_unavailable")?;
    let is_current = store.people.get(person_id).map_or_else(
        || {
            let current = empty_snapshot();
            current.generation == snapshot.generation
                && current.catalog_hash == snapshot.catalog_hash
        },
        |person| {
            person.snapshot.generation == snapshot.generation
                && person.snapshot.catalog_hash == snapshot.catalog_hash
        },
    );
    if !is_current {
        return Ok(false);
    }
    beichen.set_capability_registry_prompt(CapabilityRegistryPromptProjection::from_snapshot(
        person_id, snapshot,
    ))?;
    beichen.set_personal_visible_provider_modules(
        person_id,
        Some(visible_provider_modules_for_snapshot(snapshot)),
    )?;
    drop(store);
    Ok(true)
}

pub(crate) fn clear_person_projection(beichen: &DesktopBeichenState) -> Result<(), &'static str> {
    beichen.clear_capability_registry_prompt()
}

fn authenticated_person(identity: &DesktopIdentityState) -> Result<String, &'static str> {
    identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    command: &str,
) -> Result<yichen_contracts::TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn installed_tool_packages() -> Result<Vec<YichenToolPackage>, &'static str> {
    crate::beichen::desktop_base_tool_packages()
        .map_err(|_| "capability.registry_tool_packages_invalid")
}

fn package_index(packages: &[YichenToolPackage]) -> BTreeMap<String, Vec<String>> {
    let mut index = BTreeMap::<String, Vec<String>>::new();
    for package in packages {
        index
            .entry(package.provider_module.clone())
            .or_default()
            .push(package.package_id.clone());
    }
    for package_ids in index.values_mut() {
        package_ids.sort();
        package_ids.dedup();
    }
    index
}

fn module_entries(
    packages: &BTreeMap<String, Vec<String>>,
    preferences: &BTreeMap<String, bool>,
    workbench_available: bool,
    browser_available: bool,
) -> Vec<YichenCapabilityRegistryEntry> {
    let capability_only = CAPABILITY_ONLY_MODULE_CATALOG.iter().map(|module| {
        (
            module.module_id,
            module.display_name,
            module.summary,
            module.availability,
            module.workspace_scope,
            module.provider_modules,
        )
    });
    let fixed = personal_fixed_module_descriptors()
        .iter()
        .filter(|module| !is_passive_room_module(module.module_id))
        .map(|module| {
            let availability = match module.availability {
                yichen_contracts::WorkspacePageAvailability::Available => {
                    YichenCapabilityAvailability::Available
                }
                yichen_contracts::WorkspacePageAvailability::Blocked => {
                    YichenCapabilityAvailability::Disabled
                }
                _ => YichenCapabilityAvailability::Unavailable,
            };
            (
                module.module_id,
                module.display_name,
                module.summary,
                availability,
                module.workspace_scope,
                module.provider_modules,
            )
        });
    fixed
        .chain(capability_only)
        .map(
            |(
                module_id,
                display_name,
                summary,
                availability,
                workspace_scope,
                provider_modules,
            )| {
                let availability = if (module_id == "system.llm_workbench" && !workbench_available)
                    || (module_id == "system.browser" && !browser_available)
                {
                    YichenCapabilityAvailability::Unavailable
                } else {
                    availability
                };
                let provider_modules = provider_modules
                    .iter()
                    .map(|provider| (*provider).to_owned())
                    .collect::<Vec<_>>();
                let tool_package_ids = provider_modules
                    .iter()
                    .flat_map(|provider| packages.get(provider).into_iter().flatten().cloned())
                    .collect::<Vec<_>>();
                entry(
                    capability_entry_id(YichenCapabilityKind::Module, module_id),
                    YichenCapabilityKind::Module,
                    module_id.to_owned(),
                    display_name.to_owned(),
                    summary.to_owned(),
                    availability,
                    workspace_scope,
                    provider_modules,
                    tool_package_ids,
                    Vec::new(),
                    preferences,
                )
            },
        )
        .collect()
}

fn component_entries(
    catalog: &ComponentCatalogSnapshot,
    packages: &BTreeMap<String, Vec<String>>,
    preferences: &BTreeMap<String, bool>,
) -> Vec<YichenCapabilityRegistryEntry> {
    catalog
        .components
        .iter()
        .map(|component| {
            let provider = format!(
                "component.{}",
                component.component_id.replace(['.', '-'], "_")
            );
            let provider_modules = packages
                .contains_key(&provider)
                .then_some(vec![provider.clone()])
                .unwrap_or_default();
            let tool_package_ids = packages.get(&provider).cloned().unwrap_or_default();
            entry(
                capability_entry_id(YichenCapabilityKind::Component, &component.component_id),
                YichenCapabilityKind::Component,
                component.component_id.clone(),
                component.display_name.clone(),
                component.summary.clone(),
                if component.enabled {
                    YichenCapabilityAvailability::Available
                } else {
                    YichenCapabilityAvailability::Disabled
                },
                component_workspace_scope(component.workspace_applicability),
                provider_modules,
                tool_package_ids,
                Vec::new(),
                preferences,
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn entry(
    entry_id: String,
    kind: YichenCapabilityKind,
    source_id: String,
    display_name: String,
    summary: String,
    availability: YichenCapabilityAvailability,
    workspace_scope: YichenCapabilityWorkspaceScope,
    mut provider_modules: Vec<String>,
    mut tool_package_ids: Vec<String>,
    mut operations: Vec<String>,
    preferences: &BTreeMap<String, bool>,
) -> YichenCapabilityRegistryEntry {
    provider_modules.sort();
    provider_modules.dedup();
    tool_package_ids.sort();
    tool_package_ids.dedup();
    operations.sort();
    operations.dedup();
    let exposure_configurable = !provider_modules.is_empty();
    let exposed_to_beichen =
        exposure_configurable && preferences.get(&entry_id).copied().unwrap_or(true);
    YichenCapabilityRegistryEntry {
        entry_id,
        kind,
        source_id,
        display_name,
        summary,
        availability,
        workspace_scope,
        exposed_to_beichen,
        exposure_configurable,
        provider_modules,
        tool_package_ids,
        operations,
    }
}

fn component_workspace_scope(
    applicability: yichen_contracts::ComponentWorkspaceApplicability,
) -> YichenCapabilityWorkspaceScope {
    match applicability {
        yichen_contracts::ComponentWorkspaceApplicability::PersonalOnly => {
            YichenCapabilityWorkspaceScope::Personal
        }
        yichen_contracts::ComponentWorkspaceApplicability::ServerOnly
        | yichen_contracts::ComponentWorkspaceApplicability::AdminOnly => {
            YichenCapabilityWorkspaceScope::Server
        }
        yichen_contracts::ComponentWorkspaceApplicability::Universal => {
            YichenCapabilityWorkspaceScope::PersonalAndServer
        }
    }
}

fn previous_entries(
    previous: Option<&PersistedPersonRegistry>,
    kind: YichenCapabilityKind,
) -> Vec<YichenCapabilityRegistryEntry> {
    previous
        .into_iter()
        .flat_map(|person| person.snapshot.entries.iter())
        .filter(|entry| entry.kind == kind)
        .cloned()
        .collect()
}

fn fresh_source(kind: YichenCapabilityKind) -> YichenCapabilitySourceStatus {
    YichenCapabilitySourceStatus {
        kind,
        state: YichenCapabilitySourceState::Fresh,
        status_code: None,
    }
}

fn stale_source(
    kind: YichenCapabilityKind,
    code: &str,
    has_previous: bool,
) -> YichenCapabilitySourceStatus {
    YichenCapabilitySourceStatus {
        kind,
        state: if has_previous {
            YichenCapabilitySourceState::Stale
        } else {
            YichenCapabilitySourceState::Unavailable
        },
        status_code: Some(code.to_owned()),
    }
}

fn empty_snapshot() -> YichenCapabilityRegistrySnapshot {
    build_snapshot(
        0,
        None,
        vec![
            YichenCapabilitySourceStatus {
                kind: YichenCapabilityKind::Module,
                state: YichenCapabilitySourceState::NotLoaded,
                status_code: None,
            },
            YichenCapabilitySourceStatus {
                kind: YichenCapabilityKind::Component,
                state: YichenCapabilitySourceState::NotLoaded,
                status_code: None,
            },
        ],
        Vec::new(),
    )
    .expect("static empty capability registry is valid")
}

fn build_snapshot(
    generation: u64,
    refreshed_at_unix_ms: Option<u64>,
    sources: Vec<YichenCapabilitySourceStatus>,
    entries: Vec<YichenCapabilityRegistryEntry>,
) -> Result<YichenCapabilityRegistrySnapshot, &'static str> {
    let snapshot = YichenCapabilityRegistrySnapshot {
        schema_version: YICHEN_CAPABILITY_REGISTRY_SCHEMA_VERSION,
        generation,
        catalog_hash: catalog_hash(&sources, &entries)?,
        refreshed_at_unix_ms,
        sources,
        entries,
    };
    snapshot
        .validate()
        .map_err(|_| "capability.registry_snapshot_invalid")?;
    Ok(snapshot)
}

fn catalog_hash(
    sources: &[YichenCapabilitySourceStatus],
    entries: &[YichenCapabilityRegistryEntry],
) -> Result<String, &'static str> {
    let bytes = serde_json::to_vec(&(sources, entries))
        .map_err(|_| "capability.registry_snapshot_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn capability_entry_id(kind: YichenCapabilityKind, source_id: &str) -> String {
    let prefix = match kind {
        YichenCapabilityKind::Module => "module",
        YichenCapabilityKind::Component => "component",
    };
    let normalized = source_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("{prefix}.{normalized}")
}

fn load_store(path: &Path) -> Result<PersistedRegistryStore, &'static str> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PersistedRegistryStore::default());
        }
        Err(_) => return Err("capability.registry_store_unavailable"),
    };
    let mut value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "capability.registry_store_invalid")?;
    let cleaned_people = remove_retired_channel_cache(&mut value);
    let mut store: PersistedRegistryStore =
        serde_json::from_value(value).map_err(|_| "capability.registry_store_invalid")?;
    for person_id in cleaned_people {
        if let Some(person) = store.people.get_mut(&person_id) {
            person.snapshot.catalog_hash =
                catalog_hash(&person.snapshot.sources, &person.snapshot.entries)?;
        }
    }
    migrate_legacy_module_entries(&mut store)?;
    if store.schema_version != PERSISTED_SCHEMA_VERSION
        || store.people.iter().any(|(person_id, person)| {
            person_id.is_empty()
                || person_id.len() > 128
                || !person_id.is_ascii()
                || person_id.chars().any(char::is_whitespace)
                || person.snapshot.validate().is_err()
        })
    {
        return Err("capability.registry_store_invalid");
    }
    Ok(store)
}

// Only the persisted cache accepts this retired shape. Public contracts remain strict.
fn remove_retired_channel_cache(value: &mut serde_json::Value) -> BTreeSet<String> {
    let mut changed_people = BTreeSet::new();
    if value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        != Some(u64::from(PERSISTED_SCHEMA_VERSION))
    {
        return changed_people;
    }
    let Some(people) = value
        .get_mut("people")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return changed_people;
    };
    for (person_id, person) in people {
        let mut changed = false;
        if let Some(snapshot) = person
            .get_mut("snapshot")
            .and_then(serde_json::Value::as_object_mut)
        {
            for field in ["sources", "entries"] {
                if let Some(items) = snapshot
                    .get_mut(field)
                    .and_then(serde_json::Value::as_array_mut)
                {
                    let previous_len = items.len();
                    items.retain(|item| {
                        item.get("kind").and_then(serde_json::Value::as_str) != Some("channel")
                    });
                    changed |= items.len() != previous_len;
                    if field == "entries" {
                        for item in items {
                            if let Some(entry) = item.as_object_mut() {
                                if matches!(
                                    entry.get("kind").and_then(serde_json::Value::as_str),
                                    Some("module" | "component")
                                ) && entry
                                    .get("model_ids")
                                    .and_then(serde_json::Value::as_array)
                                    .is_some_and(Vec::is_empty)
                                {
                                    entry.remove("model_ids");
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(preferences) = person
            .get_mut("exposure_preferences")
            .and_then(serde_json::Value::as_object_mut)
        {
            let previous_len = preferences.len();
            preferences.retain(|entry_id, _| !entry_id.starts_with("channel."));
            changed |= preferences.len() != previous_len;
        }
        if changed {
            changed_people.insert(person_id.clone());
        }
    }
    changed_people
}

fn migrate_legacy_module_entries(store: &mut PersistedRegistryStore) -> Result<(), &'static str> {
    let retired_page_insight_entry_id =
        capability_entry_id(YichenCapabilityKind::Module, "system.page_insight");
    for person in store.people.values_mut() {
        let previous_len = person.snapshot.entries.len();
        person.snapshot.entries.retain(|entry| {
            entry.kind != YichenCapabilityKind::Module
                || (!is_passive_room_module(&entry.source_id)
                    && entry.source_id != "system.page_insight")
        });
        person.exposure_preferences.retain(|entry_id, _| {
            entry_id != "module.system_pixel_room"
                && entry_id != "module.server_pixel_room"
                && entry_id != &retired_page_insight_entry_id
        });
        let mut changed = previous_len != person.snapshot.entries.len();
        for entry in &mut person.snapshot.entries {
            if entry.kind != YichenCapabilityKind::Module {
                continue;
            }
            let Some(descriptor) = personal_fixed_module_descriptors()
                .iter()
                .find(|descriptor| descriptor.module_id == entry.source_id)
            else {
                continue;
            };
            if entry.display_name != descriptor.display_name
                || entry.summary != descriptor.summary
                || entry.workspace_scope != descriptor.workspace_scope
            {
                entry.display_name = descriptor.display_name.to_owned();
                entry.summary = descriptor.summary.to_owned();
                entry.workspace_scope = descriptor.workspace_scope;
                changed = true;
            }
            if descriptor.provider_modules.is_empty()
                && (!entry.provider_modules.is_empty()
                    || !entry.tool_package_ids.is_empty()
                    || entry.exposure_configurable
                    || entry.exposed_to_beichen)
            {
                entry.provider_modules.clear();
                entry.tool_package_ids.clear();
                entry.exposure_configurable = false;
                entry.exposed_to_beichen = false;
                changed = true;
            }
        }
        if changed {
            person.snapshot.catalog_hash =
                catalog_hash(&person.snapshot.sources, &person.snapshot.entries)?;
        }
    }
    Ok(())
}

fn is_passive_room_module(module_id: &str) -> bool {
    matches!(module_id, "system.pixel_room" | "server.pixel_room")
}

fn persist_store(path: &Path, store: &PersistedRegistryStore) -> Result<(), &'static str> {
    let parent = path
        .parent()
        .ok_or("capability.registry_store_unavailable")?;
    fs::create_dir_all(parent).map_err(|_| "capability.registry_store_unavailable")?;
    let bytes =
        serde_json::to_vec_pretty(store).map_err(|_| "capability.registry_store_unavailable")?;
    let temporary = parent.join(format!(".{STORE_FILE_NAME}.{}.tmp", random_hex(8)?));
    let displaced = parent.join(format!(".{STORE_FILE_NAME}.{}.bak", random_hex(8)?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| "capability.registry_store_unavailable")?;
    if file
        .write_all(&bytes)
        .and_then(|()| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
        return Err("capability.registry_store_unavailable");
    }
    if !path.exists() {
        return fs::rename(&temporary, path).map_err(|_| "capability.registry_store_unavailable");
    }
    fs::rename(path, &displaced).map_err(|_| "capability.registry_store_unavailable")?;
    if fs::rename(&temporary, path).is_err() {
        let _ = fs::rename(&displaced, path);
        let _ = fs::remove_file(&temporary);
        return Err("capability.registry_store_unavailable");
    }
    let _ = fs::remove_file(displaced);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench_tools::WORKBENCH_PROVIDER_MODULE;
    use yichen_contracts::{
        ComponentCatalogBinding, ComponentSummary, ComponentTrustLevel,
        ComponentWorkspaceApplicability,
    };

    #[test]
    fn status_observation_does_not_wait_for_registry_mutation() {
        let registry = DesktopCapabilityRegistryState {
            path: PathBuf::from("unused-registry-observation-fixture.json"),
            store: Mutex::new(PersistedRegistryStore::default()),
        };
        assert!(registry.try_snapshot("person-1").is_ok());
        let _mutation = registry.store.lock().expect("store lock");
        assert!(matches!(
            registry.try_snapshot("person-1"),
            Err("system_job_status.capability_registry_busy")
        ));
    }

    #[test]
    fn vision_prompt_and_module_commands_follow_enabled_mode_scope_and_exposure() {
        let state = DesktopVisionControlState::default();
        let mut projection = CapabilityRegistryPromptProjection::test_available(
            "person-a",
            1,
            &"a".repeat(64),
            "Current capabilities",
        )
        .with_vision_control(state.clone());
        projection.vision_exposed = true;
        assert!(
            !projection
                .scoped("person-a", "workspace-a")
                .expect("off prompt")
                .content
                .expect("content")
                .contains("system.vision_control")
        );
        assert!(
            projection
                .module_commands("person-a", "workspace-a", "system.vision_control")
                .is_err()
        );
        state.test_activate("person-a", "workspace-a", "vision_only", &"1".repeat(32));
        let visual = projection
            .scoped("person-a", "workspace-a")
            .expect("visual prompt")
            .content
            .expect("content");
        assert!(visual.contains("yichen.vision_control.capture"));
        assert!(!visual.contains("pointer_click"));
        assert_eq!(
            projection
                .module_commands("person-a", "workspace-a", "system.vision_control")
                .expect("visual commands")
                .len(),
            1
        );
        assert!(
            !projection
                .scoped("person-a", "workspace-b")
                .expect("other scope")
                .content
                .expect("content")
                .contains("system.vision_control")
        );
        state.test_activate("person-a", "workspace-a", "full_control", &"2".repeat(32));
        assert!(
            projection
                .scoped("person-a", "workspace-a")
                .expect("control prompt")
                .content
                .expect("content")
                .contains("pointer_click")
        );
        assert_eq!(
            projection
                .module_commands("person-a", "workspace-a", "system.vision_control")
                .expect("control commands")
                .len(),
            2
        );
        projection.vision_exposed = false;
        assert!(
            !projection
                .scoped("person-a", "workspace-a")
                .expect("hidden prompt")
                .content
                .expect("content")
                .contains("system.vision_control")
        );
        assert!(
            projection
                .module_commands("person-a", "workspace-a", "system.vision_control")
                .is_err()
        );
        state.clear().expect("stop vision");
    }

    #[test]
    fn retired_channel_cache_is_removed_without_losing_other_exposure_preferences() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-channel-cache-{}",
            random_hex(8).expect("suffix")
        ));
        fs::create_dir_all(&root).expect("create test root");
        let path = root.join(STORE_FILE_NAME);
        let preferences = BTreeMap::from([
            ("module.probe".to_owned(), false),
            ("component.probe".to_owned(), true),
            ("channel.old".to_owned(), true),
        ]);
        let entries = [
            YichenCapabilityKind::Module,
            YichenCapabilityKind::Component,
        ]
        .into_iter()
        .map(|kind| {
            entry(
                capability_entry_id(kind, "probe"),
                kind,
                "probe".to_owned(),
                "Probe".to_owned(),
                "Probe tools".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                vec!["provider.probe".to_owned()],
                Vec::new(),
                Vec::new(),
                &preferences,
            )
        })
        .collect();
        let snapshot = build_snapshot(
            3,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            entries,
        )
        .expect("snapshot");
        let store = PersistedRegistryStore {
            schema_version: PERSISTED_SCHEMA_VERSION,
            people: BTreeMap::from([(
                "person-a".to_owned(),
                PersistedPersonRegistry {
                    snapshot,
                    exposure_preferences: preferences,
                },
            )]),
        };
        let mut value = serde_json::to_value(store).expect("store JSON");
        let snapshot = &mut value["people"]["person-a"]["snapshot"];
        snapshot["sources"].as_array_mut().expect("sources").push(serde_json::json!({
            "kind": "channel", "state": "stale", "status_code": "capability.channel_unavailable",
        }));
        for entry in snapshot["entries"].as_array_mut().expect("entries") {
            entry["model_ids"] = serde_json::json!([]);
        }
        let mut channel = snapshot["entries"][0].clone();
        channel["kind"] = serde_json::json!("channel");
        channel["entry_id"] = serde_json::json!("channel.old");
        channel["source_id"] = serde_json::json!("old");
        channel["model_ids"] = serde_json::json!(["old-model"]);
        snapshot["entries"]
            .as_array_mut()
            .expect("entries")
            .push(channel);
        snapshot["catalog_hash"] = serde_json::json!("0".repeat(64));
        fs::write(
            &path,
            serde_json::to_vec(&value).expect("serialize old cache"),
        )
        .expect("write old cache");

        let cleaned = load_store(&path).expect("load legacy cache");
        let person = &cleaned.people["person-a"];
        assert_eq!(person.snapshot.generation, 3);
        assert_eq!(person.snapshot.sources.len(), 2);
        assert_eq!(person.snapshot.entries.len(), 2);
        assert!(!person.snapshot.entries[0].exposed_to_beichen);
        assert!(person.snapshot.entries[1].exposed_to_beichen);
        assert_eq!(
            person.exposure_preferences,
            BTreeMap::from([
                ("module.probe".to_owned(), false),
                ("component.probe".to_owned(), true),
            ])
        );
        assert_eq!(
            person.snapshot.catalog_hash,
            catalog_hash(&person.snapshot.sources, &person.snapshot.entries).expect("hash")
        );
        person.snapshot.validate().expect("cleaned snapshot");

        value["people"]["person-a"]["snapshot"]["entries"][0]["unrelated_unknown_field"] =
            serde_json::json!(true);
        fs::write(
            &path,
            serde_json::to_vec(&value).expect("serialize malformed cache"),
        )
        .expect("write malformed cache");
        assert!(
            load_store(&path).is_err(),
            "cache cleanup must not relax unrelated strict fields"
        );
        fs::remove_dir_all(root).expect("remove test root");
    }

    #[test]
    fn empty_snapshot_is_fail_closed_until_refresh() {
        let value = empty_snapshot();
        assert_eq!(value.generation, 0);
        assert!(value.entries.is_empty());
        assert!(
            value
                .sources
                .iter()
                .all(|source| source.state == YichenCapabilitySourceState::NotLoaded)
        );
    }

    #[test]
    fn missing_person_registry_is_fail_closed() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-missing-{}",
            random_hex(8).expect("random suffix")
        ));
        let state = DesktopCapabilityRegistryState {
            path: root.join(STORE_FILE_NAME),
            store: Mutex::new(PersistedRegistryStore::default()),
        };

        assert_eq!(
            visible_provider_modules_for_snapshot(
                &state.snapshot(&"1".repeat(64)).expect("empty snapshot")
            ),
            BTreeSet::new()
        );
    }

    #[test]
    fn first_refresh_builds_persists_and_projects_registry() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-first-refresh-{}",
            random_hex(8).expect("random suffix")
        ));
        fs::create_dir_all(&root).expect("create registry test root");
        let path = root.join(STORE_FILE_NAME);
        let registry = DesktopCapabilityRegistryState {
            path: path.clone(),
            store: Mutex::new(PersistedRegistryStore::default()),
        };
        let person_id = "1".repeat(64);

        let snapshot = registry
            .refresh(
                &person_id,
                Err("component catalog unavailable"),
                true,
                true,
                10,
            )
            .expect("first refresh");
        assert_eq!(snapshot.generation, 1);
        assert_eq!(snapshot.refreshed_at_unix_ms, Some(10));
        assert!(path.is_file(), "refresh persists the first person snapshot");

        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("data root layout");
        let beichen =
            DesktopBeichenState::new_with_runtime_root(layout, root.join("missing-runtime"));
        assert_eq!(
            apply_if_current(&registry, &beichen, &person_id, &snapshot),
            Ok(true)
        );

        let projection = beichen
            .capability_registry_prompt_snapshot(&person_id, "personal")
            .expect("projected snapshot");
        assert_eq!(projection.generation, snapshot.generation);
        assert_eq!(projection.catalog_hash, snapshot.catalog_hash);
        let prompt = projection.content.expect("projected prompt");
        assert!(prompt.contains("当前可用能力"));
        assert!(prompt.contains("目标不明才用 yichen_search_tools 搜索"));
        assert!(prompt.contains("缺少目标定义、参数或授权已失效时用 yichen_describe_tool 精读"));
        assert!(prompt.contains("目录文字不授予执行权限"));
        assert!(!prompt.contains("第 1 代"));
        assert!(prompt.contains("system.llm_workbench"));
        let visibility = beichen
            .personal_tool_visibility(&person_id, None)
            .expect("projected visibility");
        let providers = visibility
            .visible_provider_modules
            .expect("fail-closed visibility set");
        assert!(providers.contains(WORKBENCH_PROVIDER_MODULE));
        assert!(providers.contains(CAPABILITY_REGISTRY_PROVIDER_MODULE));

        let unavailable = registry
            .refresh(&person_id, Err("component unavailable"), false, true, 20)
            .expect("unavailable workbench refresh");
        let providers = visible_provider_modules_for_snapshot(&unavailable);
        assert!(!providers.contains(WORKBENCH_PROVIDER_MODULE));
        assert!(providers.contains(CAPABILITY_REGISTRY_PROVIDER_MODULE));
        let registry_entry = unavailable
            .entries
            .iter()
            .find(|entry| {
                entry
                    .provider_modules
                    .iter()
                    .any(|provider| provider == CAPABILITY_REGISTRY_PROVIDER_MODULE)
            })
            .expect("registry capability entry");
        let hidden = registry
            .update_exposure(
                &person_id,
                &YichenCapabilityExposureUpdateRequest {
                    entry_id: registry_entry.entry_id.clone(),
                    expected_generation: unavailable.generation,
                    exposed_to_beichen: false,
                },
            )
            .expect("disable registry exposure");
        assert!(
            !visible_provider_modules_for_snapshot(&hidden)
                .contains(CAPABILITY_REGISTRY_PROVIDER_MODULE)
        );

        drop(beichen);
        fs::remove_dir_all(root).expect("remove registry test root");
    }

    #[test]
    fn explicit_snapshot_drives_prompt_and_visibility_from_one_generation() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-projection-{}",
            random_hex(8).expect("random suffix")
        ));
        fs::create_dir_all(&root).expect("create registry test root");
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("data root layout");
        let beichen =
            DesktopBeichenState::new_with_runtime_root(layout, root.join("missing-runtime"));
        let person_id = "1".repeat(64);
        let snapshot = build_snapshot(
            7,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            vec![entry(
                capability_entry_id(YichenCapabilityKind::Module, "system.projection_probe"),
                YichenCapabilityKind::Module,
                "system.projection_probe".to_owned(),
                "Projection Probe".to_owned(),
                "Projection summary".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                vec!["module.projection_probe".to_owned()],
                Vec::new(),
                Vec::new(),
                &BTreeMap::new(),
            )],
        )
        .expect("projection snapshot");
        let registry = DesktopCapabilityRegistryState {
            path: root.join(STORE_FILE_NAME),
            store: Mutex::new(PersistedRegistryStore {
                schema_version: PERSISTED_SCHEMA_VERSION,
                people: BTreeMap::from([(
                    person_id.clone(),
                    PersistedPersonRegistry {
                        snapshot: snapshot.clone(),
                        exposure_preferences: BTreeMap::new(),
                    },
                )]),
            }),
        };

        assert_eq!(
            apply_if_current(&registry, &beichen, &person_id, &snapshot),
            Ok(true)
        );

        let projection = beichen
            .capability_registry_prompt_snapshot(&person_id, "personal")
            .expect("projected snapshot");
        assert_eq!(projection.generation, snapshot.generation);
        assert_eq!(projection.catalog_hash, snapshot.catalog_hash);
        let prompt = projection.content.expect("projected prompt");
        assert!(prompt.contains("当前可用能力"));
        assert!(!prompt.contains("第 7 代"));
        assert_eq!(
            beichen
                .personal_tool_visibility(&person_id, None)
                .expect("projected visibility")
                .visible_provider_modules,
            Some(BTreeSet::from(["module.projection_probe".to_owned()]))
        );

        drop(beichen);
        fs::remove_dir_all(root).expect("remove registry test root");
    }

    #[test]
    fn stale_snapshot_cannot_roll_back_prompt_or_visibility() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-stale-projection-{}",
            random_hex(8).expect("random suffix")
        ));
        fs::create_dir_all(&root).expect("create registry test root");
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("data root layout");
        let beichen =
            DesktopBeichenState::new_with_runtime_root(layout, root.join("missing-runtime"));
        let person_id = "1".repeat(64);
        let build_projection = |generation, source_id: &str, display_name: &str, provider: &str| {
            build_snapshot(
                generation,
                Some(10),
                vec![
                    fresh_source(YichenCapabilityKind::Module),
                    fresh_source(YichenCapabilityKind::Component),
                ],
                vec![entry(
                    capability_entry_id(YichenCapabilityKind::Module, source_id),
                    YichenCapabilityKind::Module,
                    source_id.to_owned(),
                    display_name.to_owned(),
                    format!("{display_name} summary"),
                    YichenCapabilityAvailability::Available,
                    YichenCapabilityWorkspaceScope::Personal,
                    vec![provider.to_owned()],
                    Vec::new(),
                    Vec::new(),
                    &BTreeMap::new(),
                )],
            )
            .expect("projection snapshot")
        };
        let stale = build_projection(
            7,
            "system.stale_projection",
            "Stale Projection",
            "module.stale_projection",
        );
        let current = build_projection(
            8,
            "system.current_projection",
            "Current Projection",
            "module.current_projection",
        );
        let registry = DesktopCapabilityRegistryState {
            path: root.join(STORE_FILE_NAME),
            store: Mutex::new(PersistedRegistryStore {
                schema_version: PERSISTED_SCHEMA_VERSION,
                people: BTreeMap::from([(
                    person_id.clone(),
                    PersistedPersonRegistry {
                        snapshot: current.clone(),
                        exposure_preferences: BTreeMap::new(),
                    },
                )]),
            }),
        };

        assert_eq!(
            apply_if_current(&registry, &beichen, &person_id, &current),
            Ok(true)
        );
        assert_eq!(
            apply_if_current(&registry, &beichen, &person_id, &stale),
            Ok(false)
        );

        let projection = beichen
            .capability_registry_prompt_snapshot(&person_id, "personal")
            .expect("current snapshot remains projected");
        assert_eq!(projection.generation, current.generation);
        assert_eq!(projection.catalog_hash, current.catalog_hash);
        let prompt = projection
            .content
            .expect("current prompt remains projected");
        assert!(prompt.contains("当前可用能力"));
        assert!(!prompt.contains("第 8 代"));
        assert!(prompt.contains("Current Projection"));
        assert!(!prompt.contains("Stale Projection"));
        assert_eq!(
            beichen
                .personal_tool_visibility(&person_id, None)
                .expect("current visibility remains projected")
                .visible_provider_modules,
            Some(BTreeSet::from(["module.current_projection".to_owned()]))
        );

        drop(beichen);
        fs::remove_dir_all(root).expect("remove registry test root");
    }

    #[test]
    fn readiness_refresh_preserves_exposure_and_person_scope() {
        let root = std::env::temp_dir().join(format!(
            "yichen-registry-readiness-{}",
            random_hex(8).expect("generate the isolated registry test suffix")
        ));
        fs::create_dir_all(&root).expect("create the isolated registry test root");
        let registry = DesktopCapabilityRegistryState {
            path: root.join(STORE_FILE_NAME),
            store: Mutex::new(PersistedRegistryStore::default()),
        };
        let refresh = |person: &str, ready| {
            registry
                .refresh(person, Err("unavailable"), ready, true, 10)
                .expect("refresh the test capability snapshot")
        };
        let starting = refresh("person-a", false);
        assert!(
            !visible_provider_modules_for_snapshot(&starting).contains(WORKBENCH_PROVIDER_MODULE)
        );
        let ready = refresh("person-a", true);
        assert!(visible_provider_modules_for_snapshot(&ready).contains(WORKBENCH_PROVIDER_MODULE));
        let entry = ready
            .entries
            .iter()
            .find(|entry| entry.source_id == "system.llm_workbench")
            .expect("find the workbench capability entry");
        registry
            .update_exposure(
                "person-a",
                &YichenCapabilityExposureUpdateRequest {
                    expected_generation: ready.generation,
                    entry_id: entry.entry_id.clone(),
                    exposed_to_beichen: false,
                },
            )
            .expect("update the test capability exposure");
        let hidden = refresh("person-a", true);
        assert!(
            !visible_provider_modules_for_snapshot(&hidden).contains(WORKBENCH_PROVIDER_MODULE)
        );
        let hidden_projection =
            CapabilityRegistryPromptProjection::from_snapshot("person-a", &hidden);
        assert_eq!(
            hidden_projection.module_commands("person-a", "workspace-a", "system.llm_workbench"),
            Err("yichen.capability_registry.module_not_found")
        );
        let other = refresh("person-b", true);
        assert!(visible_provider_modules_for_snapshot(&other).contains(WORKBENCH_PROVIDER_MODULE));
        assert!(
            !visible_provider_modules_for_snapshot(
                &registry
                    .snapshot("person-a")
                    .expect("read person-a test snapshot"),
            )
            .contains(WORKBENCH_PROVIDER_MODULE)
        );
        assert_eq!(
            CapabilityRegistryPromptProjection::from_snapshot("person-b", &other)
                .scoped("person-a", "personal"),
            Err("yichen.capability_registry_scope_mismatch")
        );
        fs::remove_dir_all(root).expect("remove the isolated registry test root");
    }

    #[test]
    fn saved_prompt_uses_the_real_gateway_contracts() {
        let mut entries = module_entries(
            &package_index(&installed_tool_packages().expect("packages")),
            &BTreeMap::new(),
            true,
            true,
        );
        entries.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
        let snapshot = build_snapshot(
            7,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            entries,
        )
        .expect("snapshot");

        let prompt = render_saved_prompt(&snapshot);
        let projection = CapabilityRegistryPromptProjection::from_snapshot("person-a", &snapshot);
        let workbench_commands = projection
            .module_commands("person-a", "workspace-a", "system.llm_workbench")
            .expect("structured workbench commands");
        let planning_commands = projection
            .module_commands("person-a", "workspace-a", "system.planning")
            .expect("structured planning commands");
        assert_eq!(planning_commands.len(), 1);
        assert!(planning_commands[0].contains("检查日历里的计划信息"));
        assert!(planning_commands[0].contains("yichen.planning.inspect"));
        assert!(planning_commands[0].contains("只查询，不修改计划"));
        assert!(prompt.contains(planning_commands[0].as_str()));
        assert_eq!(
            projection.module_commands("person-b", "workspace-a", "system.planning"),
            Err("yichen.capability_registry_scope_mismatch")
        );
        assert!(
            workbench_commands
                .iter()
                .any(|command| command.contains("yichen.workbench.task_submit"))
        );
        assert_eq!(
            projection.module_commands("person-b", "workspace-a", "system.llm_workbench"),
            Err("yichen.capability_registry_scope_mismatch")
        );
        assert!(!prompt.contains("yichen_workbench_task_submit"));
        assert!(prompt.contains("yichen.workbench.task_submit"));
        assert!(!prompt.contains("yichen.workbench.run_"));
        assert!(!prompt.contains("yichen_workbench_run_submit"));
        assert!(!prompt.contains("yichen_active_subagents"));
        assert!(prompt.contains("活跃列表不是提交前置条件"));
        assert!(prompt.contains("yichen.workbench.task_cancel"));
        assert!(prompt.contains("yichen_search_tools"));
        assert!(prompt.contains("yichen_describe_tool"));
        assert!(prompt.contains("yichen_invoke_tool"));
        assert_eq!(prompt.matches("yichen_search_tools").count(), 1);
        assert_eq!(prompt.matches("yichen_describe_tool").count(), 1);
        assert_eq!(prompt.matches("yichen_invoke_tool").count(), 3);
        assert!(prompt.contains("详细展开"));
        assert!(prompt.contains("shortcuts.status=ready"));
        assert!(prompt.contains("无需再次搜索或描述"));
        assert!(!prompt.contains("直接 yichen_describe_tool"));
        assert!(prompt.contains("yichen.capability_registry.module_commands"));
        assert!(
            !prompt.contains("\"maxLength\""),
            "schemas stay out of the global prompt"
        );
        assert!(prompt.contains("browser.service.browser_acquire"));
        assert!(prompt.contains("browser.service.browser_release"));
        assert!(prompt.contains("父对话无需轮询等待"));
        assert!(!prompt.contains("disclosure_id"));
        assert!(!prompt.contains("第 7 代"));
        assert!(prompt.contains("{{yichen.dynamic.ai_avatar.current_model_control}}"));
        assert!(!prompt.contains("module_commands(module_id)"));
        assert!(!prompt.contains("system.page_insight"));
        assert!(!prompt.contains("page_screenshot"));
        assert!(!prompt.contains("page_info"));
    }

    #[test]
    fn saved_prompt_does_not_advertise_gateway_when_every_entry_is_hidden() {
        let mut entries = module_entries(
            &package_index(&installed_tool_packages().expect("packages")),
            &BTreeMap::new(),
            true,
            true,
        );
        for entry in &mut entries {
            entry.exposed_to_beichen = false;
        }
        entries.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
        let snapshot = build_snapshot(
            8,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            entries,
        )
        .expect("snapshot");

        let prompt = render_saved_prompt(&snapshot);
        assert!(!prompt.contains("yichen_search_tools"));
        assert!(!prompt.contains("yichen.workbench.task_submit"));
        assert!(!prompt.contains("yichen_workbench_task_submit"));
        assert!(!prompt.contains("LLM 工作台："));
    }

    #[test]
    fn unavailable_and_disabled_entries_are_not_projected_to_beichen() {
        let entries = [
            (
                "system.available_probe",
                "Available Probe",
                YichenCapabilityAvailability::Available,
                "module.available_probe",
            ),
            (
                "system.disabled_probe",
                "Disabled Probe",
                YichenCapabilityAvailability::Disabled,
                "module.disabled_probe",
            ),
            (
                "system.unavailable_probe",
                "Unavailable Probe",
                YichenCapabilityAvailability::Unavailable,
                "module.unavailable_probe",
            ),
        ]
        .into_iter()
        .map(|(source_id, display_name, availability, provider)| {
            entry(
                capability_entry_id(YichenCapabilityKind::Module, source_id),
                YichenCapabilityKind::Module,
                source_id.to_owned(),
                display_name.to_owned(),
                format!("{display_name} summary"),
                availability,
                YichenCapabilityWorkspaceScope::Personal,
                vec![provider.to_owned()],
                Vec::new(),
                Vec::new(),
                &BTreeMap::new(),
            )
        })
        .collect::<Vec<_>>();
        let snapshot = build_snapshot(
            9,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            entries,
        )
        .expect("snapshot");
        let person_id = "1".repeat(64);
        let state = DesktopCapabilityRegistryState {
            path: PathBuf::new(),
            store: Mutex::new(PersistedRegistryStore {
                schema_version: PERSISTED_SCHEMA_VERSION,
                people: BTreeMap::from([(
                    person_id.clone(),
                    PersistedPersonRegistry {
                        snapshot: snapshot.clone(),
                        exposure_preferences: BTreeMap::new(),
                    },
                )]),
            }),
        };

        let prompt = render_saved_prompt(&snapshot);
        assert!(prompt.contains("Available Probe"));
        assert!(!prompt.contains("Disabled Probe"));
        assert!(!prompt.contains("Unavailable Probe"));
        assert_eq!(
            visible_provider_modules_for_snapshot(
                &state.snapshot(&person_id).expect("registry snapshot")
            ),
            BTreeSet::from(["module.available_probe".to_owned()])
        );
    }

    #[test]
    fn disabled_exposure_survives_store_reload() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-reload-{}",
            random_hex(8).expect("random suffix")
        ));
        let path = root.join(STORE_FILE_NAME);
        let person_id = "1".repeat(64);
        let entry_id = capability_entry_id(YichenCapabilityKind::Module, "system.resource_manager");
        let preferences = BTreeMap::from([(entry_id.clone(), false)]);
        let snapshot = build_snapshot(
            1,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            vec![entry(
                entry_id,
                YichenCapabilityKind::Module,
                "system.resource_manager".to_owned(),
                "资源管理器".to_owned(),
                "资源工具".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                vec!["module.resource".to_owned()],
                vec!["yichen.resource".to_owned()],
                Vec::new(),
                &preferences,
            )],
        )
        .expect("snapshot");
        let store = PersistedRegistryStore {
            schema_version: PERSISTED_SCHEMA_VERSION,
            people: BTreeMap::from([(
                person_id.clone(),
                PersistedPersonRegistry {
                    snapshot,
                    exposure_preferences: preferences,
                },
            )]),
        };
        persist_store(&path, &store).expect("persist registry");

        let reloaded = DesktopCapabilityRegistryState {
            path: path.clone(),
            store: Mutex::new(load_store(&path).expect("reload registry")),
        };
        assert_eq!(
            visible_provider_modules_for_snapshot(
                &reloaded.snapshot(&person_id).expect("reloaded snapshot")
            ),
            BTreeSet::new()
        );
        assert!(!reloaded.snapshot(&person_id).expect("snapshot").entries[0].exposed_to_beichen);

        fs::remove_dir_all(root).expect("remove registry test root");
    }

    #[test]
    fn failed_persistence_does_not_mutate_live_exposure() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-transaction-{}",
            random_hex(8).expect("random suffix")
        ));
        fs::create_dir_all(&root).expect("create registry test root");
        let blocked_parent = root.join("not-a-directory");
        fs::write(&blocked_parent, b"blocked").expect("create blocking file");
        let person_id = "1".repeat(64);
        let entry_id = capability_entry_id(YichenCapabilityKind::Module, "system.resource_manager");
        let snapshot = build_snapshot(
            1,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            vec![entry(
                entry_id.clone(),
                YichenCapabilityKind::Module,
                "system.resource_manager".to_owned(),
                "资源管理器".to_owned(),
                "资源工具".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                vec!["module.resource".to_owned()],
                vec!["yichen.resource".to_owned()],
                Vec::new(),
                &BTreeMap::new(),
            )],
        )
        .expect("snapshot");
        let state = DesktopCapabilityRegistryState {
            path: blocked_parent.join(STORE_FILE_NAME),
            store: Mutex::new(PersistedRegistryStore {
                schema_version: PERSISTED_SCHEMA_VERSION,
                people: BTreeMap::from([(
                    person_id.clone(),
                    PersistedPersonRegistry {
                        snapshot,
                        exposure_preferences: BTreeMap::new(),
                    },
                )]),
            }),
        };

        assert_eq!(
            state.update_exposure(
                &person_id,
                &YichenCapabilityExposureUpdateRequest {
                    entry_id,
                    exposed_to_beichen: false,
                    expected_generation: 1,
                },
            ),
            Err("capability.registry_store_unavailable")
        );
        let unchanged = state.snapshot(&person_id).expect("live snapshot");
        assert_eq!(unchanged.generation, 1);
        assert!(unchanged.entries[0].exposed_to_beichen);

        fs::remove_dir_all(root).expect("remove registry test root");
    }

    #[test]
    fn package_index_keeps_provider_packages_sorted() {
        let index = package_index(&installed_tool_packages().expect("packages"));
        assert!(index.contains_key("module.resource"));
        assert!(index.contains_key("module.component_runtime"));
    }

    #[test]
    fn page_insight_registry_migration_is_precise_in_memory_and_idempotent() {
        let retired_id = capability_entry_id(YichenCapabilityKind::Module, "system.page_insight");
        assert_eq!(retired_id, "module.system_page_insight");
        let preferences = BTreeMap::from([
            (retired_id.clone(), true),
            ("module.system_vision_control".to_owned(), false),
            ("module.custom_unknown".to_owned(), true),
            ("component.system_page_insight".to_owned(), true),
        ]);
        let mut rows: Vec<_> = [
            (
                "system.page_insight",
                "module.page_insight",
                "yichen.page_insight",
            ),
            (
                "system.vision_control",
                "module.vision_control",
                "yichen.vision_control",
            ),
            ("custom.unknown", "module.custom", "custom.tools"),
        ]
        .into_iter()
        .map(|(source_id, provider_module, package_id)| {
            entry(
                capability_entry_id(YichenCapabilityKind::Module, source_id),
                YichenCapabilityKind::Module,
                source_id.to_owned(),
                source_id.to_owned(),
                "cached module metadata".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                vec![provider_module.to_owned()],
                vec![package_id.to_owned()],
                vec!["cached.module_command".to_owned()],
                &preferences,
            )
        })
        .collect();
        rows.sort_by(|left, right| (left.kind, &left.entry_id).cmp(&(right.kind, &right.entry_id)));
        let snapshot = build_snapshot(
            7,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            rows,
        )
        .expect("cached registry snapshot");
        let expected_entries = snapshot
            .entries
            .iter()
            .filter(|entry| entry.source_id != "system.page_insight")
            .cloned()
            .collect::<Vec<_>>();
        let old_hash = snapshot.catalog_hash.clone();
        let mut store = PersistedRegistryStore {
            schema_version: PERSISTED_SCHEMA_VERSION,
            people: BTreeMap::from([(
                "owner".to_owned(),
                PersistedPersonRegistry {
                    snapshot,
                    exposure_preferences: preferences,
                },
            )]),
        };
        migrate_legacy_module_entries(&mut store).expect("retire page insight in memory");
        let person = store.people.get("owner").expect("owner");
        assert_eq!(person.snapshot.entries, expected_entries);
        assert_ne!(person.snapshot.catalog_hash, old_hash);
        assert_eq!(person.snapshot.generation, 7);
        assert_eq!(person.snapshot.refreshed_at_unix_ms, Some(10));
        assert_eq!(
            person.exposure_preferences,
            BTreeMap::from([
                ("module.system_vision_control".to_owned(), false),
                ("module.custom_unknown".to_owned(), true),
                ("component.system_page_insight".to_owned(), true),
            ])
        );
        let once = serde_json::to_value(&store).expect("migrated registry");
        migrate_legacy_module_entries(&mut store).expect("idempotent migration");
        assert_eq!(serde_json::to_value(&store).expect("registry"), once);
    }

    #[test]
    fn pixel_room_registry_migration_removes_cached_rows_and_never_exposes_tools() {
        let preferences = BTreeMap::from([
            ("module.system_pixel_room".to_owned(), true),
            ("module.server_pixel_room".to_owned(), true),
            ("module.system_browser".to_owned(), false),
        ]);
        let mut rows: Vec<_> = ["system.pixel_room", "server.pixel_room"]
            .into_iter()
            .map(|id| {
                entry(
                    capability_entry_id(YichenCapabilityKind::Module, id),
                    YichenCapabilityKind::Module,
                    id.to_owned(),
                    "legacy room".to_owned(),
                    "legacy control".to_owned(),
                    YichenCapabilityAvailability::Available,
                    YichenCapabilityWorkspaceScope::PersonalAndServer,
                    vec!["module.pixel_room".to_owned()],
                    vec!["pixel_room.control".to_owned()],
                    vec!["pixel_room.move".to_owned()],
                    &preferences,
                )
            })
            .collect();
        rows.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
        assert!(rows.iter().all(|row| row.exposed_to_beichen));
        assert!(rows.iter().all(|row| !available_to_beichen(row)));
        let snapshot = build_snapshot(
            7,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            rows,
        )
        .expect("cached room snapshot");
        let old_hash = snapshot.catalog_hash.clone();
        let store = PersistedRegistryStore {
            schema_version: PERSISTED_SCHEMA_VERSION,
            people: BTreeMap::from([(
                "owner".to_owned(),
                PersistedPersonRegistry {
                    snapshot,
                    exposure_preferences: preferences,
                },
            )]),
        };
        let root = std::env::temp_dir().join(format!(
            "yichen-pixel-room-registry-migration-{}",
            random_hex(8).expect("test directory suffix")
        ));
        let path = root.join(STORE_FILE_NAME);
        persist_store(&path, &store).expect("persist valid historical room cache");
        let store = load_store(&path).expect("load and migrate historical room cache");
        let person = store.people.get("owner").expect("owner");
        assert!(person.snapshot.entries.is_empty());
        assert_ne!(person.snapshot.catalog_hash, old_hash);
        assert_eq!(person.snapshot.generation, 7);
        assert_eq!(
            person.exposure_preferences,
            BTreeMap::from([("module.system_browser".to_owned(), false)])
        );
        assert!(!render_saved_prompt(&person.snapshot).contains("pixel_room"));
        fs::remove_dir_all(root).expect("remove registry migration test directory");
    }

    #[test]
    fn fixed_module_registry_projection_uses_the_workspace_module_catalog() {
        let mut entries = module_entries(
            &package_index(&installed_tool_packages().expect("packages")),
            &BTreeMap::new(),
            true,
            true,
        );
        let descriptors = personal_fixed_module_descriptors();
        assert_eq!(
            entries.len(),
            descriptors
                .iter()
                .filter(|module| !is_passive_room_module(module.module_id))
                .count()
                + CAPABILITY_ONLY_MODULE_CATALOG.len()
        );
        for descriptor in descriptors {
            if is_passive_room_module(descriptor.module_id) {
                assert!(
                    !entries
                        .iter()
                        .any(|entry| entry.source_id == descriptor.module_id)
                );
                continue;
            }
            let projected = entries
                .iter()
                .find(|entry| entry.source_id == descriptor.module_id)
                .expect("fixed module registry projection");
            assert_eq!(projected.display_name, descriptor.display_name);
            assert_eq!(projected.summary, descriptor.summary);
            assert_eq!(projected.workspace_scope, descriptor.workspace_scope);
        }
        for module in CAPABILITY_ONLY_MODULE_CATALOG {
            let projected = entries
                .iter()
                .find(|entry| entry.source_id == module.module_id)
                .expect("capability-only module registry projection");
            assert_eq!(projected.display_name, module.display_name);
            assert_eq!(projected.summary, module.summary);
            assert_eq!(projected.workspace_scope, module.workspace_scope);
        }

        let conversation = entries
            .iter()
            .find(|entry| entry.source_id == "system.ai_floating")
            .expect("legacy-stable conversation module ID");
        assert_eq!(conversation.display_name, "对话");
        assert!(conversation.summary.contains("LLM 对话"));
        assert_eq!(
            conversation.workspace_scope,
            YichenCapabilityWorkspaceScope::PersonalAndServer
        );

        let browser = entries
            .iter()
            .find(|entry| entry.source_id == "system.browser")
            .expect("browser module remains registered");
        assert!(browser.summary.contains("渐进披露"));
        assert!(browser.summary.contains("按需截图"));
        assert_eq!(
            browser.availability,
            YichenCapabilityAvailability::Available
        );
        assert_eq!(browser.provider_modules, vec!["module.browser"]);
        assert_eq!(browser.tool_package_ids, vec!["browser.service"]);
        assert!(browser.exposure_configurable);
        assert!(browser.exposed_to_beichen);

        entries.sort_by(|left, right| {
            (left.kind, left.entry_id.as_str()).cmp(&(right.kind, right.entry_id.as_str()))
        });
        let snapshot = build_snapshot(
            1,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            entries,
        )
        .expect("browser registry snapshot");
        let prompt = render_saved_prompt(&snapshot);
        assert!(prompt.contains("system.browser"));
        assert!(prompt.contains("browser.service"));
        assert!(prompt.contains("browser.service.browser_acquire"));
        assert!(prompt.contains("browser.service.browser_release"));
        assert_eq!(prompt.matches("yichen_search_tools").count(), 1);
        assert!(visible_provider_modules_for_snapshot(&snapshot).contains("module.browser"));
    }

    #[test]
    fn browser_provider_is_hidden_when_the_authenticated_host_is_not_ready() {
        let entries = module_entries(
            &package_index(&installed_tool_packages().expect("packages")),
            &BTreeMap::new(),
            true,
            false,
        );
        let browser = entries
            .iter()
            .find(|entry| entry.source_id == "system.browser")
            .expect("browser module");
        assert_eq!(
            browser.availability,
            YichenCapabilityAvailability::Unavailable
        );
        assert!(browser.exposed_to_beichen);

        let snapshot = build_snapshot(
            1,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            {
                let mut entries = entries;
                entries.sort_by(|left, right| {
                    (left.kind, left.entry_id.as_str()).cmp(&(right.kind, right.entry_id.as_str()))
                });
                entries
            },
        )
        .expect("snapshot");
        assert!(!visible_provider_modules_for_snapshot(&snapshot).contains("module.browser"));
        assert!(!render_saved_prompt(&snapshot).contains("browser.service"));
    }

    #[test]
    fn prompt_token_estimate_uses_provider_neutral_utf8_bytes() {
        assert_eq!(estimate_provider_neutral_tokens("abc"), 1);
        assert_eq!(estimate_provider_neutral_tokens("abcd"), 2);
        assert_eq!(estimate_provider_neutral_tokens("易辰"), 2);
    }

    #[test]
    fn legacy_ai_registry_row_is_migrated_without_losing_its_preference() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-ai-migration-{}",
            random_hex(8).expect("random suffix")
        ));
        fs::create_dir_all(&root).expect("create migration test root");
        let path = root.join(STORE_FILE_NAME);
        let person_id = "1".repeat(64);
        let entry_id = capability_entry_id(YichenCapabilityKind::Module, "system.ai_floating");
        let preferences = BTreeMap::from([(entry_id.clone(), false)]);
        let snapshot = build_snapshot(
            1,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            vec![entry(
                entry_id,
                YichenCapabilityKind::Module,
                "system.ai_floating".to_owned(),
                "AI 对话".to_owned(),
                "legacy summary".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                &preferences,
            )],
        )
        .expect("legacy snapshot");
        let store = PersistedRegistryStore {
            schema_version: PERSISTED_SCHEMA_VERSION,
            people: BTreeMap::from([(
                person_id.clone(),
                PersistedPersonRegistry {
                    snapshot,
                    exposure_preferences: preferences,
                },
            )]),
        };
        let mut json = serde_json::to_value(store).expect("legacy store JSON");
        json["people"][&person_id]["snapshot"]["entries"][0]
            .as_object_mut()
            .expect("legacy entry object")
            .remove("workspace_scope");
        fs::write(
            &path,
            serde_json::to_vec_pretty(&json).expect("legacy store bytes"),
        )
        .expect("write legacy registry");

        let migrated = load_store(&path).expect("migrate registry");
        let person = migrated.people.get(&person_id).expect("migrated person");
        assert_eq!(person.snapshot.entries[0].display_name, "对话");
        assert_eq!(
            person.snapshot.entries[0].workspace_scope,
            YichenCapabilityWorkspaceScope::PersonalAndServer
        );
        assert_eq!(
            person.exposure_preferences.get("module.system_ai_floating"),
            Some(&false)
        );

        fs::remove_dir_all(root).expect("remove migration test root");
    }

    #[test]
    fn legacy_browser_provider_remains_visible_before_the_next_refresh() {
        let root = std::env::temp_dir().join(format!(
            "yichen-capability-registry-browser-migration-{}",
            random_hex(8).expect("random suffix")
        ));
        fs::create_dir_all(&root).expect("create migration test root");
        let path = root.join(STORE_FILE_NAME);
        let person_id = "1".repeat(64);
        let entry_id = capability_entry_id(YichenCapabilityKind::Module, "system.browser");
        let preferences = BTreeMap::from([(entry_id.clone(), true)]);
        let snapshot = build_snapshot(
            1,
            Some(10),
            vec![
                fresh_source(YichenCapabilityKind::Module),
                fresh_source(YichenCapabilityKind::Component),
            ],
            vec![entry(
                entry_id.clone(),
                YichenCapabilityKind::Module,
                "system.browser".to_owned(),
                "浏览器".to_owned(),
                "legacy browser summary".to_owned(),
                YichenCapabilityAvailability::Available,
                YichenCapabilityWorkspaceScope::Personal,
                vec!["module.browser".to_owned()],
                vec!["browser.service".to_owned()],
                Vec::new(),
                &preferences,
            )],
        )
        .expect("legacy browser snapshot");
        persist_store(
            &path,
            &PersistedRegistryStore {
                schema_version: PERSISTED_SCHEMA_VERSION,
                people: BTreeMap::from([(
                    person_id.clone(),
                    PersistedPersonRegistry {
                        snapshot,
                        exposure_preferences: preferences,
                    },
                )]),
            },
        )
        .expect("persist legacy browser registry");

        let migrated = load_store(&path).expect("migrate browser registry");
        let person = migrated.people.get(&person_id).expect("migrated person");
        let browser = &person.snapshot.entries[0];
        assert!(browser.summary.contains("渐进披露"));
        assert_eq!(browser.provider_modules, vec!["module.browser"]);
        assert_eq!(browser.tool_package_ids, vec!["browser.service"]);
        assert!(browser.exposure_configurable);
        assert!(browser.exposed_to_beichen);
        assert!(visible_provider_modules_for_snapshot(&person.snapshot).contains("module.browser"));
        assert_eq!(person.exposure_preferences.get(&entry_id), Some(&true));

        fs::remove_dir_all(root).expect("remove migration test root");
    }

    #[test]
    fn component_without_tools_is_visible_but_not_exposable() {
        let catalog = ComponentCatalogSnapshot {
            catalog: ComponentCatalogBinding {
                generation: 1,
                catalog_hash: "0".repeat(64),
            },
            components: vec![ComponentSummary {
                component_id: "yichen.read_only".to_owned(),
                component_version: "0.1.0".to_owned(),
                display_name: "Read only".to_owned(),
                summary: "No tools".to_owned(),
                icon_ref: "icon.read_only".to_owned(),
                provider_id: "provider.yichen".to_owned(),
                trust_level: ComponentTrustLevel::System,
                instance_policy: yichen_contracts::ComponentInstancePolicy::Singleton,
                instance_scope: yichen_contracts::ComponentInstanceScope::Person,
                workspace_applicability: ComponentWorkspaceApplicability::PersonalOnly,
                service_mode: yichen_contracts::ComponentServiceMode::LocalOnly,
                temporary_identity_allowed: false,
                enabled: true,
                view_ids: Vec::new(),
                views: Vec::new(),
                default_view_id: String::new(),
                default_viewport_style_id: String::new(),
                viewport_styles: Vec::new(),
            }],
        };
        let entries = component_entries(&catalog, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].exposure_configurable);
        assert!(!entries[0].exposed_to_beichen);
    }
}
