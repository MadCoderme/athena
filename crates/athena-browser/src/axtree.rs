use std::collections::HashSet;

use serde_json::Value;

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "tab",
    "menuitem",
    "option",
    "slider",
    "spinbutton",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxElementRef {
    pub ref_id: String,
    pub backend_dom_node_id: i64,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AxSnapshot {
    pub elements: Vec<AxElementRef>,
    pub visible_text: String,
    pub formatted: String,
}

fn ax_str(node: &Value, field: &str) -> String {
    node.get(field)
        .and_then(|v| v.get("value"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

/// Converts a raw CDP `Accessibility.getFullAXTree` JSON response into a compact,
/// stable-ref snapshot (`[e1] textbox "Email" value=""`, `[e2] button "Submit"`).
pub fn build_ax_snapshot(ax_tree_json: &Value, max_elements: usize) -> AxSnapshot {
    let nodes = ax_tree_json
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let limit = max_elements.clamp(1, 200);
    let mut elements = Vec::new();
    let mut text_parts = Vec::new();
    let mut seen_text = HashSet::new();
    let mut text_chars = 0usize;
    const MAX_VISIBLE_CHARS: usize = 2_000;

    for node in nodes {
        if node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let role = ax_str(node, "role");
        let role_lower = role.to_ascii_lowercase();
        let name = ax_str(node, "name");
        let value_raw = ax_str(node, "value");
        let backend_id = node.get("backendDOMNodeId").and_then(Value::as_i64);

        if INTERACTIVE_ROLES.contains(&role_lower.as_str())
            && elements.len() < limit
            && let Some(backend_dom_node_id) = backend_id
        {
            let ref_id = format!("e{}", elements.len() + 1);
            let value = if matches!(
                role_lower.as_str(),
                "textbox" | "searchbox" | "combobox" | "spinbutton" | "slider"
            ) || !value_raw.is_empty()
            {
                Some(value_raw)
            } else {
                None
            };
            elements.push(AxElementRef {
                ref_id,
                backend_dom_node_id,
                role: role_lower,
                name: truncate_inline(&name, 80),
                value: value.map(|v| truncate_inline(&v, 60)),
            });
            continue;
        }

        if matches!(role_lower.as_str(), "statictext" | "heading")
            && !name.is_empty()
            && text_chars < MAX_VISIBLE_CHARS
        {
            let cleaned = name.split_whitespace().collect::<Vec<_>>().join(" ");
            if cleaned.len() >= 2 && seen_text.insert(cleaned.clone()) {
                if role_lower == "heading" {
                    let line = format!("## {cleaned}");
                    text_chars += line.len() + 1;
                    text_parts.push(line);
                } else {
                    text_chars += cleaned.len() + 1;
                    text_parts.push(cleaned);
                }
            }
        }
    }

    let visible_text = text_parts.join("\n");
    let mut formatted = String::new();
    if !elements.is_empty() {
        formatted.push_str("Interactive elements:\n");
        for el in &elements {
            match &el.value {
                Some(v) => formatted.push_str(&format!(
                    "[{}] {} \"{}\" value=\"{}\"\n",
                    el.ref_id, el.role, el.name, v
                )),
                None => {
                    formatted.push_str(&format!("[{}] {} \"{}\"\n", el.ref_id, el.role, el.name))
                }
            }
        }
    } else {
        formatted.push_str("(no interactive elements found)\n");
    }

    if !visible_text.is_empty() {
        formatted.push_str("\nVisible text:\n");
        formatted.push_str(&visible_text);
    }

    AxSnapshot {
        elements,
        visible_text,
        formatted: formatted.trim_end().to_string(),
    }
}

fn truncate_inline(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!(
            "{}…",
            flat.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    } else {
        flat
    }
}
