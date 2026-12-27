use std::path::Path;

const SECRET_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_SECRET",
    "_TOKEN",
    "_PASSWORD",
    "_PASSWD",
    "_CREDENTIAL",
    "_CREDENTIALS",
    "_PRIVATE_KEY",
    "_ACCESS_KEY",
];

const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "GEMINI_",
    "GOOGLE_API",
    "GROQ_",
    "OPENROUTER_",
    "STRIPE_",
    "GITHUB_",
    "GH_",
    "NPM_",
    "PYPI_",
    "CARGO_REGISTRY_TOKEN",
    "DOCKER_",
    "AZURE_",
    "GCP_",
    "SUPABASE_",
];

const SECRET_EXACT: &[&str] = &[
    "DATABASE_URL",
    "REDIS_URL",
    "GITHUB_TOKEN",
    "NPM_TOKEN",
    "AUTH_TOKEN",
    "API_KEY",
    "SECRET_KEY",
    "JWT_SECRET",
    "PRIVATE_KEY",
    "SSH_AUTH_SOCK",
];

/// Returns `true` if `key` matches any known secret/credential environment variable pattern.
pub fn is_secret_env_var(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_EXACT.contains(&upper.as_str())
        || SECRET_SUFFIXES.iter().any(|s| upper.ends_with(s))
        || SECRET_PREFIXES.iter().any(|p| upper.starts_with(p))
}

/// Filters environment key/value pairs, stripping all secrets and jailing `HOME`/`TMPDIR`
/// to `sandbox_dir` (creating `sandbox_dir/.tmp` cleanly).
pub fn filter_env_pairs(
    vars: impl IntoIterator<Item = (String, String)>,
    sandbox_dir: &Path,
) -> Vec<(String, String)> {
    let tmp_dir = sandbox_dir.join(".tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);

    let mut out = Vec::new();
    for (key, val) in vars {
        if is_secret_env_var(&key) {
            continue;
        }
        if matches!(key.as_str(), "HOME" | "TMPDIR" | "TEMP" | "TMP") {
            continue;
        }
        if matches!(
            key.as_str(),
            "PATH" | "LANG" | "LC_ALL" | "LC_CTYPE" | "TERM" | "TZ" | "NO_COLOR" | "USER"
        ) {
            out.push((key, val));
        }
    }
    let home = sandbox_dir.display().to_string();
    let tmp = tmp_dir.display().to_string();
    out.push(("HOME".to_string(), home));
    out.push(("TMPDIR".to_string(), tmp.clone()));
    out.push(("TEMP".to_string(), tmp.clone()));
    out.push(("TMP".to_string(), tmp));
    out
}

/// Returns scrubbed host environment variables safe to pass into a sandboxed child process.
pub fn scrubbed_host_env(sandbox_dir: &Path) -> Vec<(String, String)> {
    filter_env_pairs(std::env::vars(), sandbox_dir)
}
