use std::collections::BTreeSet;

use super::{
    BILIBILI_MODULE_ID, ExternalCollectionError, ExternalCollectionErrorKind,
    ExternalConnectionAuth, ExternalConnectionLimits, ExternalConnectionMethod,
    ExternalConnectionPlan, ExternalConnectionResponseKind, ExternalEntryRole,
    ExternalIndexRecipePlaceholder, ExternalModuleDescriptor, ExternalResourceKindDescriptor,
    ExternalSourceFieldDefinition, ExternalSourceFieldKind, ExternalUsagePipeline,
    GENERIC_WEB_MODULE_ID, NETEASE_MUSIC_MODULE_ID, validate_connection_plan,
};

const HTML_GET_LIMITS: ExternalConnectionLimits = ExternalConnectionLimits {
    timeout_seconds: 20,
    max_response_bytes: 4 * 1024 * 1024,
    max_retries: 2,
};

const BILIBILI_FAVORITE_PLAN: ExternalConnectionPlan = ExternalConnectionPlan {
    method: ExternalConnectionMethod::Get,
    auth: ExternalConnectionAuth::AccountReference,
    response_kind: ExternalConnectionResponseKind::Html,
    limits: HTML_GET_LIMITS,
    parser_id: "bilibili.favorite_page.v1",
    documentation_ref: "external_collection/modules/bilibili#network-favorite",
};

const BILIBILI_VIDEO_PLAN: ExternalConnectionPlan = ExternalConnectionPlan {
    method: ExternalConnectionMethod::Get,
    auth: ExternalConnectionAuth::None,
    response_kind: ExternalConnectionResponseKind::Html,
    limits: HTML_GET_LIMITS,
    parser_id: "bilibili.video_page.v1",
    documentation_ref: "external_collection/modules/bilibili#network-video",
};

const BILIBILI_ARTICLE_PLAN: ExternalConnectionPlan = ExternalConnectionPlan {
    method: ExternalConnectionMethod::Get,
    auth: ExternalConnectionAuth::None,
    response_kind: ExternalConnectionResponseKind::Html,
    limits: HTML_GET_LIMITS,
    parser_id: "bilibili.article_page.v1",
    documentation_ref: "external_collection/modules/bilibili#network-article",
};

const NETEASE_PLAYLIST_PLAN: ExternalConnectionPlan = ExternalConnectionPlan {
    method: ExternalConnectionMethod::Get,
    auth: ExternalConnectionAuth::AccountReference,
    response_kind: ExternalConnectionResponseKind::Html,
    limits: HTML_GET_LIMITS,
    parser_id: "netease_music.playlist_page.v1",
    documentation_ref: "external_collection/modules/netease_music#network-playlist",
};

const NETEASE_SONG_PLAN: ExternalConnectionPlan = ExternalConnectionPlan {
    method: ExternalConnectionMethod::Get,
    auth: ExternalConnectionAuth::None,
    response_kind: ExternalConnectionResponseKind::Html,
    limits: HTML_GET_LIMITS,
    parser_id: "netease_music.song_page.v1",
    documentation_ref: "external_collection/modules/netease_music#network-song",
};

const GENERIC_WEB_PLAN: ExternalConnectionPlan = ExternalConnectionPlan {
    method: ExternalConnectionMethod::Get,
    auth: ExternalConnectionAuth::None,
    response_kind: ExternalConnectionResponseKind::Html,
    limits: HTML_GET_LIMITS,
    parser_id: "generic_web.page.v1",
    documentation_ref: "external_collection/modules/generic_web#network-page",
};

const BILIBILI_KINDS: &[ExternalResourceKindDescriptor] = &[
    ExternalResourceKindDescriptor {
        resource_kind: "favorite",
        role: ExternalEntryRole::Collection,
        usage_pipeline: None,
        connection_plan: &BILIBILI_FAVORITE_PLAN,
    },
    ExternalResourceKindDescriptor {
        resource_kind: "video",
        role: ExternalEntryRole::Item,
        usage_pipeline: Some(ExternalUsagePipeline::Video),
        connection_plan: &BILIBILI_VIDEO_PLAN,
    },
    ExternalResourceKindDescriptor {
        resource_kind: "article",
        role: ExternalEntryRole::Item,
        usage_pipeline: Some(ExternalUsagePipeline::Web),
        connection_plan: &BILIBILI_ARTICLE_PLAN,
    },
];

const BILIBILI_FIELDS: &[ExternalSourceFieldDefinition] = &[
    field("title", "标题", ExternalSourceFieldKind::Text),
    field("cover_url", "封面来源", ExternalSourceFieldKind::Url),
    field("creator", "UP 主", ExternalSourceFieldKind::Text),
    field("published_at", "发布时间", ExternalSourceFieldKind::Integer),
    field("duration_seconds", "时长", ExternalSourceFieldKind::Integer),
    field("parts", "分 P", ExternalSourceFieldKind::TextList),
];

const BILIBILI_SETTING_KEYS: &[&str] = &["danmaku_enabled", "preferred_quality"];

const BILIBILI_RECIPES: &[ExternalIndexRecipePlaceholder] = &[
    ExternalIndexRecipePlaceholder {
        recipe_id: "bilibili.video.default",
        applies_to_resource_kind: "video",
        documentation_ref: "external_collection/modules/bilibili#llm-placeholder",
    },
    ExternalIndexRecipePlaceholder {
        recipe_id: "bilibili.article.default",
        applies_to_resource_kind: "article",
        documentation_ref: "external_collection/modules/bilibili#llm-placeholder",
    },
];

const NETEASE_KINDS: &[ExternalResourceKindDescriptor] = &[
    ExternalResourceKindDescriptor {
        resource_kind: "playlist",
        role: ExternalEntryRole::Collection,
        usage_pipeline: None,
        connection_plan: &NETEASE_PLAYLIST_PLAN,
    },
    ExternalResourceKindDescriptor {
        resource_kind: "song",
        role: ExternalEntryRole::Item,
        usage_pipeline: Some(ExternalUsagePipeline::Audio),
        connection_plan: &NETEASE_SONG_PLAN,
    },
];

const NETEASE_FIELDS: &[ExternalSourceFieldDefinition] = &[
    field("title", "曲名", ExternalSourceFieldKind::Text),
    field("cover_url", "封面来源", ExternalSourceFieldKind::Url),
    field("artists", "作者", ExternalSourceFieldKind::TextList),
    field("album", "专辑", ExternalSourceFieldKind::Text),
    field("duration_seconds", "时长", ExternalSourceFieldKind::Integer),
    field(
        "lyrics_available",
        "歌词可用",
        ExternalSourceFieldKind::Boolean,
    ),
];

const NETEASE_SETTING_KEYS: &[&str] = &["lyrics_enabled", "preferred_quality"];

const NETEASE_RECIPES: &[ExternalIndexRecipePlaceholder] = &[ExternalIndexRecipePlaceholder {
    recipe_id: "netease_music.song.default",
    applies_to_resource_kind: "song",
    documentation_ref: "external_collection/modules/netease_music#llm-placeholder",
}];

const GENERIC_WEB_KINDS: &[ExternalResourceKindDescriptor] = &[ExternalResourceKindDescriptor {
    resource_kind: "web_page",
    role: ExternalEntryRole::Item,
    usage_pipeline: Some(ExternalUsagePipeline::Web),
    connection_plan: &GENERIC_WEB_PLAN,
}];

const GENERIC_WEB_FIELDS: &[ExternalSourceFieldDefinition] = &[];
const GENERIC_WEB_SETTING_KEYS: &[&str] = &[];

const GENERIC_WEB_RECIPES: &[ExternalIndexRecipePlaceholder] = &[ExternalIndexRecipePlaceholder {
    recipe_id: "generic_web.page.default",
    applies_to_resource_kind: "web_page",
    documentation_ref: "external_collection/modules/generic_web#llm-placeholder",
}];

const BUILTIN_MODULES: &[ExternalModuleDescriptor] = &[
    ExternalModuleDescriptor {
        module_id: BILIBILI_MODULE_ID,
        module_version: 1,
        display_name: "Bilibili",
        resource_kinds: BILIBILI_KINDS,
        source_fields_version: 1,
        source_fields: BILIBILI_FIELDS,
        settings_version: 1,
        setting_keys: BILIBILI_SETTING_KEYS,
        recipe_placeholders: BILIBILI_RECIPES,
        documentation_ref: "external_collection/modules/bilibili",
    },
    ExternalModuleDescriptor {
        module_id: NETEASE_MUSIC_MODULE_ID,
        module_version: 1,
        display_name: "网易云音乐",
        resource_kinds: NETEASE_KINDS,
        source_fields_version: 1,
        source_fields: NETEASE_FIELDS,
        settings_version: 1,
        setting_keys: NETEASE_SETTING_KEYS,
        recipe_placeholders: NETEASE_RECIPES,
        documentation_ref: "external_collection/modules/netease_music",
    },
    ExternalModuleDescriptor {
        module_id: GENERIC_WEB_MODULE_ID,
        module_version: 1,
        display_name: "通用网页",
        resource_kinds: GENERIC_WEB_KINDS,
        source_fields_version: 1,
        source_fields: GENERIC_WEB_FIELDS,
        settings_version: 1,
        setting_keys: GENERIC_WEB_SETTING_KEYS,
        recipe_placeholders: GENERIC_WEB_RECIPES,
        documentation_ref: "external_collection/modules/generic_web",
    },
];

const fn field(
    key: &'static str,
    display_name: &'static str,
    value_kind: ExternalSourceFieldKind,
) -> ExternalSourceFieldDefinition {
    ExternalSourceFieldDefinition {
        key,
        display_name,
        value_kind,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ExternalModuleRegistry {
    modules: &'static [ExternalModuleDescriptor],
}

impl ExternalModuleRegistry {
    #[must_use]
    pub const fn modules(self) -> &'static [ExternalModuleDescriptor] {
        self.modules
    }

    #[must_use]
    pub fn module(self, module_id: &str) -> Option<&'static ExternalModuleDescriptor> {
        self.modules
            .iter()
            .find(|module| module.module_id == module_id)
    }

    #[must_use]
    pub fn resource_kind(
        self,
        module_id: &str,
        resource_kind: &str,
    ) -> Option<&'static ExternalResourceKindDescriptor> {
        self.module(module_id).and_then(|module| {
            module
                .resource_kinds
                .iter()
                .find(|descriptor| descriptor.resource_kind == resource_kind)
        })
    }

    pub fn validate(self) -> Result<(), ExternalCollectionError> {
        let mut module_ids = BTreeSet::new();
        for module in self.modules {
            if !valid_machine_id(module.module_id)
                || module.module_version == 0
                || module.source_fields_version == 0
                || module.settings_version == 0
                || module.display_name.is_empty()
                || module.documentation_ref.is_empty()
                || !module_ids.insert(module.module_id)
            {
                return Err(invalid_registry());
            }
            validate_module(module)?;
        }
        Ok(())
    }
}

#[must_use]
pub const fn builtin_external_module_registry() -> ExternalModuleRegistry {
    ExternalModuleRegistry {
        modules: BUILTIN_MODULES,
    }
}

fn validate_module(module: &ExternalModuleDescriptor) -> Result<(), ExternalCollectionError> {
    let mut kinds = BTreeSet::new();
    for descriptor in module.resource_kinds {
        if !valid_machine_id(descriptor.resource_kind)
            || !kinds.insert(descriptor.resource_kind)
            || (descriptor.role == ExternalEntryRole::Collection
                && descriptor.usage_pipeline.is_some())
            || (descriptor.role == ExternalEntryRole::Item && descriptor.usage_pipeline.is_none())
        {
            return Err(invalid_registry());
        }
        validate_connection_plan(descriptor.connection_plan)?;
    }

    let mut fields = BTreeSet::new();
    for field in module.source_fields {
        if !valid_machine_id(field.key)
            || super::forbidden_dynamic_key(field.key)
            || field.display_name.is_empty()
            || !fields.insert(field.key)
        {
            return Err(invalid_registry());
        }
    }

    let mut setting_keys = BTreeSet::new();
    for setting_key in module.setting_keys {
        if !valid_machine_id(setting_key)
            || super::forbidden_dynamic_key(setting_key)
            || !setting_keys.insert(*setting_key)
        {
            return Err(invalid_registry());
        }
    }

    let mut recipes = BTreeSet::new();
    for recipe in module.recipe_placeholders {
        if !valid_recipe_id(recipe.recipe_id)
            || recipe.documentation_ref.is_empty()
            || !kinds.contains(recipe.applies_to_resource_kind)
            || !recipes.insert(recipe.recipe_id)
        {
            return Err(invalid_registry());
        }
    }
    Ok(())
}

fn valid_machine_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_recipe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'.'
        })
}

fn invalid_registry() -> ExternalCollectionError {
    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_three_fixed_modules_with_valid_descriptors() {
        let registry = builtin_external_module_registry();
        assert_eq!(registry.modules().len(), 3);
        assert!(registry.validate().is_ok());
        assert!(registry.module(BILIBILI_MODULE_ID).is_some());
        assert!(registry.module(NETEASE_MUSIC_MODULE_ID).is_some());
        assert!(registry.module(GENERIC_WEB_MODULE_ID).is_some());
    }

    #[test]
    fn every_leaf_has_one_pipeline_and_collections_have_none() {
        let registry = builtin_external_module_registry();
        for module in registry.modules() {
            for descriptor in module.resource_kinds {
                match descriptor.role {
                    ExternalEntryRole::Collection => {
                        assert_eq!(descriptor.usage_pipeline, None);
                    }
                    ExternalEntryRole::Item => {
                        assert!(descriptor.usage_pipeline.is_some());
                    }
                }
            }
        }
        assert_eq!(
            registry
                .resource_kind(BILIBILI_MODULE_ID, "video")
                .and_then(|value| value.usage_pipeline),
            Some(ExternalUsagePipeline::Video)
        );
        assert_eq!(
            registry
                .resource_kind(BILIBILI_MODULE_ID, "article")
                .and_then(|value| value.usage_pipeline),
            Some(ExternalUsagePipeline::Web)
        );
        assert_eq!(
            registry
                .resource_kind(NETEASE_MUSIC_MODULE_ID, "song")
                .and_then(|value| value.usage_pipeline),
            Some(ExternalUsagePipeline::Audio)
        );
    }
}
