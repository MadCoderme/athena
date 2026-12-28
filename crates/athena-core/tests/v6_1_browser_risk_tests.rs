use athena_core::classify_browser_tool_risk;
use athena_types::{BrowserConfig, BrowserExternalPolicy, RiskTier};
use serde_json::json;

#[test]
fn browser_risk_classifier_enforces_localhost_ask_and_auto_policies() {
    let ask_cfg = BrowserConfig {
        external_policy: BrowserExternalPolicy::Ask,
        ..Default::default()
    };
    let local_only_cfg = BrowserConfig {
        external_policy: BrowserExternalPolicy::LocalhostOnly,
        ..Default::default()
    };
    let auto_cfg = BrowserConfig {
        external_policy: BrowserExternalPolicy::Auto,
        ..Default::default()
    };
    let disabled_cfg = BrowserConfig {
        enabled: false,
        ..Default::default()
    };

    // Localhost open is always Tier 0 regardless of external_policy (unless disabled).
    assert_eq!(
        classify_browser_tool_risk(
            "browser_open",
            &json!({ "url": "http://localhost:3000" }),
            &ask_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier0
    );
    assert_eq!(
        classify_browser_tool_risk(
            "browser_open",
            &json!({ "url": "http://127.0.0.1:5173" }),
            &local_only_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier0
    );

    // External browser_open obeys policy.
    assert_eq!(
        classify_browser_tool_risk(
            "browser_open",
            &json!({ "url": "https://example.com" }),
            &ask_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier2
    );
    assert!(
        classify_browser_tool_risk(
            "browser_open",
            &json!({ "url": "https://example.com" }),
            &local_only_cfg,
            false
        )
        .is_err()
    );
    assert_eq!(
        classify_browser_tool_risk(
            "browser_open",
            &json!({ "url": "https://example.com" }),
            &auto_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier0
    );

    // browser_act / browser_eval inherit session locality.
    assert_eq!(
        classify_browser_tool_risk("browser_act", &json!({ "action": "click" }), &ask_cfg, true)
            .unwrap()
            .tier,
        RiskTier::Tier0
    );
    assert_eq!(
        classify_browser_tool_risk(
            "browser_act",
            &json!({ "action": "click" }),
            &ask_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier2
    );
    assert!(
        classify_browser_tool_risk(
            "browser_eval",
            &json!({ "expression": "1+1" }),
            &local_only_cfg,
            false
        )
        .is_err()
    );

    // web_fetch tiers.
    assert_eq!(
        classify_browser_tool_risk(
            "web_fetch",
            &json!({ "url": "https://docs.rs" }),
            &ask_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier1
    );
    assert_eq!(
        classify_browser_tool_risk(
            "web_fetch",
            &json!({ "url": "https://docs.rs" }),
            &auto_cfg,
            false
        )
        .unwrap()
        .tier,
        RiskTier::Tier0
    );
    assert!(
        classify_browser_tool_risk(
            "web_fetch",
            &json!({ "url": "https://docs.rs" }),
            &local_only_cfg,
            false
        )
        .is_err()
    );

    // Disabled config blocks everything.
    assert!(
        classify_browser_tool_risk("browser_snapshot", &json!({}), &disabled_cfg, true).is_err()
    );
}
