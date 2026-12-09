//! Copy one catalog set (a project and its required files) into the server
//! folder as a unit. If any copy fails, every file this job already wrote is
//! removed, and every replaced file is restored from a temporary backup.
//!
//! Downloads and JAR verification happen before this helper is called, so a
//! failed download never reaches the folder in the first place.

use std::fs;
use std::path::{Path, PathBuf};

use crate::files::InstallPlan;

struct Saved {
    target: PathBuf,
    backup: Option<PathBuf>,
}

/// Copies all `plans` in order. `copy` is the real copy step, kept as a
/// parameter so an offline test can fail one copy at a known point.
pub(crate) fn copy_with_rollback(
    plans: &[InstallPlan],
    backup_root: &Path,
    mut copy: impl FnMut(usize, &InstallPlan) -> Result<(), String>,
) -> Result<(), String> {
    let backup_dir = backup_root.join("rollback");
    fs::create_dir_all(&backup_dir)
        .map_err(|error| format!("Could not prepare the install rollback: {error}"))?;
    let mut saved: Vec<Saved> = Vec::with_capacity(plans.len());
    for (index, plan) in plans.iter().enumerate() {
        let target = plan.root.join(&plan.relative);
        if target.exists() {
            let backup = backup_dir.join(format!("{index}.jar"));
            if let Err(error) = fs::copy(&target, &backup) {
                return Err(fail(
                    plan,
                    &format!("could not back up the existing file: {error}"),
                    &rollback(&saved),
                ));
            }
            saved.push(Saved {
                target,
                backup: Some(backup),
            });
        } else {
            saved.push(Saved {
                target,
                backup: None,
            });
        }
        if let Err(error) = copy(index, plan) {
            let rollback_errors = rollback(&saved);
            return Err(fail(plan, &error, &rollback_errors));
        }
    }
    Ok(())
}

fn fail(plan: &InstallPlan, error: &str, rollback_errors: &[String]) -> String {
    let mut message = format!("Could not install {}: {error}", plan.relative.display());
    if rollback_errors.is_empty() {
        message.push_str(" Nothing from this install was kept.");
    } else {
        message.push_str(&format!(
            " Rollback also failed: {}.",
            rollback_errors.join("; ")
        ));
    }
    message
}

/// Puts every target back the way it was. A new file is removed; a replaced
/// file is restored from its backup. Errors are collected so one locked file
/// does not hide another.
fn rollback(saved: &[Saved]) -> Vec<String> {
    let mut errors = Vec::new();
    for entry in saved.iter().rev() {
        match &entry.backup {
            Some(backup) => {
                if let Err(error) = fs::copy(backup, &entry.target) {
                    errors.push(format!("{}: {error}", entry.target.display()));
                }
            }
            None => {
                if let Err(error) = fs::remove_file(&entry.target) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        errors.push(format!("{}: {error}", entry.target.display()));
                    }
                }
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::InstallDestination;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "crafthost-copy-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(dir.join("server/plugins")).unwrap();
        fs::create_dir_all(dir.join("sources")).unwrap();
        fs::create_dir_all(dir.join("backup")).unwrap();
        dir
    }

    fn plan(root: &Path, source: &Path, overwrite: bool) -> InstallPlan {
        fs::write(source, b"new bytes").unwrap();
        crate::files::plan_install(root, source, InstallDestination::Plugins, overwrite).unwrap()
    }

    #[test]
    fn a_failed_copy_removes_new_files_and_restores_replaced_ones() {
        let dir = scratch("rollback");
        let root = dir.join("server");
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::write(root.join("plugins/Existing.jar"), b"old bytes").unwrap();
        let new_plan = plan(&root, &dir.join("sources/New.jar"), false);
        let existing_plan = plan(&root, &dir.join("sources/Existing.jar"), true);

        let error = copy_with_rollback(
            &[new_plan, existing_plan],
            &dir.join("backup"),
            |index, plan| {
                if index == 1 {
                    // Simulate a copy that starts writing and then fails. The
                    // helper must put the old bytes back, not leave a mix.
                    fs::write(plan.root.join(&plan.relative), b"partial bytes").unwrap();
                    return Err("the disk is full".to_string());
                }
                fs::write(plan.root.join(&plan.relative), b"new bytes")
                    .map_err(|error| error.to_string())
            },
        )
        .unwrap_err();

        assert!(
            error.contains("Nothing from this install was kept"),
            "{error}"
        );
        assert!(
            !root.join("plugins/New.jar").exists(),
            "a copied file must be removed when a later file fails"
        );
        assert_eq!(
            fs::read(root.join("plugins/Existing.jar")).unwrap(),
            b"old bytes",
            "a replaced file must get its old bytes back"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_successful_set_keeps_every_file() {
        let dir = scratch("success");
        let root = dir.join("server");
        let new_plan = plan(&root, &dir.join("sources/New.jar"), false);
        let other_plan = plan(&root, &dir.join("sources/Other.jar"), false);

        copy_with_rollback(&[new_plan, other_plan], &dir.join("backup"), |_, plan| {
            fs::write(plan.root.join(&plan.relative), b"installed")
                .map_err(|error| error.to_string())
        })
        .unwrap();

        assert_eq!(
            fs::read(root.join("plugins/New.jar")).unwrap(),
            b"installed"
        );
        assert_eq!(
            fs::read(root.join("plugins/Other.jar")).unwrap(),
            b"installed"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
