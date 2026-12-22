//! Plugin package manager for Ferrix projects (discovery, verified install, removal).

use ferrix_plugin::{PluginKind, PluginManifest, read_verified_plugin};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Curated extension/shader pack catalog record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    pub description: String,
}

/// Verified plugin installed under `<project>/.ferrix/plugins/<id>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum PluginManagerError {
    #[error("plugin verification failed: {0}")]
    Plugin(#[from] ferrix_plugin::PluginError),
    #[error("plugin manager I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("plugin not installed: {0}")]
    NotInstalled(String),
}

/// Search the built-in extension & shader pack catalog (case-insensitive substring).
#[must_use]
pub fn search_catalog(query: &str) -> Vec<CatalogEntry> {
    let q = query.trim().to_ascii_lowercase();
    let catalog = [
        CatalogEntry {
            id: "ferrix.procedural-stairs".into(),
            name: "Procedural Stairs Generator".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Generator,
            description: "Parametric staircase and railing B-Rep mesh generator".into(),
        },
        CatalogEntry {
            id: "ferrix.measure-gizmo".into(),
            name: "Viewport Measure Gizmo".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Gizmo,
            description: "Interactive 3D ruler and angle protractor overlay".into(),
        },
        CatalogEntry {
            id: "ferrix.pbr-weathering".into(),
            name: "PBR Weathering Shader Pack".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Inspector,
            description: "Procedural moss, rust and wet-edge material inspector controls".into(),
        },
        CatalogEntry {
            id: "ferrix.vox-importer".into(),
            name: "MagicaVoxel Importer".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Importer,
            description: "Sandboxed .vox palette and chunk converter".into(),
        },
    ];
    catalog
        .into_iter()
        .filter(|e| {
            q.is_empty()
                || e.id.to_ascii_lowercase().contains(&q)
                || e.name.to_ascii_lowercase().contains(&q)
                || e.description.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Verify and install a plugin directory (`plugin.ron` + `.wasm`) into `<project>/.ferrix/plugins/<id>`.
///
/// # Errors
/// Returns [`PluginManagerError`] if manifest/checksum validation or file copy fails.
pub fn install_plugin(
    project_dir: &Path,
    source_dir: &Path,
) -> Result<InstalledPlugin, PluginManagerError> {
    let (manifest, bytes) = read_verified_plugin(source_dir)?;
    let dest = project_dir
        .join(".ferrix")
        .join("plugins")
        .join(&manifest.id);
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::create_dir_all(&dest)?;
    let raw_manifest = fs::read_to_string(source_dir.join("plugin.ron"))?;
    fs::write(dest.join("plugin.ron"), raw_manifest)?;
    let wasm_dest = dest.join(&manifest.entry_wasm);
    if let Some(parent) = wasm_dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(wasm_dest, bytes)?;
    Ok(InstalledPlugin {
        manifest,
        dir: dest,
    })
}

/// List all valid installed plugins under `<project>/.ferrix/plugins` in sorted ID order.
#[must_use]
pub fn list_installed_plugins(project_dir: &Path) -> Vec<InstalledPlugin> {
    let root = project_dir.join(".ferrix").join("plugins");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if let Ok((manifest, _)) = read_verified_plugin(&dir) {
            out.push(InstalledPlugin { manifest, dir });
        }
    }
    out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    out
}

/// Remove an installed plugin by ID.
///
/// # Errors
/// Returns [`PluginManagerError::NotInstalled`] if the plugin does not exist.
pub fn remove_plugin(project_dir: &Path, id: &str) -> Result<(), PluginManagerError> {
    let dir = project_dir.join(".ferrix").join("plugins").join(id);
    if !dir.exists() {
        return Err(PluginManagerError::NotInstalled(id.to_owned()));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_plugin::{PluginPermission, SandboxLimits, sha256_hex};
    use std::collections::BTreeSet;

    #[test]
    fn install_list_and_remove_verified_plugin() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("game");
        let src = tmp.path().join("pkg");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&src).unwrap();

        let wasm = b"(module)";
        let manifest = PluginManifest {
            id: "ferrix.demo".into(),
            name: "Demo".into(),
            version: "0.1.0".into(),
            author: "Ferrix".into(),
            entry_wasm: "demo.wasm".into(),
            sha256: sha256_hex(wasm),
            kind: PluginKind::Generator,
            permissions: BTreeSet::from([PluginPermission::GenerateAsset]),
            limits: SandboxLimits::default(),
        };
        fs::write(
            src.join("plugin.ron"),
            ron::ser::to_string_pretty(&manifest, ron::ser::PrettyConfig::default()).unwrap(),
        )
        .unwrap();
        fs::write(src.join("demo.wasm"), wasm).unwrap();

        let installed = install_plugin(&proj, &src).unwrap();
        assert_eq!(installed.manifest.id, "ferrix.demo");
        assert_eq!(list_installed_plugins(&proj).len(), 1);
        remove_plugin(&proj, "ferrix.demo").unwrap();
        assert_eq!(list_installed_plugins(&proj).len(), 0);
        assert_ne!(search_catalog("shader").len(), 0);
    }
}
