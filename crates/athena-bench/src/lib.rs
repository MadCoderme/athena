use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use athena_core::{AutoVerifierHook, GitWorktreeBackend, NullEventSink, WorkflowEngine};
use athena_tools::ToolRegistry;
use athena_types::{
    AthenaConfig, ModelConfig, ModelsConfig, RunStatus, SecretResolver, UserInput, VerifierConfig,
    VerifierPreset, WorkspaceConfig,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Error)]
pub enum BenchError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("core error: {0}")]
    Core(#[from] athena_core::CoreError),
    #[error("benchmark setup error: {0}")]
    Setup(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct BenchTaskSpec {
    pub name: String,
    pub prompt: String,
    pub language: String,
    pub verify_cmd: String,
}

#[derive(Debug, Clone)]
pub struct BenchTask {
    pub spec: BenchTaskSpec,
    pub repo_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BenchMatrix {
    pub configs: Vec<BenchMatrixEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BenchMatrixEntry {
    pub name: String,
    #[serde(default)]
    pub workspace: Option<WorkspaceConfig>,
    #[serde(default)]
    pub models: Option<BenchModelsSpec>,
}

/// Explicit per-entry model roles for reproducible benchmark matrices.
/// Omitted optional roles stay disabled instead of inheriting default localhost Ollama.
#[derive(Debug, Clone, Deserialize)]
pub struct BenchModelsSpec {
    #[serde(default)]
    pub scout: Option<ModelConfig>,
    pub coder: ModelConfig,
    #[serde(default)]
    pub escalate: Option<ModelConfig>,
    #[serde(default)]
    pub verify: Option<ModelConfig>,
    #[serde(default)]
    pub vision: Option<ModelConfig>,
}

impl From<BenchModelsSpec> for ModelsConfig {
    fn from(spec: BenchModelsSpec) -> Self {
        Self {
            scout: spec.scout,
            coder: spec.coder,
            escalate: spec.escalate,
            verify: spec.verify,
            vision: spec.vision,
            btw: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchTaskResult {
    pub task_name: String,
    pub language: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub cache_hit_pct: f64,
    pub total_cost_usd: f64,
    pub est_saved_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchConfigSummary {
    pub config_name: String,
    pub passed_count: usize,
    pub total_count: usize,
    pub median_duration_ms: u64,
    pub avg_cache_hit_pct: f64,
    pub total_cost_usd: f64,
    pub avg_saved_pct: f64,
    pub tasks: Vec<BenchTaskResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchReport {
    pub summaries: Vec<BenchConfigSummary>,
}

impl BenchReport {
    pub fn to_markdown(&self) -> String {
        let mut out = String::from(
            "| Config | Pass Rate | Median Time | Cache Hit % | Total Cost | % Saved |\n\
             | --- | --- | --- | --- | --- | --- |\n",
        );
        for s in &self.summaries {
            let pass_pct = if s.total_count == 0 {
                0.0
            } else {
                (s.passed_count as f64 / s.total_count as f64) * 100.0
            };
            out.push_str(&format!(
                "| {} | {}/{} ({:.0}%) | {:.2}s | {:.1}% | ${:.4} | {:.0}% |\n",
                s.config_name,
                s.passed_count,
                s.total_count,
                pass_pct,
                s.median_duration_ms as f64 / 1000.0,
                s.avg_cache_hit_pct,
                s.total_cost_usd,
                s.avg_saved_pct,
            ));
        }
        out
    }
}

pub fn load_suite(suite_dir: &Path) -> Result<Vec<BenchTask>, BenchError> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(suite_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("task.toml").exists() && p.join("repo").is_dir())
        .collect();
    entries.sort();

    let mut tasks = Vec::new();
    for dir in entries {
        let text = std::fs::read_to_string(dir.join("task.toml"))?;
        let spec: BenchTaskSpec = toml::from_str(&text)?;
        tasks.push(BenchTask {
            spec,
            repo_dir: dir.join("repo"),
        });
    }
    Ok(tasks)
}

pub fn load_matrix(matrix_path: &Path) -> Result<BenchMatrix, BenchError> {
    let text = std::fs::read_to_string(matrix_path)?;
    let matrix: BenchMatrix = toml::from_str(&text)?;
    Ok(matrix)
}

pub async fn run_suite(
    suite_dir: &Path,
    matrix_path: &Path,
    secrets: &dyn SecretResolver,
) -> Result<BenchReport, BenchError> {
    let tasks = load_suite(suite_dir)?;
    if tasks.is_empty() {
        return Err(BenchError::Setup(format!(
            "no benchmark tasks found in {}",
            suite_dir.display()
        )));
    }
    let matrix = load_matrix(matrix_path)?;
    let mut summaries = Vec::new();

    for entry in &matrix.configs {
        let mut config = AthenaConfig::default();
        if let Some(ws) = &entry.workspace {
            config.workspace = ws.clone();
        }
        if let Some(models) = &entry.models {
            config.models = models.clone().into();
        }

        let mut task_results = Vec::new();
        for task in &tasks {
            let res = run_single_task(&config, task, secrets).await?;
            task_results.push(res);
        }

        let passed_count = task_results.iter().filter(|r| r.passed).count();
        let total_count = task_results.len();
        let mut durations: Vec<u64> = task_results.iter().map(|r| r.duration_ms).collect();
        durations.sort_unstable();
        let median_duration_ms = if durations.is_empty() {
            0
        } else {
            durations[durations.len() / 2]
        };
        let avg_cache_hit_pct = if total_count == 0 {
            0.0
        } else {
            task_results.iter().map(|r| r.cache_hit_pct).sum::<f64>() / total_count as f64
        };
        let total_cost_usd: f64 = task_results.iter().map(|r| r.total_cost_usd).sum();
        let avg_saved_pct = if total_count == 0 {
            0.0
        } else {
            task_results.iter().map(|r| r.est_saved_pct).sum::<f64>() / total_count as f64
        };

        summaries.push(BenchConfigSummary {
            config_name: entry.name.clone(),
            passed_count,
            total_count,
            median_duration_ms,
            avg_cache_hit_pct,
            total_cost_usd,
            avg_saved_pct,
            tasks: task_results,
        });
    }

    Ok(BenchReport { summaries })
}

async fn run_single_task(
    config: &AthenaConfig,
    task: &BenchTask,
    secrets: &dyn SecretResolver,
) -> Result<BenchTaskResult, BenchError> {
    let temp = tempfile::tempdir()?;
    copy_dir_recursive(&task.repo_dir, temp.path())?;
    init_git_repo(temp.path())?;

    let wt = GitWorktreeBackend::create(temp.path(), &format!("bench-{}", task.spec.name))?;
    let backend: Arc<dyn athena_core::ExecutionBackend> = Arc::new(wt);

    let verifier_cfg = VerifierConfig {
        preset: VerifierPreset::Auto,
        custom_commands: vec![task.spec.verify_cmd.clone()],
        use_verify_llm_triage: false,
    };
    let verifier = Arc::new(AutoVerifierHook::new(
        verifier_cfg,
        config.context.max_tool_output_chars,
    ));
    let tools = Arc::new(ToolRegistry::with_defaults());
    let engine = WorkflowEngine::from_config(config.clone(), secrets, tools, verifier)?;

    let t0 = Instant::now();
    let run_res = engine
        .run(
            backend,
            UserInput::text_only(task.spec.prompt.clone()),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await?;
    let duration_ms = t0.elapsed().as_millis() as u64;

    Ok(BenchTaskResult {
        task_name: task.spec.name.clone(),
        language: task.spec.language.clone(),
        passed: run_res.status == RunStatus::Succeeded,
        duration_ms,
        cache_hit_pct: run_res.usage.cache_hit_pct(),
        total_cost_usd: run_res.usage.total.cost_usd,
        est_saved_pct: run_res.usage.est_saved_pct(),
    })
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else {
            std::fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

fn init_git_repo(root: &Path) -> Result<(), BenchError> {
    let run = |args: &[&str]| -> Result<(), BenchError> {
        let status = Command::new("git").args(args).current_dir(root).status()?;
        if !status.success() {
            return Err(BenchError::Setup(format!("git {:?} failed", args)));
        }
        Ok(())
    };
    run(&["init", "-q"])?;
    run(&["config", "user.email", "bench@athena.local"])?;
    run(&["config", "user.name", "Athena Bench"])?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "bench starter"])?;
    Ok(())
}
