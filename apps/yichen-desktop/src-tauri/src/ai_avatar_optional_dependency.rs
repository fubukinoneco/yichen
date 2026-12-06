use super::*;
use yichen_maintenance::optional_avatar_model as source;

fn status_at(directory: &Path) -> Result<&'static str, String> {
    let path = directory.join(source::PACKAGE);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok("missing"),
        Err(_) => Err("ai_avatar.model_library_unavailable".into()),
        Ok(_) => {
            let verified = verify_managed_directory(directory, &path).is_ok() && source::verify_installed(&path).is_ok()
                && inventory_package_counted(&path, &mut 0)
                    .and_then(|i| validate_live2d_package(&i, source::PACKAGE)).is_ok();
            Ok(if verified { "installed" } else { "conflict" })
        }
    }
}

pub(crate) fn status(app: &AppHandle) -> Result<&'static str, String> {
    let root = managed_library_root(app)?;
    status_at(&managed_model_directory_target(&root, AiAvatarManagedModelMode::Live2d)?)
}

pub(crate) fn install(app: &AppHandle, authorize: impl Fn() -> Result<(), String>) -> Result<&'static str, String> {
    authorize()?;
    let root = managed_library_root(app)?;
    let mode = AiAvatarManagedModelMode::Live2d;
    let directory = managed_model_directory_target(&root, mode)?;
    match status_at(&directory)? {
        "installed" => return Ok("installed"),
        "missing" => (),
        _ => return Err("maintenance.models.optional_destination_conflict".into()),
    }
    // Stage outside all scannable model modes, on the same filesystem as the final package.
    let stage = source::download_to_stage(&root)?;
    let inventory = inventory_package_counted(stage.path(), &mut 0)?;
    validate_live2d_package(&inventory, source::PACKAGE)?;
    authorize()?;
    if directory != managed_model_directory_target(&managed_library_root(app)?, mode)?
        || status_at(&directory)? != "missing" { return Err("maintenance.models.optional_destination_conflict".into()); }
    fs::rename(stage.path(), directory.join(source::PACKAGE)).map_err(|_| "maintenance.models.optional_publish_failed")?;
    invalidate_runtime_validation_cache(&root, mode);
    Ok("installed")
}
