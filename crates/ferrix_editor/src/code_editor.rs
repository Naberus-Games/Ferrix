//! VS Code + Godot-style built-in Code Editor for `.fx` scripts, `.ron` scenes, and `.wgsl` shaders.
//! Features: multi-file tabs, per-tab undo/redo (`Cmd+Z`/`Cmd+Shift+Z`), revert/cancel changes,
//! Find (`Cmd+F`), toggle comment (`Cmd+/`), duplicate/delete/move lines, auto-close brackets,
//! live `.fx` LSP autocomplete, hover signatures, structured diagnostics, and built-in API docs.

use crate::Editor;
use ferrix_script::{
    ScriptVm,
    lsp::{self, CompletionItem, Diagnostic, DocumentSymbol, HoverInfo},
};
use gpui::{Div, FontWeight, KeyDownEvent, MouseButton, div, prelude::*, px, rgb};
use std::path::{Path, PathBuf};

const MAX_UNDO: usize = 200;

#[derive(Clone)]
struct EditSnapshot {
    lines: Vec<String>,
    cursor_line: usize,
    cursor_col: usize,
}

/// One open file tab inside [`CodeEditor`].
pub struct CodeTab {
    pub path: Option<PathBuf>,
    pub lines: Vec<String>,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub dirty: bool,
    pub diagnostic: Option<Diagnostic>,
    pub completions: Vec<CompletionItem>,
    pub completion_prefix_len: usize,
    pub completion_index: usize,
    pub hover: Option<HoverInfo>,
    pub symbols: Vec<DocumentSymbol>,
    undo: Vec<EditSnapshot>,
    redo: Vec<EditSnapshot>,
}

impl CodeTab {
    fn welcome() -> Self {
        Self {
            path: None,
            lines: vec![
                "// Open a .fx script from Assets or click '+ New .fx Script' on any entity."
                    .into(),
                "// Shortcuts: Cmd+S Save · Cmd+Z Undo · Cmd+Shift+Z Redo · Cmd+F Find · Cmd+/ Comment · Cmd+D Duplicate".into(),
            ],
            cursor_line: 0,
            cursor_col: 0,
            dirty: false,
            diagnostic: None,
            completions: Vec::new(),
            completion_prefix_len: 0,
            completion_index: 0,
            hover: None,
            symbols: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn from_file(path: PathBuf, vm: &ScriptVm) -> Result<Self, String> {
        let src = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let lines = if src.is_empty() {
            vec![String::new()]
        } else {
            src.lines().map(ToOwned::to_owned).collect()
        };
        let mut tab = Self {
            path: Some(path),
            lines,
            cursor_line: 0,
            cursor_col: 0,
            dirty: false,
            diagnostic: None,
            completions: Vec::new(),
            completion_prefix_len: 0,
            completion_index: 0,
            hover: None,
            symbols: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        };
        tab.revalidate(vm);
        Ok(tab)
    }

    pub fn text(&self) -> String {
        let mut out = self.lines.join("\n");
        out.push('\n');
        out
    }

    pub fn file_label(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| "Welcome.fx".into(), |s| s.to_string_lossy().into_owned())
    }

    fn is_fx(&self) -> bool {
        self.path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("fx"))
    }

    fn snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            lines: self.lines.clone(),
            cursor_line: self.cursor_line,
            cursor_col: self.cursor_col,
        }
    }

    fn push_undo(&mut self) {
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.snapshot());
        self.redo.clear();
    }

    fn undo(&mut self, vm: &ScriptVm) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.lines = prev.lines;
        self.cursor_line = prev.cursor_line;
        self.cursor_col = prev.cursor_col;
        self.dirty = true;
        self.revalidate(vm);
        true
    }

    fn redo(&mut self, vm: &ScriptVm) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.lines = next.lines;
        self.cursor_line = next.cursor_line;
        self.cursor_col = next.cursor_col;
        self.dirty = true;
        self.revalidate(vm);
        true
    }

    fn revalidate(&mut self, vm: &ScriptVm) {
        if self.is_fx() {
            let src = self.text();
            self.diagnostic = lsp::diagnose(vm, &src);
            self.symbols = lsp::symbols(&src);
            let (plen, items) = lsp::complete_at(&src, self.cursor_line, self.cursor_col);
            self.completion_prefix_len = plen;
            self.completions = items;
            self.completion_index = 0;
            self.hover = lsp::hover_at(&src, self.cursor_line, self.cursor_col);
        } else {
            self.diagnostic = None;
            self.symbols.clear();
            self.completions.clear();
            self.hover = None;
        }
    }

    fn refresh_cursor_lsp(&mut self) {
        if !self.is_fx() {
            return;
        }
        let src = self.text();
        let (plen, items) = lsp::complete_at(&src, self.cursor_line, self.cursor_col);
        self.completion_prefix_len = plen;
        self.completions = items;
        self.completion_index = 0;
        self.hover = lsp::hover_at(&src, self.cursor_line, self.cursor_col);
    }

    fn set_cursor(&mut self, line: usize, col: usize) {
        self.cursor_line = line.min(self.lines.len().saturating_sub(1));
        let max_col = self.lines[self.cursor_line].chars().count();
        self.cursor_col = col.min(max_col);
        self.refresh_cursor_lsp();
    }

    fn byte_index(s: &str, char_col: usize) -> usize {
        s.char_indices()
            .nth(char_col)
            .map_or(s.len(), |(idx, _)| idx)
    }

    fn insert_str(&mut self, text: &str, vm: &ScriptVm) {
        self.push_undo();
        let line = &mut self.lines[self.cursor_line];
        let byte = Self::byte_index(line, self.cursor_col);
        line.insert_str(byte, text);
        self.cursor_col += text.chars().count();
        self.dirty = true;
        self.revalidate(vm);
    }

    fn insert_pair(&mut self, open: &str, close: &str, vm: &ScriptVm) {
        self.push_undo();
        let line = &mut self.lines[self.cursor_line];
        let byte = Self::byte_index(line, self.cursor_col);
        let pair = format!("{open}{close}");
        line.insert_str(byte, &pair);
        self.cursor_col += open.chars().count();
        self.dirty = true;
        self.revalidate(vm);
    }

    fn accept_completion(&mut self, index: usize, vm: &ScriptVm) -> bool {
        let Some(item) = self.completions.get(index).cloned() else {
            return false;
        };
        self.push_undo();
        let line = &mut self.lines[self.cursor_line];
        let end = Self::byte_index(line, self.cursor_col);
        let start = Self::byte_index(
            line,
            self.cursor_col.saturating_sub(self.completion_prefix_len),
        );
        line.replace_range(start..end, &item.insert_text);
        self.cursor_col = self.cursor_col.saturating_sub(self.completion_prefix_len)
            + item.insert_text.chars().count();
        self.dirty = true;
        self.completions.clear();
        self.revalidate(vm);
        true
    }

    fn toggle_comment(&mut self, vm: &ScriptVm) {
        self.push_undo();
        let line = &mut self.lines[self.cursor_line];
        let trimmed = line.trim_start();
        if let Some(pos) = line.find("// ") {
            line.replace_range(pos..pos + 3, "");
            self.cursor_col = self.cursor_col.saturating_sub(3);
        } else if let Some(pos) = line.find("//") {
            line.replace_range(pos..pos + 2, "");
            self.cursor_col = self.cursor_col.saturating_sub(2);
        } else {
            let indent = line.len() - trimmed.len();
            line.insert_str(indent, "// ");
            self.cursor_col += 3;
        }
        self.dirty = true;
        self.revalidate(vm);
    }

    fn duplicate_line(&mut self, vm: &ScriptVm) {
        self.push_undo();
        let copy = self.lines[self.cursor_line].clone();
        self.cursor_line += 1;
        self.lines.insert(self.cursor_line, copy);
        self.dirty = true;
        self.revalidate(vm);
    }

    fn delete_line(&mut self, vm: &ScriptVm) {
        self.push_undo();
        if self.lines.len() == 1 {
            self.lines[0].clear();
            self.cursor_col = 0;
        } else {
            self.lines.remove(self.cursor_line);
            self.cursor_line = self.cursor_line.min(self.lines.len() - 1);
            self.cursor_col = self
                .cursor_col
                .min(self.lines[self.cursor_line].chars().count());
        }
        self.dirty = true;
        self.revalidate(vm);
    }

    fn move_line(&mut self, up: bool, vm: &ScriptVm) {
        if up && self.cursor_line > 0 {
            self.push_undo();
            self.lines.swap(self.cursor_line, self.cursor_line - 1);
            self.cursor_line -= 1;
            self.dirty = true;
            self.revalidate(vm);
        } else if !up && self.cursor_line + 1 < self.lines.len() {
            self.push_undo();
            self.lines.swap(self.cursor_line, self.cursor_line + 1);
            self.cursor_line += 1;
            self.dirty = true;
            self.revalidate(vm);
        }
    }
}

/// Multi-tab VS Code + Godot-style Code Editor state.
pub struct CodeEditor {
    pub tabs: Vec<CodeTab>,
    pub active: usize,
    pub find_query: Option<String>,
    pub show_docs: bool,
    pub notice: String,
    vm: ScriptVm,
}

impl Default for CodeEditor {
    fn default() -> Self {
        Self {
            tabs: vec![CodeTab::welcome()],
            active: 0,
            find_query: None,
            show_docs: false,
            notice: String::new(),
            vm: ScriptVm::new(),
        }
    }
}

impl CodeEditor {
    #[must_use]
    pub fn current(&self) -> &CodeTab {
        &self.tabs[self.active.min(self.tabs.len().saturating_sub(1))]
    }

    pub fn current_mut(&mut self) -> &mut CodeTab {
        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        self.active = idx;
        &mut self.tabs[idx]
    }

    pub fn open(&mut self, path: PathBuf) -> Result<(), String> {
        if let Some(pos) = self
            .tabs
            .iter()
            .position(|t| t.path.as_ref() == Some(&path))
        {
            self.active = pos;
            return Ok(());
        }
        let tab = CodeTab::from_file(path, &self.vm)?;
        if self.tabs.len() == 1 && self.tabs[0].path.is_none() && !self.tabs[0].dirty {
            self.tabs[0] = tab;
            self.active = 0;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
        self.notice.clear();
        Ok(())
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.tabs.push(CodeTab::welcome());
            self.active = 0;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        let vm = &self.vm;
        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        let tab = &mut self.tabs[idx];
        let Some(path) = tab.path.clone() else {
            return Err("No file open".into());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, tab.text()).map_err(|e| e.to_string())?;
        tab.dirty = false;
        tab.revalidate(vm);
        self.notice = format!(
            "Saved {} (live hot-reload active)",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        Ok(())
    }

    pub fn revert(&mut self) -> Result<(), String> {
        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        let Some(path) = self.tabs[idx].path.clone() else {
            return Err("No file to revert".into());
        };
        let fresh = CodeTab::from_file(path.clone(), &self.vm)?;
        self.tabs[idx] = fresh;
        self.notice = format!(
            "Reverted {} to saved version",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        self.tabs[idx].undo(&self.vm)
    }

    pub fn redo(&mut self) -> bool {
        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        self.tabs[idx].redo(&self.vm)
    }

    pub fn file_label(&self) -> String {
        self.current().file_label()
    }

    fn jump_next_match(&mut self) {
        let Some(query) = self.find_query.as_deref() else {
            return;
        };
        if query.is_empty() {
            return;
        }
        let q = query.to_ascii_lowercase();
        let tab = self.current_mut();
        let total = tab.lines.len();
        for offset in 1..=total {
            let line_idx = (tab.cursor_line + offset) % total;
            if let Some(byte_pos) = tab.lines[line_idx].to_ascii_lowercase().find(&q) {
                let col = tab.lines[line_idx][..byte_pos].chars().count();
                tab.set_cursor(line_idx, col);
                return;
            }
        }
    }

    fn handle_find_key(&mut self, event: &KeyDownEvent) -> bool {
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.find_query = None;
                true
            }
            "enter" | "return" => {
                self.jump_next_match();
                true
            }
            "backspace" => {
                if let Some(q) = &mut self.find_query {
                    q.pop();
                }
                true
            }
            _ => {
                if let Some(ch) = &event.keystroke.key_char
                    && !ch.is_empty()
                    && !ch.chars().any(char::is_control)
                {
                    if let Some(q) = &mut self.find_query {
                        q.push_str(ch);
                    }
                    self.jump_next_match();
                    return true;
                }
                false
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn handle_key(&mut self, event: &KeyDownEvent) -> bool {
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let cmd = m.platform || m.control;

        if cmd && key == "f" {
            self.find_query = Some(String::new());
            return true;
        }
        if self.find_query.is_some() && !cmd {
            return self.handle_find_key(event);
        }
        if cmd {
            match key {
                "s" => {
                    if let Err(err) = self.save() {
                        self.notice = format!("Save failed: {err}");
                    }
                    return true;
                }
                "z" => {
                    return if m.shift { self.redo() } else { self.undo() };
                }
                "y" => return self.redo(),
                "d" => {
                    let idx = self.active;
                    self.tabs[idx].duplicate_line(&self.vm);
                    return true;
                }
                "/" => {
                    let idx = self.active;
                    self.tabs[idx].toggle_comment(&self.vm);
                    return true;
                }
                "k" if m.shift => {
                    let idx = self.active;
                    self.tabs[idx].delete_line(&self.vm);
                    return true;
                }
                "w" => {
                    self.close_tab(self.active);
                    return true;
                }
                "space" => {
                    self.current_mut().refresh_cursor_lsp();
                    return true;
                }
                _ => return false,
            }
        }
        if m.alt {
            match key {
                "up" => {
                    let idx = self.active;
                    self.tabs[idx].move_line(true, &self.vm);
                    return true;
                }
                "down" => {
                    let idx = self.active;
                    self.tabs[idx].move_line(false, &self.vm);
                    return true;
                }
                _ => {}
            }
        }

        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        let tab = &mut self.tabs[idx];
        let vm = &self.vm;
        if key == "escape" && !tab.completions.is_empty() {
            tab.completions.clear();
            return true;
        }
        if key == "tab" && !tab.completions.is_empty() {
            return tab.accept_completion(tab.completion_index, vm);
        }
        match key {
            "up" => {
                if !tab.completions.is_empty() {
                    tab.completion_index = tab.completion_index.saturating_sub(1);
                } else if tab.cursor_line > 0 {
                    tab.set_cursor(tab.cursor_line - 1, tab.cursor_col);
                }
                true
            }
            "down" => {
                if !tab.completions.is_empty() {
                    let max_idx = tab.completions.len().min(6).saturating_sub(1);
                    tab.completion_index = (tab.completion_index + 1).min(max_idx);
                } else if tab.cursor_line + 1 < tab.lines.len() {
                    tab.set_cursor(tab.cursor_line + 1, tab.cursor_col);
                }
                true
            }
            "left" => {
                if tab.cursor_col > 0 {
                    tab.cursor_col -= 1;
                } else if tab.cursor_line > 0 {
                    tab.cursor_line -= 1;
                    tab.cursor_col = tab.lines[tab.cursor_line].chars().count();
                }
                tab.refresh_cursor_lsp();
                true
            }
            "right" => {
                let len = tab.lines[tab.cursor_line].chars().count();
                if tab.cursor_col < len {
                    tab.cursor_col += 1;
                } else if tab.cursor_line + 1 < tab.lines.len() {
                    tab.cursor_line += 1;
                    tab.cursor_col = 0;
                }
                tab.refresh_cursor_lsp();
                true
            }
            "home" => {
                tab.cursor_col = 0;
                true
            }
            "end" => {
                tab.cursor_col = tab.lines[tab.cursor_line].chars().count();
                true
            }
            "enter" | "return" => {
                tab.push_undo();
                let line = &mut tab.lines[tab.cursor_line];
                let byte = CodeTab::byte_index(line, tab.cursor_col);
                let tail = line.split_off(byte);
                let indent: String = line.chars().take_while(|c| *c == ' ').collect();
                let extra = if line.trim_end().ends_with('{') {
                    "    "
                } else {
                    ""
                };
                let new_line = format!("{indent}{extra}{tail}");
                let new_col = indent.len() + extra.len();
                tab.cursor_line += 1;
                tab.lines.insert(tab.cursor_line, new_line);
                tab.cursor_col = new_col;
                tab.dirty = true;
                tab.revalidate(vm);
                true
            }
            "backspace" => {
                if tab.cursor_col > 0 {
                    tab.push_undo();
                    let line = &mut tab.lines[tab.cursor_line];
                    let end = CodeTab::byte_index(line, tab.cursor_col);
                    let start = CodeTab::byte_index(line, tab.cursor_col - 1);
                    line.replace_range(start..end, "");
                    tab.cursor_col -= 1;
                    tab.dirty = true;
                    tab.revalidate(vm);
                } else if tab.cursor_line > 0 {
                    tab.push_undo();
                    let removed = tab.lines.remove(tab.cursor_line);
                    tab.cursor_line -= 1;
                    let prev_len = tab.lines[tab.cursor_line].chars().count();
                    tab.lines[tab.cursor_line].push_str(&removed);
                    tab.cursor_col = prev_len;
                    tab.dirty = true;
                    tab.revalidate(vm);
                }
                true
            }
            "tab" => {
                tab.insert_str("    ", vm);
                true
            }
            "space" => {
                tab.insert_str(" ", vm);
                true
            }
            _ => {
                if let Some(ch) = &event.keystroke.key_char {
                    match ch.as_str() {
                        "(" => {
                            tab.insert_pair("(", ")", vm);
                            return true;
                        }
                        "{" => {
                            tab.insert_pair("{", "}", vm);
                            return true;
                        }
                        "[" => {
                            tab.insert_pair("[", "]", vm);
                            return true;
                        }
                        "\"" => {
                            tab.insert_pair("\"", "\"", vm);
                            return true;
                        }
                        s if !s.is_empty() && !s.chars().any(char::is_control) => {
                            tab.insert_str(s, vm);
                            return true;
                        }
                        _ => {}
                    }
                }
                if key.len() == 1 {
                    let b = key.as_bytes()[0];
                    if b.is_ascii_graphic() {
                        let s = if m.shift {
                            key.to_ascii_uppercase()
                        } else {
                            key.to_owned()
                        };
                        tab.insert_str(&s, vm);
                        return true;
                    }
                }
                false
            }
        }
    }
}

fn line_color(line: &str, default_text: u32) -> u32 {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") {
        0x6a_99_55
    } else if trimmed.starts_with("fn ")
        || trimmed.starts_with("let ")
        || trimmed.starts_with("if ")
        || trimmed.starts_with("else")
        || trimmed.starts_with("return")
    {
        0x93_c5_fd
    } else if trimmed.contains("node.") {
        0x67_e8_f9
    } else {
        default_text
    }
}

impl Editor {
    pub fn open_in_code_editor(&mut self, path: &Path) {
        match self.code_editor.open(path.to_path_buf()) {
            Ok(()) => {
                self.cancel();
                self.canvas.cancel_drag();
                self.canvas_mode = false;
                self.code_mode = true;
                self.controls.notice = format!("Editing {}", self.code_editor.file_label());
            }
            Err(err) => {
                self.controls.notice = format!("Could not open file: {err}");
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn code_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let tab = self.code_editor.current();
        let status = if let Some(diag) = &tab.diagnostic {
            (
                format!("L{}:{} · {}", diag.line + 1, diag.col + 1, diag.message),
                0xf8_71_71,
            )
        } else {
            ("✓ Valid".into(), 0x4a_de_80)
        };
        let mut bar = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .id("code-save-btn")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(8.))
                    .py(px(3.))
                    .bg(rgb(theme.accent))
                    .text_color(rgb(0xff_ff_ff))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(|s| s.bg(rgb(0x60_a5_fa)))
                    .child("Save")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Err(err) = this.code_editor.save() {
                            this.code_editor.notice = format!("Save failed: {err}");
                        }
                        cx.notify();
                    })),
            )
            .when(tab.dirty && tab.path.is_some(), |s| {
                s.child(
                    div()
                        .id("code-revert-btn")
                        .cursor_pointer()
                        .rounded(px(6.))
                        .px(px(8.))
                        .py(px(3.))
                        .bg(rgb(0x3a_18_20))
                        .text_color(rgb(0xf8_71_71))
                        .text_size(px(11.))
                        .hover(|s| s.bg(rgb(0x52_1e_2a)))
                        .child("Revert")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Err(err) = this.code_editor.revert() {
                                this.code_editor.notice = format!("Revert failed: {err}");
                            }
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .id("code-undo-btn")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(7.))
                    .py(px(3.))
                    .bg(rgb(theme.bar))
                    .text_color(rgb(theme.muted))
                    .text_size(px(11.))
                    .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    .child("Undo")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.code_editor.undo();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("code-redo-btn")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(7.))
                    .py(px(3.))
                    .bg(rgb(theme.bar))
                    .text_color(rgb(theme.muted))
                    .text_size(px(11.))
                    .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    .child("Redo")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.code_editor.redo();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("code-docs-btn")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(7.))
                    .py(px(3.))
                    .bg(rgb(if self.code_editor.show_docs {
                        theme.accent
                    } else {
                        theme.bar
                    }))
                    .text_color(rgb(if self.code_editor.show_docs {
                        0xff_ff_ff
                    } else {
                        theme.muted
                    }))
                    .text_size(px(11.))
                    .child("API Docs")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.code_editor.show_docs = !this.code_editor.show_docs;
                        cx.notify();
                    })),
            );
        for (i, sym) in tab.symbols.iter().take(3).enumerate() {
            let target_line = sym.line;
            bar = bar.child(
                div()
                    .id(("code-sym", i))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(6.))
                    .py(px(2.))
                    .bg(rgb(theme.bar))
                    .text_size(px(10.))
                    .text_color(rgb(0x93_c5_fd))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(format!("fn {}", sym.name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.code_editor.current_mut().set_cursor(target_line, 0);
                        cx.notify();
                    })),
            );
        }
        bar.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(status.1))
                .child(status.0),
        )
    }

    fn code_tab_strip(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut strip = div()
            .flex()
            .items_center()
            .h(px(34.))
            .px(px(8.))
            .gap(px(4.))
            .bg(rgb(0x0d_0d_11))
            .border_b_1()
            .border_color(rgb(theme.border));
        for (i, tab) in self.code_editor.tabs.iter().enumerate() {
            let active = i == self.code_editor.active;
            let title = format!("{}{}", tab.file_label(), if tab.dirty { " ●" } else { "" });
            strip = strip.child(
                div()
                    .id(("code-tab", i))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(active, |s| {
                        s.bg(rgb(0x1b_1d_27))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_color(rgb(theme.text))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.code_editor.active = i;
                        cx.notify();
                    }))
                    .child(div().text_size(px(11.)).child(title))
                    .child(
                        div()
                            .id(("code-tab-x", i))
                            .cursor_pointer()
                            .px(px(3.))
                            .rounded(px(4.))
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.code_editor.close_tab(i);
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    ),
            );
        }
        strip.child(
            div()
                .id("code-tab-add")
                .cursor_pointer()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(5.))
                .text_size(px(13.))
                .text_color(rgb(theme.muted))
                .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
                .child("+")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.create_new_script();
                    cx.notify();
                })),
        )
    }

    #[allow(clippy::too_many_lines)]
    pub fn code_view(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let tab = self.code_editor.current();
        let err_line = tab.diagnostic.as_ref().map(|d| d.line);
        let find_q = self
            .code_editor
            .find_query
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(str::to_ascii_lowercase);

        let mut body = div()
            .id("code-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .bg(rgb(0x111_116))
            .py(px(10.))
            .font_family("Menlo");

        let ghost_suffix: Option<String> = tab
            .completions
            .get(tab.completion_index)
            .map(|item| {
                let first_line = item.insert_text.lines().next().unwrap_or("");
                first_line
                    .chars()
                    .skip(tab.completion_prefix_len)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty());

        for (idx, line) in tab.lines.iter().enumerate() {
            let active = idx == tab.cursor_line;
            let is_err = err_line == Some(idx);
            let is_match = find_q
                .as_deref()
                .is_some_and(|q| line.to_ascii_lowercase().contains(q));
            let color = line_color(line, theme.text);
            let line_len = line.chars().count();
            let line_content = if active {
                let b = CodeTab::byte_index(line, tab.cursor_col);
                let before = line[..b].to_owned();
                let after = line[b..].to_owned();
                let mut row_el = div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .text_size(px(13.))
                    .child(div().text_color(rgb(color)).child(before))
                    .child(div().w(px(1.5)).h(px(15.)).bg(rgb(theme.accent)));
                if let Some(ghost) = &ghost_suffix {
                    row_el = row_el.child(div().text_color(rgb(0x63_66_7a)).child(ghost.clone()));
                }
                if !after.is_empty() {
                    row_el = row_el.child(div().text_color(rgb(color)).child(after));
                }
                row_el
            } else {
                div()
                    .flex_1()
                    .text_size(px(13.))
                    .text_color(rgb(color))
                    .child(if line.is_empty() {
                        " ".into()
                    } else {
                        line.clone()
                    })
            };
            body = body.child(
                div()
                    .id(("code-line", idx))
                    .flex()
                    .items_center()
                    .w_full()
                    .px(px(12.))
                    .py(px(2.))
                    .when(is_err, |s| s.bg(rgb(0x36_16_1c)))
                    .when(is_match && !is_err, |s| s.bg(rgb(0x2c2_916)))
                    .when(active && !is_err && !is_match, |s| s.bg(rgb(0x1b_1d_27)))
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.code_editor.current_mut().set_cursor(idx, line_len);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(36.))
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(if is_err {
                                0xf8_71_71
                            } else if active {
                                theme.text
                            } else {
                                0x52_52_5e
                            }))
                            .child(format!("{}", idx + 1)),
                    )
                    .child(line_content),
            );
        }

        let mut wrap = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.code_tab_strip(cx));

        if let Some(q) = &self.code_editor.find_query {
            wrap = wrap.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.))
                    .px(px(14.))
                    .bg(rgb(0x18_19_22))
                    .border_b_1()
                    .border_color(rgb(theme.accent))
                    .text_size(px(11.))
                    .child(format!("Find: {q}|   (Enter next · Esc close)"))
                    .child(
                        div()
                            .id("code-find-close")
                            .cursor_pointer()
                            .text_color(rgb(theme.muted))
                            .child("Close")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.code_editor.find_query = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        wrap = wrap.child(body);

        if self.code_editor.show_docs {
            wrap = wrap.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .p(px(10.))
                    .bg(rgb(0x14_16_1f))
                    .border_t_1()
                    .border_color(rgb(theme.border))
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Ferrix Script (.fx) API  ·  fn _ready(node)  ·  fn _process(node, dt)")
                    .child("Properties: node.pos_x/y/z · node.base_x/y/z · node.rot_y · node.scale_x/y/z · node.emissive · node.light_intensity · node.time · node.player_dist")
                    .child("Methods: node.set_pos(x,y,z) · node.translate(dx,dy,dz) · node.rotate_y(rad) · node.collect() · sin/cos/abs/clamp/lerp"),
            );
        }

        if !tab.completions.is_empty() {
            let find_off = if self.code_editor.find_query.is_some() {
                30.0
            } else {
                0.0
            };
            #[allow(clippy::cast_precision_loss)]
            let popup_top = 48.0 + find_off + (tab.cursor_line as f32 + 1.0) * 21.0;
            #[allow(clippy::cast_precision_loss)]
            let popup_left = (48.0 + tab.cursor_col as f32 * 7.8).min(340.0);
            let mut popup = div()
                .absolute()
                .left(px(popup_left))
                .top(px(popup_top))
                .w(px(320.))
                .p(px(5.))
                .rounded(px(9.))
                .bg(rgb(0x18_18_20))
                .border_1()
                .border_color(rgb(0x32_32_40))
                .flex()
                .flex_col()
                .gap(px(2.));
            for (i, item) in tab.completions.iter().take(6).enumerate() {
                let selected = i == tab.completion_index;
                popup = popup.child(
                    div()
                        .id(("code-comp", i))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .when(selected, |s| s.bg(rgb(theme.accent)))
                        .when(!selected, |s| s.hover(|s| s.bg(rgb(theme.bar))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let active = this.code_editor.active;
                            let vm = &this.code_editor.vm;
                            this.code_editor.tabs[active].accept_completion(i, vm);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(rgb(if selected {
                                            0xe0_f2_fe
                                        } else {
                                            0x67_e8_f9
                                        }))
                                        .child(item.kind.badge()),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xff_ff_ff))
                                        .child(item.label.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(rgb(if selected { 0xe0_f2_fe } else { theme.muted }))
                                .child(item.detail.clone()),
                        ),
                );
            }
            wrap = wrap.child(popup);
        }

        if let Some(hover) = &tab.hover {
            wrap = wrap.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(28.))
                    .px(px(14.))
                    .bg(rgb(0x16_16_1d))
                    .border_t_1()
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x67_e8_f9))
                            .child(hover.signature.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child(hover.doc.clone()),
                    ),
            );
        }

        wrap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_undo_redo_revert_and_save_work() {
        let path =
            std::env::temp_dir().join(format!("ferrix-code-editor-test-{}.fx", std::process::id()));
        let original = ferrix_script::default_script_template("Cube");
        std::fs::write(&path, &original).unwrap();
        let mut ed = CodeEditor::default();
        ed.open(path.clone()).unwrap();
        assert!(ed.current().diagnostic.is_none());

        let vm = ScriptVm::new();
        ed.current_mut().insert_str("// edited ", &vm);
        assert!(ed.current().dirty);
        assert!(ed.current().lines[0].starts_with("// edited "));

        assert!(ed.undo());
        assert!(!ed.current().lines[0].starts_with("// edited "));
        assert!(ed.redo());
        assert!(ed.current().lines[0].starts_with("// edited "));

        ed.revert().unwrap();
        assert!(!ed.current().dirty);
        assert_eq!(ed.current().text(), original);

        let _ = std::fs::remove_file(&path);
    }
}
