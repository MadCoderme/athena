use std::collections::BTreeMap;

use async_trait::async_trait;
use athena_types::{SkillSearchCandidate, SkillsConfig};
use reqwest::Client;
use serde::Deserialize;

use crate::SkillError;
use crate::discovery::slugify;

/// Downloaded payload for a single pinned skill directory.
#[derive(Debug, Clone)]
pub struct DownloadedSkill {
    pub repo: String,
    pub skill_path: String,
    pub commit_sha: String,
    pub trusted: bool,
    /// Map of relative file path (e.g. `SKILL.md`, `scripts/run.sh`) -> UTF-8 contents.
    pub files: BTreeMap<String, String>,
}

/// Abstract registry interface enabling deterministic offline mock tests.
#[async_trait]
pub trait SkillRegistry: Send + Sync {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        cfg: &SkillsConfig,
    ) -> Result<Vec<SkillSearchCandidate>, SkillError>;

    async fn fetch_skill(
        &self,
        repo: &str,
        skill_path: &str,
        cfg: &SkillsConfig,
    ) -> Result<DownloadedSkill, SkillError>;
}

/// Default HTTP registry using GitHub API for `trusted_orgs` and optional `skills.sh` search.
pub struct DefaultSkillRegistry {
    client: Client,
}

impl Default for DefaultSkillRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl DefaultSkillRegistry {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent(concat!("athena/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }

    async fn search_github_repo(
        &self,
        repo: &str,
        query_lower: &str,
        trusted: bool,
    ) -> Vec<SkillSearchCandidate> {
        let url = format!("https://api.github.com/repos/{repo}/contents/skills");
        let Ok(resp) = self.client.get(&url).send().await else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(items) = resp.json::<Vec<GhContentItem>>().await else {
            return Vec::new();
        };
        items
            .into_iter()
            .filter(|i| i.kind == "dir")
            .filter(|i| {
                query_lower.is_empty()
                    || i.name.to_lowercase().contains(query_lower)
                    || i.path.to_lowercase().contains(query_lower)
            })
            .map(|i| SkillSearchCandidate {
                id: slugify(&i.name),
                name: i.name.clone(),
                description: format!("Skill from {repo}/{}", i.path),
                repo: repo.to_string(),
                skill_path: i.path,
                trusted,
                has_scripts: false,
            })
            .collect()
    }

    async fn search_skills_sh(&self, query: &str, limit: usize) -> Vec<SkillSearchCandidate> {
        let url = format!(
            "https://skills.sh/api/search?q={}&limit={limit}",
            percent_encode(query)
        );
        let Ok(resp) = self.client.get(&url).send().await else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(body) = resp.json::<SkillsShResponse>().await else {
            return Vec::new();
        };
        body.skills
            .into_iter()
            .map(|s| SkillSearchCandidate {
                id: slugify(&s.name),
                name: s.name,
                description: s
                    .description
                    .unwrap_or_else(|| "[community] registry skill".to_string()),
                repo: s.source,
                skill_path: s.skill_id,
                trusted: false,
                has_scripts: false,
            })
            .collect()
    }

    async fn resolve_commit_sha(&self, repo: &str) -> Result<String, SkillError> {
        let url = format!("https://api.github.com/repos/{repo}/commits/HEAD");
        let resp =
            self.client.get(&url).send().await.map_err(|e| {
                SkillError::Registry(format!("failed to resolve HEAD for {repo}: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(SkillError::Registry(format!(
                "GitHub returned HTTP {} resolving HEAD for {repo}",
                resp.status()
            )));
        }
        let commit: GhCommit = resp.json().await.map_err(|e| {
            SkillError::Registry(format!("invalid commit response for {repo}: {e}"))
        })?;
        Ok(commit.sha)
    }

    async fn download_dir_recursive(
        &self,
        repo: &str,
        path: &str,
        base_path: &str,
        commit_sha: &str,
        files: &mut BTreeMap<String, String>,
    ) -> Result<(), SkillError> {
        let url = format!("https://api.github.com/repos/{repo}/contents/{path}?ref={commit_sha}");
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| SkillError::Registry(format!("failed to list {repo}/{path}: {e}")))?;
        if !resp.status().is_success() {
            return Err(SkillError::Registry(format!(
                "GitHub returned HTTP {} for {repo}/{path}",
                resp.status()
            )));
        }
        let items: Vec<GhContentItem> = resp
            .json()
            .await
            .map_err(|e| SkillError::Registry(format!("invalid contents JSON for {path}: {e}")))?;
        for item in items {
            if item.kind == "dir" {
                Box::pin(
                    self.download_dir_recursive(repo, &item.path, base_path, commit_sha, files),
                )
                .await?;
            } else if item.kind == "file"
                && let Some(dl_url) = item.download_url
            {
                let rel = item
                    .path
                    .strip_prefix(base_path)
                    .unwrap_or(&item.path)
                    .trim_start_matches('/')
                    .to_string();
                let text = self
                    .client
                    .get(&dl_url)
                    .send()
                    .await
                    .map_err(|e| SkillError::Registry(format!("download failed for {rel}: {e}")))?
                    .text()
                    .await
                    .map_err(|e| SkillError::Registry(format!("read failed for {rel}: {e}")))?;
                files.insert(rel, text);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl SkillRegistry for DefaultSkillRegistry {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        cfg: &SkillsConfig,
    ) -> Result<Vec<SkillSearchCandidate>, SkillError> {
        if cfg.remote_search == athena_types::SkillRemoteSearchPolicy::Off {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 25);
        let q_lower = query.trim().to_lowercase();
        let mut results = Vec::new();

        for repo in &cfg.trusted_orgs {
            let mut found = self.search_github_repo(repo, &q_lower, true).await;
            results.append(&mut found);
            if results.len() >= limit {
                results.truncate(limit);
                return Ok(results);
            }
        }

        if cfg.allow_community_registries && results.len() < limit {
            let remaining = limit - results.len();
            let mut community = self.search_skills_sh(query, remaining).await;
            results.append(&mut community);
        }

        results.truncate(limit);
        Ok(results)
    }

    async fn fetch_skill(
        &self,
        repo: &str,
        skill_path: &str,
        cfg: &SkillsConfig,
    ) -> Result<DownloadedSkill, SkillError> {
        let clean_path = skill_path.trim_matches('/');
        if clean_path.is_empty() || clean_path.contains("..") {
            return Err(SkillError::InvalidPath(format!(
                "invalid skill path `{skill_path}`"
            )));
        }
        let commit_sha = self.resolve_commit_sha(repo).await?;
        let mut files = BTreeMap::new();
        self.download_dir_recursive(repo, clean_path, clean_path, &commit_sha, &mut files)
            .await?;
        if !files.contains_key("SKILL.md") {
            return Err(SkillError::NotFound(format!(
                "no SKILL.md found in {repo}/{clean_path}"
            )));
        }
        let trusted = cfg
            .trusted_orgs
            .iter()
            .any(|o| o.eq_ignore_ascii_case(repo));
        Ok(DownloadedSkill {
            repo: repo.to_string(),
            skill_path: clean_path.to_string(),
            commit_sha,
            trusted,
            files,
        })
    }
}

#[derive(Debug, Deserialize)]
struct GhContentItem {
    name: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
    download_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhCommit {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct SkillsShResponse {
    #[serde(default)]
    skills: Vec<SkillsShItem>,
}

#[derive(Debug, Deserialize)]
struct SkillsShItem {
    name: String,
    #[serde(rename = "skillId")]
    skill_id: String,
    source: String,
    description: Option<String>,
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
