use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use yichen_contracts::{
    LlmWorkbenchToolPackageRef, RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST,
    RESOURCE_STAGE1_TOOL_PACKAGE_ID, RESOURCE_STAGE1_TOOL_PACKAGE_VERSION,
    RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST, RESOURCE_STAGE2_TOOL_PACKAGE_ID,
    RESOURCE_STAGE2_TOOL_PACKAGE_VERSION, RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST,
    RESOURCE_STAGE3_TOOL_PACKAGE_ID, RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
};
use yichen_llm_toolbox::FileToolPackageResolver;

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let Some(root) = arguments.next().map(PathBuf::from) else {
        eprintln!("usage: verify_resource_index_tool_packages <tool-package-root>");
        return ExitCode::from(2);
    };
    if arguments.next().is_some() {
        eprintln!("exactly one tool-package root is required");
        return ExitCode::from(2);
    }

    let refs = [
        LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE1_TOOL_PACKAGE_VERSION,
            package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST.to_owned(),
        },
        LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE2_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
            package_digest: RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST.to_owned(),
        },
        LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
            package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
        },
    ];
    let result = FileToolPackageResolver::new(root)
        .and_then(|resolver| resolver.resolve_tool_packages(&refs));
    match result {
        Ok(manifests) if manifests.len() == refs.len() => {
            println!(
                "Validated candidate resource tool packages: {}",
                manifests
                    .iter()
                    .map(|manifest| manifest.package_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("candidate resource tool-package set is incomplete");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("candidate resource tool-package validation failed: {error}");
            ExitCode::FAILURE
        }
    }
}
