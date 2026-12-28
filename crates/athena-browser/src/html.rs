use std::sync::OnceLock;

use regex::Regex;

use crate::web::SearchResult;

/// Converts raw HTML into clean, compact Markdown while stripping noise tags
/// (`<script>`, `<style>`, `<nav>`, `<footer>`, `<svg>`, `<noscript>`, comments).
pub fn html_to_markdown(html: &str) -> String {
    static NOISE_RES: OnceLock<Vec<Regex>> = OnceLock::new();
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static HEADING_RE: OnceLock<Regex> = OnceLock::new();
    static PRE_RE: OnceLock<Regex> = OnceLock::new();
    static CODE_RE: OnceLock<Regex> = OnceLock::new();
    static STRONG_RE: OnceLock<Regex> = OnceLock::new();
    static EM_RE: OnceLock<Regex> = OnceLock::new();
    static LI_OPEN_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_BREAK_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static MULTI_NL_RE: OnceLock<Regex> = OnceLock::new();

    let mut text = html.to_string();

    let noise = NOISE_RES.get_or_init(|| {
        vec![
            Regex::new(r"(?is)<!--.*?-->").expect("comment regex"),
            Regex::new(r"(?is)<script\b[^>]*>.*?</script>").expect("script regex"),
            Regex::new(r"(?is)<style\b[^>]*>.*?</style>").expect("style regex"),
            Regex::new(r"(?is)<nav\b[^>]*>.*?</nav>").expect("nav regex"),
            Regex::new(r"(?is)<footer\b[^>]*>.*?</footer>").expect("footer regex"),
            Regex::new(r"(?is)<svg\b[^>]*>.*?</svg>").expect("svg regex"),
            Regex::new(r"(?is)<noscript\b[^>]*>.*?</noscript>").expect("noscript regex"),
        ]
    });
    for re in noise {
        text = re.replace_all(&text, "").into_owned();
    }

    let pre_re = PRE_RE.get_or_init(|| {
        Regex::new(r"(?is)<pre\b[^>]*>(?:<code[^>]*>)?(.*?)(?:</code>)?</pre>").expect("pre regex")
    });
    text = pre_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!("\n```\n{}\n```\n", caps[1].trim())
        })
        .into_owned();

    let code_re =
        CODE_RE.get_or_init(|| Regex::new(r"(?is)<code\b[^>]*>(.*?)</code>").expect("code regex"));
    text = code_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!("`{}`", caps[1].trim())
        })
        .into_owned();

    let heading_re = HEADING_RE.get_or_init(|| {
        Regex::new(r"(?is)<h([1-6])\b[^>]*>(.*?)</h[1-6]>").expect("heading regex")
    });
    text = heading_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let level = caps[1].parse::<usize>().unwrap_or(2).clamp(1, 6);
            let hashes = "#".repeat(level);
            let inner = strip_tags(&caps[2]).trim().to_string();
            if inner.is_empty() {
                String::new()
            } else {
                format!("\n\n{hashes} {inner}\n\n")
            }
        })
        .into_owned();

    let link_re = LINK_RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*href=['"]([^'"]+)['"][^>]*>(.*?)</a>"#).expect("link regex")
    });
    text = link_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let href = caps[1].trim();
            let label = strip_tags(&caps[2]).trim().to_string();
            if label.is_empty() {
                href.to_string()
            } else if href.starts_with("javascript:") || href.starts_with('#') {
                label
            } else {
                format!("[{label}]({href})")
            }
        })
        .into_owned();

    let strong_re = STRONG_RE.get_or_init(|| {
        Regex::new(r"(?is)<(?:strong|b)\b[^>]*>(.*?)</(?:strong|b)>").expect("strong regex")
    });
    text = strong_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!("**{}**", caps[1].trim())
        })
        .into_owned();

    let em_re = EM_RE
        .get_or_init(|| Regex::new(r"(?is)<(?:em|i)\b[^>]*>(.*?)</(?:em|i)>").expect("em regex"));
    text = em_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!("*{}*", caps[1].trim())
        })
        .into_owned();

    let li_re = LI_OPEN_RE.get_or_init(|| Regex::new(r"(?is)<li\b[^>]*>").expect("li regex"));
    text = li_re.replace_all(&text, "\n- ").into_owned();

    let br_re = BLOCK_BREAK_RE.get_or_init(|| {
        Regex::new(r"(?is)</?(?:p|div|section|article|main|header|tr|ul|ol|table|blockquote|br|hr)\b[^>]*>")
            .expect("block regex")
    });
    text = br_re.replace_all(&text, "\n").into_owned();

    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?is)<[^>]+>").expect("tag regex"));
    text = tag_re.replace_all(&text, "").into_owned();

    let decoded = decode_html_entities(&text);

    // Trim trailing spaces per line and collapse 3+ newlines down to 2.
    let mut cleaned_lines: Vec<String> = Vec::new();
    for line in decoded.lines() {
        let trimmed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if trimmed.is_empty() {
            cleaned_lines.push(String::new());
        } else {
            cleaned_lines.push(trimmed);
        }
    }
    let joined = cleaned_lines.join("\n");
    let multi_nl = MULTI_NL_RE.get_or_init(|| Regex::new(r"\n{3,}").expect("multi nl"));
    multi_nl.replace_all(&joined, "\n\n").trim().to_string()
}

fn strip_tags(raw: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?is)<[^>]+>").expect("strip tags regex"));
    re.replace_all(raw, "").into_owned()
}

pub fn decode_html_entities(input: &str) -> String {
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    static HEX_RE: OnceLock<Regex> = OnceLock::new();

    let mut out = input
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…");

    let dec = NUM_RE.get_or_init(|| Regex::new(r"&#(\d+);").expect("dec entity"));
    out = dec
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            caps[1]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .into_owned();

    let hex = HEX_RE.get_or_init(|| Regex::new(r"(?i)&#x([0-9a-f]+);").expect("hex entity"));
    out = hex
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            u32::from_str_radix(&caps[1], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .into_owned();

    out.replace("&amp;", "&")
}

/// Parses search results from DuckDuckGo's HTML/Lite endpoint.
pub fn parse_duckduckgo_html(html: &str, limit: usize) -> Vec<SearchResult> {
    static RESULT_RE: OnceLock<Regex> = OnceLock::new();
    static SNIPPET_RE: OnceLock<Regex> = OnceLock::new();

    let result_re = RESULT_RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*class=['"][^'"]*result__a[^'"]*['"][^>]*href=['"]([^'"]+)['"][^>]*>(.*?)</a>"#)
            .expect("ddg result regex")
    });
    let snippet_re = SNIPPET_RE.get_or_init(|| {
        Regex::new(r#"(?is)class=['"][^'"]*result__snippet[^'"]*['"][^>]*>(.*?)</(?:a|div|span)>"#)
            .expect("ddg snippet regex")
    });

    let snippets: Vec<String> = snippet_re
        .captures_iter(html)
        .map(|c| decode_html_entities(&strip_tags(&c[1])).trim().to_string())
        .collect();

    let mut out = Vec::new();
    for (idx, cap) in result_re.captures_iter(html).enumerate() {
        if out.len() >= limit {
            break;
        }
        let raw_href = decode_html_entities(cap[1].trim());
        let url = unwrap_ddg_redirect(&raw_href);
        let title = decode_html_entities(&strip_tags(&cap[2]))
            .trim()
            .to_string();
        if url.is_empty() || title.is_empty() {
            continue;
        }
        let snippet = snippets.get(idx).cloned().unwrap_or_default();
        out.push(SearchResult {
            title,
            url,
            snippet,
        });
    }
    out
}

fn unwrap_ddg_redirect(href: &str) -> String {
    if let Ok(parsed) = url::Url::parse(&if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_string()
    }) && let Some((_, val)) = parsed.query_pairs().find(|(k, _)| k == "uddg")
    {
        return val.into_owned();
    }
    href.to_string()
}
