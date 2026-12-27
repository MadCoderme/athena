use std::path::{Component, Path};

/// Vendor, build, cache, and internal directories always skipped by `search`, `list_dir`,
/// and `ast_repo_map` even when no `.gitignore` file exists.
pub const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".turbo",
    "__pycache__",
    ".venv",
    "venv",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".athena",
];

/// Returns `true` if a directory entry name matches [`DEFAULT_IGNORED_DIRS`].
pub fn is_ignored_dir_name(name: &str) -> bool {
    DEFAULT_IGNORED_DIRS.contains(&name)
}

/// Returns `true` if `path` matches Athena's default secret/credential file denylist.
///
/// Blocked by default:
/// - `.env`, `.env.*` (except `.env.example` and `.env.sample`)
/// - `*.pem`, `*.key`, `*.p12`, `*.pfx`
/// - `id_rsa*`, `id_ed25519*`
/// - `.netrc`, `.npmrc`, `credentials.json`
/// - anything inside `.git/`
pub fn is_sensitive_path(path: &Path) -> bool {
    for comp in path.components() {
        if let Component::Normal(os_name) = comp {
            let name = os_name.to_string_lossy().to_lowercase();
            if name == ".git" {
                return true;
            }
        }
    }

    let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
        return false;
    };

    if file_name == ".env.example" || file_name == ".env.sample" {
        return false;
    }

    if file_name == ".env" || file_name.starts_with(".env.") {
        return true;
    }

    if matches!(file_name.as_str(), ".netrc" | ".npmrc" | "credentials.json") {
        return true;
    }

    if file_name.starts_with("id_rsa") || file_name.starts_with("id_ed25519") {
        return true;
    }

    for ext in [".pem", ".key", ".p12", ".pfx"] {
        if file_name.ends_with(ext) {
            return true;
        }
    }

    false
}

/// Human-readable error message when a tool blocks access to a sensitive file.
pub fn sensitive_block_message(rel_path: &str) -> String {
    format!(
        "Blocked: refusing to read sensitive secret file ({rel_path}). Add explicit allow rule if intended."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_sensitive_files_and_allows_examples() {
        assert!(is_sensitive_path(Path::new(".env")));
        assert!(is_sensitive_path(Path::new("example/.env")));
        assert!(is_sensitive_path(Path::new(".env.local")));
        assert!(is_sensitive_path(Path::new(".env.production")));
        assert!(is_sensitive_path(Path::new("certs/server.pem")));
        assert!(is_sensitive_path(Path::new("certs/private.key")));
        assert!(is_sensitive_path(Path::new("keystore.p12")));
        assert!(is_sensitive_path(Path::new("cert.pfx")));
        assert!(is_sensitive_path(Path::new("id_rsa")));
        assert!(is_sensitive_path(Path::new("id_rsa.pub")));
        assert!(is_sensitive_path(Path::new("id_ed25519")));
        assert!(is_sensitive_path(Path::new(".netrc")));
        assert!(is_sensitive_path(Path::new(".npmrc")));
        assert!(is_sensitive_path(Path::new("config/credentials.json")));
        assert!(is_sensitive_path(Path::new(".git/config")));

        assert!(!is_sensitive_path(Path::new(".env.example")));
        assert!(!is_sensitive_path(Path::new("example/.env.sample")));
        assert!(!is_sensitive_path(Path::new("src/main.rs")));
        assert!(!is_sensitive_path(Path::new("README.md")));
    }
}
