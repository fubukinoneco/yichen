//! Explicit same-build repair. The signed/embedded archive is never executed.
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, IsTerminal, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use yichen_webview_native::{NamedInstallationInstance, NamedInstallationInstanceAcquire};

use crate::activation::{self, ActiveRelease};
use crate::managed::{ManagedContext, archive::VerifiedProgramArchive};
use crate::manifest::{PortableRelease, ReleaseFile, lower_hex};
use crate::{MaintenanceResult, builtin_model_download, builtin_models, installation_digest, tree};

mod files;
#[cfg(test)]
mod tests;

const EXACT_RELEASE_REQUIRED: &str = "maintenance.repair.exact_installed_release_required";
const INDEPENDENT_REQUIRED: &str = "maintenance.repair.independent_helper_required";

#[derive(Clone, Copy)]
enum RepairScope { Framework, BuiltinModels }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepairPromptKind { RecoverPrevious, Framework, CheckBuiltinModels, RestoreBuiltinModel, ApplyBuiltinModels }

pub(crate) struct RepairPrompt<'a> {
    pub(crate) kind: RepairPromptKind,
    pub(crate) detail: &'a str,
}

pub fn recognizes(args: &[OsString]) -> bool {
    args.first().is_some_and(|arg| arg == "repair-online" || arg == "repair-installer")
}

pub fn run_cli(args: &[OsString]) -> i32 {
    let installer = args.first().is_some_and(|arg| arg == "repair-installer");
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let result = if interactive {
        execute(args)
    } else {
        Err("maintenance.repair.interactive_console_required".into())
    };
    let code = match result {
        Ok(true) => 0,
        Ok(false) => {
            println!("\u{5df2}\u{53d6}\u{6d88}\u{ff0c}\u{672a}\u{66f4}\u{6539}\u{7a0b}\u{5e8f}\u{6587}\u{4ef6}\u{3002} / Cancelled. No program files were changed.");
            3
        }
        Err(error) => {
            eprintln!("\u{4fee}\u{590d}\u{672a}\u{5b8c}\u{6210}\u{ff0c}\u{8bf7}\u{4fdd}\u{7559}\u{9519}\u{8bef}\u{7801}\u{3002} / Repair did not complete. Keep the error code.");
            eprintln!("{error}");
            2
        }
    };
    if installer && interactive {
        println!("\u{6309}\u{56de}\u{8f66}\u{5173}\u{95ed}\u{6b64}\u{7a97}\u{53e3}\u{3002} / Press Enter to close this window.");
        let _ = io::stdin().read_line(&mut String::new());
    }
    code
}

fn execute(args: &[OsString]) -> MaintenanceResult<bool> {
    let mut source = match args {
        [command, root] if command == "repair-online" => {
            let scope = Scope::open(Path::new(root))?;
            scope.require_independent(&current_executable()?)?;
            let context = ManagedContext::open(&scope.installation)
                .map_err(|error| format!("maintenance.repair.use_same_build_installer:{error}"))?;
            if scope.resource != context.resource_root || scope.data != context.data_root {
                return Err(EXACT_RELEASE_REQUIRED.into());
            }
            return crate::updates::github::run_online_repair(&context, None, |prompt| confirm(prompt.detail));
        }
        [command, staging_flag, staging, assets_flag, assets, digest_flag, digest, target_flag, target]
            if command == "repair-installer"
                && staging_flag == "--staging-root" && assets_flag == "--asset-root"
                && digest_flag == "--descriptor-sha256" && target_flag == "--target-root" =>
        {
            let scope = Scope::open(Path::new(target))?;
            let staging = tree::canonical_root(Path::new(staging))?;
            let executable = current_executable()?;
            scope.require_independent(&executable)?;
            if executable.parent().map(tree::canonical_root).transpose()?.as_ref() != Some(&staging)
                || scope.overlaps(&staging)? {
                return Err(INDEPENDENT_REQUIRED.into());
            }
            let digest = digest.to_str().filter(|value| lower_hex(value, 64))
                .ok_or("maintenance.repair.arguments_invalid")?;
            println!("\u{6b63}\u{5728}\u{9a8c}\u{8bc1}\u{5b89}\u{88c5}\u{5305}\u{5185}\u{7684}\u{5b8c}\u{6574}\u{7a0b}\u{5e8f}\u{5f52}\u{6863}\u{3002} / Verifying the complete program archive from Setup.");
            let archive = crate::installer_program::open_installer_archive(&staging, Path::new(assets), digest)?;
            (scope, archive)
        }
        _ => return Err("maintenance.repair.arguments_invalid".into()),
    };
    let (scope, archive) = (&source.0, &mut source.1);
    run_with_archive(scope, archive, |prompt| confirm(prompt.detail))
}

fn current_executable() -> MaintenanceResult<PathBuf> {
    std::env::current_exe().map_err(|_| INDEPENDENT_REQUIRED.into())
}

#[derive(Debug, PartialEq, Eq)]
struct Scope {
    installation: PathBuf,
    resource: PathBuf,
    data: PathBuf,
    active: Option<(ActiveRelease, Vec<u8>)>,
}

impl Scope {
    fn open(installation: &Path) -> MaintenanceResult<Self> {
        crate::install::local_windows_absolute_path(installation)?;
        let installation = tree::canonical_root(installation)?;
        let active = activation::read_active_record(&installation, None)?;
        let (resource, data) = if let Some((selected, _)) = active.as_ref() {
            let next = installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json");
            if exists(&next)? { return Err("maintenance.repair.activation_unresolved".into()); }
            (activation::resource_for(&installation, Some(selected))?, selected.data_root.clone())
        } else {
            // An unpersisted override is not an authority for selecting Data.
            if std::env::var_os("YICHEN_DATA_ROOT").is_some() {
                return Err("installer.external_data_locator_required".into());
            }
            activation::reject_unowned_slots(&installation)?;
            (installation.clone(), installation.join("data"))
        };
        crate::install::local_windows_absolute_path(&data)?;
        if exists(&data)? && tree::canonical_root(&data)? != data {
            return Err("maintenance.repair.data_scope_invalid".into());
        }
        Ok(Self { installation, resource, data, active })
    }

    fn overlaps(&self, path: &Path) -> MaintenanceResult<bool> {
        Ok(tree::overlaps(path, &self.installation)?
            || (exists(&self.data)? && tree::overlaps(path, &self.data)?))
    }

    fn require_independent(&self, executable: &Path) -> MaintenanceResult<()> {
        tree::canonical_root(executable.parent().ok_or(INDEPENDENT_REQUIRED)?)?;
        tree::safe_file(executable)?;
        if self.overlaps(executable)? {
            return Err(INDEPENDENT_REQUIRED.into());
        }
        Ok(())
    }

    fn prove_release(&self, release: &PortableRelease) -> MaintenanceResult<()> {
        let slot = self.active.as_ref().filter(|(selected, _)| selected.active_build_id.is_some());
        if let Some((selected, _)) = slot {
            // A selected slot can lose its manifest. Its existing, validated
            // selector still binds the source build, startup protocol and Data.
            activation::verify_selected_release(selected, release)?;
            if let Ok(current) = PortableRelease::read(&self.resource) {
                if !current.same_manifest(release) && current.validate_previous_package().is_ok()
                    && (current.build_id != release.build_id || current.version != release.version)
                {
                    return Err(EXACT_RELEASE_REQUIRED.into());
                }
            }
        } else {
            // A flat install has no independent binding for a missing or
            // corrupted manifest. Do not infer its build from the installer.
            let current = PortableRelease::read(&self.resource)
                .map_err(|error| format!("{EXACT_RELEASE_REQUIRED}:{error}"))?;
            if !current.same_manifest(release)
                || current.build_id != release.build_id || current.version != release.version {
                return Err(EXACT_RELEASE_REQUIRED.into());
            }
            if let Some((selected, _)) = &self.active {
                activation::verify_selected_release(selected, release)?;
            }
        }
        Ok(())
    }
}

fn marker_name(installation: &Path, scope: RepairScope) -> String {
    let prefix = match scope { RepairScope::Framework => ".yc-repair", RepairScope::BuiltinModels => ".yc-model-repair" };
    format!("{prefix}-{}", &installation_digest(installation)[..16])
}

/// Checks only this canonical installation's sibling control path. Unknown
/// material is not interpreted as a valid journal or removed by startup.
pub(crate) fn require_resolved(installation: &Path) -> MaintenanceResult<()> {
    let parent = installation.parent().ok_or("maintenance.repair.target_invalid")?;
    if exists(&parent.join(marker_name(installation, RepairScope::Framework)))? {
        return Err("maintenance.repair.pending_use_same_build_repair".into());
    }
    Ok(())
}

pub(crate) fn require_models_resolved(installation: &Path) -> MaintenanceResult<()> {
    let parent = installation.parent().ok_or("maintenance.repair.target_invalid")?;
    if exists(&parent.join(marker_name(installation, RepairScope::BuiltinModels)))? {
        return Err("maintenance.repair.pending_model_repair_use_same_build_repair".into());
    }
    Ok(())
}

fn exists(path: &Path) -> MaintenanceResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("maintenance.repair.path_unavailable:{error}")),
    }
}

struct ColdRepair {
    _installation: NamedInstallationInstance,
    _data: Option<yichen_file_native::NativeDirectory>,
    _existing_writer_lock: Option<File>,
}

impl ColdRepair {
    fn acquire(scope: &Scope) -> MaintenanceResult<Self> {
        let digest = installation_digest(&scope.installation);
        let NamedInstallationInstanceAcquire::Primary(installation) = NamedInstallationInstance::acquire(
            &format!("Global\\YiChen.Program.v1.{digest}"),
            &format!("Global\\YiChen.Activate.v1.{digest}"),
            false,
        ).map_err(|_| "maintenance.installation_guard_unavailable")? else {
            return Err("maintenance.repair.close_yichen_first".into());
        };
        let data = &scope.data;
        let data_directory = if exists(data)? {
            Some(yichen_file_native::NativeDirectory::open_trusted(data)
                .map_err(|error| format!("maintenance.repair.data_scope_invalid:{error}"))?)
        } else { None };
        let writer = if exists(&data.join("system"))? {
            tree::canonical_root(&data.join("system"))?;
            let lock = data.join(tree::WRITER_LOCK);
            if exists(&lock)? {
                tree::safe_file(&lock)?;
                let file = OpenOptions::new().read(true).share_mode(0).custom_flags(0x0020_0000)
                    .open(&lock).map_err(tree::open_error)?;
                let info = winapi_util::file::information(&file)
                    .map_err(|_| "maintenance.repair.writer_lease_invalid")?;
                if info.number_of_links() != 1 || file.metadata()
                    .map_err(|_| "maintenance.repair.writer_lease_invalid")?.file_attributes() & 0x400 != 0 {
                    return Err("maintenance.repair.writer_lease_invalid".into());
                }
                Some(file)
            } else { None }
        } else { None };
        if exists(&data.join("system/maintenance-pending.next.json"))? {
            return Err("maintenance.previous_update_unresolved".into());
        }
        activation::require_no_pending(data)?;
        let pg = data.join("postgres/cluster");
        if exists(&data.join("postgres"))? {
            tree::canonical_root(&data.join("postgres"))?;
            if exists(&pg)? {
                tree::canonical_root(&pg)?;
                if exists(&pg.join("postmaster.pid"))? {
                    return Err("maintenance.postgres_not_cold".into());
                }
            }
        }
        if *scope != Scope::open(&scope.installation)? {
            return Err("maintenance.repair.selection_changed".into());
        }
        if scope.resource != scope.installation {
            // The base launcher can be in use even while no active-slot DLL is.
            let path = scope.installation.join("yichen.exe");
            if exists(&path)? { prove_executable_released(&path)?; }
        }
        Ok(Self { _installation: installation, _data: data_directory, _existing_writer_lock: writer })
    }
}

fn prove_executable_released(path: &Path) -> MaintenanceResult<()> {
    tree::safe_file(path)?;
    OpenOptions::new().read(true).write(true).share_mode(0).custom_flags(0x0020_0000)
        .open(path).map(drop).map_err(tree::open_error)
}

fn confirmation_accepted(answer: &str) -> bool { answer.trim() == "YES" }

fn confirm(prompt: &str) -> MaintenanceResult<bool> {
    println!("{prompt}");
    println!("\u{4ec5}\u{63a5}\u{53d7}\u{5927}\u{5199} YES\u{ff0c}\u{56de}\u{8f66}\u{6216}\u{5176}\u{4ed6}\u{8f93}\u{5165}\u{53d6}\u{6d88}\u{3002} / Only uppercase YES confirms. Enter or any other answer cancels.");
    io::stdout().flush().map_err(|_| "maintenance.repair.confirmation_unavailable")?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).map_err(|_| "maintenance.repair.confirmation_unavailable")?;
    Ok(confirmation_accepted(&answer))
}

fn run_with_archive(
    scope: &Scope,
    archive: &mut VerifiedProgramArchive,
    ask: impl FnMut(RepairPrompt<'_>) -> MaintenanceResult<bool>,
) -> MaintenanceResult<bool> {
    let release = archive.release().clone();
    let manifest_size = archive.manifest_bytes().len() as u64;
    let models = archive.repairable_model_files().to_vec();
    run_with_source(scope, &release, manifest_size, Duration::ZERO, ask, ModelMaterial::Installer(&models),
        |path, write| archive.write_selected_member(path, write))
}

pub(crate) type WriteChunk<'a> = dyn FnMut(&[u8]) -> MaintenanceResult<()> + 'a;

pub(crate) fn run_signed_delta(context: &ManagedContext, release: &PortableRelease, manifest_size: u64,
    wait: Duration, ask: impl FnMut(RepairPrompt<'_>) -> MaintenanceResult<bool>,
    write: impl FnMut(&str, &mut WriteChunk<'_>) -> MaintenanceResult<()>)
    -> MaintenanceResult<bool> {
    let scope = Scope::open(&context.installation_root)?;
    scope.require_independent(&current_executable()?)?;
    if scope.resource != context.resource_root || scope.data != context.data_root {
        return Err(EXACT_RELEASE_REQUIRED.into());
    }
    run_with_source(&scope, release, manifest_size, wait, ask, ModelMaterial::SignedDelta, write)
}

#[derive(Clone, Copy)]
enum ModelMaterial<'a> { Installer(&'a [ReleaseFile]), SignedDelta }

fn run_with_source(scope: &Scope, release: &PortableRelease, manifest_size: u64, wait: Duration,
    mut ask: impl FnMut(RepairPrompt<'_>) -> MaintenanceResult<bool>, model_material: ModelMaterial<'_>,
    mut write: impl FnMut(&str, &mut WriteChunk<'_>) -> MaintenanceResult<()>) -> MaintenanceResult<bool> {
    println!("\u{8bf7}\u{5148}\u{6b63}\u{5e38}\u{9000}\u{51fa}\u{6613}\u{8fb0}\u{3002}\u{4e0d}\u{4f1a}\u{5f3a}\u{5236}\u{5173}\u{95ed}\u{6216}\u{542f}\u{52a8}\u{7a0b}\u{5e8f}\u{3002} / Close YiChen normally before repair. This will not terminate or launch it.");
    let deadline = Instant::now() + wait;
    let _cold = loop {
        match ColdRepair::acquire(scope) {
            Ok(lease) => break lease,
            Err(code) if matches!(code.as_str(), "maintenance.repair.close_yichen_first" | "maintenance.file_in_use"
                | "maintenance.postgres_not_cold") && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(code) => return Err(code),
        }
    };
    scope.prove_release(release)?;
    let build = release.build_id.as_deref().ok_or(EXACT_RELEASE_REQUIRED)?;
    println!("\u{7a0b}\u{5e8f}\u{76ee}\u{5f55} / Program directory: {:?}\n\u{7248}\u{672c} / Version: {}\n\u{6784}\u{5efa} / Build: {build}",
        scope.resource, release.version);
    let mut expected = files::expected_files(release, manifest_size)?;
    let mut target = files::Target::open(scope)?;
    let reconciled = if let Some(work) = files::Work::open_pending(scope, RepairScope::Framework)? {
        // Legacy journals can include legacy model members. Reconciliation is
        // explicitly authorized and does not acquire new package bytes.
        let plan = work.read_plan(scope, release, &target, &expected)?;
        if !ask(RepairPrompt { kind: RepairPromptKind::RecoverPrevious,
            detail: "\u{68c0}\u{6d4b}\u{5230}\u{4e0a}\u{6b21}\u{4fee}\u{590d}\u{4e2d}\u{65ad}\u{ff0c}\u{662f}\u{5426}\u{6062}\u{590d}\u{8be5}\u{4fee}\u{590d}\u{7684}\u{72b6}\u{6001}\u{ff1f} / A previous repair was interrupted. Recover its state?" })? {
            return Ok(false);
        }
        work.recover(&plan, &mut target, &expected)?;
        println!("\u{5df2}\u{5904}\u{7406}\u{4e0a}\u{6b21}\u{4fee}\u{590d}\u{7684}\u{72b6}\u{6001}\u{3002} / The previous repair state was reconciled.");
        true
    } else { false };
    expected.retain(|path, _| !builtin_models::stock_path(path));
    println!("\u{6b63}\u{5728}\u{5b8c}\u{6574}\u{6bd4}\u{5bf9}\u{7a0b}\u{5e8f}\u{6587}\u{4ef6}\u{7684} SHA-256\u{3002} / Deep-checking program files against the verified SHA-256 inventory.");
    let changes = target.scan(&expected)?;
    if changes.is_empty() {
        println!("\u{6846}\u{67b6}\u{6587}\u{4ef6}\u{5df2}\u{901a}\u{8fc7}\u{6821}\u{9a8c}\u{3002} / Framework files verified; no repair needed.");
    } else {
        let missing = changes.iter().filter(|change| change.original.is_none()).count();
        let different = changes.len() - missing;
        let mut detail = format!("\u{6846}\u{67b6}\u{6587}\u{4ef6}\u{7f3a}\u{5931}\u{ff1a}{missing}\u{ff1b}\u{4e0e}\u{5b98}\u{65b9}\u{6784}\u{5efa}\u{4e0d}\u{540c}\u{ff1a}{different}\u{3002}\n\n\u{4ec5}\u{6062}\u{590d}\u{6e05}\u{5355}\u{5185}\u{7684}\u{6846}\u{67b6}\u{6587}\u{4ef6}\u{ff0c}\u{53ef}\u{80fd}\u{8986}\u{76d6}\u{624b}\u{52a8}\u{4fee}\u{6539}\u{3002}\u{4e0d}\u{4f1a}\u{66f4}\u{6539}\u{901a}\u{8fc7}\u{6613}\u{8fb0}\u{6dfb}\u{52a0}\u{7684}\u{7ec4}\u{4ef6}\u{3001}\u{5de5}\u{5177}\u{3001}\u{4e2a}\u{4eba}\u{6570}\u{636e}\u{6216}\u{5185}\u{7f6e}\u{6a21}\u{578b}\u{3002}\n\nFramework: {missing} missing, {different} different. Only listed framework files are restored; manual edits may be overwritten. Components, tools and personal Data added through YiChen, and bundled models, are left unchanged.");
        for change in changes.iter().take(8) { detail.push_str(&format!("\n  {}", change.path.escape_debug())); }
        if changes.len() > 8 { detail.push_str(&format!("\n  ... ({} more)", changes.len() - 8)); }
        if !ask(RepairPrompt { kind: RepairPromptKind::Framework, detail: &detail })? {
            if reconciled { return Err("maintenance.repair.previous_state_reconciled_additional_repair_cancelled".into()); }
            return Ok(false);
        }
        let (work, plan) = files::Work::stage(scope, RepairScope::Framework, &target, release, &expected, changes, &mut write)?;
        work.apply_and_finish(&plan, &mut target, &expected)?;
        println!("\u{6846}\u{67b6}\u{6587}\u{4ef6}\u{5df2}\u{4fee}\u{590d}\u{5e76}\u{6821}\u{9a8c}\u{3002} / Framework files repaired and verified.");
    }
    run_model_check(scope, release, model_material, ask, write)
        .map_err(|error| format!("maintenance.repair.framework_complete_model_repair_failed:{error}"))?;
    Ok(true)
}

enum ModelBytes { BoundMember, Upstream(builtin_model_download::ModelSource) }

fn run_model_check(scope: &Scope, release: &PortableRelease, material: ModelMaterial<'_>,
    mut ask: impl FnMut(RepairPrompt<'_>) -> MaintenanceResult<bool>,
    mut write_bound: impl FnMut(&str, &mut WriteChunk<'_>) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    let legacy = !release.has_detached_builtin_models();
    let present = match material {
        ModelMaterial::Installer(rows) => !rows.is_empty(),
        ModelMaterial::SignedDelta => !legacy || release.program_files.iter().any(|row| builtin_models::stock_path(&row.path)),
    };
    if !present || !ask(RepairPrompt { kind: RepairPromptKind::CheckBuiltinModels, detail:
        "\u{6846}\u{67b6}\u{6821}\u{9a8c}\u{5df2}\u{5b8c}\u{6210}\u{3002}\u{8981}\u{53e6}\u{884c}\u{68c0}\u{67e5}\u{5185}\u{7f6e}\u{6a21}\u{578b}\u{5417}\u{ff1f}\u{4ec5}\u{68c0}\u{67e5}\u{ff0c}\u{4e0d}\u{4e0b}\u{8f7d}\u{6216}\u{66ff}\u{6362}\u{6587}\u{4ef6}\u{3002} / Framework verification is complete. Check bundled models separately? This check does not download or replace any model." })? {
        return Ok(());
    }

    crate::installer_upgrade::progress::stage("checking_builtin_models");
    let rows = match material {
        ModelMaterial::Installer(rows) => rows.to_vec(),
        ModelMaterial::SignedDelta if legacy => builtin_models::legacy_files(release),
        ModelMaterial::SignedDelta => builtin_models::read_catalog(release, &scope.resource)?,
    };
    let mut inventory = files::expected_rows(&rows)?;
    let mut transport_names = BTreeMap::new();
    let mut target = if legacy {
        files::Target::open(scope)?
    } else {
        // Only the installed paths change; the signed source names do not.
        for (transport, proof) in std::mem::take(&mut inventory) {
            let relative = builtin_models::stable_relative(&transport)
                .ok_or("maintenance.repair.unsafe_member")?;
            let installed = format!("{}/{relative}", yichen_runtime::BUILTIN_MODEL_DIRECTORY);
            transport_names.insert(installed.clone(), transport);
            if inventory.insert(installed, proof).is_some() {
                return Err("maintenance.repair.unsafe_member".into());
            }
        }
        files::Target::open_at(&scope.installation)?
    };
    if let Some(work) = files::Work::open_pending(scope, RepairScope::BuiltinModels)? {
        let plan = work.read_plan(scope, release, &target, &inventory)?;
        if !ask(RepairPrompt { kind: RepairPromptKind::RecoverPrevious, detail:
            "\u{4e0a}\u{6b21}\u{5185}\u{7f6e}\u{6a21}\u{578b}\u{4fee}\u{590d}\u{88ab}\u{4e2d}\u{65ad}\u{3002}\u{662f}\u{5426}\u{6062}\u{590d}\u{4e0a}\u{6b21}\u{7684}\u{6a21}\u{578b}\u{4fee}\u{590d}\u{72b6}\u{6001}\u{ff1f} / An optional model repair was interrupted. Reconcile only that previous model repair?" })? { return Ok(()); }
        work.recover(&plan, &mut target, &inventory)?;
    }
    let mut selected = Vec::new();
    let mut sources = BTreeMap::new();
    for change in target.scan(&inventory)? {
        let source = match material {
            ModelMaterial::Installer(_) => ModelBytes::BoundMember,
            ModelMaterial::SignedDelta if legacy => ModelBytes::BoundMember,
            ModelMaterial::SignedDelta => match builtin_model_download::source_for(
                &scope.resource, release, &transport_names[&change.path],
            )? {
                Some(source) => ModelBytes::Upstream(source),
                None => {
                    println!("maintenance.repair.builtin_model_requires_same_build_installer:{}", change.path);
                    continue;
                }
            },
        };
        let state = if change.original.is_some() { "\u{4e0e}\u{5b98}\u{65b9}\u{6587}\u{4ef6}\u{4e0d}\u{540c} / differs from stock" } else { "\u{7f3a}\u{5931} / missing" };
        let detail = format!("{}\n{state}\n\n\u{6062}\u{590d}\u{8be5}\u{6587}\u{4ef6}\u{4f1a}\u{8986}\u{76d6}\u{81ea}\u{5b9a}\u{4e49}\u{7248}\u{672c}\u{3002}\u{53ef}\u{4fdd}\u{7559}\u{73b0}\u{72b6}\u{3002}\nRestoring this file replaces any custom version. You can keep its current state.", change.path);
        if ask(RepairPrompt { kind: RepairPromptKind::RestoreBuiltinModel, detail: &detail })? {
            sources.insert(change.path.clone(), source);
            selected.push(change);
        }
    }
    if selected.is_empty() { return Ok(()); }
    let count = selected.len();
    let material_detail = match material {
        ModelMaterial::Installer(_) => "\u{53ea}\u{4ece}\u{540c}\u{4e00}\u{6784}\u{5efa}\u{7684}\u{79bb}\u{7ebf}\u{5b89}\u{88c5}\u{5305}\u{8bfb}\u{53d6}\u{3002}\nRead only from the matching offline installer.",
        ModelMaterial::SignedDelta if legacy => "\u{53ea}\u{4ece}\u{5f53}\u{524d}\u{6784}\u{5efa}\u{7684}\u{7b7e}\u{540d}\u{53d1}\u{5e03}\u{5305}\u{53d6}\u{5f97}\u{3002}\nFetch only from this build's signed release.",
        ModelMaterial::SignedDelta => "\u{53ea}\u{4ece}\u{6b64}\u{7b7e}\u{540d}\u{6784}\u{5efa}\u{9501}\u{5b9a}\u{7684}\u{6765}\u{6e90}\u{4e0b}\u{8f7d}\u{ff0c}\u{53ef}\u{80fd}\u{9700}\u{8981}\u{4e0b}\u{8f7d}\u{6574}\u{4e2a}\u{4e0a}\u{6e38}\u{538b}\u{7f29}\u{5305}\u{3002}\nFetch only from sources pinned by this signed build. This may download an upstream archive.",
    };
    let detail = format!("\u{786e}\u{8ba4}\u{6062}\u{590d}\u{6240}\u{9009}\u{7684} {count} \u{4e2a}\u{5185}\u{7f6e}\u{6a21}\u{578b}\u{6587}\u{4ef6}\u{ff1f}\u{5176}\u{4ed6}\u{6587}\u{4ef6}\u{4fdd}\u{6301}\u{539f}\u{6837}\u{3002}\nRestore the {count} selected bundled model files? Other files are left unchanged.\n\n{material_detail}");
    if !ask(RepairPrompt { kind: RepairPromptKind::ApplyBuiltinModels, detail: &detail })? { return Ok(()); }

    crate::installer_upgrade::progress::stage("restoring_builtin_models");
    let mut downloads = builtin_model_download::DownloadSession::default();
    let (work, plan) = files::Work::stage(scope, RepairScope::BuiltinModels, &target, release, &inventory, selected, |path, output| {
        match sources.get(path).ok_or("maintenance.repair.builtin_model_source_not_admitted")? {
            ModelBytes::BoundMember => write_bound(
                transport_names.get(path).map(String::as_str).unwrap_or(path), output,
            ),
            ModelBytes::Upstream(source) => source.fetch_in(&mut downloads, &mut ChunkAdapter(output)),
        }
    })?;
    work.apply_and_finish(&plan, &mut target, &inventory)?;
    println!("\u{6240}\u{9009}\u{5185}\u{7f6e}\u{6a21}\u{578b}\u{6587}\u{4ef6}\u{5df2}\u{6062}\u{590d}\u{5e76}\u{6821}\u{9a8c}\u{3002} / The selected bundled model files were restored and verified.");
    Ok(())
}

struct ChunkAdapter<'a, 'b>(&'a mut WriteChunk<'b>);

impl Write for ChunkAdapter<'_, '_> {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        (self.0)(chunk).map_err(io::Error::other)?;
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
