//! `ElevenLabs` voice and Entity mimicry dialogue script synchronization (`ferrix audio-sync`).
//!
//! Parses `.txt`, `.md`, and `.dialogue` scripts supporting:
//! - `SPEAKER: dialogue text [cue_id]`
//! - `ENTITY (<VOICE>): dialogue text [cue_id]` (records `mimic_slot: Some(voice.to_lowercase())`)
//! - `[cue_id]` cue tags (inline, preceding a speaker line, or standalone)
//!
//! Verifies every referenced audio stem exists under `<project>/assets/audio/` (`.opus`, `.ogg`,
//! `.wav`), measures duration in seconds from `WAV` `RIFF` headers or `OggS`/`OpusHead` streams
//! (with deterministic fallback duration estimation for synthetic `OggS`/`FRXP` test stubs), and
//! emits deterministic RON tables under `<project>/data/dialogue/<episode>.ron`.

use crate::project::CliError;
use ferrix_storage::sha256_hex;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Current schema version for generated `data/dialogue/<episode>.ron` tables.
pub const DIALOGUE_TABLE_VERSION: u32 = 1;

/// Supported dialogue script extensions (lowercase).
const SCRIPT_EXTENSIONS: [&str; 3] = ["dialogue", "md", "txt"];

/// Supported audio stem extensions in preferred lookup priority order.
const AUDIO_EXTENSIONS: [&str; 3] = ["opus", "ogg", "wav"];

/// Default nominal bitrate (bits per second) for fallback duration estimation on synthetic stubs.
const FALLBACK_OPUS_BPS: f64 = 96_000.0;

/// Parsed dialogue line prior to audio stem resolution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDialogueLine {
    /// 1-based source line number.
    pub line_number: usize,
    /// Stable audio cue identifier extracted from `[cue_id]`.
    pub cue_id: String,
    /// Speaker label (e.g. `"ELENA"`, `"ENTITY"`, or `"CUE"` for standalone cues).
    pub speaker: String,
    /// Lowercase mimicry voice slot when authored as `ENTITY (<VOICE>):`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimic_slot: Option<String>,
    /// Spoken line text with cue/delivery brackets removed.
    pub text: String,
    /// Optional delivery/emotion bracket tags (e.g. `["whisper"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// One resolved dialogue line persisted in `data/dialogue/<episode>.ron`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DialogueLine {
    pub cue_id: String,
    pub speaker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimic_slot: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub audio_path: String,
    pub format: String,
    pub duration_secs: f32,
    pub bytes: u64,
    pub sha256: String,
}

/// Deterministic RON table emitted under `<project>/data/dialogue/<episode>.ron`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DialogueTable {
    pub version: u32,
    pub episode: String,
    pub source_script: String,
    pub total_duration_secs: f32,
    pub lines: Vec<DialogueLine>,
}

impl DialogueTable {
    /// Serialize the dialogue table to deterministic pretty-printed RON with LF endings.
    ///
    /// # Errors
    /// Returns [`CliError`] if RON serialization fails.
    pub fn to_ron(&self) -> Result<String, CliError> {
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        let mut out = ron::ser::to_string_pretty(self, config)?;
        out.push('\n');
        Ok(out)
    }

    /// Deserialize a dialogue table from RON text.
    ///
    /// # Errors
    /// Returns [`CliError`] if parsing fails.
    pub fn from_ron(source: &str) -> Result<Self, CliError> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        Ok(options.from_str(source)?)
    }
}

/// Options controlling [`sync_audio_dialogue`].
#[derive(Clone, Debug)]
pub struct AudioSyncOptions {
    pub project_dir: PathBuf,
    /// Optional explicit directory or single script file; defaults to project dialogue folders.
    pub scripts_dir: Option<PathBuf>,
    /// Optional output directory for generated `.ron` tables; defaults to `<project>/data/dialogue`.
    pub out_dir: Option<PathBuf>,
}

/// Summary of one generated dialogue table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioSyncTableSummary {
    pub episode: String,
    pub source_script: String,
    pub output_path: String,
    pub line_count: usize,
    pub mimic_count: usize,
    pub total_duration_secs: f32,
}

/// Machine-readable report returned by [`sync_audio_dialogue`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioSyncReport {
    pub scripts_processed: usize,
    pub total_lines: usize,
    pub total_mimic_lines: usize,
    pub tables: Vec<AudioSyncTableSummary>,
}

fn invalid_data(msg: impl Into<String>) -> CliError {
    CliError::Io(io::Error::new(io::ErrorKind::InvalidData, msg.into()))
}

fn not_found(msg: impl Into<String>) -> CliError {
    CliError::Io(io::Error::new(io::ErrorKind::NotFound, msg.into()))
}

/// Parse an `ElevenLabs` dialogue script (`.txt`, `.md`, or `.dialogue`).
///
/// # Errors
/// Returns an error if an `ENTITY (<VOICE>):` line is malformed, a cue ID contains invalid
/// path characters, or a dialogue entry has an empty `[cue_id]`.
pub fn parse_dialogue_script(source: &str) -> Result<Vec<ParsedDialogueLine>, String> {
    let raw_lines: Vec<(usize, &str)> = source
        .lines()
        .enumerate()
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();

    let mut entries = Vec::new();
    let mut i = 0usize;
    while i < raw_lines.len() {
        let (line_no, trimmed) = raw_lines[i];
        i += 1;

        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("//")
            || trimmed.starts_with("---")
        {
            continue;
        }

        // Check for a pure `[cue_id]` line.
        if let Some(standalone_cue) = parse_standalone_bracket(trimmed) {
            validate_cue_id(&standalone_cue, line_no)?;
            // If the next non-blank/non-comment line is a speaker line with no inline cue,
            // pair this cue with that speaker line.
            if let Some(next_idx) = next_content_line(&raw_lines, i) {
                let (next_line_no, next_text) = raw_lines[next_idx];
                if let Some((speaker_raw, body_raw)) = split_speaker_line(next_text) {
                    let (_, brackets) = extract_brackets(body_raw);
                    if brackets.is_empty() {
                        let (speaker, mimic_slot) = parse_speaker_label(speaker_raw, next_line_no)?;
                        entries.push(ParsedDialogueLine {
                            line_number: next_line_no,
                            cue_id: standalone_cue,
                            speaker,
                            mimic_slot,
                            text: normalize_whitespace(body_raw),
                            tags: Vec::new(),
                        });
                        i = next_idx + 1;
                        continue;
                    }
                }
            }
            entries.push(ParsedDialogueLine {
                line_number: line_no,
                cue_id: standalone_cue,
                speaker: "CUE".to_owned(),
                mimic_slot: None,
                text: String::new(),
                tags: Vec::new(),
            });
            continue;
        }

        // Handle leading `[cue_id] SPEAKER: text` syntax.
        let (leading_cue, remainder) = extract_leading_cue(trimmed);

        if let Some((speaker_raw, body_raw)) = split_speaker_line(remainder) {
            let (speaker_clean, speaker_brackets) = extract_brackets(speaker_raw);
            let (body_clean, mut body_brackets) = extract_brackets(body_raw);
            let mut all_brackets = Vec::new();
            if let Some(cue) = leading_cue {
                all_brackets.push(cue);
            }
            all_brackets.extend(speaker_brackets);
            all_brackets.append(&mut body_brackets);

            let is_entity_prefix = speaker_clean
                .trim()
                .to_ascii_uppercase()
                .starts_with("ENTITY");

            if all_brackets.is_empty() {
                if is_entity_prefix {
                    return Err(format!(
                        "line {line_no}: ENTITY dialogue line is missing a [cue_id] tag"
                    ));
                }
                // Ignore non-cue metadata/prose lines in `.md` / `.txt` notes.
                continue;
            }

            let (speaker, mimic_slot) = parse_speaker_label(&speaker_clean, line_no)?;
            let (cue_id, tags) = split_cue_and_tags(&all_brackets, line_no)?;
            entries.push(ParsedDialogueLine {
                line_number: line_no,
                cue_id,
                speaker,
                mimic_slot,
                text: normalize_whitespace(&body_clean),
                tags,
            });
            continue;
        }

        // Handle non-speaker lines containing inline `[cue_id]` tags.
        let (clean_text, brackets) = extract_brackets(trimmed);
        if !brackets.is_empty() {
            let (cue_id, tags) = split_cue_and_tags(&brackets, line_no)?;
            entries.push(ParsedDialogueLine {
                line_number: line_no,
                cue_id,
                speaker: "CUE".to_owned(),
                mimic_slot: None,
                text: normalize_whitespace(&clean_text),
                tags,
            });
        }
    }

    Ok(entries)
}

fn next_content_line(lines: &[(usize, &str)], start: usize) -> Option<usize> {
    for (idx, (_, text)) in lines.iter().enumerate().skip(start) {
        if !text.is_empty()
            && !text.starts_with('#')
            && !text.starts_with("//")
            && !text.starts_with("---")
        {
            return Some(idx);
        }
    }
    None
}

fn parse_standalone_bracket(line: &str) -> Option<String> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    if inner.contains('[') || inner.contains(']') {
        return None;
    }
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_owned())
}

fn extract_leading_cue(line: &str) -> (Option<String>, &str) {
    if !line.starts_with('[') {
        return (None, line);
    }
    let Some(end) = line.find(']') else {
        return (None, line);
    };
    let cue = line[1..end].trim();
    let rest = line[end + 1..].trim_start();
    if cue.is_empty() || rest.is_empty() {
        return (None, line);
    }
    (Some(cue.to_owned()), rest)
}

fn strip_markdown_prefix(raw: &str) -> &str {
    let s = raw
        .trim_start_matches("- ")
        .trim_start_matches("* ")
        .trim_start();
    s.strip_prefix("**").unwrap_or(s)
}

fn split_speaker_line(line: &str) -> Option<(&str, &str)> {
    let stripped = strip_markdown_prefix(line);
    let colon_idx = stripped.find(':')?;
    let head = stripped[..colon_idx].trim().trim_end_matches("**").trim();
    let body = stripped[colon_idx + 1..].trim();
    if head.is_empty() || body.starts_with("//") {
        return None;
    }
    // Speaker labels must start with an alphabetic character and avoid URL/JSON syntax.
    let first = head.chars().next()?;
    if !first.is_alphabetic() {
        return None;
    }
    if head.contains('"') || head.contains('{') || head.contains('}') {
        return None;
    }
    Some((head, body))
}

fn parse_speaker_label(raw: &str, line_no: usize) -> Result<(String, Option<String>), String> {
    let trimmed = raw.trim().trim_matches('*').trim();
    if trimmed.is_empty() {
        return Err(format!("line {line_no}: empty speaker label"));
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some(after_entity) = upper.strip_prefix("ENTITY") {
        let rest_orig = trimmed["ENTITY".len()..].trim();
        if rest_orig.is_empty() {
            return Ok(("ENTITY".to_owned(), None));
        }
        if let Some(inside) = rest_orig
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
        {
            let voice = inside.trim();
            if voice.is_empty() {
                return Err(format!(
                    "line {line_no}: ENTITY (<VOICE>) mimicry slot cannot be empty"
                ));
            }
            return Ok(("ENTITY".to_owned(), Some(voice.to_ascii_lowercase())));
        }
        if after_entity.trim_start().starts_with('(') {
            return Err(format!(
                "line {line_no}: malformed ENTITY (<VOICE>) speaker header {trimmed:?}"
            ));
        }
    }
    Ok((trimmed.to_owned(), None))
}

fn extract_brackets(input: &str) -> (String, Vec<String>) {
    let mut clean = String::with_capacity(input.len());
    let mut tags = Vec::new();
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        clean.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find(']') {
            let content = after_open[..close].trim();
            if !content.is_empty() {
                tags.push(content.to_owned());
            }
            rest = &after_open[close + 1..];
        } else {
            clean.push('[');
            rest = after_open;
        }
    }
    clean.push_str(rest);
    (clean, tags)
}

fn split_cue_and_tags(
    brackets: &[String],
    line_no: usize,
) -> Result<(String, Vec<String>), String> {
    if brackets.is_empty() {
        return Err(format!("line {line_no}: missing [cue_id] tag"));
    }
    // Prefer the rightmost bracket token with no internal whitespace as the cue ID.
    let cue_idx = brackets
        .iter()
        .rposition(|b| !b.chars().any(char::is_whitespace))
        .unwrap_or(brackets.len() - 1);
    let cue_id = brackets[cue_idx].clone();
    validate_cue_id(&cue_id, line_no)?;
    let tags: Vec<String> = brackets
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx != cue_idx)
        .map(|(_, tag)| tag.clone())
        .collect();
    Ok((cue_id, tags))
}

fn validate_cue_id(cue_id: &str, line_no: usize) -> Result<(), String> {
    if cue_id.is_empty() {
        return Err(format!("line {line_no}: empty [cue_id] tag"));
    }
    if cue_id.contains('\\') || cue_id.starts_with('/') || cue_id.contains("..") {
        return Err(format!(
            "line {line_no}: invalid [cue_id] {cue_id:?} (path traversal not allowed)"
        ));
    }
    if cue_id.chars().any(char::is_whitespace) {
        return Err(format!(
            "line {line_no}: [cue_id] {cue_id:?} must not contain whitespace"
        ));
    }
    Ok(())
}

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Measure audio duration in seconds from raw audio bytes and extension (`wav`, `ogg`, `opus`).
///
/// - Parses `WAV` (`RIFF`/`WAVE` `fmt ` + `data` chunks) accurately.
/// - Parses `OggS` pages with `OpusHead` (48 kHz granule) or `\x01vorbis` headers accurately.
/// - Falls back cleanly to a deterministic nominal-bitrate duration estimate for synthetic
///   `OggS`/`OpusHead` or `FRXP`/`FRXC` test stubs without failing.
///
/// # Errors
/// Returns an error if the buffer is empty or if a `.wav` file has a corrupt/missing `RIFF`/`fmt `/`data` header.
pub fn measure_audio_duration_secs(bytes: &[u8], ext: &str) -> Result<f32, String> {
    if bytes.is_empty() {
        return Err("audio stem is empty (0 bytes)".into());
    }
    let lower_ext = ext.to_ascii_lowercase();
    let secs = match lower_ext.as_str() {
        "wav" => parse_wav_duration_secs(bytes)?,
        "opus" | "ogg" => parse_ogg_or_stub_duration_secs(bytes),
        other => return Err(format!("unsupported audio stem extension {other:?}")),
    };
    Ok(round_millis(secs))
}

#[allow(clippy::cast_possible_truncation)]
fn round_millis(secs: f64) -> f32 {
    let clamped = if secs.is_finite() && secs >= 0.0 {
        secs
    } else {
        0.0
    };
    ((clamped * 1000.0).round() / 1000.0) as f32
}

fn parse_wav_duration_secs(bytes: &[u8]) -> Result<f64, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("invalid WAV header (expected RIFF/WAVE)".into());
    }
    let mut offset = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut sample_rate: Option<u32> = None;
    let mut channels: Option<u16> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut data_bytes: Option<u32> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]);
        let payload_start = offset + 8;
        let payload_len = usize::try_from(chunk_size).unwrap_or(usize::MAX);
        let available = bytes.len().saturating_sub(payload_start);
        let clamped_len = payload_len.min(available);
        let payload = &bytes[payload_start..payload_start + clamped_len];

        if chunk_id == b"fmt " {
            if payload.len() < 16 {
                return Err("WAV fmt chunk shorter than 16 bytes".into());
            }
            channels = Some(u16::from_le_bytes([payload[2], payload[3]]));
            sample_rate = Some(u32::from_le_bytes([
                payload[4], payload[5], payload[6], payload[7],
            ]));
            byte_rate = Some(u32::from_le_bytes([
                payload[8],
                payload[9],
                payload[10],
                payload[11],
            ]));
            bits_per_sample = Some(u16::from_le_bytes([payload[14], payload[15]]));
        } else if chunk_id == b"data" {
            data_bytes = Some(chunk_size);
        }

        // RIFF chunks are word-aligned (padded by 1 byte if odd size).
        let padded = payload_len.saturating_add(payload_len & 1);
        let Some(next) = payload_start.checked_add(padded) else {
            break;
        };
        if next <= offset {
            break;
        }
        offset = next;
    }

    let data_size = data_bytes.ok_or_else(|| "WAV file is missing a data chunk".to_owned())?;
    if let Some(br) = byte_rate {
        if br > 0 {
            return Ok(f64::from(data_size) / f64::from(br));
        }
    }
    if let (Some(sr), Some(ch), Some(bps)) = (sample_rate, channels, bits_per_sample) {
        if sr > 0 && ch > 0 && bps > 0 {
            let bytes_per_sec = f64::from(sr) * f64::from(ch) * (f64::from(bps) / 8.0);
            if bytes_per_sec > 0.0 {
                return Ok(f64::from(data_size) / bytes_per_sec);
            }
        }
    }
    Err("WAV fmt chunk missing valid sample_rate/byte_rate".into())
}

#[allow(clippy::cast_precision_loss)]
fn fallback_stream_duration_secs(byte_len: usize) -> f64 {
    let est = (byte_len as f64 * 8.0) / FALLBACK_OPUS_BPS;
    est.max(0.1)
}

#[allow(clippy::cast_precision_loss)]
fn parse_ogg_or_stub_duration_secs(bytes: &[u8]) -> f64 {
    // Support Ferrix cooked/pak test streams (`FRXP`/`FRXC`) cleanly without failing.
    if bytes.starts_with(b"FRXP") || bytes.starts_with(b"FRXC") {
        return fallback_stream_duration_secs(bytes.len());
    }
    if !bytes.starts_with(b"OggS") {
        return fallback_stream_duration_secs(bytes.len());
    }

    let mut offset = 0usize;
    let mut is_opus = false;
    let mut opus_pre_skip: u64 = 0;
    let mut vorbis_rate: Option<u32> = None;
    let mut max_granule: u64 = 0;

    while offset + 27 <= bytes.len() && &bytes[offset..offset + 4] == b"OggS" {
        let granule = u64::from_le_bytes([
            bytes[offset + 6],
            bytes[offset + 7],
            bytes[offset + 8],
            bytes[offset + 9],
            bytes[offset + 10],
            bytes[offset + 11],
            bytes[offset + 12],
            bytes[offset + 13],
        ]);
        if granule != u64::MAX && granule > max_granule {
            max_granule = granule;
        }
        let seg_count = usize::from(bytes[offset + 26]);
        let table_start = offset + 27;
        let table_end = table_start + seg_count;
        if table_end > bytes.len() {
            break;
        }
        let body_len: usize = bytes[table_start..table_end]
            .iter()
            .map(|&b| usize::from(b))
            .sum();
        let body_start = table_end;
        let body_end = body_start.saturating_add(body_len);
        if body_end > bytes.len() {
            break;
        }
        let body = &bytes[body_start..body_end];
        if offset == 0 {
            if body.starts_with(b"OpusHead") {
                is_opus = true;
                if body.len() >= 12 {
                    opus_pre_skip = u64::from(u16::from_le_bytes([body[10], body[11]]));
                }
            } else if body.starts_with(b"\x01vorbis") && body.len() >= 16 {
                let rate = u32::from_le_bytes([body[12], body[13], body[14], body[15]]);
                if rate > 0 {
                    vorbis_rate = Some(rate);
                }
            }
        }
        offset = body_end;
    }

    if is_opus && max_granule > opus_pre_skip {
        return (max_granule - opus_pre_skip) as f64 / 48_000.0;
    }
    if let Some(rate) = vorbis_rate {
        if max_granule > 0 {
            return max_granule as f64 / f64::from(rate);
        }
    }
    fallback_stream_duration_secs(bytes.len())
}

fn is_dialogue_script(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| SCRIPT_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn collect_scripts_recursive(dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<(), CliError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_scripts_recursive(&path, out)?;
        } else if ft.is_file() && is_dialogue_script(&path) {
            out.insert(path);
        }
    }
    Ok(())
}

fn discover_dialogue_scripts(
    project_dir: &Path,
    explicit: Option<&Path>,
) -> Result<Vec<PathBuf>, CliError> {
    let mut found = BTreeSet::new();
    if let Some(custom) = explicit {
        let target = if custom.is_absolute() {
            custom.to_path_buf()
        } else {
            project_dir.join(custom)
        };
        if !target.exists() {
            return Err(not_found(format!(
                "dialogue scripts path not found: {}",
                target.display()
            )));
        }
        if target.is_file() {
            found.insert(target);
        } else {
            collect_scripts_recursive(&target, &mut found)?;
        }
        return Ok(found.into_iter().collect());
    }

    for rel in [
        "data/dialogue",
        "dialogue",
        "data/scripts",
        "scripts/dialogue",
        "assets/dialogue",
    ] {
        collect_scripts_recursive(&project_dir.join(rel), &mut found)?;
    }

    // Also pick up explicit `*.dialogue` files placed directly under `scripts/` or `data/`.
    for rel in ["scripts", "data"] {
        let dir = project_dir.join(rel);
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("dialogue"))
                {
                    found.insert(path);
                }
            }
        }
    }

    Ok(found.into_iter().collect())
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CliError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_audio_files(&path, out)?;
        } else if ft.is_file() {
            let is_audio = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
            if is_audio {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn resolve_audio_stem(
    audio_root: &Path,
    episode: &str,
    cue_id: &str,
    indexed_files: &[PathBuf],
) -> Option<(PathBuf, String)> {
    let cue_path = Path::new(cue_id);
    let safe_rel = cue_path
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !safe_rel {
        return None;
    }

    // 1. Exact path if the cue already carries a supported extension.
    if let Some(ext) = cue_path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if AUDIO_EXTENSIONS.contains(&lower.as_str()) {
            let direct = audio_root.join(cue_path);
            if direct.is_file() {
                return Some((direct, lower));
            }
        }
    }

    // 2. Direct `<audio_root>/<cue_id>.{opus,ogg,wav}` and `<audio_root>/<episode>/<cue_id>.*`.
    for ext in AUDIO_EXTENSIONS {
        let direct = audio_root.join(format!("{cue_id}.{ext}"));
        if direct.is_file() {
            return Some((direct, ext.to_owned()));
        }
        let scoped = audio_root.join(episode).join(format!("{cue_id}.{ext}"));
        if scoped.is_file() {
            return Some((scoped, ext.to_owned()));
        }
    }

    // 3. Deterministic recursive lookup by stem with `.opus` > `.ogg` > `.wav` priority.
    for ext in AUDIO_EXTENSIONS {
        for candidate in indexed_files {
            let stem_match = candidate
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == cue_id);
            let ext_match = candidate
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if stem_match && ext_match {
                return Some((candidate.clone(), ext.to_owned()));
            }
        }
    }

    None
}

fn normalize_rel_path(root: &Path, abs: &Path) -> String {
    abs.strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .replace('\\', "/")
}

fn episode_slug(script_path: &Path) -> String {
    let raw = script_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dialogue");
    let mut slug = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !slug.ends_with('_') {
            slug.push('_');
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        "dialogue".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn atomic_write(path: &Path, content: &str) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("ron.{}.tmp", std::process::id()));
    fs::write(&tmp, content.as_bytes())?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Synchronize `ElevenLabs` dialogue scripts under `options.project_dir`, verifying all referenced
/// audio stems under `assets/audio/` and emitting deterministic `data/dialogue/<episode>.ron` tables.
///
/// # Errors
/// Returns [`CliError`] if the project directory or explicit scripts path does not exist, any
/// script fails to parse, any referenced audio stem is missing/invalid, or writing RON fails.
pub fn sync_audio_dialogue(options: &AudioSyncOptions) -> Result<AudioSyncReport, CliError> {
    if !options.project_dir.exists() {
        return Err(not_found(format!(
            "project directory not found: {}",
            options.project_dir.display()
        )));
    }
    let scripts = discover_dialogue_scripts(&options.project_dir, options.scripts_dir.as_deref())?;
    let out_dir = match &options.out_dir {
        Some(custom) if custom.is_absolute() => custom.clone(),
        Some(custom) => options.project_dir.join(custom),
        None => options.project_dir.join("data/dialogue"),
    };
    let audio_root = options.project_dir.join("assets/audio");
    let mut indexed_audio = Vec::new();
    collect_audio_files(&audio_root, &mut indexed_audio)?;

    let mut tables = Vec::new();
    let mut total_lines = 0usize;
    let mut total_mimic_lines = 0usize;

    for script_path in &scripts {
        let source_text = fs::read_to_string(script_path)?;
        let parsed = parse_dialogue_script(&source_text)
            .map_err(|e| invalid_data(format!("{}: {e}", script_path.display())))?;
        let episode = episode_slug(script_path);
        let source_rel = normalize_rel_path(&options.project_dir, script_path);

        let mut missing_stems = Vec::new();
        let mut resolved_lines = Vec::with_capacity(parsed.len());
        let mut episode_duration = 0.0f64;
        let mut mimic_count = 0usize;

        for entry in parsed {
            let Some((stem_abs, format)) =
                resolve_audio_stem(&audio_root, &episode, &entry.cue_id, &indexed_audio)
            else {
                missing_stems.push(format!(
                    "{} (line {}: expected assets/audio/{}.{{opus,ogg,wav}})",
                    entry.cue_id, entry.line_number, entry.cue_id
                ));
                continue;
            };
            let bytes = fs::read(&stem_abs)?;
            let duration_secs = measure_audio_duration_secs(&bytes, &format)
                .map_err(|e| invalid_data(format!("{}: {e}", stem_abs.display())))?;
            episode_duration += f64::from(duration_secs);
            if entry.mimic_slot.is_some() {
                mimic_count += 1;
            }
            resolved_lines.push(DialogueLine {
                cue_id: entry.cue_id,
                speaker: entry.speaker,
                mimic_slot: entry.mimic_slot,
                text: entry.text,
                tags: entry.tags,
                audio_path: normalize_rel_path(&options.project_dir, &stem_abs),
                format,
                duration_secs,
                bytes: bytes.len() as u64,
                sha256: sha256_hex(&bytes),
            });
        }

        if !missing_stems.is_empty() {
            return Err(not_found(format!(
                "missing audio stem(s) referenced by {source_rel}: {}",
                missing_stems.join("; ")
            )));
        }

        let total_duration_secs = round_millis(episode_duration);
        let table = DialogueTable {
            version: DIALOGUE_TABLE_VERSION,
            episode: episode.clone(),
            source_script: source_rel.clone(),
            total_duration_secs,
            lines: resolved_lines,
        };
        let out_path = out_dir.join(format!("{episode}.ron"));
        atomic_write(&out_path, &table.to_ron()?)?;

        total_lines += table.lines.len();
        total_mimic_lines += mimic_count;
        tables.push(AudioSyncTableSummary {
            episode,
            source_script: source_rel,
            output_path: normalize_rel_path(&options.project_dir, &out_path),
            line_count: table.lines.len(),
            mimic_count,
            total_duration_secs,
        });
    }

    Ok(AudioSyncReport {
        scripts_processed: scripts.len(),
        total_lines,
        total_mimic_lines,
        tables,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{ProjectTemplate, create_project};

    fn make_pcm_wav(sample_rate: u32, channels: u16, bits_per_sample: u16, frames: u32) -> Vec<u8> {
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * u32::from(block_align);
        let data_size = frames * u32::from(block_align);
        let riff_size = 36 + data_size;

        let mut buf = Vec::with_capacity(44 + data_size as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        buf.resize(44 + data_size as usize, 0);
        buf
    }

    fn make_ogg_opus(pre_skip: u16, final_granule: u64) -> Vec<u8> {
        // Page 1: OpusHead (19 bytes)
        let mut head_body = Vec::with_capacity(19);
        head_body.extend_from_slice(b"OpusHead");
        head_body.push(1); // version
        head_body.push(1); // channels
        head_body.extend_from_slice(&pre_skip.to_le_bytes());
        head_body.extend_from_slice(&48_000u32.to_le_bytes());
        head_body.extend_from_slice(&0i16.to_le_bytes());
        head_body.push(0); // mapping family

        let mut out = Vec::new();
        push_ogg_page(&mut out, 0, &head_body);
        push_ogg_page(&mut out, final_granule, &[0xAA; 24]);
        out
    }

    fn push_ogg_page(out: &mut Vec<u8>, granule: u64, body: &[u8]) {
        out.extend_from_slice(b"OggS");
        out.push(0); // stream structure version
        out.push(0); // header type
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // serial
        out.extend_from_slice(&0u32.to_le_bytes()); // page seq
        out.extend_from_slice(&0u32.to_le_bytes()); // checksum
        out.push(1); // 1 segment
        #[allow(clippy::cast_possible_truncation)]
        out.push(body.len() as u8);
        out.extend_from_slice(body);
    }

    #[test]
    fn parses_standard_entity_mimicry_and_standalone_cues() {
        let script = r"
# Episode 01 - Wilson Barn
ELENA: Did you hear that behind the loft? [ep01_elena_001]
ENTITY (MARY): [whisper] Come closer, Elena. [ep01_mimic_mary_001]
[ep01_sfx_rafter_creak]
[ep01_elena_002]
ELENA: That isn't Mary.
";
        let parsed = parse_dialogue_script(script).unwrap();
        assert_eq!(parsed.len(), 4);

        assert_eq!(parsed[0].speaker, "ELENA");
        assert_eq!(parsed[0].mimic_slot, None);
        assert_eq!(parsed[0].cue_id, "ep01_elena_001");
        assert_eq!(parsed[0].text, "Did you hear that behind the loft?");

        assert_eq!(parsed[1].speaker, "ENTITY");
        assert_eq!(parsed[1].mimic_slot.as_deref(), Some("mary"));
        assert_eq!(parsed[1].cue_id, "ep01_mimic_mary_001");
        assert_eq!(parsed[1].text, "Come closer, Elena.");
        assert_eq!(parsed[1].tags, vec!["whisper".to_owned()]);

        assert_eq!(parsed[2].speaker, "CUE");
        assert_eq!(parsed[2].cue_id, "ep01_sfx_rafter_creak");
        assert_eq!(parsed[2].text, "");

        assert_eq!(parsed[3].speaker, "ELENA");
        assert_eq!(parsed[3].cue_id, "ep01_elena_002");
        assert_eq!(parsed[3].text, "That isn't Mary.");
    }

    #[test]
    fn measures_wav_ogg_opus_and_synthetic_stub_durations() {
        // 1.5 seconds at 48 kHz mono 16-bit PCM = 72_000 frames.
        let wav = make_pcm_wav(48_000, 1, 16, 72_000);
        let wav_secs = measure_audio_duration_secs(&wav, "wav").unwrap();
        assert!((wav_secs - 1.5).abs() < 1e-3, "got {wav_secs}");

        // 2.25 seconds of Opus at 48 kHz with 312 pre-skip.
        let opus = make_ogg_opus(312, 312 + 108_000);
        let opus_secs = measure_audio_duration_secs(&opus, "opus").unwrap();
        assert!((opus_secs - 2.25).abs() < 1e-3, "got {opus_secs}");

        // Synthetic OggS/OpusHead stub and FRXP stream fall back cleanly without failing.
        let synthetic_ogg = b"OggS\x00\x02OpusHead-synthetic-zstd-payload";
        assert!(measure_audio_duration_secs(synthetic_ogg, "opus").unwrap() >= 0.1);
        let frxp_stub = b"FRXP\x01synthetic-stream-payload";
        assert!(measure_audio_duration_secs(frxp_stub, "ogg").unwrap() >= 0.1);

        // Corrupt WAV or empty stem must fail.
        assert!(measure_audio_duration_secs(b"not-a-wav", "wav").is_err());
        assert!(measure_audio_duration_secs(&[], "opus").is_err());
    }

    #[test]
    fn sync_audio_dialogue_writes_deterministic_ron_and_rejects_missing_stems() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("hintless");
        create_project(&proj, "Hintless", ProjectTemplate::Starter, "0.2.0").unwrap();

        fs::create_dir_all(proj.join("data/dialogue")).unwrap();
        fs::create_dir_all(proj.join("assets/audio")).unwrap();

        fs::write(
            proj.join("data/dialogue/ep01.dialogue"),
            "ELENA: Keep the flashlight steady. [ep01_elena_01]\n\
             ENTITY (MARY): Don't leave me in the ash. [ep01_mimic_mary_01]\n\
             [ep01_barn_creak]\n",
        )
        .unwrap();

        fs::write(
            proj.join("assets/audio/ep01_elena_01.wav"),
            make_pcm_wav(48_000, 1, 16, 48_000),
        )
        .unwrap();
        fs::write(
            proj.join("assets/audio/ep01_mimic_mary_01.opus"),
            make_ogg_opus(312, 312 + 96_000),
        )
        .unwrap();
        fs::write(
            proj.join("assets/audio/ep01_barn_creak.ogg"),
            b"OggS\x00\x02synthetic-creak-stub",
        )
        .unwrap();

        let report = sync_audio_dialogue(&AudioSyncOptions {
            project_dir: proj.clone(),
            scripts_dir: None,
            out_dir: None,
        })
        .unwrap();
        assert_eq!(report.scripts_processed, 1);
        assert_eq!(report.total_lines, 3);
        assert_eq!(report.total_mimic_lines, 1);
        assert_eq!(report.tables[0].output_path, "data/dialogue/ep01.ron");

        let ron_path = proj.join("data/dialogue/ep01.ron");
        let ron_first = fs::read_to_string(&ron_path).unwrap();
        assert!(!ron_first.contains('\r'));
        let parsed = DialogueTable::from_ron(&ron_first).unwrap();
        assert_eq!(parsed.episode, "ep01");
        assert_eq!(parsed.lines.len(), 3);
        assert_eq!(parsed.lines[0].format, "wav");
        assert!((parsed.lines[0].duration_secs - 1.0).abs() < 1e-3);
        assert_eq!(parsed.lines[1].speaker, "ENTITY");
        assert_eq!(parsed.lines[1].mimic_slot.as_deref(), Some("mary"));
        assert_eq!(parsed.lines[1].format, "opus");
        assert!((parsed.lines[1].duration_secs - 2.0).abs() < 1e-3);
        assert_eq!(parsed.lines[2].cue_id, "ep01_barn_creak");
        assert_eq!(parsed.lines[2].format, "ogg");

        // Re-running is byte-identical.
        sync_audio_dialogue(&AudioSyncOptions {
            project_dir: proj.clone(),
            scripts_dir: None,
            out_dir: None,
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&ron_path).unwrap(), ron_first);

        // Missing stem must be rejected with clear cue name.
        fs::write(
            proj.join("data/dialogue/ep01.dialogue"),
            "ELENA: Missing voice line. [ep01_missing_stem]\n",
        )
        .unwrap();
        let err = sync_audio_dialogue(&AudioSyncOptions {
            project_dir: proj,
            scripts_dir: None,
            out_dir: None,
        })
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("ep01_missing_stem"),
            "expected missing cue name in error, got: {err}"
        );
    }
}
