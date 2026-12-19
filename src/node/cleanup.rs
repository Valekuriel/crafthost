//! Node-side deletion of a server folder.
//!
//! The node validates the target against its own data folder before removing
//! anything. Roots, symlinks, the data folder itself and paths outside it are
//! refused, so a remote request cannot delete unrelated files.

use std::fs;
use std::path::{Component, Path, PathBuf};

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Removes one server folder inside `data_root`. A missing folder is already
/// deleted. Returns an error without touching anything when the target is not
/// a safe child of the node data folder.
pub fn delete_server_folder(data_root: &Path, server_dir: &Path) -> Result<(), String> {
    if data_root.as_os_str().is_empty() {
        return Err("the node has no data folder configured, so nothing was deleted".to_string());
    }
    if server_dir.as_os_str().is_empty() {
        return Err("the server has no folder configured, so nothing was deleted".to_string());
    }
    if server_dir
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(format!(
            "refusing to delete {} because the path contains relative parts",
            server_dir.display()
        ));
    }
    if server_dir.parent().is_none() {
        return Err(format!(
            "refusing to delete the filesystem root {}",
            server_dir.display()
        ));
    }
    let root = canonical(data_root);
    if !root.is_dir() {
        return Err(format!(
            "the node data folder {} is not a folder",
            data_root.display()
        ));
    }
    let target = if server_dir.exists() {
        let metadata = fs::symlink_metadata(server_dir).map_err(|error| {
            format!(
                "could not inspect the server folder {}: {error}",
                server_dir.display()
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "refusing to follow the link at {} while deleting the server folder",
                server_dir.display()
            ));
        }
        if !metadata.is_dir() {
            return Err(format!(
                "{} is not a folder, so it was not deleted",
                server_dir.display()
            ));
        }
        fs::canonicalize(server_dir).map_err(|error| {
            format!(
                "could not resolve the server folder {}: {error}",
                server_dir.display()
            )
        })?
    } else {
        let parent = server_dir.parent().unwrap_or_else(|| Path::new(""));
        let parent = fs::canonicalize(parent).map_err(|_| {
            format!(
                "refusing to delete {} because it is outside the node data folder",
                server_dir.display()
            )
        })?;
        let name = server_dir
            .file_name()
            .ok_or_else(|| format!("{} has no folder name", server_dir.display()))?;
        parent.join(name)
    };
    if target == root || !target.starts_with(&root) {
        return Err(format!(
            "refusing to delete {} because it is not inside the node data folder {}",
            server_dir.display(),
            data_root.display()
        ));
    }
    if target.parent().is_none() {
        return Err(format!(
            "refusing to delete the filesystem root {}",
            server_dir.display()
        ));
    }
    if std::env::current_dir()
        .ok()
        .is_some_and(|current| canonical(&current) == target)
    {
        return Err(format!(
            "refusing to delete the current working folder {}",
            server_dir.display()
        ));
    }
    if !server_dir.exists() {
        return Ok(());
    }
    fs::remove_dir_all(server_dir).map_err(|error| {
        format!(
            "could not delete the server folder {}: {error}",
            server_dir.display()
        )
    })?;
    if server_dir.exists() {
        return Err(format!(
            "the server folder {} is still present after deletion",
            server_dir.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(1);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-cleanup-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn deletes_a_server_folder_inside_the_node_data_folder() {
        let root = scratch("inside");
        let server = root.join("servers").join("alpha");
        fs::create_dir_all(server.join("world")).unwrap();
        fs::write(server.join("server.jar"), b"jar").unwrap();
        delete_server_folder(&root, &server).unwrap();
        assert!(!server.exists());
        assert!(root.is_dir());
        // Missing folders are already gone.
        delete_server_folder(&root, &server).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn refuses_roots_the_data_folder_itself_and_paths_outside() {
        let root = scratch("outside");
        let outside = scratch("other");
        let server = outside.join("server");
        fs::create_dir_all(&server).unwrap();
        let root_server = root.join("servers").join("alpha");
        fs::create_dir_all(&root_server).unwrap();

        let error = delete_server_folder(&root, &outside).unwrap_err();
        assert!(error.contains("not inside the node data folder"), "{error}");
        assert!(outside.is_dir());
        let error = delete_server_folder(&root, &root).unwrap_err();
        assert!(error.contains("not inside the node data folder"), "{error}");
        assert!(root.is_dir());
        let error = delete_server_folder(&root, &server).unwrap_err();
        assert!(error.contains("not inside the node data folder"), "{error}");
        assert!(server.is_dir());
        let error = delete_server_folder(&root, &root.join("servers").join("..").join("servers"))
            .unwrap_err();
        assert!(error.contains("relative parts"), "{error}");
        let error = delete_server_folder(&root, &root.join("missing").join("..")).unwrap_err();
        assert!(error.contains("relative parts"), "{error}");

        delete_server_folder(&root, &root_server).unwrap();
        assert!(!root_server.exists());
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }
}
