use std::collections::BTreeMap;
use std::path::Path;

use athena_types::SecretResolver;

/// Resolves secrets from the process environment first, then falls back to a local `.env` file.
/// This allows keys saved by `athena setup` to work immediately without manual `source .env`.
pub struct DotEnvSecretResolver {
    dotenv: BTreeMap<String, String>,
}

impl DotEnvSecretResolver {
    pub fn load(workspace_root: &Path) -> Self {
        let path = workspace_root.join(".env");
        let dotenv = if let Ok(content) = std::fs::read_to_string(path) {
            parse_dotenv(&content)
        } else {
            BTreeMap::new()
        };
        Self { dotenv }
    }
}

impl SecretResolver for DotEnvSecretResolver {
    fn resolve(&self, env_var: &str) -> Option<String> {
        if let Ok(val) = std::env::var(env_var)
            && !val.is_empty()
        {
            return Some(val);
        }
        self.dotenv.get(env_var).cloned().filter(|v| !v.is_empty())
    }
}

/// Parses standard `.env` lines (`KEY=VALUE`, `export KEY="VALUE"`, `# comment`).
pub fn parse_dotenv(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = raw_val.trim();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = &val[1..val.len() - 1];
        }
        map.insert(key.to_string(), val.to_string());
    }
    map
}

/// Writes or updates keys inside `<dir>/.env`, sets mode `0600` on Unix,
/// and ensures `.env` is listed in `<dir>/.gitignore`.
pub fn save_dotenv_keys(
    workspace_root: &Path,
    updates: &BTreeMap<String, String>,
) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let env_path = workspace_root.join(".env");
    let mut existing = if let Ok(text) = std::fs::read_to_string(&env_path) {
        parse_dotenv(&text)
    } else {
        BTreeMap::new()
    };
    for (k, v) in updates {
        existing.insert(k.clone(), v.clone());
    }

    let mut content = String::from("# Athena API keys (do not commit)\n");
    for (k, v) in existing {
        let escaped = if v.contains(' ') || v.contains('#') {
            format!("\"{v}\"")
        } else {
            v
        };
        content.push_str(&format!("{k}={escaped}\n"));
    }
    std::fs::write(&env_path, content)
        .map_err(|e| format!("failed to write {}: {e}", env_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        let _ = std::fs::set_permissions(&env_path, perms);
    }

    ensure_gitignored(workspace_root, ".env");
    Ok(())
}

fn ensure_gitignored(root: &Path, entry: &str) {
    let gitignore = root.join(".gitignore");
    let current = std::fs::read_to_string(&gitignore).unwrap_or_default();
    let already_present = current
        .lines()
        .any(|l| l.trim() == entry || l.trim() == format!("/{entry}"));
    if !already_present {
        let mut updated = current;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(entry);
        updated.push('\n');
        let _ = std::fs::write(&gitignore, updated);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_saves_dotenv_and_updates_gitignore() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parsed = parse_dotenv(
            "# comment\nexport OPENROUTER_API_KEY=\"sk-or-123\"\nGROQ_API_KEY='gsk-456'\nEMPTY=\n",
        );
        assert_eq!(
            parsed.get("OPENROUTER_API_KEY").map(String::as_str),
            Some("sk-or-123")
        );
        assert_eq!(
            parsed.get("GROQ_API_KEY").map(String::as_str),
            Some("gsk-456")
        );

        let mut updates = BTreeMap::new();
        updates.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-789".to_string());
        save_dotenv_keys(dir.path(), &updates).expect("save dotenv");

        let resolver = DotEnvSecretResolver::load(dir.path());
        assert_eq!(
            resolver.resolve("ANTHROPIC_API_KEY").as_deref(),
            Some("sk-ant-789")
        );
        let gi = std::fs::read_to_string(dir.path().join(".gitignore")).expect("gitignore");
        assert!(gi.lines().any(|l| l.trim() == ".env"));
    }
}
