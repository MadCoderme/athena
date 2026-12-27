use std::path::{Component, Path, PathBuf};

use crate::ToolError;

/// Resolves a relative (or inside-root absolute) path strictly inside `root`.
/// Blocks `..` traversal and symlink escapes for both existing and not-yet-created files.
pub fn resolve_safe_path(root: &Path, raw: &str) -> Result<PathBuf, ToolError> {
    if raw.contains('\0') {
        return Err(ToolError::PathEscape("null byte in path".to_string()));
    }
    let canonical_root = root.canonicalize()?;
    let input = Path::new(raw);

    let candidate = if input.is_absolute() {
        input.to_path_buf()
    } else {
        canonical_root.join(input)
    };

    // Normalize lexical `.` and `..` components before checking filesystem symlinks.
    let mut normalized = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(ToolError::PathEscape(raw.to_string()));
                }
            }
            Component::Normal(c) => normalized.push(c),
        }
    }

    if !normalized.starts_with(&canonical_root) {
        return Err(ToolError::PathEscape(raw.to_string()));
    }

    // Walk up to the deepest existing ancestor so symlinks are fully resolved even for new files.
    let mut existing = normalized.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        // Also catch dangling symlinks pointing outside root.
        if let Ok(meta) = std::fs::symlink_metadata(&existing)
            && meta.file_type().is_symlink()
        {
            return Err(ToolError::PathEscape(format!(
                "dangling symlink rejected: {raw}"
            )));
        }
        let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
            break;
        };
        tail.push(name);
        if !existing.pop() {
            break;
        }
    }

    let mut resolved = existing.canonicalize()?;
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }

    if !resolved.starts_with(&canonical_root) {
        return Err(ToolError::PathEscape(raw.to_string()));
    }

    Ok(resolved)
}

/// Formats `abs_path` relative to `workspace_root` using forward slashes (e.g. `src/app.ts`),
/// avoiding absolute paths like `--- a//home/...` in diffs and summaries.
pub fn display_rel_path(workspace_root: &Path, abs_path: &Path, fallback: &str) -> String {
    let root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let target = abs_path
        .canonicalize()
        .unwrap_or_else(|_| abs_path.to_path_buf());
    let rel = target
        .strip_prefix(&root)
        .or_else(|_| abs_path.strip_prefix(workspace_root))
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| fallback.replace('\\', "/"));
    rel.strip_prefix("./").unwrap_or(&rel).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn allows_valid_relative_and_nested_new_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/main.rs"), "fn main() {}").expect("write");

        let existing = resolve_safe_path(root, "src/main.rs").expect("existing");
        assert!(existing.ends_with("src/main.rs"));

        let new_file = resolve_safe_path(root, "src/new_dir/mod.rs").expect("new file");
        assert!(new_file.ends_with("src/new_dir/mod.rs"));
    }

    #[test]
    fn blocks_traversal_and_outside_absolute_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        assert!(resolve_safe_path(root, "../etc/passwd").is_err());
        assert!(resolve_safe_path(root, "src/../../outside.txt").is_err());
        assert!(resolve_safe_path(root, "/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn blocks_symlink_escape() {
        let root_dir = tempfile::tempdir().expect("root tempdir");
        let outside_dir = tempfile::tempdir().expect("outside tempdir");
        let secret = outside_dir.path().join("secret.txt");
        fs::write(&secret, "top-secret").expect("write secret");

        let link = root_dir.path().join("escape_link");
        std::os::unix::fs::symlink(outside_dir.path(), &link).expect("symlink");

        assert!(resolve_safe_path(root_dir.path(), "escape_link/secret.txt").is_err());
        assert!(resolve_safe_path(root_dir.path(), "escape_link/new.txt").is_err());
    }
}
