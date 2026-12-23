//! Headless, window-independent Export Project / Build Profiles manager.
//!
//! Backs the Godot/Unity-style Export modal in `ferrix_editor` and persists
//! named presets to `<project>/.ferrix/export.ron` via `ferrix_hub::export`.

use ferrix_hub::{
    CustomExport, ExportOptions, ExportPreset, ExportPresetStore, ExportPreview, ExportReport,
    ExportTarget, export_project, load_export_presets, preview_export, save_export_presets,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ExportTab {
    #[default]
    Options,
    Resources,
    Advanced,
}

impl ExportTab {
    pub const ALL: [Self; 3] = [Self::Options, Self::Resources, Self::Advanced];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Options => "Options",
            Self::Resources => "Resources",
            Self::Advanced => "Hooks & Meta",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportField {
    PresetName,
    AppName,
    BundleId,
    Version,
    OutputDir,
    CustomTarget,
    DataSubdir,
    IncludePaths,
    ExcludePatterns,
    Metadata,
    PostHook,
}

impl ExportField {
    #[must_use]
    pub fn fields_for(tab: ExportTab, target: ExportTarget) -> Vec<Self> {
        match tab {
            ExportTab::Options => {
                let mut fields = vec![Self::PresetName];
                if target == ExportTarget::Custom {
                    fields.push(Self::CustomTarget);
                }
                fields.extend([
                    Self::AppName,
                    Self::BundleId,
                    Self::Version,
                    Self::OutputDir,
                ]);
                fields
            }
            ExportTab::Resources => {
                vec![Self::IncludePaths, Self::ExcludePatterns, Self::DataSubdir]
            }
            ExportTab::Advanced => vec![Self::Metadata, Self::PostHook],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportResultBanner {
    pub ok: bool,
    pub summary: String,
    pub detail: String,
    pub bundle_root: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKeyOutcome {
    Ignored,
    Consumed,
    NeedsPreviewRefresh,
    Closed,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug)]
pub struct ExportManager {
    pub open: bool,
    pub presets: Vec<ExportPreset>,
    pub selected: usize,
    pub tab: ExportTab,
    pub add_menu_open: bool,
    pub editing_field: Option<(ExportField, String)>,
    pub field_error: Option<String>,
    pub dirty: bool,
    pub preview: Option<Result<ExportPreview, String>>,
    pub last_result: Option<ExportResultBanner>,
}

impl Default for ExportManager {
    fn default() -> Self {
        Self {
            open: false,
            presets: Vec::new(),
            selected: 0,
            tab: ExportTab::Options,
            add_menu_open: false,
            editing_field: None,
            field_error: None,
            dirty: false,
            preview: None,
            last_result: None,
        }
    }
}

impl ExportManager {
    #[must_use]
    pub fn load(
        project_root: &Path,
        project_name: &str,
        default_target: ExportTarget,
        game_icon: Option<&str>,
    ) -> Self {
        let mut mgr = Self::default();
        mgr.reload_from_disk(project_root, project_name, default_target, game_icon);
        mgr
    }

    pub fn reload_from_disk(
        &mut self,
        project_root: &Path,
        project_name: &str,
        default_target: ExportTarget,
        game_icon: Option<&str>,
    ) {
        self.editing_field = None;
        self.field_error = None;
        self.add_menu_open = false;
        match load_export_presets(project_root) {
            Ok(store) if !store.presets.is_empty() => {
                self.presets = store.presets.into_values().collect();
                self.selected = self.selected.min(self.presets.len().saturating_sub(1));
                self.dirty = false;
            }
            Ok(_) | Err(_) => {
                self.presets = vec![default_preset(default_target, project_name, game_icon)];
                self.selected = 0;
                self.dirty = false;
            }
        }
    }

    #[must_use]
    pub fn active_preset(&self) -> Option<&ExportPreset> {
        self.presets.get(self.selected)
    }

    pub fn active_preset_mut(&mut self) -> Option<&mut ExportPreset> {
        self.presets.get_mut(self.selected)
    }

    #[must_use]
    pub fn active_target(&self) -> ExportTarget {
        self.active_preset()
            .map_or_else(ExportTarget::host_default, |p| p.target)
    }

    pub fn open_dialog(
        &mut self,
        project_root: &Path,
        project_name: &str,
        default_target: ExportTarget,
        game_icon: Option<&str>,
        host_binary: Option<PathBuf>,
    ) {
        if self.presets.is_empty() {
            self.reload_from_disk(project_root, project_name, default_target, game_icon);
        }
        self.open = true;
        self.add_menu_open = false;
        self.editing_field = None;
        self.field_error = None;
        self.refresh_preview(project_root, game_icon, host_binary);
    }

    pub fn close_dialog(&mut self) {
        self.open = false;
        self.add_menu_open = false;
        self.editing_field = None;
        self.field_error = None;
    }

    pub fn select_preset(&mut self, idx: usize) {
        if idx < self.presets.len() {
            let _ = self.commit_field();
            self.selected = idx;
            self.editing_field = None;
            self.field_error = None;
            self.add_menu_open = false;
        }
    }

    pub fn set_tab(&mut self, tab: ExportTab) {
        if self.tab != tab {
            let _ = self.commit_field();
            self.tab = tab;
            self.editing_field = None;
            self.field_error = None;
        }
    }

    pub fn add_preset(
        &mut self,
        target: ExportTarget,
        project_name: &str,
        game_icon: Option<&str>,
    ) -> usize {
        let _ = self.commit_field();
        let mut preset = default_preset(target, project_name, game_icon);
        preset.name = self.unique_preset_name(target.default_preset_name());
        self.presets.push(preset);
        self.selected = self.presets.len() - 1;
        self.dirty = true;
        self.add_menu_open = false;
        self.editing_field = None;
        self.field_error = None;
        self.selected
    }

    pub fn duplicate_selected(&mut self) -> Option<usize> {
        let _ = self.commit_field();
        let mut clone = self.active_preset()?.clone();
        let base = format!("{}-copy", clone.name);
        clone.name = self.unique_preset_name(&base);
        self.presets.push(clone);
        self.selected = self.presets.len() - 1;
        self.dirty = true;
        self.editing_field = None;
        self.field_error = None;
        Some(self.selected)
    }

    pub fn delete_selected(&mut self) -> bool {
        if self.presets.len() <= 1 || self.selected >= self.presets.len() {
            return false;
        }
        self.editing_field = None;
        self.field_error = None;
        self.presets.remove(self.selected);
        if self.selected >= self.presets.len() {
            self.selected = self.presets.len().saturating_sub(1);
        }
        self.dirty = true;
        true
    }

    pub fn set_active_target(&mut self, target: ExportTarget) {
        let _ = self.commit_field();
        if let Some(preset) = self.active_preset_mut()
            && preset.target != target
        {
            preset.target = target;
            if target == ExportTarget::Custom && preset.custom.target_name.is_none() {
                preset.custom.target_name = Some("custom".into());
            }
            if !target.is_host_native() {
                preset.include_runtime = false;
            }
            self.dirty = true;
        }
    }

    pub fn set_active_debug(&mut self, debug: bool) {
        if let Some(preset) = self.active_preset_mut()
            && preset.debug != debug
        {
            preset.debug = debug;
            self.dirty = true;
        }
    }

    pub fn toggle_include_runtime(&mut self) {
        if let Some(preset) = self.active_preset_mut() {
            preset.include_runtime = !preset.include_runtime;
            self.dirty = true;
        }
    }

    pub fn set_active_icon(&mut self, icon: Option<String>) {
        if let Some(preset) = self.active_preset_mut()
            && preset.icon_path != icon
        {
            preset.icon_path = icon;
            self.dirty = true;
        }
    }

    #[must_use]
    pub fn field_display_value(&self, field: ExportField) -> String {
        if let Some((active, draft)) = &self.editing_field
            && *active == field
        {
            return draft.clone();
        }
        let Some(p) = self.active_preset() else {
            return String::new();
        };
        match field {
            ExportField::PresetName => p.name.clone(),
            ExportField::AppName => p.app_name.clone(),
            ExportField::BundleId => p.bundle_id.clone(),
            ExportField::Version => p.version.clone(),
            ExportField::OutputDir => {
                if p.out_dir.is_empty() {
                    "exports".into()
                } else {
                    p.out_dir.clone()
                }
            }
            ExportField::CustomTarget => p.custom.target_name.clone().unwrap_or_default(),
            ExportField::DataSubdir => p.custom.data_subdir.clone().unwrap_or_default(),
            ExportField::IncludePaths => p.custom.include_paths.join(", "),
            ExportField::ExcludePatterns => p.custom.exclude_patterns.join(", "),
            ExportField::Metadata => format_metadata(&p.custom.metadata),
            ExportField::PostHook => p.custom.post_export_hook.clone().unwrap_or_default(),
        }
    }

    pub fn begin_field(&mut self, field: ExportField) {
        if self
            .editing_field
            .as_ref()
            .is_some_and(|(f, _)| *f == field)
        {
            return;
        }
        let _ = self.commit_field();
        let current = self.field_display_value(field);
        self.editing_field = Some((field, current));
        self.field_error = None;
    }

    pub fn cancel_field(&mut self) {
        self.editing_field = None;
        self.field_error = None;
    }

    /// Commit the currently edited text field into the active preset.
    ///
    /// # Errors
    /// Returns a human-readable validation error when the draft is malformed.
    #[allow(clippy::too_many_lines)]
    pub fn commit_field(&mut self) -> Result<(), String> {
        let Some((field, draft)) = self.editing_field.clone() else {
            return Ok(());
        };
        let trimmed = draft.trim();
        match field {
            ExportField::PresetName => {
                if trimmed.is_empty()
                    || trimmed.len() > 64
                    || !trimmed
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                {
                    let err = "Preset name must use 1-64 ASCII letters, numbers, '-', '_', or '.'."
                        .to_owned();
                    self.field_error = Some(err.clone());
                    return Err(err);
                }
                if self
                    .presets
                    .iter()
                    .enumerate()
                    .any(|(i, p)| i != self.selected && p.name == trimmed)
                {
                    let err = format!("A preset named '{trimmed}' already exists.");
                    self.field_error = Some(err.clone());
                    return Err(err);
                }
                if let Some(p) = self.active_preset_mut()
                    && p.name != trimmed
                {
                    trimmed.clone_into(&mut p.name);
                    self.dirty = true;
                }
            }
            ExportField::AppName => {
                if trimmed.is_empty() {
                    let err = "Application name cannot be empty.".to_owned();
                    self.field_error = Some(err.clone());
                    return Err(err);
                }
                if let Some(p) = self.active_preset_mut()
                    && p.app_name != trimmed
                {
                    trimmed.clone_into(&mut p.app_name);
                    self.dirty = true;
                }
            }
            ExportField::BundleId => {
                if let Some(p) = self.active_preset_mut()
                    && p.bundle_id != trimmed
                {
                    trimmed.clone_into(&mut p.bundle_id);
                    self.dirty = true;
                }
            }
            ExportField::Version => {
                let next = if trimmed.is_empty() { "0.1.0" } else { trimmed };
                if let Some(p) = self.active_preset_mut()
                    && p.version != next
                {
                    next.clone_into(&mut p.version);
                    self.dirty = true;
                }
            }
            ExportField::OutputDir => {
                let next = if trimmed.is_empty() {
                    "exports"
                } else {
                    trimmed
                };
                if let Some(p) = self.active_preset_mut()
                    && p.out_dir != next
                {
                    next.clone_into(&mut p.out_dir);
                    self.dirty = true;
                }
            }
            ExportField::CustomTarget => {
                let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                if let Some(p) = self.active_preset_mut()
                    && p.custom.target_name != next
                {
                    p.custom.target_name = next;
                    self.dirty = true;
                }
            }
            ExportField::DataSubdir => {
                let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                if let Some(p) = self.active_preset_mut()
                    && p.custom.data_subdir != next
                {
                    p.custom.data_subdir = next;
                    self.dirty = true;
                }
            }
            ExportField::IncludePaths => {
                let next = parse_csv(trimmed);
                if let Some(p) = self.active_preset_mut()
                    && p.custom.include_paths != next
                {
                    p.custom.include_paths = next;
                    self.dirty = true;
                }
            }
            ExportField::ExcludePatterns => {
                let next = parse_csv(trimmed);
                if let Some(p) = self.active_preset_mut()
                    && p.custom.exclude_patterns != next
                {
                    p.custom.exclude_patterns = next;
                    self.dirty = true;
                }
            }
            ExportField::Metadata => {
                let next = parse_metadata(trimmed).inspect_err(|err| {
                    self.field_error = Some(err.clone());
                })?;
                if let Some(p) = self.active_preset_mut()
                    && p.custom.metadata != next
                {
                    p.custom.metadata = next;
                    self.dirty = true;
                }
            }
            ExportField::PostHook => {
                let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                if let Some(p) = self.active_preset_mut()
                    && p.custom.post_export_hook != next
                {
                    p.custom.post_export_hook = next;
                    self.dirty = true;
                }
            }
        }
        self.editing_field = None;
        self.field_error = None;
        Ok(())
    }

    pub fn handle_key_input(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        command: bool,
    ) -> ExportKeyOutcome {
        if !self.open {
            return ExportKeyOutcome::Ignored;
        }
        if let Some((active_field, draft)) = &mut self.editing_field {
            let active_field = *active_field;
            match key {
                "escape" => {
                    self.cancel_field();
                    return ExportKeyOutcome::Consumed;
                }
                "enter" | "return" => {
                    return if self.commit_field().is_ok() {
                        ExportKeyOutcome::NeedsPreviewRefresh
                    } else {
                        ExportKeyOutcome::Consumed
                    };
                }
                "tab" => {
                    if self.commit_field().is_ok() {
                        let fields = ExportField::fields_for(self.tab, self.active_target());
                        if let Some(pos) = fields.iter().position(|&f| f == active_field) {
                            let next = fields[(pos + 1) % fields.len()];
                            self.begin_field(next);
                        }
                        return ExportKeyOutcome::NeedsPreviewRefresh;
                    }
                    return ExportKeyOutcome::Consumed;
                }
                "backspace" => {
                    draft.pop();
                    self.field_error = None;
                    return ExportKeyOutcome::Consumed;
                }
                "a" if command => {
                    draft.clear();
                    self.field_error = None;
                    return ExportKeyOutcome::Consumed;
                }
                "space" => {
                    if draft.len() < 240 {
                        draft.push(' ');
                    }
                    return ExportKeyOutcome::Consumed;
                }
                _ if !command => {
                    if let Some(text) = key_char {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.len() < 240 {
                                draft.push(ch);
                            }
                        }
                        self.field_error = None;
                        return ExportKeyOutcome::Consumed;
                    }
                }
                _ => {}
            }
            return ExportKeyOutcome::Consumed;
        }

        if key == "escape" {
            if self.add_menu_open {
                self.add_menu_open = false;
                return ExportKeyOutcome::Consumed;
            }
            self.close_dialog();
            return ExportKeyOutcome::Closed;
        }
        // Keep viewport shortcuts blocked while the modal is open.
        ExportKeyOutcome::Consumed
    }

    #[must_use]
    pub fn options_for(
        project_root: &Path,
        preset: &ExportPreset,
        fallback_icon: Option<&str>,
        host_binary: Option<PathBuf>,
    ) -> ExportOptions {
        let out_raw = preset.out_dir.trim();
        let output_dir = if out_raw.is_empty() {
            project_root.join("exports")
        } else {
            let candidate = PathBuf::from(out_raw);
            if candidate.is_absolute() {
                candidate
            } else {
                project_root.join(candidate)
            }
        };
        let runtime_binary = if preset.include_runtime && preset.target.is_host_native() {
            host_binary
        } else {
            None
        };
        let icon_path = preset
            .icon_path
            .as_deref()
            .or(fallback_icon)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        ExportOptions {
            project_dir: project_root.to_path_buf(),
            output_dir,
            target: preset.target,
            app_name: if preset.app_name.trim().is_empty() {
                "FerrixGame".into()
            } else {
                preset.app_name.clone()
            },
            bundle_id: preset.bundle_id.clone(),
            version: if preset.version.trim().is_empty() {
                "0.1.0".into()
            } else {
                preset.version.clone()
            },
            runtime_binary,
            icon_path,
            custom: preset.custom.clone(),
        }
    }

    pub fn refresh_preview(
        &mut self,
        project_root: &Path,
        fallback_icon: Option<&str>,
        host_binary: Option<PathBuf>,
    ) {
        let Some(preset) = self.active_preset() else {
            self.preview = None;
            return;
        };
        let opts = Self::options_for(project_root, preset, fallback_icon, host_binary);
        self.preview = Some(preview_export(&opts).map_err(|e| e.to_string()));
    }

    /// Persist all configured presets to `<project>/.ferrix/export.ron`.
    ///
    /// # Errors
    /// Returns validation or disk I/O errors.
    pub fn save_presets(&mut self, project_root: &Path) -> Result<(), String> {
        self.commit_field()?;
        let mut store = ExportPresetStore::default();
        for preset in &self.presets {
            store.presets.insert(preset.name.clone(), preset.clone());
        }
        save_export_presets(project_root, &store).map_err(|e| e.to_string())?;
        self.dirty = false;
        Ok(())
    }

    /// Save presets and export the currently selected preset.
    ///
    /// # Errors
    /// Returns validation, preset save, or packaging errors.
    pub fn export_selected(
        &mut self,
        project_root: &Path,
        fallback_icon: Option<&str>,
        host_binary: Option<PathBuf>,
    ) -> Result<ExportReport, String> {
        if let Err(err) = self.save_presets(project_root) {
            self.last_result = Some(ExportResultBanner {
                ok: false,
                summary: "Export blocked".into(),
                detail: err.clone(),
                bundle_root: None,
            });
            return Err(err);
        }
        let Some(preset) = self.active_preset().cloned() else {
            return Err("No export preset selected".into());
        };
        let opts = Self::options_for(project_root, &preset, fallback_icon, host_binary.clone());
        match export_project(&opts) {
            Ok(report) => {
                let short_hash = &report.manifest_sha256[..report.manifest_sha256.len().min(8)];
                let bin_tag = if report.included_binary {
                    "with runtime"
                } else {
                    "data bundle"
                };
                self.last_result = Some(ExportResultBanner {
                    ok: true,
                    summary: format!(
                        "Exported '{}' ({}) · {} files · {} · {bin_tag}",
                        preset.name,
                        report.target.label(),
                        report.file_count,
                        format_bytes(report.total_bytes),
                    ),
                    detail: format!(
                        "{}  ·  manifest sha256:{short_hash}",
                        report.bundle_root.display()
                    ),
                    bundle_root: Some(report.bundle_root.clone()),
                });
                self.refresh_preview(project_root, fallback_icon, host_binary);
                Ok(report)
            }
            Err(err) => {
                let msg = err.to_string();
                self.last_result = Some(ExportResultBanner {
                    ok: false,
                    summary: format!("Export '{}' failed", preset.name),
                    detail: msg.clone(),
                    bundle_root: None,
                });
                Err(msg)
            }
        }
    }

    /// Save presets and export every configured preset in order.
    ///
    /// # Errors
    /// Returns the first preset error encountered.
    pub fn export_all(
        &mut self,
        project_root: &Path,
        fallback_icon: Option<&str>,
        host_binary: Option<PathBuf>,
    ) -> Result<Vec<(String, ExportReport)>, String> {
        self.save_presets(project_root)?;
        let presets = self.presets.clone();
        let mut reports = Vec::with_capacity(presets.len());
        let mut total_bytes = 0u64;
        for preset in &presets {
            let opts = Self::options_for(project_root, preset, fallback_icon, host_binary.clone());
            match export_project(&opts) {
                Ok(report) => {
                    total_bytes += report.total_bytes;
                    reports.push((preset.name.clone(), report));
                }
                Err(err) => {
                    let msg = format!("{}: {err}", preset.name);
                    self.last_result = Some(ExportResultBanner {
                        ok: false,
                        summary: format!("Export All stopped at '{}'", preset.name),
                        detail: err.to_string(),
                        bundle_root: None,
                    });
                    return Err(msg);
                }
            }
        }
        let last_root = reports.last().map(|(_, r)| r.bundle_root.clone());
        self.last_result = Some(ExportResultBanner {
            ok: true,
            summary: format!(
                "Exported all {} presets · {} total",
                reports.len(),
                format_bytes(total_bytes)
            ),
            detail: reports
                .iter()
                .map(|(n, r)| format!("{n} ({})", r.target.short_label()))
                .collect::<Vec<_>>()
                .join("  ·  "),
            bundle_root: last_root,
        });
        self.refresh_preview(project_root, fallback_icon, host_binary);
        Ok(reports)
    }

    #[must_use]
    pub fn cli_command_for_active(&self) -> String {
        let Some(p) = self.active_preset() else {
            return "ferrix build --project .".into();
        };
        let mut cmd = format!("ferrix build --project . --preset {}", p.name);
        if p.debug {
            cmd.push_str(" --debug");
        }
        if !p.include_runtime {
            cmd.push_str(" --no-binary");
        }
        cmd
    }

    fn unique_preset_name(&self, base: &str) -> String {
        if !self.presets.iter().any(|p| p.name == base) {
            return base.to_owned();
        }
        let mut idx = 2u32;
        loop {
            let candidate = format!("{base}-{idx}");
            if !self.presets.iter().any(|p| p.name == candidate) {
                return candidate;
            }
            idx += 1;
        }
    }
}

#[must_use]
pub fn default_preset(
    target: ExportTarget,
    project_name: &str,
    game_icon: Option<&str>,
) -> ExportPreset {
    let app_name = if project_name.trim().is_empty() {
        "FerrixGame".into()
    } else {
        project_name.to_owned()
    };
    let slug = slugify(&app_name);
    ExportPreset {
        name: target.default_preset_name().into(),
        target,
        app_name,
        bundle_id: format!("com.ferrix.{slug}"),
        version: "0.1.0".into(),
        out_dir: "exports".into(),
        debug: false,
        include_runtime: target.is_host_native(),
        icon_path: game_icon.map(str::to_owned),
        custom: CustomExport {
            target_name: (target == ExportTarget::Custom).then(|| "custom".into()),
            ..CustomExport::default()
        },
    }
}

#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        let whole = bytes / MB;
        let tenths = ((bytes % MB) * 10) / MB;
        format!("{whole}.{tenths} MB")
    } else if bytes >= KB {
        let whole = bytes / KB;
        let tenths = ((bytes % KB) * 10) / KB;
        format!("{whole}.{tenths} KB")
    } else {
        format!("{bytes} B")
    }
}

fn slugify(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, ' ' | '-' | '_') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "ferrix-game".into()
    } else {
        trimmed.to_owned()
    }
}

fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn format_metadata(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_metadata(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    if raw.trim().is_empty() {
        return Ok(out);
    }
    for entry in raw.split(',') {
        let item = entry.trim();
        if item.is_empty() {
            continue;
        }
        let Some((k, v)) = item.split_once('=') else {
            return Err(format!(
                "Invalid metadata '{item}': expected comma-separated key=value pairs."
            ));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err("Metadata key cannot be empty.".into());
        }
        out.insert(key.to_owned(), v.trim().to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_hub::{ProjectTemplate, create_project};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "ferrix-export-modal-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn default_seed_add_duplicate_delete_and_ron_roundtrip() {
        let tmp = TestDir::new("roundtrip");
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();

        let mut mgr = ExportManager::load(&proj, "DemoGame", ExportTarget::MacosApp, None);
        assert_eq!(mgr.presets.len(), 1);
        assert_eq!(mgr.presets[0].name, "macos-release");
        assert_eq!(mgr.presets[0].bundle_id, "com.ferrix.demogame");

        let idx = mgr.add_preset(ExportTarget::WindowsBundle, "DemoGame", None);
        assert_eq!(idx, 1);
        assert_eq!(mgr.presets[1].name, "windows-release");
        assert!(mgr.dirty);

        let dup = mgr.duplicate_selected().unwrap();
        assert_eq!(dup, 2);
        assert_eq!(mgr.presets[2].name, "windows-release-copy");

        assert!(mgr.delete_selected());
        assert_eq!(mgr.presets.len(), 2);

        mgr.save_presets(&proj).unwrap();
        assert!(!mgr.dirty);

        let reloaded = ExportManager::load(&proj, "DemoGame", ExportTarget::MacosApp, None);
        assert_eq!(reloaded.presets.len(), 2);
        assert!(reloaded.presets.iter().any(|p| p.name == "macos-release"));
        assert!(reloaded.presets.iter().any(|p| p.name == "windows-release"));
    }

    #[test]
    fn field_editing_parses_filters_metadata_and_rejects_bad_preset_name() {
        let tmp = TestDir::new("fields");
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();

        let mut mgr = ExportManager::load(&proj, "DemoGame", ExportTarget::Custom, None);
        mgr.begin_field(ExportField::PresetName);
        mgr.editing_field = Some((ExportField::PresetName, "bad name!".into()));
        assert!(mgr.commit_field().is_err());
        assert!(mgr.field_error.is_some());

        mgr.editing_field = Some((ExportField::PresetName, "itch-demo".into()));
        mgr.commit_field().unwrap();
        assert_eq!(mgr.active_preset().unwrap().name, "itch-demo");

        mgr.begin_field(ExportField::IncludePaths);
        mgr.editing_field = Some((ExportField::IncludePaths, "README.md, data/lore.txt".into()));
        mgr.commit_field().unwrap();
        assert_eq!(
            mgr.active_preset().unwrap().custom.include_paths,
            vec!["README.md", "data/lore.txt"]
        );

        mgr.begin_field(ExportField::Metadata);
        mgr.editing_field = Some((ExportField::Metadata, "missing_equals".into()));
        assert!(mgr.commit_field().is_err());

        mgr.editing_field = Some((ExportField::Metadata, "channel=itch, build=42".into()));
        mgr.commit_field().unwrap();
        assert_eq!(
            mgr.active_preset().unwrap().custom.metadata.get("channel"),
            Some(&"itch".to_owned())
        );
        assert_eq!(
            mgr.active_preset().unwrap().custom.metadata.get("build"),
            Some(&"42".to_owned())
        );
    }

    #[test]
    fn preview_and_export_selected_and_all_create_bundles() {
        let tmp = TestDir::new("bundles");
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();

        let mut mgr = ExportManager::load(&proj, "DemoGame", ExportTarget::LinuxBundle, None);
        mgr.add_preset(ExportTarget::AndroidBundle, "DemoGame", None);
        mgr.select_preset(0);
        mgr.refresh_preview(&proj, None, None);
        let preview = mgr.preview.as_ref().unwrap().as_ref().unwrap();
        assert_ne!(preview.files.len(), 0);

        let report = mgr.export_selected(&proj, None, None).unwrap();
        assert!(report.bundle_root.exists());
        assert!(mgr.last_result.as_ref().unwrap().ok);

        let all = mgr.export_all(&proj, None, None).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|(_, r)| r.bundle_root.exists()));
    }

    #[test]
    fn keyboard_navigation_edits_commits_cancels_and_closes_modal() {
        let tmp = TestDir::new("keys");
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();

        let mut mgr = ExportManager::load(&proj, "DemoGame", ExportTarget::MacosApp, None);
        mgr.open_dialog(&proj, "DemoGame", ExportTarget::MacosApp, None, None);
        mgr.begin_field(ExportField::Version);
        assert_eq!(
            mgr.handle_key_input("a", None, true),
            ExportKeyOutcome::Consumed
        );
        assert_eq!(
            mgr.handle_key_input("1", Some("1"), false),
            ExportKeyOutcome::Consumed
        );
        assert_eq!(
            mgr.handle_key_input(".", Some("."), false),
            ExportKeyOutcome::Consumed
        );
        assert_eq!(
            mgr.handle_key_input("2", Some("2"), false),
            ExportKeyOutcome::Consumed
        );
        assert_eq!(
            mgr.handle_key_input("enter", None, false),
            ExportKeyOutcome::NeedsPreviewRefresh
        );
        assert_eq!(mgr.active_preset().unwrap().version, "1.2");

        assert_eq!(
            mgr.handle_key_input("escape", None, false),
            ExportKeyOutcome::Closed
        );
        assert!(!mgr.open);
    }
}
