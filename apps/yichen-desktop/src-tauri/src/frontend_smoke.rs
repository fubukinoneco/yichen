use std::path::Path;

const FRONTEND_SMOKE_CHALLENGE: &str = "frontend-smoke-challenge";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontendSmokeStage {
    DataRootReady,
    ComponentsReady,
    ResourcesReady,
    CapabilitiesReady,
    XingshiReady,
    BeichenReady,
    BuilderReady,
    NativeSetup,
    NativeWindowShown,
    PageLoaded,
    Invoked,
    Ready,
}

impl FrontendSmokeStage {
    const fn marker_name(self) -> &'static str {
        match self {
            Self::DataRootReady => "frontend-smoke-data-root-ready",
            Self::ComponentsReady => "frontend-smoke-components-ready",
            Self::ResourcesReady => "frontend-smoke-resources-ready",
            Self::CapabilitiesReady => "frontend-smoke-capabilities-ready",
            Self::XingshiReady => "frontend-smoke-xingshi-ready",
            Self::BeichenReady => "frontend-smoke-beichen-ready",
            Self::BuilderReady => "frontend-smoke-builder-ready",
            Self::NativeSetup => "frontend-smoke-native-setup",
            Self::NativeWindowShown => "frontend-smoke-native-window-shown",
            Self::PageLoaded => "frontend-smoke-page-loaded",
            Self::Invoked => "frontend-smoke-invoked",
            Self::Ready => "frontend-smoke-ready",
        }
    }
}

pub fn mark_frontend_smoke_stage(stage: FrontendSmokeStage) {
    let Some(data_root) = std::env::var_os("YICHEN_DATA_ROOT") else {
        return;
    };
    mark_stage_at(&Path::new(&data_root).join("system"), stage);
}

fn mark_stage_at(system_root: &Path, stage: FrontendSmokeStage) {
    let Ok(token) = std::fs::read_to_string(system_root.join(FRONTEND_SMOKE_CHALLENGE)) else {
        return;
    };
    let token = token.trim();
    if !valid_frontend_smoke_token(token) {
        return;
    }
    let _ = std::fs::write(system_root.join(stage.marker_name()), token);
}

fn valid_frontend_smoke_token(token: &str) -> bool {
    token.len() == 32 && token.bytes().all(|value| value.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        FRONTEND_SMOKE_CHALLENGE, FrontendSmokeStage, mark_stage_at, valid_frontend_smoke_token,
    };

    static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn frontend_smoke_token_is_fixed_width_hex_without_path_material() {
        assert!(valid_frontend_smoke_token(
            "0123456789abcdef0123456789abcdef"
        ));
        assert!(!valid_frontend_smoke_token("short"));
        assert!(!valid_frontend_smoke_token(
            "../../../../0123456789abcdef012345"
        ));
    }

    #[test]
    fn marker_uses_only_a_valid_challenge_and_fixed_stage_names() {
        let root = test_directory();
        std::fs::create_dir_all(&root).expect("create smoke test root");
        std::fs::write(
            root.join(FRONTEND_SMOKE_CHALLENGE),
            "0123456789abcdef0123456789abcdef\n",
        )
        .expect("write challenge");

        for stage in [
            FrontendSmokeStage::DataRootReady,
            FrontendSmokeStage::ComponentsReady,
            FrontendSmokeStage::ResourcesReady,
            FrontendSmokeStage::CapabilitiesReady,
            FrontendSmokeStage::XingshiReady,
            FrontendSmokeStage::BeichenReady,
            FrontendSmokeStage::BuilderReady,
            FrontendSmokeStage::NativeSetup,
            FrontendSmokeStage::NativeWindowShown,
            FrontendSmokeStage::PageLoaded,
            FrontendSmokeStage::Invoked,
            FrontendSmokeStage::Ready,
        ] {
            mark_stage_at(&root, stage);
        }

        for marker in [
            "frontend-smoke-data-root-ready",
            "frontend-smoke-components-ready",
            "frontend-smoke-resources-ready",
            "frontend-smoke-capabilities-ready",
            "frontend-smoke-xingshi-ready",
            "frontend-smoke-beichen-ready",
            "frontend-smoke-builder-ready",
            "frontend-smoke-native-setup",
            "frontend-smoke-native-window-shown",
            "frontend-smoke-page-loaded",
            "frontend-smoke-invoked",
            "frontend-smoke-ready",
        ] {
            assert_eq!(
                std::fs::read_to_string(root.join(marker)).expect("read smoke marker"),
                "0123456789abcdef0123456789abcdef"
            );
        }
        std::fs::remove_dir_all(root).expect("remove smoke test root");
    }

    #[test]
    fn invalid_challenge_never_creates_a_marker() {
        let root = test_directory();
        std::fs::create_dir_all(&root).expect("create smoke test root");
        std::fs::write(root.join(FRONTEND_SMOKE_CHALLENGE), "../not-a-token")
            .expect("write challenge");

        mark_stage_at(&root, FrontendSmokeStage::Ready);

        assert!(!root.join("frontend-smoke-ready").exists());
        std::fs::remove_dir_all(root).expect("remove smoke test root");
    }

    fn test_directory() -> std::path::PathBuf {
        let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "yichen-frontend-smoke-{}-{sequence}",
            std::process::id()
        ))
    }
}
