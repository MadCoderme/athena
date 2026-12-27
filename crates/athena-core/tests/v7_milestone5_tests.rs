use athena_core::{
    HealDiagnosis, LessonExtractor, LessonStore, MAX_INJECTED_LESSON_TOKENS, MAX_INJECTED_LESSONS,
    SelfHealController, SessionStore, VerifierFailureClass, classify_verifier_failure,
    crystallize_learned_skill, decay_and_prune, format_lessons_section, select_relevant_lessons,
};
use athena_skills::SkillManager;
use athena_types::{LessonEntry, LessonScope, LessonsFile, RunTelemetryRecord, SkillsConfig};
use chrono::Utc;

#[test]
fn self_heal_detects_oscillation_noop_edits_and_repeated_error_sig() {
    let mut ctrl = SelfHealController::new();
    let a = [1u8; 32];
    let b = [2u8; 32];

    assert!(ctrl.record_file_hash("src/lib.rs", a).is_none());
    assert!(ctrl.record_file_hash("src/lib.rs", b).is_none());
    let osc = ctrl
        .record_file_hash("src/lib.rs", a)
        .expect("oscillation expected");
    assert_eq!(
        osc,
        HealDiagnosis::FileOscillation {
            path: "src/lib.rs".into()
        }
    );

    assert!(ctrl.record_file_hash("src/app.ts", b).is_none());
    assert!(ctrl.record_file_hash("src/app.ts", b).is_none()); // noop 1
    let noop = ctrl
        .record_file_hash("src/app.ts", b)
        .expect("noop expected");
    assert_eq!(
        noop,
        HealDiagnosis::NoopEdits {
            path: "src/app.ts".into(),
            count: 2
        }
    );

    assert!(ctrl.record_error_signature("sig-deadbeef").is_none());
    let rep = ctrl
        .record_error_signature("sig-deadbeef")
        .expect("repeated sig expected");
    assert_eq!(
        rep,
        HealDiagnosis::RepeatedErrorSignature {
            signature: "sig-deadbeef".into(),
            count: 2
        }
    );

    let pivot = ctrl.format_pivot_diagnosis().expect("pivot text");
    assert!(pivot.contains("oscillation"));
    assert!(pivot.contains("No-op"));
    assert!(pivot.contains("sig-deadbeef"));
}

#[test]
fn classify_verifier_failure_distinguishes_deps_ports_and_relative_imports() {
    // Node missing external package
    match classify_verifier_failure("npm test", "Error: Cannot find module 'zod/v4'") {
        VerifierFailureClass::MissingDependency {
            package,
            suggested_install,
            ..
        } => {
            assert_eq!(package, "zod");
            assert_eq!(suggested_install, "npm install zod");
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }

    // Relative import must be treated as CodeError, NOT MissingDependency
    assert_eq!(
        classify_verifier_failure("npm test", "Error: Cannot find module './helper'"),
        VerifierFailureClass::CodeError
    );

    // Python missing module
    match classify_verifier_failure(
        "pytest",
        "ModuleNotFoundError: No module named 'pydantic.v1'",
    ) {
        VerifierFailureClass::MissingDependency {
            package,
            suggested_install,
            ..
        } => {
            assert_eq!(package, "pydantic");
            assert_eq!(suggested_install, "pip install pydantic");
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }

    // Port / lock errors
    assert!(matches!(
        classify_verifier_failure(
            "npm test",
            "Error: listen EADDRINUSE: address already in use"
        ),
        VerifierFailureClass::PortOrLockError { .. }
    ));
    assert!(matches!(
        classify_verifier_failure("git status", "fatal: Unable to create '.git/index.lock'"),
        VerifierFailureClass::PortOrLockError { .. }
    ));
}

#[test]
fn lesson_store_crud_caps_and_decay_prune() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\n",
    )
    .unwrap();

    // Create 7 Rust lessons
    let mut ids = Vec::new();
    for i in 0..7 {
        let entry = LessonStore::add_lesson(
            dir.path(),
            LessonScope::Project,
            format!("Rust rule #{i}: keep error handling explicit and avoid unwrap in prod code."),
            vec!["rust".into(), "cargo".into()],
            "repair cycle",
        )
        .expect("add lesson");
        ids.push(entry.id);
    }

    let loaded = LessonStore::load_project(dir.path());
    assert_eq!(loaded.lessons.len(), 7);

    // Selection strictly enforces <= 5 lessons and <= 400 est. tokens
    let selected = select_relevant_lessons(&loaded.lessons, "fix rust build", dir.path());
    assert!(selected.len() <= MAX_INJECTED_LESSONS);
    let formatted = format_lessons_section(&selected);
    assert!(formatted.len() / 4 <= MAX_INJECTED_LESSON_TOKENS + 20);

    // Delete works
    assert!(LessonStore::delete_lesson(dir.path(), &ids[0]).expect("delete"));
    assert!(!LessonStore::delete_lesson(dir.path(), "les-none").expect("delete missing"));
    assert_eq!(LessonStore::load_project(dir.path()).lessons.len(), 6);

    // Decay boosts applied lesson and prunes < 0.25
    let mut file = LessonsFile {
        lessons: vec![
            LessonEntry {
                id: "les-keep".into(),
                scope: LessonScope::Project,
                triggers: vec!["rust".into()],
                rule: "kept".into(),
                evidence: "".into(),
                confidence: 0.8,
                times_applied: 0,
                last_used: None,
            },
            LessonEntry {
                id: "les-drop".into(),
                scope: LessonScope::Project,
                triggers: vec!["old".into()],
                rule: "stale".into(),
                evidence: "".into(),
                confidence: 0.26,
                times_applied: 0,
                last_used: None,
            },
        ],
    };
    decay_and_prune(&mut file, &["les-keep".to_string()]);
    assert_eq!(file.lessons.len(), 1);
    assert_eq!(file.lessons[0].id, "les-keep");
    assert_eq!(file.lessons[0].times_applied, 1);
    assert!(file.lessons[0].confidence > 0.8);

    // Lesson extractor caps at 2
    let parsed = LessonExtractor::parse_extracted_lessons(
        "```json\n[{\"rule\":\"r1\",\"triggers\":[\"ts\"]},{\"rule\":\"r2\"},{\"rule\":\"r3\"}]\n```",
    );
    assert_eq!(parsed.len(), 2);

    // Clear project removes all
    let cleared = LessonStore::clear_project(dir.path()).expect("clear");
    assert_eq!(cleared, 6);
    assert!(LessonStore::load_project(dir.path()).lessons.is_empty());
}

#[test]
fn crystallize_learned_skill_is_discovered_by_skill_manager() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = crystallize_learned_skill(
        dir.path(),
        "Vitest Ephemeral Ports",
        "Always bind Express test servers to port 0 to avoid EADDRINUSE conflicts.",
    )
    .expect("crystallize");
    assert!(path.is_file());

    let mgr = SkillManager::discover(dir.path(), &SkillsConfig::default());
    assert!(
        mgr.skills
            .iter()
            .any(|s| s.id.contains("vitest-ephemeral-ports")),
        "skills: {:?}",
        mgr.skills.iter().map(|s| &s.id).collect::<Vec<_>>()
    );
}

#[test]
fn session_store_telemetry_aggregates_and_recommends_routing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SessionStore::open_in_workspace(dir.path()).expect("open");

    let mk = |sid: &str, model: &str, cost: f64, passed: bool, cached: u64| RunTelemetryRecord {
        session_id: sid.into(),
        task_hash: "abc123def456".into(),
        language: "rust".into(),
        provider: "anthropic".into(),
        model: model.into(),
        role: "coder".into(),
        input_tokens: 1000,
        output_tokens: 200,
        cached_tokens: cached,
        cost_usd: cost,
        repair_cycles: if passed { 0 } else { 2 },
        escalated: false,
        passed,
        duration_ms: 1500,
        created_at: Utc::now(),
    };

    store
        .record_run_telemetry(&mk("s1", "model-cheap", 0.01, true, 500))
        .unwrap();
    store
        .record_run_telemetry(&mk("s2", "model-cheap", 0.01, true, 600))
        .unwrap();
    store
        .record_run_telemetry(&mk("s3", "model-pricey", 0.20, true, 200))
        .unwrap();
    store
        .record_run_telemetry(&mk("s4", "model-pricey", 0.20, false, 100))
        .unwrap();

    let stats = store.aggregate_routing_stats().expect("stats");
    assert_eq!(stats.len(), 2);
    let recs = store.recommend_routing().expect("recs");
    assert_eq!(recs.len(), 1);
    assert!(recs[0].contains("model-cheap"), "got: {}", recs[0]);
}
