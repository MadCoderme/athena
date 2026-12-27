use std::sync::OnceLock;

use regex::Regex;

/// Pure-Rust RTK-style deterministic log minifier.
/// Strips ANSI codes, `\r` spinner frames, passing test noise, build chatter, and
/// duplicate internal stack frames while preserving error headers, assertion diffs, and file:line.
/// Returns `(minified_output, truncated_chars)`.
pub fn minify_tool_output(raw: &str, max_chars: usize) -> (String, usize) {
    let no_ansi = strip_ansi(raw);
    let collapsed = collapse_carriage_returns(&no_ansi);

    let mut out_lines: Vec<String> = Vec::new();
    let mut skipped_pass_lines = 0usize;
    let mut skipped_build_lines = 0usize;
    let mut skipped_frames = 0usize;
    let mut last_boilerplate_sig: Option<String> = None;

    for raw_line in collapsed.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim();

        if trimmed.is_empty() {
            if out_lines.last().is_some_and(|l| !l.is_empty()) {
                out_lines.push(String::new());
            }
            continue;
        }

        if is_passing_noise(trimmed) {
            skipped_pass_lines += 1;
            continue;
        }

        if is_build_chatter(trimmed) {
            skipped_build_lines += 1;
            continue;
        }

        if is_boilerplate_frame(trimmed) {
            let sig = frame_signature(trimmed);
            if last_boilerplate_sig.as_deref() == Some(sig.as_str()) {
                skipped_frames += 1;
                continue;
            }
            last_boilerplate_sig = Some(sig);
            out_lines.push(line.to_string());
            continue;
        }

        last_boilerplate_sig = None;
        out_lines.push(line.to_string());
    }

    let mut summary_notes = Vec::new();
    if skipped_build_lines > 0 {
        summary_notes.push(format!("elided {skipped_build_lines} build lines"));
    }
    if skipped_pass_lines > 0 {
        summary_notes.push(format!("elided {skipped_pass_lines} passing test lines"));
    }
    if skipped_frames > 0 {
        summary_notes.push(format!(
            "elided {skipped_frames} duplicate internal stack frames"
        ));
    }

    let mut result = out_lines.join("\n").trim().to_string();
    if !summary_notes.is_empty() {
        let note = format!("[rtk: {}]", summary_notes.join(", "));
        if result.is_empty() {
            result = note;
        } else {
            result = format!("{note}\n{result}");
        }
    }

    head_tail_clip(&result, max_chars)
}

pub fn strip_ansi(input: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    let re = ANSI_RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)")
            .expect("valid ansi regex")
    });
    re.replace_all(input, "").into_owned()
}

fn collapse_carriage_returns(input: &str) -> String {
    let mut out = Vec::new();
    for line in input.split('\n') {
        if let Some(last) = line.rsplit('\r').find(|seg| !seg.is_empty()) {
            out.push(last);
        } else {
            out.push("");
        }
    }
    out.join("\n")
}

fn is_passing_noise(trimmed: &str) -> bool {
    if (trimmed.starts_with("test ") && trimmed.ends_with(" ... ok"))
        || trimmed.ends_with(" PASSED")
        || trimmed.starts_with("PASSED ")
        || trimmed.starts_with("✓ ")
        || trimmed.starts_with("PASS ")
        || (trimmed.contains("...") && trimmed.ends_with(" ok"))
    {
        return !trimmed.contains("test result:");
    }
    false
}

fn is_build_chatter(trimmed: &str) -> bool {
    trimmed.starts_with("Compiling ")
        || trimmed.starts_with("Downloading ")
        || trimmed.starts_with("Downloaded ")
        || trimmed.starts_with("Fetching ")
        || trimmed.starts_with("Fresh ")
        || trimmed.starts_with("Locking ")
}

fn is_boilerplate_frame(trimmed: &str) -> bool {
    trimmed.contains("std::rt::lang_start")
        || trimmed.contains("core::ops::function::FnOnce")
        || trimmed.contains("tokio::runtime::")
        || trimmed.contains("test::run_test::")
        || trimmed.contains("/site-packages/_pytest/")
        || trimmed.contains("node:internal/")
}

fn frame_signature(trimmed: &str) -> String {
    if trimmed.contains("std::rt::") {
        "std::rt".to_string()
    } else if trimmed.contains("tokio::runtime::") {
        "tokio::runtime".to_string()
    } else if trimmed.contains("_pytest") {
        "_pytest".to_string()
    } else if trimmed.contains("node:internal/") {
        "node:internal".to_string()
    } else {
        "boilerplate".to_string()
    }
}

/// Keeps 35% head and 65% tail when `text` exceeds `max_chars`.
pub fn head_tail_clip(text: &str, max_chars: usize) -> (String, usize) {
    let total_chars = text.chars().count();
    if max_chars == 0 || total_chars <= max_chars {
        return (text.to_string(), 0);
    }
    let head_budget = (max_chars as f64 * 0.35) as usize;
    let tail_budget = max_chars.saturating_sub(head_budget);

    let head: String = text.chars().take(head_budget).collect();
    let tail: String = text
        .chars()
        .rev()
        .take(tail_budget)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let truncated = total_chars.saturating_sub(head_budget + tail_budget);
    (
        format!("{head}\n[... truncated {truncated} chars ...]\n{tail}"),
        truncated,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_noisy_cargo_test_while_preserving_failure() {
        let mut raw = String::new();
        raw.push_str("\x1b[32mCompiling\x1b[0m dep_a v0.1.0\n");
        for i in 0..40 {
            raw.push_str(&format!("   Compiling crate_{i} v1.0.0\n"));
        }
        raw.push_str("spinner 10%\rspinner 50%\rrunning 51 tests\n");
        for i in 0..50 {
            raw.push_str(&format!("test suite::pass_{i} ... ok\n"));
        }
        raw.push_str(
            "test math::add_works ... FAILED\n\
failures:\n\
---- math::add_works stdout ----\n\
thread 'math::add_works' panicked at src/math.rs:14:9:\n\
assertion `left == right` failed\n\
  left: 5\n\
 right: 4\n\
   at tokio::runtime::park::CachedParkThread\n\
   at tokio::runtime::task::core::Core\n\
   at tokio::runtime::scheduler::current_thread\n\
test result: FAILED. 50 passed; 1 failed; 0 ignored\n",
        );

        let (min, truncated) = minify_tool_output(&raw, 12_000);
        assert_eq!(truncated, 0);
        assert!(
            min.len() * 2 < raw.len(),
            "expected >50% compression: {} -> {}",
            raw.len(),
            min.len()
        );
        assert!(!min.contains("\x1b["));
        assert!(!min.contains("spinner 10%"));
        assert!(min.contains("test math::add_works ... FAILED"));
        assert!(min.contains("src/math.rs:14:9"));
        assert!(min.contains("left: 5"));
        assert!(min.contains("right: 4"));
        assert!(min.contains("test result: FAILED. 50 passed; 1 failed"));
    }

    #[test]
    fn compresses_noisy_pytest_and_tsc_outputs() {
        let mut pytest = String::new();
        for i in 0..30 {
            pytest.push_str(&format!("tests/test_app.py::test_ok_{i} PASSED\n"));
        }
        pytest.push_str(
            "tests/test_app.py::test_parse FAILED\n\
AssertionError: assert 'foo' == 'bar'\n\
  at /usr/lib/python3/site-packages/_pytest/runner.py:112\n\
  at /usr/lib/python3/site-packages/_pytest/main.py:88\n\
1 failed, 30 passed in 0.42s\n",
        );
        let (pmin, _) = minify_tool_output(&pytest, 12_000);
        assert!(pmin.len() * 2 < pytest.len());
        assert!(pmin.contains("test_parse FAILED"));
        assert!(pmin.contains("AssertionError: assert 'foo' == 'bar'"));

        let tsc = "\x1b[96msrc/index.ts\x1b[0m:\x1b[93m42\x1b[0m:\x1b[93m5\x1b[0m - \x1b[91merror\x1b[0m TS2322: Type 'string' is not assignable to type 'number'.\n";
        let (tmin, _) = minify_tool_output(tsc, 12_000);
        assert!(!tmin.contains("\x1b["));
        assert!(tmin.contains("src/index.ts:42:5 - error TS2322"));
    }

    #[test]
    fn head_tail_clip_respects_budget() {
        let long = "A".repeat(500) + &"B".repeat(500);
        let (clipped, trunc) = head_tail_clip(&long, 200);
        assert_eq!(trunc, 800);
        assert!(clipped.starts_with(&"A".repeat(70)));
        assert!(clipped.ends_with(&"B".repeat(130)));
        assert!(clipped.contains("truncated 800 chars"));
    }
}
