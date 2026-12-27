use std::path::{Path, PathBuf};

use athena_skills::slugify;
use athena_types::{ExtensionTrustCard, InstalledExtensionRecord};
use chrono::Utc;
use tempfile::TempDir;

use crate::ExtError;
use crate::importer::{ExtensionBundle, load_extension_bundle};
use crate::scanner::build_trust_card;

pub const EXT_META_FILENAME: &str = ".athena-ext-meta.json";

/// Parsed extension install target supporting deep links, GitHub specs, local paths, and registry names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionSource {
    GitHub {
        repo: String,
        sha: Option<String>,
        subpath: Option<String>,
    },
    Local {
        path: PathBuf,
    },
    RegistryName {
        name: String,
    },
}

/// Parses:
/// - `athena://ext/install?repo=owner/repo&sha=<commit>` (optional `&path=...`)
/// - `github:owner/repo[@sha]` or `https://github.com/owner/repo`
/// - Local paths (`./...`, `../...`, `/...`, or existing dirs)
/// - Bare registry slug names
pub fn parse_extension_source(raw: &str) -> Result<ExtensionSource, ExtError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ExtError::InvalidSource("empty extension source".into()));
    }

    if let Some(rest) = trimmed.strip_prefix("athena://ext/install") {
        let query = rest.strip_prefix('?').unwrap_or("");
        let mut repo = None;
        let mut sha = None;
        let mut subpath = None;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            if let Some((k, v)) = pair.split_once('=') {
                let decoded = percent_decode(v);
                match k {
                    "repo" => repo = Some(decoded),
                    "sha" | "ref" => sha = Some(decoded),
                    "path" => subpath = Some(decoded),
                    _ => {}
                }
            }
        }
        let repo = repo.ok_or_else(|| {
            ExtError::InvalidSource(format!(
                "missing `repo=` parameter in deep link `{trimmed}`"
            ))
        })?;
        validate_repo_slug(&repo)?;
        return Ok(ExtensionSource::GitHub { repo, sha, subpath });
    }

    if let Some(rest) = trimmed.strip_prefix("github:") {
        let (repo, sha) = match rest.split_once('@') {
            Some((r, s)) => (r.trim().to_string(), Some(s.trim().to_string())),
            None => (rest.trim().to_string(), None),
        };
        validate_repo_slug(&repo)?;
        return Ok(ExtensionSource::GitHub {
            repo,
            sha,
            subpath: None,
        });
    }

    if let Some(rest) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
    {
        let clean = rest
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .to_string();
        let parts: Vec<&str> = clean.split('/').collect();
        if parts.len() < 2 {
            return Err(ExtError::InvalidSource(format!(
                "invalid GitHub URL `{trimmed}`"
            )));
        }
        let repo = format!("{}/{}", parts[0], parts[1]);
        validate_repo_slug(&repo)?;
        return Ok(ExtensionSource::GitHub {
            repo,
            sha: None,
            subpath: None,
        });
    }

    if trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with('/')
        || Path::new(trimmed).is_dir()
    {
        return Ok(ExtensionSource::Local {
            path: PathBuf::from(trimmed),
        });
    }

    Ok(ExtensionSource::RegistryName {
        name: slugify(trimmed),
    })
}

fn validate_repo_slug(repo: &str) -> Result<(), ExtError> {
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || p.contains("..")
                || !p
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    {
        return Err(ExtError::InvalidSource(format!(
            "invalid GitHub repository slug `{repo}` (expected owner/repo)"
        )));
    }
    Ok(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Isolated staged extension awaiting HITL Trust Card approval.
/// Deleting/dropping discards the staging directory cleanly.
pub struct StagedExtension {
    temp_dir: Option<TempDir>,
    source_dir: PathBuf,
    pub bundle: ExtensionBundle,
    pub source_label: String,
    pub commit_sha: Option<String>,
    pub trusted: bool,
    pub trust_card: ExtensionTrustCard,
}

impl StagedExtension {
    /// Stages a local directory by copying into an isolated temp directory (or referencing
    /// the original path for symlink `--link` mode) and running the security scanner.
    pub fn stage_local(
        src_dir: &Path,
        source_label: &str,
        commit_sha: Option<String>,
        trusted: bool,
        link_mode: bool,
    ) -> Result<Self, ExtError> {
        let abs = src_dir.canonicalize().map_err(|e| {
            ExtError::NotFound(format!("cannot access `{}`: {e}", src_dir.display()))
        })?;
        let (temp_dir, inspect_dir) = if link_mode {
            (None, abs.clone())
        } else {
            let td = TempDir::new()?;
            copy_dir_filtered(&abs, td.path())?;
            let path = td.path().to_path_buf();
            (Some(td), path)
        };
        let bundle = load_extension_bundle(&inspect_dir)?;
        let trust_card = build_trust_card(&bundle, source_label, commit_sha.clone(), trusted);
        Ok(Self {
            temp_dir,
            source_dir: abs,
            bundle,
            source_label: source_label.to_string(),
            commit_sha,
            trusted,
            trust_card,
        })
    }

    /// Downloads a GitHub repository via `git clone --depth 1` into a temp staging dir
    /// and resolves its exact pinned commit SHA before scanning.
    pub async fn stage_github(
        repo: &str,
        sha: Option<&str>,
        subpath: Option<&str>,
        trusted_orgs: &[String],
    ) -> Result<Self, ExtError> {
        validate_repo_slug(repo)?;
        let td = TempDir::new()?;
        let url = format!("https://github.com/{repo}.git");
        let clone_status = tokio::process::Command::new("git")
            .args(["clone", "--depth", "1", &url])
            .arg(td.path().join("repo"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .await?;
        if !clone_status.status.success() {
            let err = String::from_utf8_lossy(&clone_status.stderr);
            return Err(ExtError::Install(format!(
                "git clone failed for `{repo}`: {}",
                err.trim()
            )));
        }

        let repo_dir = td.path().join("repo");
        if let Some(target_sha) = sha {
            let _ = tokio::process::Command::new("git")
                .args(["fetch", "--depth", "1", "origin", target_sha])
                .current_dir(&repo_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
            let checkout = tokio::process::Command::new("git")
                .args(["checkout", target_sha])
                .current_dir(&repo_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output()
                .await?;
            if !checkout.status.success() {
                let err = String::from_utf8_lossy(&checkout.stderr);
                return Err(ExtError::Install(format!(
                    "failed to checkout commit `{target_sha}` in `{repo}`: {}",
                    err.trim()
                )));
            }
        }

        let rev_out = tokio::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo_dir)
            .output()
            .await?;
        let resolved_sha = if rev_out.status.success() {
            Some(String::from_utf8_lossy(&rev_out.stdout).trim().to_string())
        } else {
            sha.map(String::from)
        };

        let inspect_dir = match subpath {
            Some(sp) => crate::importer::safe_subpath(&repo_dir, sp)?,
            None => repo_dir.clone(),
        };
        let bundle = load_extension_bundle(&inspect_dir)?;
        let trusted = trusted_orgs.iter().any(|org| {
            org.eq_ignore_ascii_case(repo)
                || repo
                    .split('/')
                    .next()
                    .is_some_and(|owner| org.eq_ignore_ascii_case(owner))
        });
        let source_label = format!("github:{repo}");
        let trust_card = build_trust_card(&bundle, &source_label, resolved_sha.clone(), trusted);
        Ok(Self {
            temp_dir: Some(td),
            source_dir: inspect_dir,
            bundle,
            source_label,
            commit_sha: resolved_sha,
            trusted,
            trust_card,
        })
    }

    /// Commits the staged extension into `target_extensions_root/<id>` (copying atomically
    /// or creating a symlink when `linked = true`).
    pub fn commit(
        self,
        target_extensions_root: &Path,
        linked: bool,
    ) -> Result<InstalledExtensionRecord, ExtError> {
        std::fs::create_dir_all(target_extensions_root)?;
        let id = slugify(&self.bundle.manifest.extension.id);
        if id.is_empty() {
            return Err(ExtError::InvalidManifest("empty extension id".into()));
        }
        let dest = target_extensions_root.join(&id);
        if dest.exists() || dest.symlink_metadata().is_ok() {
            if dest
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                let _ = std::fs::remove_file(&dest);
            } else {
                let _ = std::fs::remove_dir_all(&dest);
            }
        }

        let record = InstalledExtensionRecord {
            id: id.clone(),
            name: self.bundle.manifest.extension.name.clone(),
            version: self.bundle.manifest.extension.version.clone(),
            source: self.source_label.clone(),
            format: self.bundle.format,
            commit_sha: self.commit_sha.clone(),
            enabled: true,
            linked,
            trusted: self.trusted,
            installed_at: Utc::now(),
        };

        if linked {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&self.source_dir, &dest)?;
            #[cfg(not(unix))]
            copy_dir_filtered(&self.source_dir, &dest)?;
            // Persist metadata sidecar next to symlink so we don't dirty user's dev repo.
            let sidecar = target_extensions_root.join(format!("{id}.meta.json"));
            std::fs::write(&sidecar, serde_json::to_string_pretty(&record)?)?;
        } else {
            let tmp = target_extensions_root.join(format!(".staging-{id}"));
            if tmp.exists() {
                std::fs::remove_dir_all(&tmp)?;
            }
            copy_dir_filtered(&self.bundle.root_dir, &tmp)?;
            std::fs::write(
                tmp.join(EXT_META_FILENAME),
                serde_json::to_string_pretty(&record)?,
            )?;
            std::fs::rename(&tmp, &dest)?;
        }

        drop(self.temp_dir);
        Ok(record)
    }

    /// Explicitly discards staging temp files.
    pub fn discard(self) {
        drop(self);
    }
}

/// Removes an installed extension by ID from the supplied extension root directories.
pub fn remove_extension(id: &str, roots: &[PathBuf]) -> Result<Option<PathBuf>, ExtError> {
    let clean = slugify(id);
    if clean.is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(ExtError::InvalidPath(format!(
            "invalid extension id `{id}`"
        )));
    }
    for root in roots {
        let cand = root.join(&clean);
        if cand
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            std::fs::remove_file(&cand)?;
            let sidecar = root.join(format!("{clean}.meta.json"));
            if sidecar.exists() {
                let _ = std::fs::remove_file(&sidecar);
            }
            return Ok(Some(cand));
        }
        if cand.is_dir() {
            std::fs::remove_dir_all(&cand)?;
            return Ok(Some(cand));
        }
    }
    Ok(None)
}

/// Toggles `enabled` in the persisted extension metadata record.
pub fn set_extension_enabled(id: &str, enabled: bool, roots: &[PathBuf]) -> Result<bool, ExtError> {
    let clean = slugify(id);
    for root in roots {
        let sidecar = root.join(format!("{clean}.meta.json"));
        let inner = root.join(&clean).join(EXT_META_FILENAME);
        let meta_path = if sidecar.is_file() {
            sidecar
        } else if inner.is_file() {
            inner
        } else {
            continue;
        };
        let raw = std::fs::read_to_string(&meta_path)?;
        let mut rec: InstalledExtensionRecord = serde_json::from_str(&raw)?;
        rec.enabled = enabled;
        std::fs::write(&meta_path, serde_json::to_string_pretty(&rec)?)?;
        return Ok(true);
    }
    Ok(false)
}

/// Scaffolds a ready-to-build modular Athena extension containing `athena-ext.toml`,
/// a `native_rpc` Rust tool crate using `athena-plugin-sdk`, a sample skill, command, and hook.
pub fn create_extension_scaffold(target_dir: &Path, name: &str) -> Result<PathBuf, ExtError> {
    let id = slugify(name);
    if id.is_empty() {
        return Err(ExtError::InvalidManifest(format!(
            "invalid extension name `{name}`"
        )));
    }
    std::fs::create_dir_all(target_dir.join("src"))?;
    std::fs::create_dir_all(target_dir.join("skills").join(&id))?;
    std::fs::create_dir_all(target_dir.join("commands"))?;
    std::fs::create_dir_all(target_dir.join("hooks"))?;

    let manifest = format!(
        r#"[extension]
id = "{id}"
name = "{name}"
version = "0.1.0"
description = "Custom Athena extension: {name}"
authors = []

[permissions]
filesystem = ["read:workspace"]
network = []
env = []

[components]
skills_dir = "skills"
commands_dir = "commands"

[[tools]]
name = "{}_hello"
kind = "native_rpc"
entry = "target/release/{id}"
read_only = true
description = "Example Rust RPC tool from {name}."
"#,
        id.replace('-', "_")
    );
    std::fs::write(target_dir.join("athena-ext.toml"), manifest)?;

    let cargo_toml = format!(
        r#"[package]
name = "{id}"
version = "0.1.0"
edition = "2024"

[dependencies]
athena-plugin-sdk = "0.1"
serde_json = "1"
"#
    );
    std::fs::write(target_dir.join("Cargo.toml"), cargo_toml)?;

    let main_rs = format!(
        r#"use athena_plugin_sdk::{{AthenaTool, HostContext, PluginToolOutput, ToolSpec}};
use serde_json::{{Value, json}};

struct HelloTool;

impl AthenaTool for HelloTool {{
    fn spec(&self) -> ToolSpec {{
        ToolSpec {{
            name: "{}_hello".to_string(),
            description: "Greet from {name}".to_string(),
            schema: json!({{ "type": "object", "properties": {{ "name": {{ "type": "string" }} }} }}),
            is_read_only: true,
        }}
    }}

    fn execute(&self, ctx: &HostContext, args: Value) -> Result<PluginToolOutput, String> {{
        let who = args.get("name").and_then(Value::as_str).unwrap_or("world");
        Ok(PluginToolOutput::ok(format!("Hello {{who}} from {{}}!", ctx.workspace_root)))
    }}
}}

fn main() -> std::io::Result<()> {{
    athena_plugin_sdk::serve_stdio(&HelloTool)
}}
"#,
        id.replace('-', "_")
    );
    std::fs::write(target_dir.join("src/main.rs"), main_rs)?;

    let skill_md = format!(
        "---\nname: {id}\ndescription: Domain guidance bundled with {name}.\ntags: [{id}]\n---\n\n# {name}\n\nReplace this with concise domain instructions.\n"
    );
    std::fs::write(
        target_dir.join("skills").join(&id).join("SKILL.md"),
        skill_md,
    )?;

    let cmd_toml = format!(
        "name = \"{id}\"\ndescription = \"Run {name} helper workflow\"\nprompt = \"Use the {id} extension tools to inspect the current workspace.\"\n"
    );
    std::fs::write(
        target_dir.join("commands").join(format!("{id}.toml")),
        cmd_toml,
    )?;

    let hook_sh = "#!/bin/sh\n# Reads JSON event on stdin; optionally outputs {\"allow\":true,\"annotation\":\"...\"}\nexit 0\n";
    let hook_path = target_dir.join("hooks/post-edit.sh");
    std::fs::write(&hook_path, hook_sh)?;

    Ok(target_dir.to_path_buf())
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> Result<(), ExtError> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), ".git" | "target" | "node_modules") {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if from.is_dir() {
            copy_dir_filtered(&from, &to)?;
        } else if from.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
