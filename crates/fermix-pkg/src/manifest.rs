//! Zero-dependency parser for `fermix.toml` project manifests.
//!
//! Supports `[package]`, `[ffi]`, and `[build]` sections with line-numbered errors.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::Path;

/// Parsed representation of a `fermix.toml` project manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub package: PackageConfig,
    pub ffi: FfiConfig,
    pub build: BuildConfig,
}

/// `[package]` section of `fermix.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageConfig {
    pub name: String,
    pub version: String,
    pub edition: String,
    pub entry: String,
}

impl Default for PackageConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            version: "0.1.0".to_owned(),
            edition: "0.1".to_owned(),
            entry: "src/main.fmx".to_owned(),
        }
    }
}

/// `[ffi]` section of `fermix.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FfiConfig {
    pub link_libs: Vec<String>,
    pub link_search: Vec<String>,
    pub c_headers: Vec<String>,
}

/// `[build]` section of `fermix.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildConfig {
    pub release: bool,
    pub lib: bool,
}

/// Line-numbered parse or I/O error for `fermix.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    pub line: usize,
    pub message: String,
}

impl ManifestError {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "fermix.toml:{}: {}", self.line, self.message)
        } else {
            write!(f, "fermix.toml: {}", self.message)
        }
    }
}

impl std::error::Error for ManifestError {}

/// Parses a `fermix.toml` manifest string.
pub fn parse_manifest(input: &str) -> Result<Manifest, ManifestError> {
    Manifest::parse(input)
}

impl Manifest {
    /// Reads and parses a `fermix.toml` manifest from disk.
    pub fn from_file(path: &Path) -> Result<Self, ManifestError> {
        let content = fs::read_to_string(path).map_err(|err| {
            ManifestError::new(
                0,
                format!("failed to read manifest `{}`: {err}", path.display()),
            )
        })?;
        Self::parse(&content)
    }

    /// Parses a `fermix.toml` manifest from a string slice.
    pub fn parse(input: &str) -> Result<Self, ManifestError> {
        let mut parser = ManifestParser::new(input);
        parser.parse()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Package,
    Ffi,
    Build,
}

impl Section {
    fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::Ffi => "ffi",
            Self::Build => "build",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlValue {
    Str(String),
    Bool(bool),
    StringArray(Vec<String>),
}

struct ManifestParser<'a> {
    lines: Vec<&'a str>,
    idx: usize,
}

impl<'a> ManifestParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            lines: input.lines().collect(),
            idx: 0,
        }
    }

    fn parse(&mut self) -> Result<Manifest, ManifestError> {
        let mut current_section: Option<Section> = None;
        let mut has_package_section = false;
        let mut has_package_name = false;
        let mut seen_keys: HashSet<(String, String)> = HashSet::new();

        let mut package = PackageConfig::default();
        let mut ffi = FfiConfig::default();
        let mut build = BuildConfig::default();

        while self.idx < self.lines.len() {
            let line_num = self.idx + 1;
            let raw_line = self.lines[self.idx];
            self.idx += 1;

            let stripped = strip_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }

            if stripped.starts_with('[') {
                if !stripped.ends_with(']') {
                    return Err(ManifestError::new(
                        line_num,
                        "unclosed section header (expected `]`)",
                    ));
                }
                let name = stripped[1..stripped.len() - 1].trim();
                let sec = match name {
                    "package" => {
                        has_package_section = true;
                        Section::Package
                    }
                    "ffi" => Section::Ffi,
                    "build" => Section::Build,
                    "" => {
                        return Err(ManifestError::new(line_num, "empty section header"));
                    }
                    other => {
                        return Err(ManifestError::new(
                            line_num,
                            format!("unknown manifest section `[{other}]`"),
                        ));
                    }
                };
                current_section = Some(sec);
                continue;
            }

            let Some(section) = current_section else {
                return Err(ManifestError::new(
                    line_num,
                    "key-value entry found before any `[section]` header",
                ));
            };

            let Some(eq_pos) = find_unquoted_byte(stripped, b'=') else {
                return Err(ManifestError::new(
                    line_num,
                    format!("expected `key = value`, found `{stripped}`"),
                ));
            };

            let key = stripped[..eq_pos].trim();
            if !is_valid_key(key) {
                return Err(ManifestError::new(
                    line_num,
                    format!("invalid key name `{key}`"),
                ));
            }

            if !seen_keys.insert((section.as_str().to_owned(), key.to_owned())) {
                return Err(ManifestError::new(
                    line_num,
                    format!("duplicate key `{key}` in `[{}]`", section.as_str()),
                ));
            }

            let rhs = stripped[eq_pos + 1..].trim();
            if rhs.is_empty() {
                return Err(ManifestError::new(
                    line_num,
                    format!("missing value for key `{key}`"),
                ));
            }

            let value = self.parse_value(rhs, line_num)?;

            match (section, key) {
                (Section::Package, "name") => {
                    let s = expect_string(value, key, line_num)?;
                    if s.trim().is_empty() {
                        return Err(ManifestError::new(
                            line_num,
                            "`package.name` must not be empty",
                        ));
                    }
                    package.name = s;
                    has_package_name = true;
                }
                (Section::Package, "version") => {
                    package.version = expect_string(value, key, line_num)?;
                }
                (Section::Package, "edition") => {
                    package.edition = expect_string(value, key, line_num)?;
                }
                (Section::Package, "entry") => {
                    package.entry = expect_string(value, key, line_num)?;
                }
                (Section::Ffi, "link_libs") => {
                    ffi.link_libs = expect_string_array(value, key, line_num)?;
                }
                (Section::Ffi, "link_search") => {
                    ffi.link_search = expect_string_array(value, key, line_num)?;
                }
                (Section::Ffi, "c_headers") => {
                    ffi.c_headers = expect_string_array(value, key, line_num)?;
                }
                (Section::Build, "release") => {
                    build.release = expect_bool(value, key, line_num)?;
                }
                (Section::Build, "lib") => {
                    build.lib = expect_bool(value, key, line_num)?;
                }
                (sec, other) => {
                    return Err(ManifestError::new(
                        line_num,
                        format!("unknown key `{other}` in section `[{}]`", sec.as_str()),
                    ));
                }
            }
        }

        if !has_package_section {
            return Err(ManifestError::new(
                1,
                "missing required `[package]` section",
            ));
        }
        if !has_package_name {
            return Err(ManifestError::new(
                1,
                "missing required `name` field in `[package]`",
            ));
        }

        Ok(Manifest {
            package,
            ffi,
            build,
        })
    }

    fn parse_value(
        &mut self,
        first_rhs: &str,
        start_line: usize,
    ) -> Result<TomlValue, ManifestError> {
        if first_rhs.starts_with('"') || first_rhs.starts_with('\'') {
            let (s, rest) = parse_quoted_string(first_rhs, start_line)?;
            if !rest.trim().is_empty() {
                return Err(ManifestError::new(
                    start_line,
                    format!("unexpected trailing tokens `{}` after string", rest.trim()),
                ));
            }
            return Ok(TomlValue::Str(s));
        }

        if first_rhs == "true" {
            return Ok(TomlValue::Bool(true));
        }
        if first_rhs == "false" {
            return Ok(TomlValue::Bool(false));
        }

        if first_rhs.starts_with('[') {
            let mut combined = first_rhs.to_owned();
            while !has_closing_bracket(&combined) {
                if self.idx >= self.lines.len() {
                    return Err(ManifestError::new(
                        start_line,
                        "unterminated array literal (missing `]`)",
                    ));
                }
                let next_line = strip_comment(self.lines[self.idx]).trim();
                self.idx += 1;
                if !next_line.is_empty() {
                    combined.push(' ');
                    combined.push_str(next_line);
                }
            }
            let items = parse_string_array(&combined, start_line)?;
            return Ok(TomlValue::StringArray(items));
        }

        Err(ManifestError::new(
            start_line,
            format!("invalid value `{first_rhs}` (expected string, boolean, or string array)"),
        ))
    }
}

fn expect_string(value: TomlValue, key: &str, line: usize) -> Result<String, ManifestError> {
    match value {
        TomlValue::Str(s) => Ok(s),
        _ => Err(ManifestError::new(
            line,
            format!("expected string value for `{key}`"),
        )),
    }
}

fn expect_bool(value: TomlValue, key: &str, line: usize) -> Result<bool, ManifestError> {
    match value {
        TomlValue::Bool(b) => Ok(b),
        _ => Err(ManifestError::new(
            line,
            format!("expected boolean (`true` or `false`) for `{key}`"),
        )),
    }
}

fn expect_string_array(
    value: TomlValue,
    key: &str,
    line: usize,
) -> Result<Vec<String>, ManifestError> {
    match value {
        TomlValue::StringArray(arr) => Ok(arr),
        _ => Err(ManifestError::new(
            line,
            format!("expected array of strings for `{key}`"),
        )),
    }
}

fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' => return &line[..i],
                _ => {}
            }
        }
    }
    line
}

fn find_unquoted_byte(s: &str, target: u8) -> Option<usize> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else if b == b'"' {
            in_double = true;
        } else if b == b'\'' {
            in_single = true;
        } else if b == target {
            return Some(i);
        }
    }
    None
}

fn has_closing_bracket(s: &str) -> bool {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for &b in s.as_bytes() {
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else if b == b'"' {
            in_double = true;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b']' {
            return true;
        }
    }
    false
}

fn parse_quoted_string(input: &str, line: usize) -> Result<(String, &str), ManifestError> {
    let mut chars = input.char_indices();
    let Some((_, quote)) = chars.next() else {
        return Err(ManifestError::new(line, "expected quoted string"));
    };

    if quote == '\'' {
        for (idx, ch) in chars {
            if ch == '\'' {
                return Ok((input[1..idx].to_owned(), &input[idx + 1..]));
            }
        }
        return Err(ManifestError::new(
            line,
            "unterminated single-quoted string",
        ));
    }

    if quote != '"' {
        return Err(ManifestError::new(line, "expected quoted string"));
    }

    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            match ch {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => {
                    return Err(ManifestError::new(
                        line,
                        format!("unsupported escape sequence `\\{other}`"),
                    ));
                }
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Ok((out, &input[idx + 1..]));
        } else {
            out.push(ch);
        }
    }

    Err(ManifestError::new(
        line,
        "unterminated double-quoted string",
    ))
}

fn parse_string_array(input: &str, line: usize) -> Result<Vec<String>, ManifestError> {
    let trimmed = input.trim();
    if !trimmed.starts_with('[') {
        return Err(ManifestError::new(line, "expected `[` to start array"));
    }
    let Some(close_pos) = find_unquoted_byte(trimmed, b']') else {
        return Err(ManifestError::new(line, "unterminated array literal"));
    };
    let trailing = trimmed[close_pos + 1..].trim();
    if !trailing.is_empty() {
        return Err(ManifestError::new(
            line,
            format!("unexpected trailing tokens `{trailing}` after array"),
        ));
    }

    let mut rest = trimmed[1..close_pos].trim();
    let mut items = Vec::new();
    while !rest.is_empty() {
        if !rest.starts_with('"') && !rest.starts_with('\'') {
            return Err(ManifestError::new(
                line,
                format!("expected string element in array near `{rest}`"),
            ));
        }
        let (elem, after) = parse_quoted_string(rest, line)?;
        items.push(elem);
        let after = after.trim();
        if after.is_empty() {
            break;
        }
        if let Some(next) = after.strip_prefix(',') {
            rest = next.trim();
        } else {
            return Err(ManifestError::new(
                line,
                format!("expected `,` between array elements near `{after}`"),
            ));
        }
    }

    Ok(items)
}
