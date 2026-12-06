use std::collections::BTreeSet;

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ComponentSummary, ComponentWorkspaceApplicability,
    ServerContentKind, WORKSPACE_PAGE_SCHEMA_VERSION, WorkspaceComponentSlot, WorkspaceEntryKind,
    WorkspaceFixedModuleDeclaration, WorkspaceFixedModuleKind, WorkspaceMissingComponent,
    WorkspacePageAvailability, WorkspacePageDeclaration, WorkspacePageRequest,
    YichenCapabilityWorkspaceScope,
};

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::ipc;
use crate::remote_capability_adapter::remote_adapter_content_kind;
use crate::workspace_directory::{DesktopWorkspaceState, WorkspacePageResolution};

pub const WORKSPACE_PAGE_COMMAND: &str = "workspace.page";

pub fn handle_page(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspacePageRequest>,
) -> Result<CommandResponseEnvelope<WorkspacePageDeclaration>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != WORKSPACE_PAGE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "workspace.page_request_invalid")?;
    let local_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let page = match workspaces.resolve_page(&local_workspace_id, &request.payload.workspace_id)? {
        WorkspacePageResolution::Local => {
            let scope = identity
                .authenticated_interconnect_scope()?
                .ok_or("identity.authentication_required")?;
            if scope.native.personal_workspace_id != local_workspace_id {
                return Err("identity.authentication_required");
            }
            let catalog = components.catalog_snapshot_for_scope(
                &scope.native.owner_person_id,
                &scope.native.personal_workspace_id,
            )?;
            let mut page = personal_page(&local_workspace_id, catalog.components);
            page.display_name =
                crate::interconnect_preferences::PersonalWorkspaceNameStore::load(&scope.profile)?;
            identity.check_interconnect_scope(&scope)?;
            page
        }
        WorkspacePageResolution::Remote(page) => page,
    };
    page.validate().map_err(|_| "workspace.page_invalid")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, page)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub(crate) fn personal_page(
    workspace_id: &str,
    component_summaries: Vec<ComponentSummary>,
) -> WorkspacePageDeclaration {
    let mut components = Vec::new();
    let mut seen = BTreeSet::new();
    for summary in component_summaries {
        if !component_visible_in_personal_workspace(&summary) {
            continue;
        }
        let default_view_id = summary.default_view_id.clone();
        if default_view_id.is_empty() || !summary.view_ids.contains(&default_view_id) {
            continue;
        }
        seen.insert(summary.component_id.clone());
        components.push(WorkspaceComponentSlot {
            component_id: summary.component_id,
            required_version: summary.component_version,
            display_name: summary.display_name,
            default_view_id,
            availability: if summary.enabled {
                WorkspacePageAvailability::Available
            } else {
                WorkspacePageAvailability::Blocked
            },
            service_mode: Some(summary.service_mode),
        });
    }
    components.sort_by(|left, right| left.component_id.cmp(&right.component_id));
    let missing_components = expected_personal_components()
        .into_iter()
        .filter(|(component_id, _)| !seen.contains(*component_id))
        .map(
            |(component_id, required_version)| WorkspaceMissingComponent {
                component_id: component_id.to_owned(),
                required_version: required_version.to_owned(),
                reason: "local component is not installed or not enabled".to_owned(),
            },
        )
        .collect();
    WorkspacePageDeclaration {
        public_description: None,
        schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
        workspace_id: workspace_id.to_owned(),
        display_name: "本机个人工作区".to_owned(),
        kind: WorkspaceEntryKind::LocalPersonal,
        fixed_modules: personal_fixed_modules(),
        components,
        channels: Vec::new(),
        missing_components,
    }
}

pub(crate) fn trusted_device_page(
    workspace_id: &str,
    display_name: &str,
    component_summaries: Vec<ComponentSummary>,
) -> WorkspacePageDeclaration {
    let mut page = personal_page(workspace_id, component_summaries);
    page.display_name = display_name.to_owned();
    page.kind = WorkspaceEntryKind::TrustedDevice;
    page.fixed_modules.retain(|module| {
        module.service_mode == Some(yichen_contracts::WorkspaceModuleServiceMode::WorkspaceService)
    });
    page.components.retain(|component| {
        component.service_mode == Some(yichen_contracts::ComponentServiceMode::WorkspaceService)
            && crate::remote_component_instances::embedded_component_supported(
                &component.component_id,
            )
    });
    page.missing_components.clear();
    page
}

pub(crate) fn server_content_catalog(
    component_summaries: Vec<ComponentSummary>,
) -> yichen_server::ServerWorkspaceContentCatalog {
    server_content_catalog_using(component_summaries, |id| {
        remote_adapter_content_kind(id) == Some(ServerContentKind::Component)
    })
}

pub(crate) fn server_content_catalog_with_standard_tools(
    mut component_summaries: Vec<ComponentSummary>,
    service: &crate::remote_component_instances::RemoteComponentService,
    ports: &crate::remote_component_instances::RemoteComponentStandardToolContext<'_>,
) -> yichen_server::ServerWorkspaceContentCatalog {
    for summary in &mut component_summaries {
        if service.supports_component_with_standard_tools(&summary.component_id, ports) {
            summary.service_mode = yichen_contracts::ComponentServiceMode::WorkspaceService;
            if summary.workspace_applicability == ComponentWorkspaceApplicability::PersonalOnly {
                summary.workspace_applicability = ComponentWorkspaceApplicability::Universal;
            }
        }
    }
    server_content_catalog_using(component_summaries, |id| {
        service.supports_component_with_standard_tools(id, ports)
    })
}

fn server_content_catalog_using(
    component_summaries: Vec<ComponentSummary>,
    supported: impl Fn(&str) -> bool,
) -> yichen_server::ServerWorkspaceContentCatalog {
    // Fixed server services are owned by yichen-server's built-in catalog.
    // Personal fixed modules are client surfaces and must never become export
    // candidates merely because they can render inside a server workspace.
    let fixed_modules = Vec::new();
    let mut components = component_summaries
        .into_iter()
        .filter(component_visible_in_server_workspace)
        .filter_map(server_component_slot)
        .collect::<Vec<_>>();
    for component in &mut components {
        if !supported(&component.component_id) {
            component.availability = WorkspacePageAvailability::Incompatible;
        }
    }
    components.sort_by(|left, right| left.component_id.cmp(&right.component_id));
    components.dedup_by(|left, right| left.component_id == right.component_id);
    yichen_server::ServerWorkspaceContentCatalog {
        fixed_modules,
        components,
        channels: Vec::new(),
        // Personal expected-component hints are local installation guidance,
        // not server exports. A server catalog contains installed candidates
        // only, and their service/adapter status determines compatibility.
        missing_components: Vec::new(),
    }
}

fn component_visible_in_personal_workspace(summary: &ComponentSummary) -> bool {
    matches!(
        summary.workspace_applicability,
        ComponentWorkspaceApplicability::PersonalOnly | ComponentWorkspaceApplicability::Universal
    )
}

fn component_visible_in_server_workspace(summary: &ComponentSummary) -> bool {
    matches!(
        summary.workspace_applicability,
        ComponentWorkspaceApplicability::ServerOnly | ComponentWorkspaceApplicability::Universal
    ) && summary.service_mode == yichen_contracts::ComponentServiceMode::WorkspaceService
}

fn server_component_slot(summary: ComponentSummary) -> Option<WorkspaceComponentSlot> {
    let default_view_id = summary.default_view_id.clone();
    if default_view_id.is_empty() || !summary.view_ids.contains(&default_view_id) {
        return None;
    }
    Some(WorkspaceComponentSlot {
        component_id: summary.component_id,
        required_version: summary.component_version,
        display_name: summary.display_name,
        default_view_id,
        availability: if summary.enabled {
            WorkspacePageAvailability::Available
        } else {
            WorkspacePageAvailability::Blocked
        },
        service_mode: Some(summary.service_mode),
    })
}

fn expected_personal_components() -> [(&'static str, &'static str); 2] {
    [
        ("yichen.research_reader", env!("CARGO_PKG_VERSION")),
        ("yichen.inspiration_generator", env!("CARGO_PKG_VERSION")),
    ]
}

pub(crate) fn personal_fixed_modules() -> Vec<WorkspaceFixedModuleDeclaration> {
    personal_fixed_module_descriptors()
        .iter()
        .map(FixedModuleDescriptor::workspace_declaration)
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FixedModuleDescriptor {
    pub module_id: &'static str,
    pub display_name: &'static str,
    pub summary: &'static str,
    pub kind: WorkspaceFixedModuleKind,
    pub availability: WorkspacePageAvailability,
    pub workspace_scope: YichenCapabilityWorkspaceScope,
    pub provider_modules: &'static [&'static str],
}

impl FixedModuleDescriptor {
    fn workspace_declaration(&self) -> WorkspaceFixedModuleDeclaration {
        WorkspaceFixedModuleDeclaration {
            module_id: self.module_id.to_owned(),
            display_name: self.display_name.to_owned(),
            kind: self.kind,
            availability: self.availability,
            service_mode: Some(yichen_contracts::WorkspaceModuleServiceMode::LocalOnly),
        }
    }
}

pub(crate) fn personal_fixed_module_descriptors() -> &'static [FixedModuleDescriptor] {
    &PERSONAL_FIXED_MODULE_CATALOG
}

const PERSONAL_FIXED_MODULE_CATALOG: [FixedModuleDescriptor; 11] = [
    FixedModuleDescriptor {
        module_id: "system.notebook",
        display_name: "笔记本",
        summary: "管理笔记、阅读与编辑文档。",
        kind: WorkspaceFixedModuleKind::Notebook,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        module_id: "system.multimedia",
        display_name: "多媒体",
        summary: "播放音乐与视频，管理歌单和时间文本。",
        kind: WorkspaceFixedModuleKind::Multimedia,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        module_id: "system.planning",
        display_name: "计划",
        summary: "以日历组织个人日程、任务和计划。",
        kind: WorkspaceFixedModuleKind::Planning,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.planning"],
    },
    FixedModuleDescriptor {
        module_id: "system.resource_manager",
        display_name: "资源管理器",
        summary: "管理个人设备上的文件、索引与资源。",
        kind: WorkspaceFixedModuleKind::ResourceManager,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.resource"],
    },
    FixedModuleDescriptor {
        module_id: "system.download_center",
        display_name: "下载中心",
        summary: "查看与管理个人设备上的下载任务。（模块未完成）",
        kind: WorkspaceFixedModuleKind::DownloadCenter,
        availability: WorkspacePageAvailability::Blocked,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        module_id: "system.job_center",
        display_name: "系统作业状态",
        summary: "统一查看系统持续作业、LLM 作业与需要确认的通知。",
        kind: WorkspaceFixedModuleKind::JobCenter,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        module_id: "system.component_catalog",
        display_name: "组件",
        summary: "查看并打开当前设备安装的组件。",
        kind: WorkspaceFixedModuleKind::ComponentCatalog,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.component_runtime"],
    },
    FixedModuleDescriptor {
        module_id: "system.mod_store",
        display_name: "仓库",
        summary: "管理本机候选包、审查记录与分发 ZIP。",
        kind: WorkspaceFixedModuleKind::Repository,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        // Keep the legacy ID so existing layouts and exposure preferences remain valid.
        module_id: "system.ai_floating",
        display_name: "对话",
        summary: "与成员对话；其中北辰中枢能力称为 LLM 对话。",
        kind: WorkspaceFixedModuleKind::AiFloating,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::PersonalAndServer,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        module_id: "system.pixel_room",
        display_name: "像素房间",
        summary: "打开自己的像素房间；首次使用默认关闭，按需启用临时查看窗口。",
        kind: WorkspaceFixedModuleKind::PixelRoom,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::PersonalAndServer,
        provider_modules: &[],
    },
    FixedModuleDescriptor {
        module_id: "system.browser",
        display_name: "浏览器",
        summary: "使用当前身份的浏览器会话打开网页、读取页面、定位并操作元素或按需截图；完整工具通过易辰工具网关渐进披露。",
        kind: WorkspaceFixedModuleKind::Browser,
        availability: WorkspacePageAvailability::Available,
        workspace_scope: YichenCapabilityWorkspaceScope::Personal,
        provider_modules: &["module.browser"],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_page_uses_component_ids_without_renderer_payloads() {
        let page = personal_page(
            "workspace01",
            vec![ComponentSummary {
                component_id: "yichen.research_reader".to_owned(),
                component_version: "0.2.0".to_owned(),
                display_name: "Research reader".to_owned(),
                summary: "research reader fixture".to_owned(),
                icon_ref: "icon.book_open".to_owned(),
                provider_id: "provider.yichen".to_owned(),
                trust_level: yichen_contracts::ComponentTrustLevel::System,
                instance_policy: yichen_contracts::ComponentInstancePolicy::Multi,
                instance_scope: yichen_contracts::ComponentInstanceScope::Person,
                workspace_applicability: ComponentWorkspaceApplicability::PersonalOnly,
                service_mode: yichen_contracts::ComponentServiceMode::LocalOnly,
                temporary_identity_allowed: false,
                enabled: true,
                view_ids: vec!["yichen.research_reader.view.main.window".to_owned()],
                views: vec![yichen_contracts::ComponentViewSummary {
                    view_id: "yichen.research_reader.view.main.window".to_owned(),
                    surface_id: "yichen.research_reader.surface.main".to_owned(),
                    kind: yichen_contracts::ComponentViewKind::Window,
                    default_viewport_style_id: "yichen.research_reader.style.reading".to_owned(),
                }],
                default_view_id: "yichen.research_reader.view.main.window".to_owned(),
                default_viewport_style_id: "yichen.research_reader.style.reading".to_owned(),
                viewport_styles: vec![yichen_contracts::ComponentViewportStyleSummary {
                    viewport_style_id: "yichen.research_reader.style.reading".to_owned(),
                    display_name: "Reader".to_owned(),
                    purpose: "Read images".to_owned(),
                    supported_view_ids: vec!["yichen.research_reader.view.main.window".to_owned()],
                    geometry: yichen_contracts::ComponentViewGeometry {
                        min_width: 440,
                        min_height: 320,
                        default_width: 560,
                        default_height: 420,
                        max_width: None,
                        max_height: None,
                        resizable: true,
                    },
                    style_profile_ref: "yichen.research_reader.style.reading".to_owned(),
                    background_policy: yichen_contracts::ComponentBackgroundPolicy::None,
                    effect_ids: vec!["effect.fade_in".to_owned()],
                }],
            }],
        );
        page.validate().expect("valid page");
        assert_eq!(page.components.len(), 1);
        assert_eq!(page.missing_components.len(), 1);
        let encoded = serde_json::to_string(&page).expect("json");
        for forbidden in ["script", "source_url", "entrypoint", "code", "render"] {
            assert!(!encoded.contains(forbidden));
        }
    }

    #[test]
    fn personal_fixed_modules_stay_separate_from_component_registration() {
        let page = personal_page("workspace-01", Vec::new());
        let module_ids = page
            .fixed_modules
            .iter()
            .map(|module| module.module_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            module_ids,
            vec![
                "system.notebook",
                "system.multimedia",
                "system.planning",
                "system.resource_manager",
                "system.download_center",
                "system.job_center",
                "system.component_catalog",
                "system.mod_store",
                "system.ai_floating",
                "system.pixel_room",
                "system.browser",
            ]
        );
        assert!(page.components.is_empty());
        assert_eq!(
            page.missing_components
                .iter()
                .map(|component| component.component_id.as_str())
                .collect::<Vec<_>>(),
            vec!["yichen.research_reader", "yichen.inspiration_generator"]
        );
        let notebook = page
            .fixed_modules
            .iter()
            .find(|module| module.module_id == "system.notebook")
            .expect("notebook is a module, not an author component");
        assert_eq!(notebook.kind, WorkspaceFixedModuleKind::Notebook);
        assert_eq!(
            notebook.service_mode,
            Some(yichen_contracts::WorkspaceModuleServiceMode::LocalOnly)
        );
        let multimedia = page
            .fixed_modules
            .iter()
            .find(|module| module.module_id == "system.multimedia")
            .expect("multimedia is a module, not an author component");
        assert_eq!(multimedia.kind, WorkspaceFixedModuleKind::Multimedia);
        assert_eq!(
            multimedia.service_mode,
            Some(yichen_contracts::WorkspaceModuleServiceMode::LocalOnly)
        );
        assert!(page.missing_components.iter().all(|component| {
            !matches!(
                component.component_id.as_str(),
                "yichen.reader"
                    | "yichen.journal"
                    | "yichen.music_player"
                    | "yichen.video_player"
                    | "yichen.entry_wordbook"
            )
        }));
        let planning = page
            .fixed_modules
            .iter()
            .find(|module| module.module_id == "system.planning")
            .expect("planning is a personal fixed module");
        assert_eq!(planning.kind, WorkspaceFixedModuleKind::Planning);
        assert_eq!(
            planning.service_mode,
            Some(yichen_contracts::WorkspaceModuleServiceMode::LocalOnly)
        );
        assert!(
            page.fixed_modules
                .iter()
                .all(|module| !module.module_id.starts_with("server."))
        );
        let browser = page
            .fixed_modules
            .iter()
            .find(|module| module.module_id == "system.browser")
            .expect("browser remains a personal fixed module");
        assert_eq!(browser.display_name, "浏览器");
    }

    #[test]
    fn personal_page_with_current_author_components_has_no_missing_components() {
        use yichen_components::{
            ComponentRegistrationCandidate, ComponentRegistrationSource, ComponentRegistry,
            compile_author_manifest, embedded_author_manifests,
        };

        let candidates = embedded_author_manifests()
            .expect("embedded author manifests")
            .iter()
            .filter(|manifest| {
                matches!(
                    manifest.component_id.as_str(),
                    "yichen.research_reader" | "yichen.inspiration_generator"
                )
            })
            .map(|manifest| ComponentRegistrationCandidate {
                manifest: compile_author_manifest(manifest).expect("valid current author component"),
                source: ComponentRegistrationSource::SystemRelease {
                    release_id: "workspace-page-test".to_owned(),
                    provider_id: manifest.provider_id.clone(),
                },
                enabled: true,
            })
            .collect::<Vec<_>>();
        assert_eq!(candidates.len(), 2);
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(candidates)
            .expect("register current authors");

        let page = personal_page(
            "workspace-01",
            registry
                .snapshot()
                .expect("author component catalog")
                .components,
        );
        page.validate().expect("valid current author page");
        assert_eq!(page.components.len(), 2);
        assert!(page.missing_components.is_empty());
    }

    #[test]
    fn repository_management_is_available_only_on_the_local_personal_page() {
        let local = personal_page("workspace-01", Vec::new());
        let repository = local.fixed_modules.iter()
            .find(|module| module.module_id == "system.mod_store")
            .expect("local repository");
        assert_eq!(repository.kind, WorkspaceFixedModuleKind::Repository);
        assert_eq!(repository.availability, WorkspacePageAvailability::Available);
        assert_eq!(repository.service_mode, Some(yichen_contracts::WorkspaceModuleServiceMode::LocalOnly));

        let trusted = trusted_device_page("workspace-01", "Other device", Vec::new());
        let server = server_content_catalog(Vec::new());
        for remote in [&trusted.fixed_modules, &server.fixed_modules] {
            assert!(!remote.iter().any(|module| module.module_id == repository.module_id));
        }
    }

    #[test]
    fn server_management_catalog_excludes_every_personal_fixed_module() {
        let catalog = server_content_catalog(Vec::new());

        assert!(catalog.fixed_modules.is_empty());
        assert!(catalog.missing_components.is_empty());
        assert!(catalog.components.is_empty());
        assert!(catalog.channels.is_empty());
    }

    #[test]
    fn server_catalog_accepts_only_explicit_workspace_service_components() {
        for (applicability, service_mode, expected) in [
            (
                ComponentWorkspaceApplicability::PersonalOnly,
                yichen_contracts::ComponentServiceMode::WorkspaceService,
                false,
            ),
            (
                ComponentWorkspaceApplicability::ServerOnly,
                yichen_contracts::ComponentServiceMode::WorkspaceService,
                true,
            ),
            (
                ComponentWorkspaceApplicability::Universal,
                yichen_contracts::ComponentServiceMode::WorkspaceService,
                true,
            ),
            (
                ComponentWorkspaceApplicability::AdminOnly,
                yichen_contracts::ComponentServiceMode::WorkspaceService,
                false,
            ),
            (
                ComponentWorkspaceApplicability::Universal,
                yichen_contracts::ComponentServiceMode::LocalOnly,
                false,
            ),
        ] {
            let summary = ComponentSummary {
                workspace_applicability: applicability,
                service_mode,
                ..server_component_summary()
            };
            assert_eq!(component_visible_in_server_workspace(&summary), expected);
        }
    }

    #[test]
    fn adapterless_workspace_service_component_is_diagnostic_only() {
        let catalog = server_content_catalog(vec![server_component_summary()]);

        assert_eq!(catalog.components.len(), 1);
        assert_eq!(
            catalog.components[0].availability,
            WorkspacePageAvailability::Incompatible
        );
    }

    fn server_component_summary() -> ComponentSummary {
        ComponentSummary {
            component_id: "example.server_notes".to_owned(),
            component_version: "1.0.0".to_owned(),
            display_name: "Server notes".to_owned(),
            summary: "server notes".to_owned(),
            icon_ref: "icon.server_notes".to_owned(),
            provider_id: "provider.example".to_owned(),
            trust_level: yichen_contracts::ComponentTrustLevel::Declarative,
            instance_policy: yichen_contracts::ComponentInstancePolicy::Multi,
            instance_scope: yichen_contracts::ComponentInstanceScope::Workspace,
            workspace_applicability: ComponentWorkspaceApplicability::Universal,
            service_mode: yichen_contracts::ComponentServiceMode::WorkspaceService,
            temporary_identity_allowed: false,
            enabled: true,
            view_ids: vec!["example.server_notes.view".to_owned()],
            views: Vec::new(),
            default_view_id: "example.server_notes.view".to_owned(),
            default_viewport_style_id: "example.server_notes.style".to_owned(),
            viewport_styles: Vec::new(),
        }
    }

    #[test]
    fn personal_page_includes_installed_local_components_from_its_source_catalog() {
        let mut installed = server_component_summary();
        installed.component_id = "user.installed_notes".to_owned();
        installed.component_version = "0.0.3".to_owned();
        installed.workspace_applicability = ComponentWorkspaceApplicability::PersonalOnly;
        installed.service_mode = yichen_contracts::ComponentServiceMode::LocalOnly;
        let page = personal_page("workspace-01", vec![installed]);
        page.validate()
            .expect("valid installed component projection");
        assert_eq!(page.components.len(), 1);
        assert_eq!(page.components[0].component_id, "user.installed_notes");
        assert_eq!(page.components[0].required_version, "0.0.3");
        assert_eq!(
            page.components[0].availability,
            WorkspacePageAvailability::Available
        );
        assert!(page.channels.is_empty());
    }

    #[test]
    fn personal_page_does_not_promote_a_blocked_source_component() {
        let mut installed = server_component_summary();
        installed.enabled = false;
        installed.workspace_applicability = ComponentWorkspaceApplicability::PersonalOnly;
        installed.service_mode = yichen_contracts::ComponentServiceMode::LocalOnly;
        let page = personal_page("workspace-01", vec![installed]);
        assert_eq!(page.components.len(), 1);
        assert_eq!(
            page.components[0].availability,
            WorkspacePageAvailability::Blocked
        );
    }

    #[test]
    fn trusted_device_page_does_not_advertise_adapterless_workspace_service_components() {
        let page = trusted_device_page(
            "workspace-01",
            "Study computer",
            vec![server_component_summary()],
        );

        page.validate().expect("valid trusted-device page");
        assert_eq!(page.kind, WorkspaceEntryKind::TrustedDevice);
        assert_eq!(page.display_name, "Study computer");
        assert!(page.fixed_modules.is_empty());
        assert!(page.components.is_empty());
        assert!(page.missing_components.is_empty());
    }
}
