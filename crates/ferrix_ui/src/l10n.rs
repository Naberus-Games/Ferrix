//! Deterministic localization catalog, locale fallback chains, named placeholder
//! interpolation, and pluralization rules for `ferrix_ui`.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// Maximum UTF-8 byte length for a normalized locale identifier.
pub const MAX_LOCALE_BYTES: usize = 64;
/// Maximum UTF-8 byte length for a localization key.
pub const MAX_L10N_KEY_BYTES: usize = 128;

/// Error returned when validating, parsing, or serializing localization assets.
#[derive(Debug, Error)]
pub enum L10nError {
    #[error("invalid locale identifier {0:?}")]
    InvalidLocale(String),
    #[error("invalid localization key {0:?}")]
    InvalidKey(String),
    #[error("unsupported localization catalog version {0}")]
    UnsupportedVersion(u32),
    #[error("RON parse error: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("RON write error: {0}")]
    RonWrite(#[from] ron::Error),
    #[error("JSON parse error at line {line}, column {column}: {message}")]
    JsonRead {
        line: usize,
        column: usize,
        message: String,
    },
}

/// Normalized BCP-47-style locale identifier (e.g., `en`, `es-MX`, `zh-Hant-TW`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocaleId(String);

impl LocaleId {
    /// Parse and normalize a locale tag (accepts `-` or `_` separators).
    ///
    /// Normalization follows BCP-47 casing conventions:
    /// - primary language subtag: lowercase (`en`, `es`, `zh`)
    /// - 4-letter script subtag: titlecase (`Hant`, `Latn`)
    /// - 2-letter or 3-digit region subtag: uppercase (`MX`, `US`, `419`)
    /// - other subtags: lowercase
    ///
    /// # Errors
    /// Returns [`L10nError::InvalidLocale`] if `raw` is empty, too long, or contains
    /// malformed subtags.
    pub fn new(raw: &str) -> Result<Self, L10nError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_LOCALE_BYTES {
            return Err(L10nError::InvalidLocale(raw.to_string()));
        }
        let mut normalized = String::with_capacity(trimmed.len());
        let mut parts = trimmed.split(['-', '_']);
        let Some(lang) = parts.next() else {
            return Err(L10nError::InvalidLocale(raw.to_string()));
        };
        if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(L10nError::InvalidLocale(raw.to_string()));
        }
        normalized.push_str(&lang.to_ascii_lowercase());

        for subtag in parts {
            if subtag.is_empty()
                || subtag.len() > 8
                || !subtag.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return Err(L10nError::InvalidLocale(raw.to_string()));
            }
            normalized.push('-');
            if subtag.len() == 4 && subtag.bytes().all(|b| b.is_ascii_alphabetic()) {
                let mut chars = subtag.chars();
                if let Some(first) = chars.next() {
                    normalized.push(first.to_ascii_uppercase());
                    for c in chars {
                        normalized.push(c.to_ascii_lowercase());
                    }
                }
            } else if (subtag.len() == 2 && subtag.bytes().all(|b| b.is_ascii_alphabetic()))
                || (subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit()))
            {
                normalized.push_str(&subtag.to_ascii_uppercase());
            } else {
                normalized.push_str(&subtag.to_ascii_lowercase());
            }
        }
        Ok(Self(normalized))
    }

    /// Borrow the normalized BCP-47 tag string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Primary language subtag (e.g., `"es"` for `"es-MX"`).
    #[must_use]
    pub fn language(&self) -> &str {
        self.0.split('-').next().unwrap_or(&self.0)
    }

    /// Progressive subtag fallback chain from most specific to primary language.
    ///
    /// For example, `zh-Hant-TW` yields `[zh-Hant-TW, zh-Hant, zh]`, and `es-MX`
    /// yields `[es-MX, es]`.
    #[must_use]
    pub fn fallback_chain(&self) -> Vec<Self> {
        let mut chain = vec![self.clone()];
        let mut current = self.0.as_str();
        while let Some((prefix, _)) = current.rsplit_once('-') {
            chain.push(Self(prefix.to_string()));
            current = prefix;
        }
        chain
    }
}

impl fmt::Display for LocaleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for LocaleId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for LocaleId {
    type Err = L10nError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<&str> for LocaleId {
    type Error = L10nError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Serialize for LocaleId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for LocaleId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Cardinal plural category used for `one` / `other` message selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PluralCategory {
    One,
    Other,
}

impl PluralCategory {
    /// Select the cardinal plural category for an integer count (`|count| == 1` => `One`).
    #[must_use]
    pub const fn for_count(count: i64) -> Self {
        if count.unsigned_abs() == 1 {
            Self::One
        } else {
            Self::Other
        }
    }
}

/// Single localized message entry: either a plain template or `one`/`other` plural forms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageEntry {
    Text(String),
    Plural { one: String, other: String },
}

impl MessageEntry {
    /// Create a plain (non-plural) message template.
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    /// Create a pluralized message template with `one` and `other` forms.
    #[must_use]
    pub fn plural(one: impl Into<String>, other: impl Into<String>) -> Self {
        Self::Plural {
            one: one.into(),
            other: other.into(),
        }
    }

    /// Choose the active template string for an optional plural count.
    #[must_use]
    pub fn select(&self, count: Option<i64>) -> &str {
        match self {
            Self::Text(text) => text.as_str(),
            Self::Plural { one, other } => match count.map(PluralCategory::for_count) {
                Some(PluralCategory::One) => one.as_str(),
                Some(PluralCategory::Other) | None => other.as_str(),
            },
        }
    }
}

/// Diagnostic emitted when resolving or formatting localized text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum L10nDiagnostic {
    /// Key was not found in the requested locale or any fallback locale.
    MissingKey {
        key: String,
        requested_locale: LocaleId,
        tried_locales: Vec<LocaleId>,
    },
    /// Template referenced `{placeholder}` without a matching argument.
    MissingPlaceholder { key: String, placeholder: String },
    /// Template contained unbalanced or empty braces.
    MalformedTemplate { key: String, detail: String },
}

/// Output of resolving and formatting a localization key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedText {
    /// Final formatted string (or fallback marker when missing).
    pub text: String,
    /// Locale table that satisfied the lookup, or `None` if missing everywhere.
    pub resolved_locale: Option<LocaleId>,
    /// Any diagnostics encountered during lookup or interpolation.
    pub diagnostics: Vec<L10nDiagnostic>,
}

impl ResolvedText {
    /// Returns `true` if no table in the fallback chain contained the requested key.
    #[must_use]
    pub const fn is_missing(&self) -> bool {
        self.resolved_locale.is_none()
    }
}

fn validate_key(key: &str) -> Result<(), L10nError> {
    if key.trim().is_empty() || key.len() > MAX_L10N_KEY_BYTES || key.trim() != key {
        return Err(L10nError::InvalidKey(key.to_string()));
    }
    Ok(())
}

/// Deterministic string table for a single locale.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StringTable {
    pub entries: BTreeMap<String, MessageEntry>,
}

impl StringTable {
    /// Create an empty string table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a plain text message under `key`.
    ///
    /// # Errors
    /// Returns [`L10nError::InvalidKey`] if `key` is blank, has outer whitespace, or exceeds
    /// [`MAX_L10N_KEY_BYTES`].
    pub fn insert_text(
        &mut self,
        key: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<&mut Self, L10nError> {
        let key = key.into();
        validate_key(&key)?;
        self.entries.insert(key, MessageEntry::Text(text.into()));
        Ok(self)
    }

    /// Insert a pluralized `one`/`other` message under `key`.
    ///
    /// # Errors
    /// Returns [`L10nError::InvalidKey`] if `key` is invalid.
    pub fn insert_plural(
        &mut self,
        key: impl Into<String>,
        one: impl Into<String>,
        other: impl Into<String>,
    ) -> Result<&mut Self, L10nError> {
        let key = key.into();
        validate_key(&key)?;
        self.entries.insert(
            key,
            MessageEntry::Plural {
                one: one.into(),
                other: other.into(),
            },
        );
        Ok(self)
    }

    /// Look up an entry by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&MessageEntry> {
        self.entries.get(key)
    }

    /// Returns `true` if `key` exists in this table.
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Number of entries in this table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the table has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Validate all keys in the table.
    ///
    /// # Errors
    /// Returns [`L10nError::InvalidKey`] if any key is invalid.
    pub fn validate(&self) -> Result<(), L10nError> {
        for key in self.entries.keys() {
            validate_key(key)?;
        }
        Ok(())
    }

    /// Serialize this string table to deterministic, pretty-printed RON.
    ///
    /// # Errors
    /// Returns [`L10nError`] on validation or serialization failure.
    pub fn to_ron(&self) -> Result<String, L10nError> {
        self.validate()?;
        Ok(ron::ser::to_string_pretty(self, ron_pretty_config())?)
    }

    /// Parse and validate a string table from RON text.
    ///
    /// # Errors
    /// Returns [`L10nError`] on parse or validation failure.
    pub fn from_ron(source: &str) -> Result<Self, L10nError> {
        let table: Self = ron::from_str(source)?;
        table.validate()?;
        Ok(table)
    }

    /// Serialize this string table to deterministic, pretty-printed JSON.
    ///
    /// # Errors
    /// Returns [`L10nError`] on validation failure.
    pub fn to_json(&self) -> Result<String, L10nError> {
        self.validate()?;
        let mut out = String::new();
        write_table_json(self, 0, &mut out);
        out.push('\n');
        Ok(out)
    }

    /// Parse and validate a string table from JSON text.
    ///
    /// # Errors
    /// Returns [`L10nError`] on parse or validation failure.
    pub fn from_json(source: &str) -> Result<Self, L10nError> {
        let mut parser = JsonParser::new(source);
        let table = parser.parse_string_table()?;
        parser.expect_eof()?;
        table.validate()?;
        Ok(table)
    }
}

/// Versioned multi-locale localization catalog with deterministic RON/JSON serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalizationCatalog {
    pub version: u32,
    pub default_locale: LocaleId,
    pub tables: BTreeMap<LocaleId, StringTable>,
}

impl LocalizationCatalog {
    /// Current localization catalog schema version.
    pub const VERSION: u32 = 1;

    /// Create an empty catalog with the given default fallback locale.
    #[must_use]
    pub fn new(default_locale: LocaleId) -> Self {
        Self {
            version: Self::VERSION,
            default_locale,
            tables: BTreeMap::new(),
        }
    }

    /// Insert or replace the string table for `locale`.
    pub fn insert_table(&mut self, locale: LocaleId, table: StringTable) {
        self.tables.insert(locale, table);
    }

    /// Borrow the string table for `locale`, if present.
    #[must_use]
    pub fn table(&self, locale: &LocaleId) -> Option<&StringTable> {
        self.tables.get(locale)
    }

    /// Borrow or create the string table for `locale`.
    pub fn table_mut(&mut self, locale: LocaleId) -> &mut StringTable {
        self.tables.entry(locale).or_default()
    }

    /// Validate schema version and all nested string tables.
    ///
    /// # Errors
    /// Returns [`L10nError`] if the schema version is unsupported or any table is invalid.
    pub fn validate(&self) -> Result<(), L10nError> {
        if self.version != Self::VERSION {
            return Err(L10nError::UnsupportedVersion(self.version));
        }
        for table in self.tables.values() {
            table.validate()?;
        }
        Ok(())
    }

    /// Build the ordered, deduplicated locale fallback chain for `locale`.
    ///
    /// Example: requesting `es-MX` with `default_locale = en` produces `[es-MX, es, en]`.
    #[must_use]
    pub fn fallback_chain(&self, locale: &LocaleId) -> Vec<LocaleId> {
        let mut chain = locale.fallback_chain();
        for candidate in self.default_locale.fallback_chain() {
            if !chain.contains(&candidate) {
                chain.push(candidate);
            }
        }
        chain
    }

    /// Look up `key` along `locale`'s fallback chain, returning the resolving locale and entry.
    #[must_use]
    pub fn lookup(&self, locale: &LocaleId, key: &str) -> Option<(LocaleId, &MessageEntry)> {
        for candidate in self.fallback_chain(locale) {
            if let Some(table) = self.tables.get(&candidate) {
                if let Some(entry) = table.get(key) {
                    return Some((candidate, entry));
                }
            }
        }
        None
    }

    /// Resolve a plain localized string with no interpolation arguments.
    #[must_use]
    pub fn resolve(&self, locale: &LocaleId, key: &str) -> ResolvedText {
        self.format_with_options(locale, key, None, &BTreeMap::new())
    }

    /// Resolve and interpolate a localized string with named `{placeholder}` arguments.
    #[must_use]
    pub fn format(
        &self,
        locale: &LocaleId,
        key: &str,
        args: &BTreeMap<String, String>,
    ) -> ResolvedText {
        self.format_with_options(locale, key, None, args)
    }

    /// Resolve a pluralized message (`one`/`other`) for `count` and interpolate arguments.
    ///
    /// `{count}` is automatically bound to `count.to_string()` unless explicitly provided in
    /// `args`.
    #[must_use]
    pub fn format_plural(
        &self,
        locale: &LocaleId,
        key: &str,
        count: i64,
        args: &BTreeMap<String, String>,
    ) -> ResolvedText {
        self.format_with_options(locale, key, Some(count), args)
    }

    /// Resolve and format `key` with optional plural `count` and named `args`.
    #[must_use]
    pub fn format_with_options(
        &self,
        locale: &LocaleId,
        key: &str,
        count: Option<i64>,
        args: &BTreeMap<String, String>,
    ) -> ResolvedText {
        let chain = self.fallback_chain(locale);
        for candidate in &chain {
            if let Some(table) = self.tables.get(candidate) {
                if let Some(entry) = table.get(key) {
                    let template = entry.select(count);
                    let mut diagnostics = Vec::new();
                    let text = interpolate(key, template, count, args, &mut diagnostics);
                    return ResolvedText {
                        text,
                        resolved_locale: Some(candidate.clone()),
                        diagnostics,
                    };
                }
            }
        }
        ResolvedText {
            text: format!("[missing:{key}]"),
            resolved_locale: None,
            diagnostics: vec![L10nDiagnostic::MissingKey {
                key: key.to_string(),
                requested_locale: locale.clone(),
                tried_locales: chain,
            }],
        }
    }

    /// Return sorted keys that exist in the catalog's default table (or union of all tables)
    /// but are missing directly in `locale`'s own table.
    #[must_use]
    pub fn missing_keys_for_locale(&self, locale: &LocaleId) -> Vec<String> {
        let mut all_keys = BTreeSet::new();
        for table in self.tables.values() {
            for key in table.entries.keys() {
                all_keys.insert(key.as_str());
            }
        }
        let direct = self.tables.get(locale);
        all_keys
            .into_iter()
            .filter(|key| direct.is_none_or(|t| !t.contains_key(key)))
            .map(ToString::to_string)
            .collect()
    }

    /// Return sorted keys present anywhere in the catalog that cannot be resolved for `locale`
    /// even after applying the full fallback chain.
    #[must_use]
    pub fn unresolved_keys_for_locale(&self, locale: &LocaleId) -> Vec<String> {
        let mut all_keys = BTreeSet::new();
        for table in self.tables.values() {
            for key in table.entries.keys() {
                all_keys.insert(key.as_str());
            }
        }
        all_keys
            .into_iter()
            .filter(|key| self.lookup(locale, key).is_none())
            .map(ToString::to_string)
            .collect()
    }

    /// Serialize this validated catalog to deterministic, pretty-printed RON.
    ///
    /// # Errors
    /// Returns [`L10nError`] on validation or serialization failure.
    pub fn to_ron(&self) -> Result<String, L10nError> {
        self.validate()?;
        Ok(ron::ser::to_string_pretty(self, ron_pretty_config())?)
    }

    /// Parse and validate a catalog from RON text.
    ///
    /// # Errors
    /// Returns [`L10nError`] on parse or validation failure.
    pub fn from_ron(source: &str) -> Result<Self, L10nError> {
        let catalog: Self = ron::from_str(source)?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// Serialize this validated catalog to deterministic, pretty-printed JSON.
    ///
    /// # Errors
    /// Returns [`L10nError`] on validation failure.
    pub fn to_json(&self) -> Result<String, L10nError> {
        self.validate()?;
        let mut out = String::new();
        out.push_str("{\n");
        out.push_str("  \"version\": ");
        out.push_str(&self.version.to_string());
        out.push_str(",\n");
        out.push_str("  \"default_locale\": ");
        write_json_string(self.default_locale.as_str(), &mut out);
        out.push_str(",\n");
        out.push_str("  \"tables\": {");
        if !self.tables.is_empty() {
            out.push('\n');
            for (idx, (locale, table)) in self.tables.iter().enumerate() {
                if idx > 0 {
                    out.push_str(",\n");
                }
                out.push_str("    ");
                write_json_string(locale.as_str(), &mut out);
                out.push_str(": ");
                write_table_json(table, 4, &mut out);
            }
            out.push_str("\n  ");
        }
        out.push_str("}\n}\n");
        Ok(out)
    }

    /// Parse and validate a catalog from JSON text.
    ///
    /// # Errors
    /// Returns [`L10nError`] on parse or validation failure.
    pub fn from_json(source: &str) -> Result<Self, L10nError> {
        let mut parser = JsonParser::new(source);
        let catalog = parser.parse_catalog()?;
        parser.expect_eof()?;
        catalog.validate()?;
        Ok(catalog)
    }
}

fn ron_pretty_config() -> ron::ser::PrettyConfig {
    ron::ser::PrettyConfig::new()
        .depth_limit(usize::MAX)
        .new_line("\n")
        .indentor("  ")
}

/// Interpolate `{name}` placeholders, supporting `{{` and `}}` literal braces.
fn interpolate(
    key: &str,
    template: &str,
    count: Option<i64>,
    args: &BTreeMap<String, String>,
    diagnostics: &mut Vec<L10nDiagnostic>,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == '}' {
                        closed = true;
                        break;
                    }
                    name.push(next);
                }
                if !closed {
                    diagnostics.push(L10nDiagnostic::MalformedTemplate {
                        key: key.to_string(),
                        detail: "unclosed '{' placeholder".to_string(),
                    });
                    out.push('{');
                    out.push_str(&name);
                    break;
                }
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    diagnostics.push(L10nDiagnostic::MalformedTemplate {
                        key: key.to_string(),
                        detail: "empty placeholder '{}'".to_string(),
                    });
                    out.push_str("{}");
                } else if let Some(val) = args.get(trimmed) {
                    out.push_str(val);
                } else if trimmed == "count" {
                    if let Some(n) = count {
                        out.push_str(&n.to_string());
                    } else {
                        diagnostics.push(L10nDiagnostic::MissingPlaceholder {
                            key: key.to_string(),
                            placeholder: trimmed.to_string(),
                        });
                        out.push('{');
                        out.push_str(trimmed);
                        out.push('}');
                    }
                } else {
                    diagnostics.push(L10nDiagnostic::MissingPlaceholder {
                        key: key.to_string(),
                        placeholder: trimmed.to_string(),
                    });
                    out.push('{');
                    out.push_str(trimmed);
                    out.push('}');
                }
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    diagnostics.push(L10nDiagnostic::MalformedTemplate {
                        key: key.to_string(),
                        detail: "unmatched '}' brace".to_string(),
                    });
                    out.push('}');
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn push_indent(indent: usize, out: &mut String) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn write_json_string(value: &str, out: &mut String) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_table_json(table: &StringTable, base_indent: usize, out: &mut String) {
    out.push_str("{\n");
    push_indent(base_indent + 2, out);
    out.push_str("\"entries\": {");
    if !table.entries.is_empty() {
        out.push('\n');
        for (idx, (key, entry)) in table.entries.iter().enumerate() {
            if idx > 0 {
                out.push_str(",\n");
            }
            push_indent(base_indent + 4, out);
            write_json_string(key, out);
            out.push_str(": ");
            match entry {
                MessageEntry::Text(text) => write_json_string(text, out),
                MessageEntry::Plural { one, other } => {
                    out.push_str("{\n");
                    push_indent(base_indent + 6, out);
                    out.push_str("\"one\": ");
                    write_json_string(one, out);
                    out.push_str(",\n");
                    push_indent(base_indent + 6, out);
                    out.push_str("\"other\": ");
                    write_json_string(other, out);
                    out.push('\n');
                    push_indent(base_indent + 4, out);
                    out.push('}');
                }
            }
        }
        out.push('\n');
        push_indent(base_indent + 2, out);
    }
    out.push_str("}\n");
    push_indent(base_indent, out);
    out.push('}');
}

struct JsonParser<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> JsonParser<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn err(&self, message: impl Into<String>) -> L10nError {
        L10nError::JsonRead {
            line: self.line,
            column: self.col,
            message: message.into(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\r' | '\n')) {
            self.bump();
        }
    }

    fn expect_char(&mut self, expected: char) -> Result<(), L10nError> {
        self.skip_ws();
        match self.bump() {
            Some(ch) if ch == expected => Ok(()),
            Some(other) => Err(self.err(format!("expected '{expected}', found '{other}'"))),
            None => Err(self.err(format!("expected '{expected}', found end of input"))),
        }
    }

    fn expect_eof(&mut self) -> Result<(), L10nError> {
        self.skip_ws();
        if let Some(ch) = self.peek() {
            return Err(self.err(format!("unexpected trailing character '{ch}'")));
        }
        Ok(())
    }

    fn parse_u32(&mut self) -> Result<u32, L10nError> {
        self.skip_ws();
        let start = self.pos;
        while matches!(self.peek(), Some('0'..='9')) {
            self.bump();
        }
        let slice = &self.src[start..self.pos];
        if slice.is_empty() {
            return Err(self.err("expected unsigned integer"));
        }
        if slice.len() > 1 && slice.starts_with('0') {
            return Err(self.err("leading zeros are not allowed in JSON numbers"));
        }
        slice
            .parse::<u32>()
            .map_err(|_| self.err(format!("invalid u32 value {slice:?}")))
    }

    fn parse_hex4(&mut self) -> Result<u16, L10nError> {
        let mut value = 0u16;
        for _ in 0..4 {
            let Some(ch) = self.bump() else {
                return Err(self.err("unexpected end of unicode escape"));
            };
            let digit = ch
                .to_digit(16)
                .ok_or_else(|| self.err(format!("invalid hex digit '{ch}' in unicode escape")))?;
            value = (value << 4) | u16::try_from(digit).unwrap_or(0);
        }
        Ok(value)
    }

    fn parse_string(&mut self) -> Result<String, L10nError> {
        self.expect_char('"')?;
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        return Err(self.err("unterminated escape sequence"));
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.bump() != Some('\\') || self.bump() != Some('u') {
                                    return Err(self.err("missing low surrogate in unicode escape"));
                                }
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(self.err("invalid low surrogate in unicode escape"));
                                }
                                let combined = 0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00);
                                let decoded = char::from_u32(combined)
                                    .ok_or_else(|| self.err("invalid surrogate scalar value"))?;
                                out.push(decoded);
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err(self.err("unexpected lone low surrogate"));
                            } else {
                                let decoded = char::from_u32(u32::from(code))
                                    .ok_or_else(|| self.err("invalid unicode scalar value"))?;
                                out.push(decoded);
                            }
                        }
                        other => {
                            return Err(self.err(format!("unsupported escape '\\{other}'")));
                        }
                    }
                }
                c if (c as u32) < 0x20 => {
                    return Err(self.err("unescaped control character in JSON string"));
                }
                c => out.push(c),
            }
        }
        Err(self.err("unterminated JSON string"))
    }

    fn parse_object<F>(&mut self, mut on_field: F) -> Result<(), L10nError>
    where
        F: FnMut(&mut Self, String) -> Result<(), L10nError>,
    {
        self.expect_char('{')?;
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(());
        }
        let mut seen = BTreeSet::new();
        loop {
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                return Err(self.err(format!("duplicate JSON key {key:?}")));
            }
            self.expect_char(':')?;
            on_field(self, key)?;
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    return Ok(());
                }
                Some(other) => {
                    return Err(self.err(format!("expected ',' or '}}', found '{other}'")));
                }
                None => return Err(self.err("unterminated JSON object")),
            }
        }
    }

    fn parse_message_entry(&mut self) -> Result<MessageEntry, L10nError> {
        self.skip_ws();
        match self.peek() {
            Some('"') => Ok(MessageEntry::Text(self.parse_string()?)),
            Some('{') => {
                let mut one = None;
                let mut other = None;
                self.parse_object(|p, field| match field.as_str() {
                    "one" => {
                        one = Some(p.parse_string()?);
                        Ok(())
                    }
                    "other" => {
                        other = Some(p.parse_string()?);
                        Ok(())
                    }
                    unknown => Err(p.err(format!("unknown plural field {unknown:?}"))),
                })?;
                let one = one.ok_or_else(|| self.err("plural entry missing 'one' field"))?;
                let other = other.ok_or_else(|| self.err("plural entry missing 'other' field"))?;
                Ok(MessageEntry::Plural { one, other })
            }
            Some(ch) => Err(self.err(format!("expected string or plural object, found '{ch}'"))),
            None => Err(self.err("unexpected end of input parsing message entry")),
        }
    }

    fn parse_string_table(&mut self) -> Result<StringTable, L10nError> {
        let mut entries = None;
        self.parse_object(|p, field| match field.as_str() {
            "entries" => {
                let mut map = BTreeMap::new();
                p.parse_object(|inner, key| {
                    let entry = inner.parse_message_entry()?;
                    map.insert(key, entry);
                    Ok(())
                })?;
                entries = Some(map);
                Ok(())
            }
            unknown => Err(p.err(format!("unknown StringTable field {unknown:?}"))),
        })?;
        let entries = entries.ok_or_else(|| self.err("StringTable missing 'entries' field"))?;
        Ok(StringTable { entries })
    }

    fn parse_catalog(&mut self) -> Result<LocalizationCatalog, L10nError> {
        let mut version = None;
        let mut default_locale = None;
        let mut tables = None;
        self.parse_object(|p, field| match field.as_str() {
            "version" => {
                version = Some(p.parse_u32()?);
                Ok(())
            }
            "default_locale" => {
                let raw = p.parse_string()?;
                default_locale = Some(LocaleId::new(&raw)?);
                Ok(())
            }
            "tables" => {
                let mut map = BTreeMap::new();
                p.parse_object(|inner, locale_raw| {
                    let locale = LocaleId::new(&locale_raw)?;
                    if map.contains_key(&locale) {
                        return Err(inner.err(format!(
                            "duplicate normalized locale key {:?}",
                            locale.as_str()
                        )));
                    }
                    let table = inner.parse_string_table()?;
                    map.insert(locale, table);
                    Ok(())
                })?;
                tables = Some(map);
                Ok(())
            }
            unknown => Err(p.err(format!("unknown LocalizationCatalog field {unknown:?}"))),
        })?;
        Ok(LocalizationCatalog {
            version: version.ok_or_else(|| self.err("catalog missing 'version' field"))?,
            default_locale: default_locale
                .ok_or_else(|| self.err("catalog missing 'default_locale' field"))?,
            tables: tables.ok_or_else(|| self.err("catalog missing 'tables' field"))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_catalog() -> LocalizationCatalog {
        let en = LocaleId::new("en").unwrap();
        let es = LocaleId::new("es").unwrap();
        let es_mx = LocaleId::new("es_mx").unwrap();

        let mut english = StringTable::new();
        english
            .insert_text("hud.greeting", "Hello, {name}!")
            .unwrap()
            .insert_text("hud.literal", "Use {{braces}} for {name}")
            .unwrap()
            .insert_plural("hud.ammo", "{count} shell left", "{count} shells left")
            .unwrap()
            .insert_text("hud.only_en", "English fallback")
            .unwrap();

        let mut spanish = StringTable::new();
        spanish
            .insert_text("hud.greeting", "¡Hola, {name}!")
            .unwrap()
            .insert_plural("hud.ammo", "{count} cartucho", "{count} cartuchos")
            .unwrap();

        let mut mexican = StringTable::new();
        mexican
            .insert_text("hud.greeting", "¡Qué onda, {name}!")
            .unwrap();

        let mut catalog = LocalizationCatalog::new(en.clone());
        catalog.insert_table(en, english);
        catalog.insert_table(es, spanish);
        catalog.insert_table(es_mx, mexican);
        catalog
    }

    #[test]
    fn locale_normalization_and_fallback_chain() {
        let loc = LocaleId::new("zh_hant_tw").unwrap();
        assert_eq!(loc.as_str(), "zh-Hant-TW");
        assert_eq!(loc.language(), "zh");
        let chain: Vec<String> = loc
            .fallback_chain()
            .into_iter()
            .map(|l| l.to_string())
            .collect();
        assert_eq!(chain, vec!["zh-Hant-TW", "zh-Hant", "zh"]);

        let es_mx = LocaleId::new("ES-mx").unwrap();
        assert_eq!(es_mx.as_str(), "es-MX");

        assert!(LocaleId::new("").is_err());
        assert!(LocaleId::new("e").is_err());
        assert!(LocaleId::new("en--US").is_err());
        assert!(LocaleId::new("en-US!").is_err());
    }

    #[test]
    fn catalog_fallback_chain_interpolation_pluralization_and_diagnostics() {
        let catalog = sample_catalog();
        let es_mx = LocaleId::new("es-MX").unwrap();
        let mut args = BTreeMap::new();
        args.insert("name".to_string(), "Elena".to_string());

        // Direct hit in es-MX
        let direct = catalog.format(&es_mx, "hud.greeting", &args);
        assert_eq!(direct.text, "¡Qué onda, Elena!");
        assert_eq!(
            direct.resolved_locale,
            Some(LocaleId::new("es-MX").unwrap())
        );
        assert_eq!(direct.diagnostics, []);

        // Falls back es-MX -> es for plural
        let one = catalog.format_plural(&es_mx, "hud.ammo", 1, &BTreeMap::new());
        assert_eq!(one.text, "1 cartucho");
        assert_eq!(one.resolved_locale, Some(LocaleId::new("es").unwrap()));
        assert_eq!(one.diagnostics, []);

        let zero = catalog.format_plural(&es_mx, "hud.ammo", 0, &BTreeMap::new());
        assert_eq!(zero.text, "0 cartuchos");

        let many = catalog.format_plural(&es_mx, "hud.ammo", 5, &BTreeMap::new());
        assert_eq!(many.text, "5 cartuchos");

        // Falls back es-MX -> es -> en
        let fallback_en = catalog.resolve(&es_mx, "hud.only_en");
        assert_eq!(fallback_en.text, "English fallback");
        assert_eq!(
            fallback_en.resolved_locale,
            Some(LocaleId::new("en").unwrap())
        );
        assert_eq!(fallback_en.diagnostics, []);

        // Escaped braces
        let escaped = catalog.format(&es_mx, "hud.literal", &args);
        assert_eq!(escaped.text, "Use {braces} for Elena");
        assert_eq!(escaped.diagnostics, []);

        // Missing placeholder diagnostic
        let missing_arg = catalog.format(&es_mx, "hud.greeting", &BTreeMap::new());
        assert_eq!(missing_arg.text, "¡Qué onda, {name}!");
        assert_eq!(
            missing_arg.diagnostics,
            vec![L10nDiagnostic::MissingPlaceholder {
                key: "hud.greeting".to_string(),
                placeholder: "name".to_string(),
            }]
        );

        // Missing key diagnostic records full tried chain
        let missing = catalog.resolve(&es_mx, "hud.nonexistent");
        assert!(missing.is_missing());
        assert_eq!(missing.text, "[missing:hud.nonexistent]");
        assert_eq!(
            missing.diagnostics,
            vec![L10nDiagnostic::MissingKey {
                key: "hud.nonexistent".to_string(),
                requested_locale: es_mx.clone(),
                tried_locales: vec![
                    LocaleId::new("es-MX").unwrap(),
                    LocaleId::new("es").unwrap(),
                    LocaleId::new("en").unwrap(),
                ],
            }]
        );

        // Audit missing keys directly on es-MX
        assert_eq!(
            catalog.missing_keys_for_locale(&es_mx),
            vec!["hud.ammo", "hud.literal", "hud.only_en"]
        );
        assert_eq!(
            catalog.unresolved_keys_for_locale(&es_mx),
            Vec::<String>::new()
        );
    }

    #[test]
    fn ron_and_json_round_trip_are_byte_identical() {
        let catalog = sample_catalog();

        let ron_a = catalog.to_ron().unwrap();
        let from_ron = LocalizationCatalog::from_ron(&ron_a).unwrap();
        assert_eq!(catalog, from_ron);
        assert_eq!(ron_a, from_ron.to_ron().unwrap());

        let json_a = catalog.to_json().unwrap();
        let from_json = LocalizationCatalog::from_json(&json_a).unwrap();
        assert_eq!(catalog, from_json);
        assert_eq!(json_a, from_json.to_json().unwrap());

        // StringTable round-trip in both formats with special characters and unicode escapes
        let mut table = StringTable::new();
        table
            .insert_text("escaped", "Line1\nLine2\t\"quoted\"\\slash\u{1F3AE}")
            .unwrap()
            .insert_plural("items", "{count} item", "{count} items")
            .unwrap();
        let t_ron = table.to_ron().unwrap();
        assert_eq!(table, StringTable::from_ron(&t_ron).unwrap());
        let t_json = table.to_json().unwrap();
        assert_eq!(table, StringTable::from_json(&t_json).unwrap());

        // Verify JSON unicode surrogate pair decoding
        let surrogate_json = r#"{"entries":{"pad":"Emoji \uD83C\uDFAE"}}"#;
        let parsed = StringTable::from_json(surrogate_json).unwrap();
        assert_eq!(
            parsed.get("pad"),
            Some(&MessageEntry::Text("Emoji \u{1F3AE}".to_string()))
        );
    }

    #[test]
    fn json_parser_rejects_malformed_and_duplicate_inputs() {
        assert!(StringTable::from_json(r#"{"entries":{"a":"1","a":"2"}}"#).is_err());
        assert!(StringTable::from_json(r#"{"unknown":{}}"#).is_err());
        assert!(StringTable::from_json(r#"{"entries":{"a":{"one":"x"}}}"#).is_err());
        assert!(
            LocalizationCatalog::from_json(r#"{"version":99,"default_locale":"en","tables":{}}"#)
                .is_err()
        );
    }
}
