//! Unified module loader for Stage-0 `fermix-cli`.
//!
//! Resolves both string-literal relative file imports (`import "../path/to/file.fmx";`)
//! and dotted module imports (`import std.sync;`), deduplicating already-loaded files
//! in dependency-first order while preserving each item's source module origin metadata.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use fermix_syntax::ast as a;
use fermix_syntax::parse_named;

/// Result of recursively loading an entry `.fmx` file and all of its imports.
#[derive(Debug, Clone)]
pub struct LoadedProgram {
    pub unified_module: a::ModuleFile,
    /// Maps top-level item names to their defining module name (e.g. `"std.sync"`).
    pub item_origins: HashMap<String, String>,
}

/// Returns `true` if any import in `module` uses a string-literal file path.
pub fn has_string_imports(module: &a::ModuleFile) -> bool {
    module.imports.iter().any(|imp| imp.file_path.is_some())
}

/// Loads `entry_path` and recursively resolves all string-literal and dotted imports.
pub fn load_program(entry_path: &Path) -> Result<LoadedProgram, String> {
    let canonical_entry = canonicalize_or_normalize(entry_path);
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut in_progress: HashSet<PathBuf> = HashSet::new();
    let mut merged_items: Vec<a::Item> = Vec::new();
    let mut item_origins: HashMap<String, String> = HashMap::new();

    let entry_module = load_recursive(
        &canonical_entry,
        &mut visited,
        &mut in_progress,
        &mut merged_items,
        &mut item_origins,
    )?;

    let unified_module = a::ModuleFile {
        module_decl: entry_module.module_decl,
        imports: Vec::new(),
        items: merged_items,
        span: entry_module.span,
    };

    Ok(LoadedProgram {
        unified_module,
        item_origins,
    })
}

fn load_recursive(
    file_path: &Path,
    visited: &mut HashSet<PathBuf>,
    in_progress: &mut HashSet<PathBuf>,
    merged_items: &mut Vec<a::Item>,
    item_origins: &mut HashMap<String, String>,
) -> Result<a::ModuleFile, String> {
    let norm = canonicalize_or_normalize(file_path);
    if visited.contains(&norm) {
        return Ok(a::ModuleFile {
            module_decl: None,
            imports: Vec::new(),
            items: Vec::new(),
            span: fermix_syntax::Span::new(0, 0),
        });
    }
    if !in_progress.insert(norm.clone()) {
        // Cycle guard: already loading this file on the active stack.
        return Ok(a::ModuleFile {
            module_decl: None,
            imports: Vec::new(),
            items: Vec::new(),
            span: fermix_syntax::Span::new(0, 0),
        });
    }

    let path_str = norm.to_string_lossy().to_string();
    let source = fs::read_to_string(&norm)
        .map_err(|e| format!("cannot read imported module `{path_str}`: {e}"))?;

    let parsed = parse_named(&path_str, &source);
    if parsed.has_errors() {
        return Err(format!(
            "syntax errors in `{path_str}`:\n{}",
            parsed.render_diagnostics_human()
        ));
    }

    let module_name = extract_module_name(&parsed.module, &norm);
    let parent_dir = norm.parent().unwrap_or_else(|| Path::new("."));

    // Resolve imports first (dependency-first topological order).
    for imp in &parsed.module.imports {
        let target_path = resolve_import_path(parent_dir, imp)?;
        let _ = load_recursive(
            &target_path,
            visited,
            in_progress,
            merged_items,
            item_origins,
        )?;
    }

    // Record item origins and append this module's items.
    for item in &parsed.module.items {
        if let Some(name) = item_name(item) {
            item_origins
                .entry(name.to_string())
                .or_insert_with(|| module_name.clone());
        }
        merged_items.push(item.clone());
    }

    in_progress.remove(&norm);
    visited.insert(norm);

    Ok(parsed.module)
}

fn resolve_import_path(parent_dir: &Path, imp: &a::ImportDecl) -> Result<PathBuf, String> {
    if let Some(ref lit) = imp.file_path {
        let raw = PathBuf::from(&lit.value);
        let candidate = if raw.is_absolute() {
            raw
        } else {
            parent_dir.join(&raw)
        };
        if candidate.is_file() {
            return Ok(canonicalize_or_normalize(&candidate));
        }
        return Err(format!(
            "imported file `{}` not found (resolved to `{}`)",
            lit.value,
            candidate.display()
        ));
    }

    let segments: Vec<&str> = imp.path.iter().map(|id| id.name.as_str()).collect();
    if segments.is_empty() {
        return Err("empty import path".to_string());
    }

    let mut rel = PathBuf::new();
    for seg in &segments {
        rel.push(seg);
    }

    let mut roots = vec![parent_dir.to_path_buf()];
    if let Some(grandparent) = parent_dir.parent() {
        roots.push(grandparent.to_path_buf());
        roots.push(grandparent.join("crates").join("fermix-std"));
    }
    roots.push(parent_dir.join("crates").join("fermix-std"));

    for root in &roots {
        let direct = root.join(&rel).with_extension("fmx");
        if direct.is_file() {
            return Ok(canonicalize_or_normalize(&direct));
        }
        let mod_file = root.join(&rel).join("mod.fmx");
        if mod_file.is_file() {
            return Ok(canonicalize_or_normalize(&mod_file));
        }
    }

    Err(format!(
        "cannot resolve module import `{}` from `{}`",
        segments.join("."),
        parent_dir.display()
    ))
}

fn extract_module_name(module: &a::ModuleFile, file_path: &Path) -> String {
    if let Some(ref decl) = module.module_decl
        && !decl.path.is_empty()
    {
        return decl
            .path
            .iter()
            .map(|id| id.name.as_str())
            .collect::<Vec<_>>()
            .join(".");
    }
    file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("module")
        .to_string()
}

fn item_name(item: &a::Item) -> Option<&str> {
    match &item.kind {
        a::ItemKind::Fn(f) => Some(f.name.name.as_str()),
        a::ItemKind::Subscript(s) => Some(s.name.name.as_str()),
        a::ItemKind::Struct(s) => Some(s.name.name.as_str()),
        a::ItemKind::Enum(e) => Some(e.name.name.as_str()),
        a::ItemKind::Interface(i) => Some(i.name.name.as_str()),
        a::ItemKind::TypeAlias(t) => Some(t.name.name.as_str()),
        a::ItemKind::Const(c) => Some(c.name.name.as_str()),
        a::ItemKind::Impl(_) | a::ItemKind::ComptimeBlock(_) => None,
    }
}

fn canonicalize_or_normalize(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
