use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use athena_tools::{
    display_rel_path, extract_outline, is_ignored_dir_name, is_sensitive_path, resolve_safe_path,
};
use athena_types::{Attachment, ContextRef};
use base64::Engine as _;
use ignore::WalkBuilder;
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use tauri::State;
use uuid::Uuid;

use crate::state::AppState;

const MAX_IMAGE_EDGE_PX: u32 = 1568;
const MAX_INDEX_ITEMS: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceIndexItem {
    pub kind: &'static str,
    pub label: String,
    pub insert_text: String,
    pub detail: String,
    pub est_tokens: u64,
    pub context_ref: ContextRef,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AttachmentInput {
    pub path: Option<String>,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub base64_data: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedAttachment {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub preview_data_url: Option<String>,
    pub kind: &'static str,
    pub path: String,
}

/// Scans workspace files, directories, and `tree-sitter` symbols while strictly
/// excluding sensitive secret files (`.env`, `*.pem`, `*.key`, etc.) and vendor/build dirs.
pub fn build_workspace_index(root: &Path, query: Option<&str>) -> Vec<WorkspaceIndexItem> {
    let q = query.unwrap_or_default().trim().to_ascii_lowercase();

    let mut items = vec![
        WorkspaceIndexItem {
            kind: "special",
            label: "@diff".into(),
            insert_text: "@diff".into(),
            detail: "Unstaged git diff".into(),
            est_tokens: 400,
            context_ref: ContextRef::GitDiff { staged: false },
        },
        WorkspaceIndexItem {
            kind: "special",
            label: "@staged".into(),
            insert_text: "@staged".into(),
            detail: "Staged git diff".into(),
            est_tokens: 300,
            context_ref: ContextRef::GitDiff { staged: true },
        },
        WorkspaceIndexItem {
            kind: "special",
            label: "@errors".into(),
            insert_text: "@errors".into(),
            detail: "Latest verifier errors".into(),
            est_tokens: 250,
            context_ref: ContextRef::LastVerifierErrors,
        },
    ];

    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .max_depth(Some(6))
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().is_some_and(|ft| ft.is_dir()) && is_ignored_dir_name(&name) {
                return false;
            }
            !is_sensitive_path(entry.path())
        })
        .build();

    let mut sym_budget = 120usize;
    for entry in walker.flatten() {
        if items.len() >= MAX_INDEX_ITEMS {
            break;
        }
        let path = entry.path();
        if path == root || is_sensitive_path(path) {
            continue;
        }
        let rel = display_rel_path(root, path, &path.display().to_string());
        if rel.is_empty() || rel.starts_with("..") {
            continue;
        }
        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        if is_dir {
            items.push(WorkspaceIndexItem {
                kind: "folder",
                label: format!("{rel}/"),
                insert_text: format!("@{rel}/"),
                detail: "directory".into(),
                est_tokens: 200,
                context_ref: ContextRef::Folder {
                    path: PathBuf::from(&rel),
                },
            });
            continue;
        }
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let est_tokens = (size_bytes / 4).max(1);
        items.push(WorkspaceIndexItem {
            kind: "file",
            label: rel.clone(),
            insert_text: format!("@{rel}"),
            detail: format!("~{est_tokens}t"),
            est_tokens,
            context_ref: ContextRef::File {
                path: PathBuf::from(&rel),
                line_range: None,
            },
        });

        if sym_budget > 0 && size_bytes <= 128_000 {
            if let Ok(src) = std::fs::read_to_string(path) {
                for sym in extract_outline(path, &src).into_iter().take(6) {
                    if sym_budget == 0 || items.len() >= MAX_INDEX_ITEMS {
                        break;
                    }
                    sym_budget -= 1;
                    items.push(WorkspaceIndexItem {
                        kind: "symbol",
                        label: format!("{} ({rel})", sym.name),
                        insert_text: format!("@{} ", sym.name),
                        detail: format!("{} · L{}", sym.kind, sym.start_line),
                        est_tokens: 180,
                        context_ref: ContextRef::Symbol {
                            path: PathBuf::from(&rel),
                            name: sym.name,
                        },
                    });
                }
            }
        }
    }

    if !q.is_empty() {
        items.retain(|it| {
            it.label.to_ascii_lowercase().contains(&q)
                || it.detail.to_ascii_lowercase().contains(&q)
        });
    }
    items
}

#[tauri::command]
pub async fn workspace_index(
    state: State<'_, Arc<AppState>>,
    query: Option<String>,
) -> Result<Vec<WorkspaceIndexItem>, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    Ok(build_workspace_index(&root, query.as_deref()))
}

fn downscale_image_bytes(
    raw: &[u8],
    fallback_mime: &str,
) -> Result<(Vec<u8>, String, u32, u32), String> {
    let img = image::load_from_memory(raw).map_err(|e| format!("invalid image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    let (out_img, final_w, final_h) = if w.max(h) > MAX_IMAGE_EDGE_PX {
        let resized = img.resize(
            MAX_IMAGE_EDGE_PX,
            MAX_IMAGE_EDGE_PX,
            image::imageops::FilterType::Lanczos3,
        );
        let (nw, nh) = (resized.width(), resized.height());
        (resized, nw, nh)
    } else {
        (img, w, h)
    };
    let mut buf = Cursor::new(Vec::new());
    let (fmt, mime) = match fallback_mime {
        "image/jpeg" | "image/jpg" => (ImageFormat::Jpeg, "image/jpeg".to_string()),
        "image/webp" => (ImageFormat::WebP, "image/webp".to_string()),
        _ => (ImageFormat::Png, "image/png".to_string()),
    };
    out_img
        .write_to(&mut buf, fmt)
        .map_err(|e| format!("image encode error: {e}"))?;
    Ok((buf.into_inner(), mime, final_w, final_h))
}

fn infer_mime_from_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("png") => "image/png",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

pub fn decode_core_attachments(
    root: &Path,
    inputs: &[AttachmentInput],
) -> Result<Vec<Attachment>, String> {
    let mut out = Vec::with_capacity(inputs.len());
    for inp in inputs {
        if let Some(ref b64) = inp.base64_data {
            let clean = b64
                .split_once(",")
                .map(|(_, rest)| rest)
                .unwrap_or(b64.as_str());
            let raw = base64::engine::general_purpose::STANDARD
                .decode(clean)
                .map_err(|e| format!("invalid base64 attachment: {e}"))?;
            let mime = inp.mime_type.as_deref().unwrap_or("image/png");
            let (scaled, final_mime, _, _) = downscale_image_bytes(&raw, mime)?;
            let name = inp.name.clone().unwrap_or_else(|| "pasted.png".into());
            out.push(Attachment::Image {
                path: PathBuf::from(name),
                mime_type: final_mime,
                bytes: scaled,
            });
            continue;
        }
        let Some(ref raw_path) = inp.path else {
            continue;
        };
        let safe = resolve_safe_path(root, raw_path).map_err(|e| e.to_string())?;
        if is_sensitive_path(&safe) {
            return Err(format!(
                "blocked: refusing to attach sensitive file `{raw_path}`"
            ));
        }
        let mime = inp
            .mime_type
            .as_deref()
            .unwrap_or_else(|| infer_mime_from_path(&safe));
        if mime.starts_with("image/") {
            let raw = std::fs::read(&safe).map_err(|e| e.to_string())?;
            let (scaled, final_mime, _, _) = downscale_image_bytes(&raw, mime)?;
            out.push(Attachment::Image {
                path: safe,
                mime_type: final_mime,
                bytes: scaled,
            });
        } else if mime == "application/pdf" {
            out.push(Attachment::Pdf { path: safe });
        } else {
            out.push(Attachment::TextFile { path: safe });
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn resolve_attachments(
    state: State<'_, Arc<AppState>>,
    inputs: Vec<AttachmentInput>,
) -> Result<Vec<ResolvedAttachment>, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let mut results = Vec::with_capacity(inputs.len());
    for inp in &inputs {
        if let Some(ref b64) = inp.base64_data {
            let clean = b64
                .split_once(",")
                .map(|(_, rest)| rest)
                .unwrap_or(b64.as_str());
            let raw = base64::engine::general_purpose::STANDARD
                .decode(clean)
                .map_err(|e| format!("invalid base64 attachment: {e}"))?;
            let mime = inp.mime_type.as_deref().unwrap_or("image/png");
            let (scaled, final_mime, w, h) = downscale_image_bytes(&raw, mime)?;
            let preview = format!(
                "data:{final_mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&scaled)
            );
            let name = inp.name.clone().unwrap_or_else(|| "pasted.png".into());
            results.push(ResolvedAttachment {
                id: Uuid::new_v4().to_string(),
                name: name.clone(),
                mime_type: final_mime,
                width: Some(w),
                height: Some(h),
                preview_data_url: Some(preview),
                kind: "image",
                path: name,
            });
            continue;
        }
        let Some(ref raw_path) = inp.path else {
            continue;
        };
        let safe = resolve_safe_path(&root, raw_path).map_err(|e| e.to_string())?;
        if is_sensitive_path(&safe) {
            return Err(format!(
                "blocked: refusing to attach sensitive file `{raw_path}`"
            ));
        }
        let name = safe
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| raw_path.clone());
        let mime = inp
            .mime_type
            .as_deref()
            .unwrap_or_else(|| infer_mime_from_path(&safe))
            .to_string();
        if mime.starts_with("image/") {
            let raw = std::fs::read(&safe).map_err(|e| e.to_string())?;
            let (scaled, final_mime, w, h) = downscale_image_bytes(&raw, &mime)?;
            let preview = format!(
                "data:{final_mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&scaled)
            );
            results.push(ResolvedAttachment {
                id: Uuid::new_v4().to_string(),
                name,
                mime_type: final_mime,
                width: Some(w),
                height: Some(h),
                preview_data_url: Some(preview),
                kind: "image",
                path: display_rel_path(&root, &safe, raw_path),
            });
        } else {
            results.push(ResolvedAttachment {
                id: Uuid::new_v4().to_string(),
                name,
                mime_type: mime.clone(),
                width: None,
                height: None,
                preview_data_url: None,
                kind: if mime == "application/pdf" {
                    "pdf"
                } else {
                    "text"
                },
                path: display_rel_path(&root, &safe, raw_path),
            });
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_workspace_index_excludes_secrets_and_vendor_dirs() {
        let dir = std::env::temp_dir().join(format!("athena-gui-idx-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join(".env"), "SECRET=12345").unwrap();
        std::fs::write(dir.join("id_rsa"), "PRIVATE KEY").unwrap();
        std::fs::write(dir.join("node_modules/pkg/index.js"), "export {};").unwrap();
        std::fs::write(
            dir.join("src/app.ts"),
            "export function helloWorld() { return 1; }\n",
        )
        .unwrap();

        let items = build_workspace_index(&dir, None);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(
            labels.contains(&"src/app.ts"),
            "missing src/app.ts: {labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l.contains(".env")),
            "must exclude .env: {labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l.contains("id_rsa")),
            "must exclude id_rsa: {labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l.contains("node_modules")),
            "must exclude node_modules: {labels:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_core_attachments_blocks_env_and_downscales_large_png() {
        let dir = std::env::temp_dir().join(format!("athena-gui-att-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env"), "API_KEY=secret").unwrap();

        let err = decode_core_attachments(
            &dir,
            &[AttachmentInput {
                path: Some(".env".into()),
                name: None,
                mime_type: None,
                base64_data: None,
            }],
        )
        .unwrap_err();
        assert!(err.contains("sensitive"), "unexpected error: {err}");

        // Generate 2400x1200 PNG and verify downscaling to <= 1568px long edge (1568x784).
        let img = image::RgbaImage::new(2400, 1200);
        let mut raw = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut raw, ImageFormat::Png)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw.into_inner());
        let (_, mime, w, h) = downscale_image_bytes(
            &base64::engine::general_purpose::STANDARD
                .decode(&b64)
                .unwrap(),
            "image/png",
        )
        .unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!((w, h), (1568, 784));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
