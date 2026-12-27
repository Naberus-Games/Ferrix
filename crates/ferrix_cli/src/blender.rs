//! Blender AI MCP Add-on detection and one-click installation for Ferrix CLI.
use crate::project::CliError;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Status of the Ferrix Blender AI MCP Add-on package in the local workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlenderAddonStatus {
    pub source_dir: Option<PathBuf>,
    pub zip_path: Option<PathBuf>,
    pub installed_dir: Option<PathBuf>,
}

/// Locate the Ferrix Blender add-on source/ZIP under `repo_root` and check `addons_dir`.
#[must_use]
pub fn detect_blender_addon(repo_root: &Path, addons_dir: Option<&Path>) -> BlenderAddonStatus {
    let src = repo_root.join("tools/blender/ferrix_blender");
    let zip = repo_root.join("target/ferrix_blender.zip");
    let installed = addons_dir
        .map(|d| d.join("ferrix_blender"))
        .filter(|p| p.join("__init__.py").exists());
    BlenderAddonStatus {
        source_dir: src.join("__init__.py").exists().then_some(src),
        zip_path: zip.exists().then_some(zip),
        installed_dir: installed,
    }
}

/// Install the `tools/blender/ferrix_blender` package into `addons_dir/ferrix_blender`.
/// # Errors
/// Returns [`CliError`] if the add-on source is missing or file copy fails.
pub fn install_blender_addon(repo_root: &Path, addons_dir: &Path) -> Result<PathBuf, CliError> {
    let src = repo_root.join("tools/blender/ferrix_blender");
    if !src.join("__init__.py").exists() {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Blender add-on source not found at {}", src.display()),
        )));
    }
    let dest = addons_dir.join("ferrix_blender");
    fs::create_dir_all(&dest)?;
    copy_dir_recursive(&src, &dest)?;
    Ok(dest)
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), CliError> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        let from = entry.path();
        let to = dest.join(name);
        if from.is_dir() {
            fs::create_dir_all(&to)?;
            copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
