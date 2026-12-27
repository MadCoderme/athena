use std::collections::BTreeMap;

use athena_types::{ModelPricing, TokenUsage};

/// Per-1M-token pricing table with built-in model rates and TOML overrides.
#[derive(Debug, Clone, Default)]
pub struct PricingTable {
    overrides: BTreeMap<String, ModelPricing>,
}

impl PricingTable {
    pub fn new(overrides: BTreeMap<String, ModelPricing>) -> Self {
        Self { overrides }
    }

    pub fn lookup(&self, model: &str) -> Option<ModelPricing> {
        if let Some(p) = self.overrides.get(model) {
            return Some(*p);
        }
        let lower = model.to_lowercase();
        for prefix in ["openrouter/", "groq/"] {
            if let Some(stripped) = lower.strip_prefix(prefix)
                && let Some(p) = self.overrides.get(stripped)
            {
                return Some(*p);
            }
        }
        let bare = lower.rsplit('/').next().unwrap_or(lower.as_str());
        if let Some(p) = self.overrides.get(bare) {
            return Some(*p);
        }
        if lower.starts_with("ollama/") || (bare.contains("qwen") && bare.contains(':')) {
            return Some(ModelPricing {
                input: 0.0,
                output: 0.0,
                cache_read: 0.0,
                cache_write: 0.0,
            });
        }
        builtin_pricing(bare)
    }

    pub fn estimate_cost(&self, model: &str, usage: &TokenUsage) -> f64 {
        let Some(p) = self.lookup(model) else {
            return 0.0;
        };
        let million = 1_000_000.0;
        (usage.input as f64 / million) * p.input
            + (usage.output as f64 / million) * p.output
            + (usage.cache_read as f64 / million) * p.cache_read
            + (usage.cache_write as f64 / million) * p.cache_write
    }

    /// Cost of running the same total input + output tokens through an uncached baseline model.
    pub fn baseline_cost(&self, baseline_model: &str, total_input: u64, output: u64) -> f64 {
        let Some(p) = self.lookup(baseline_model) else {
            return 0.0;
        };
        let million = 1_000_000.0;
        (total_input as f64 / million) * p.input + (output as f64 / million) * p.output
    }
}

fn builtin_pricing(bare_lower: &str) -> Option<ModelPricing> {
    if bare_lower.contains("claude-opus") {
        Some(ModelPricing {
            input: 15.0,
            output: 75.0,
            cache_read: 1.50,
            cache_write: 18.75,
        })
    } else if bare_lower.contains("claude-sonnet") {
        Some(ModelPricing {
            input: 3.0,
            output: 15.0,
            cache_read: 0.30,
            cache_write: 3.75,
        })
    } else if bare_lower.contains("claude-haiku") {
        Some(ModelPricing {
            input: 0.80,
            output: 4.0,
            cache_read: 0.08,
            cache_write: 1.0,
        })
    } else if bare_lower.contains("gpt-5-mini") || bare_lower.contains("gpt-4o-mini") {
        Some(ModelPricing {
            input: 0.25,
            output: 2.0,
            cache_read: 0.025,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("gpt-5") || bare_lower.contains("gpt-4o") {
        Some(ModelPricing {
            input: 2.50,
            output: 10.0,
            cache_read: 1.25,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("o3") || bare_lower.contains("o1") {
        Some(ModelPricing {
            input: 10.0,
            output: 40.0,
            cache_read: 2.50,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("gemini-2.5-pro") {
        Some(ModelPricing {
            input: 1.25,
            output: 10.0,
            cache_read: 0.31,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("gemini-2.5-flash") || bare_lower.contains("gemini-2.0-flash") {
        Some(ModelPricing {
            input: 0.30,
            output: 2.50,
            cache_read: 0.075,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("deepseek") {
        Some(ModelPricing {
            input: 0.27,
            output: 1.10,
            cache_read: 0.07,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("llama-3.3-70b") {
        Some(ModelPricing {
            input: 0.59,
            output: 0.79,
            cache_read: 0.0,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("llama-3.1-8b") {
        Some(ModelPricing {
            input: 0.05,
            output: 0.08,
            cache_read: 0.0,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("llama-4-scout") {
        Some(ModelPricing {
            input: 0.11,
            output: 0.34,
            cache_read: 0.0,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("llama-4-maverick") {
        Some(ModelPricing {
            input: 0.20,
            output: 0.60,
            cache_read: 0.0,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("qwen-qwq") || bare_lower.contains("qwen-2.5-coder") {
        Some(ModelPricing {
            input: 0.29,
            output: 0.39,
            cache_read: 0.0,
            cache_write: 0.0,
        })
    } else if bare_lower.contains("mixtral") {
        Some(ModelPricing {
            input: 0.24,
            output: 0.24,
            cache_read: 0.0,
            cache_write: 0.0,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_cost_and_baseline_savings() {
        let pricing = PricingTable::default();
        let usage = TokenUsage {
            input: 2_000,
            output: 1_000,
            cache_read: 10_000,
            cache_write: 0,
            cost_usd: 0.0,
        };
        let sonnet_cost = pricing.estimate_cost("claude-sonnet-4-6", &usage);
        // 0.002 * 3 + 0.001 * 15 + 0.010 * 0.30 = 0.006 + 0.015 + 0.003 = 0.024
        assert!((sonnet_cost - 0.024).abs() < 1e-9);

        let opus_baseline = pricing.baseline_cost("anthropic/claude-opus", 12_000, 1_000);
        // 0.012 * 15 + 0.001 * 75 = 0.18 + 0.075 = 0.255
        assert!((opus_baseline - 0.255).abs() < 1e-9);
        assert!(opus_baseline > sonnet_cost * 10.0);
    }

    #[test]
    fn supports_overrides_and_local_ollama() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "custom/model".to_string(),
            ModelPricing {
                input: 1.0,
                output: 2.0,
                cache_read: 0.1,
                cache_write: 0.0,
            },
        );
        let pricing = PricingTable::new(overrides);
        let usage = TokenUsage {
            input: 1_000_000,
            output: 500_000,
            cache_read: 0,
            cache_write: 0,
            cost_usd: 0.0,
        };
        assert!((pricing.estimate_cost("custom/model", &usage) - 2.0).abs() < 1e-9);
        assert_eq!(
            pricing.estimate_cost("ollama/qwen2.5-coder:3b", &usage),
            0.0
        );
    }
}
