//! Multi-file module resolver for Fermix projects.
//!
//! Resolves `import foo;`, `import foo.bar;`, and
//! `import foo.{a, b};` across a project directory,
//! performs cycle detection, topologically sorts modules in dependency order,
//! and merges non-conflicting items into a unified [`ResolvedProgram`].

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use fermix_syntax::ast::{ImportDecl, Item, ItemKind, ModuleFile};
use fermix_syntax::{Diagnostic, parse_named};

/// A single parsed and resolved `.fmx` module in dependency order.
#[derive(Debug, Clone)]
pub struct ResolvedModule {
    /// Canonical module name (e.g. `"math"`, `"util.math"`, or `"main"`).
    pub name: String,
    /// Absolute/canonical path to the `.fmx` source file.
    pub path: PathBuf,
    /// Parsed AST of this module file.
    pub file: ModuleFile,
    /// Direct dependency module names (in import order).
    pub dependencies: Vec<String>,
}

/// Unified multi-file compilation unit produced by module resolution.
#[derive(Debug, Clone)]
pub struct ResolvedProgram {
    /// Path to the entry `.fmx` file.
    pub entry: PathBuf,
    /// Modules in topological compilation order (dependencies before dependents; entry last).
    pub modules: Vec<ResolvedModule>,
    /// Merged non-conflicting top-level items in topological order.
    pub merged_items: Vec<Item>,
    /// Convenience unified [`ModuleFile`] combining entry metadata and `merged_items`.
    pub unified_module: ModuleFile,
}

/// Errors that can occur during multi-file module resolution.
#[derive(Debug, Clone)]
pub enum ResolveError {
    Io {
        path: PathBuf,
        message: String,
    },
    Parse {
        path: PathBuf,
        diagnostics: Vec<Diagnostic>,
        rendered: String,
    },
    ModuleNotFound {
        importer: PathBuf,
        import_path: String,
        searched: Vec<PathBuf>,
    },
    SymbolNotFound {
        importer: PathBuf,
        module: String,
        symbol: String,
    },
    DependencyCycle {
        cycle: Vec<String>,
    },
    NameConflict {
        symbol: String,
        first_module: String,
        second_module: String,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(f, "failed to read `{}`: {message}", path.display())
            }
            Self::Parse { path, rendered, .. } => {
                write!(f, "syntax error in `{}`:\n{rendered}", path.display())
            }
            Self::ModuleNotFound {
                importer,
                import_path,
                searched,
            } => {
                let paths: Vec<String> = searched.iter().map(|p| p.display().to_string()).collect();
                write!(
                    f,
                    "module `{import_path}` imported by `{}` not found (searched: {})",
                    importer.display(),
                    paths.join(", ")
                )
            }
            Self::SymbolNotFound {
                importer,
                module,
                symbol,
            } => {
                write!(
                    f,
                    "symbol `{symbol}` not found in module `{module}` (imported by `{}`)",
                    importer.display()
                )
            }
            Self::DependencyCycle { cycle } => {
                write!(f, "dependency cycle detected: {}", cycle.join(" -> "))
            }
            Self::NameConflict {
                symbol,
                first_module,
                second_module,
            } => {
                write!(
                    f,
                    "conflicting item `{symbol}` defined in both `{first_module}` and `{second_module}`"
                )
            }
        }
    }
}

impl std::error::Error for ResolveError {}

/// Resolves a Fermix project starting from `entry_path`.
pub fn resolve_entry(entry_path: &Path) -> Result<ResolvedProgram, ResolveError> {
    let canonical_entry = canonicalize_or_normalize(entry_path)?;
    let entry_dir = canonical_entry
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let mut search_roots = vec![entry_dir.clone()];
    let src_subdir = entry_dir.join("src");
    if src_subdir.is_dir() {
        search_roots.push(src_subdir);
    }

    let mut resolver = Resolver::new(search_roots);
    resolver.resolve(&canonical_entry)
}

/// Resolves a Fermix project given a project root directory and an entry file path
/// (relative to `project_dir`, e.g. `"src/main.fmx"`).
pub fn resolve_project(
    project_dir: &Path,
    entry_rel: &Path,
) -> Result<ResolvedProgram, ResolveError> {
    let entry_path = if entry_rel.is_absolute() {
        entry_rel.to_path_buf()
    } else {
        project_dir.join(entry_rel)
    };
    let canonical_entry = canonicalize_or_normalize(&entry_path)?;
    let canonical_root = canonicalize_or_normalize(project_dir)?;

    let mut search_roots = Vec::new();
    if let Some(entry_parent) = canonical_entry.parent() {
        search_roots.push(entry_parent.to_path_buf());
    }
    let root_src = canonical_root.join("src");
    if root_src.is_dir() && !search_roots.contains(&root_src) {
        search_roots.push(root_src);
    }
    if !search_roots.contains(&canonical_root) {
        search_roots.push(canonical_root);
    }

    let mut resolver = Resolver::new(search_roots);
    resolver.resolve(&canonical_entry)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

#[derive(Debug, Clone)]
enum ImportFilter {
    All,
    Selected(HashSet<String>),
}

struct Resolver {
    search_roots: Vec<PathBuf>,
    visit_state: HashMap<PathBuf, VisitState>,
    stack: Vec<(PathBuf, String)>,
    parsed_cache: HashMap<PathBuf, (String, ModuleFile)>,
    requested_symbols: HashMap<PathBuf, ImportFilter>,
    topo_modules: Vec<ResolvedModule>,
}

impl Resolver {
    fn new(search_roots: Vec<PathBuf>) -> Self {
        Self {
            search_roots,
            visit_state: HashMap::new(),
            stack: Vec::new(),
            parsed_cache: HashMap::new(),
            requested_symbols: HashMap::new(),
            topo_modules: Vec::new(),
        }
    }

    fn resolve(&mut self, entry_path: &Path) -> Result<ResolvedProgram, ResolveError> {
        self.visit(entry_path)?;

        // Merge non-conflicting items in topological order.
        let mut merged_items = Vec::new();
        let mut seen_symbols: HashMap<String, String> = HashMap::new();

        let last_idx = self.topo_modules.len().saturating_sub(1);
        for (idx, module) in self.topo_modules.iter().enumerate() {
            let is_entry = idx == last_idx;
            let filter = self.requested_symbols.get(&module.path);

            for item in &module.file.items {
                let sym_name = item_symbol_name(item);
                let is_explicitly_imported = match filter {
                    None | Some(ImportFilter::All) => true,
                    Some(ImportFilter::Selected(set)) => sym_name.is_some_and(|n| set.contains(n)),
                };

                if let Some(name) = sym_name {
                    if let Some(prev_mod) = seen_symbols.get(name) {
                        if is_entry || is_explicitly_imported {
                            return Err(ResolveError::NameConflict {
                                symbol: name.to_owned(),
                                first_module: prev_mod.clone(),
                                second_module: module.name.clone(),
                            });
                        }
                        // Non-imported helper in a selectively imported module with a colliding name: skip.
                        continue;
                    }
                    seen_symbols.insert(name.to_owned(), module.name.clone());
                }

                merged_items.push(item.clone());
            }
        }

        let entry_mod = self
            .topo_modules
            .last()
            .expect("entry module must be present");
        let unified_module = ModuleFile {
            module_decl: entry_mod.file.module_decl.clone(),
            imports: Vec::new(),
            items: merged_items.clone(),
            span: entry_mod.file.span,
        };

        Ok(ResolvedProgram {
            entry: entry_path.to_path_buf(),
            modules: self.topo_modules.clone(),
            merged_items,
            unified_module,
        })
    }

    fn visit(&mut self, file_path: &Path) -> Result<String, ResolveError> {
        if let Some(&state) = self.visit_state.get(file_path) {
            match state {
                VisitState::Visited => {
                    let (name, _) = &self.parsed_cache[file_path];
                    return Ok(name.clone());
                }
                VisitState::Visiting => {
                    let pos = self
                        .stack
                        .iter()
                        .position(|(p, _)| p == file_path)
                        .unwrap_or(0);
                    let mut cycle: Vec<String> = self.stack[pos..]
                        .iter()
                        .map(|(_, name)| name.clone())
                        .collect();
                    if let Some((_, first)) = self.stack.get(pos) {
                        cycle.push(first.clone());
                    }
                    return Err(ResolveError::DependencyCycle { cycle });
                }
            }
        }

        let (mod_name, module_file) = self.load_and_parse(file_path)?;
        self.parsed_cache.insert(
            file_path.to_path_buf(),
            (mod_name.clone(), module_file.clone()),
        );
        self.visit_state
            .insert(file_path.to_path_buf(), VisitState::Visiting);
        self.stack.push((file_path.to_path_buf(), mod_name.clone()));

        let mut deps = Vec::new();
        for import_decl in &module_file.imports {
            let (target_path, selected_syms) =
                self.resolve_import_target(file_path, import_decl)?;

            let dep_name = self.visit(&target_path)?;

            // Verify explicitly named symbols exist in the target module.
            if let Some(ref syms) = selected_syms {
                let (_, target_ast) = &self.parsed_cache[&target_path];
                let available: HashSet<&str> = target_ast
                    .items
                    .iter()
                    .filter_map(item_symbol_name)
                    .collect();
                for sym in syms {
                    if !available.contains(sym.as_str()) {
                        return Err(ResolveError::SymbolNotFound {
                            importer: file_path.to_path_buf(),
                            module: dep_name.clone(),
                            symbol: sym.clone(),
                        });
                    }
                }
                self.record_import_filter(
                    &target_path,
                    ImportFilter::Selected(syms.iter().cloned().collect()),
                );
            } else {
                self.record_import_filter(&target_path, ImportFilter::All);
            }

            if !deps.contains(&dep_name) {
                deps.push(dep_name);
            }
        }

        self.stack.pop();
        self.visit_state
            .insert(file_path.to_path_buf(), VisitState::Visited);

        self.topo_modules.push(ResolvedModule {
            name: mod_name.clone(),
            path: file_path.to_path_buf(),
            file: module_file,
            dependencies: deps,
        });

        Ok(mod_name)
    }

    fn record_import_filter(&mut self, target: &Path, filter: ImportFilter) {
        match self.requested_symbols.get_mut(target) {
            None => {
                self.requested_symbols.insert(target.to_path_buf(), filter);
            }
            Some(ImportFilter::All) => {}
            Some(existing @ ImportFilter::Selected(_)) => match filter {
                ImportFilter::All => {
                    *existing = ImportFilter::All;
                }
                ImportFilter::Selected(new_syms) => {
                    if let ImportFilter::Selected(set) = existing {
                        set.extend(new_syms);
                    }
                }
            },
        }
    }

    fn load_and_parse(&self, file_path: &Path) -> Result<(String, ModuleFile), ResolveError> {
        let raw_source = fs::read_to_string(file_path).map_err(|err| ResolveError::Io {
            path: file_path.to_path_buf(),
            message: err.to_string(),
        })?;

        let parsed = parse_named(file_path.display().to_string(), &raw_source);
        if parsed.has_errors() {
            return Err(ResolveError::Parse {
                path: file_path.to_path_buf(),
                rendered: parsed.render_diagnostics_human(),
                diagnostics: parsed.diagnostics,
            });
        }

        let name = if let Some(ref decl) = parsed.module.module_decl {
            decl.path
                .iter()
                .map(|id| id.name.as_str())
                .collect::<Vec<_>>()
                .join(".")
        } else {
            file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("module")
                .to_owned()
        };

        Ok((name, parsed.module))
    }

    fn resolve_import_target(
        &self,
        importer: &Path,
        decl: &ImportDecl,
    ) -> Result<(PathBuf, Option<Vec<String>>), ResolveError> {
        let segments: Vec<&str> = decl.path.iter().map(|id| id.name.as_str()).collect();
        if segments.is_empty() {
            return Err(ResolveError::ModuleNotFound {
                importer: importer.to_path_buf(),
                import_path: String::new(),
                searched: Vec::new(),
            });
        }

        let mut roots = Vec::new();
        if let Some(parent) = importer.parent() {
            roots.push(parent.to_path_buf());
        }
        for r in &self.search_roots {
            if !roots.contains(r) {
                roots.push(r.clone());
            }
        }

        let mut searched = Vec::new();

        // 1. Try resolving full path `a/b.fmx` or `a/b/mod.fmx`.
        if let Some(found) = find_module_file(&roots, &segments, &mut searched) {
            let selected = decl
                .items
                .as_ref()
                .map(|list| list.iter().map(|it| it.name.name.clone()).collect());
            return Ok((found, selected));
        }

        // 2. If `import foo::bar;` (no `{...}` group) and `foo/bar.fmx` doesn't exist,
        //    check if `foo.fmx` exists and treat `bar` as a symbol imported from `foo`.
        if decl.items.is_none() && segments.len() >= 2 {
            let parent_segs = &segments[..segments.len() - 1];
            let sym = segments[segments.len() - 1].to_owned();
            if let Some(found) = find_module_file(&roots, parent_segs, &mut searched) {
                return Ok((found, Some(vec![sym])));
            }
        }

        Err(ResolveError::ModuleNotFound {
            importer: importer.to_path_buf(),
            import_path: segments.join("::"),
            searched,
        })
    }
}

fn find_module_file(
    roots: &[PathBuf],
    segments: &[&str],
    searched: &mut Vec<PathBuf>,
) -> Option<PathBuf> {
    for root in roots {
        let mut rel = PathBuf::new();
        for seg in segments {
            rel.push(seg);
        }

        let direct = root.join(&rel).with_extension("fmx");
        searched.push(direct.clone());
        if direct.is_file() {
            if let Ok(canon) = canonicalize_or_normalize(&direct) {
                return Some(canon);
            }
            return Some(direct);
        }

        let mod_file = root.join(&rel).join("mod.fmx");
        searched.push(mod_file.clone());
        if mod_file.is_file() {
            if let Ok(canon) = canonicalize_or_normalize(&mod_file) {
                return Some(canon);
            }
            return Some(mod_file);
        }
    }
    None
}

fn canonicalize_or_normalize(path: &Path) -> Result<PathBuf, ResolveError> {
    fs::canonicalize(path).map_err(|err| ResolveError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    })
}

fn item_symbol_name(item: &Item) -> Option<&str> {
    match &item.kind {
        ItemKind::Fn(f) => Some(f.name.name.as_str()),
        ItemKind::Subscript(s) => Some(s.name.name.as_str()),
        ItemKind::Struct(s) => Some(s.name.name.as_str()),
        ItemKind::Enum(e) => Some(e.name.name.as_str()),
        ItemKind::Interface(i) => Some(i.name.name.as_str()),
        ItemKind::TypeAlias(t) => Some(t.name.name.as_str()),
        ItemKind::Const(c) => Some(c.name.name.as_str()),
        ItemKind::Impl(_) | ItemKind::ComptimeBlock(_) => None,
    }
}
