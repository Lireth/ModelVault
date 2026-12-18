//! Civitai 元数据整形（纯函数，无 IO，对齐旧 `civitai/meta.js`）。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::api::CivitaiVersionInfo;

fn decode_entity(text: &str) -> Option<&'static str> {
    match text {
        "&amp;" => Some("&"),
        "&lt;" => Some("<"),
        "&gt;" => Some(">"),
        "&quot;" => Some("\""),
        "&#39;" => Some("'"),
        "&nbsp;" => Some(" "),
        _ => None,
    }
}

/// 单趟解码常见 HTML 命名实体/数字引用（避免 `&amp;lt;` 二次解码）。
fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let mut matched = None;
            for len in (3..=6).rev() {
                if i + len <= bytes.len() {
                    if let Some(text) = input.get(i..i + len) {
                        if let Some(replacement) = decode_entity(text) {
                            matched = Some((len, replacement));
                            break;
                        }
                    }
                }
            }
            if let Some((len, replacement)) = matched {
                out.push_str(replacement);
                i += len;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rel_end) = input[i..].find('>') {
                let tag = &input[i + 1..i + rel_end];
                let lower = tag.to_ascii_lowercase();
                let trimmed = lower.trim();
                let closing_tag = trimmed.starts_with('/');
                let name = if closing_tag {
                    trimmed[1..].trim_start()
                } else {
                    trimmed
                };
                if name.starts_with("br") {
                    out.push('\n');
                } else if closing_tag
                    && (name == "p"
                        || name == "div"
                        || name == "li"
                        || (name.len() == 2
                            && name.starts_with('h')
                            && matches!(name.as_bytes()[1], b'1'..=b'6')))
                {
                    out.push('\n');
                }
                i += rel_end + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 剥离 Civitai 描述富文本标签并压缩空白（与旧 `stripHtml` 输出一致）。
pub fn strip_html(html: &str) -> String {
    let with_breaks = strip_tags(html);
    let decoded = decode_entities(&with_breaks);
    // 折叠 3 个及以上连续换行为 2 个
    let mut collapsed = String::with_capacity(decoded.len());
    let mut newline_run = 0usize;
    for ch in decoded.chars() {
        if ch == '\n' {
            newline_run += 1;
            if newline_run <= 2 {
                collapsed.push(ch);
            }
        } else {
            newline_run = 0;
            collapsed.push(ch);
        }
    }
    collapsed.trim().to_string()
}

/// 一键补全结果（仅补空缺字段，绝不覆盖用户已有标注）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CivitaiCompletePatch {
    pub patch: Map<String, Value>,
    pub applied: Vec<String>,
}

/// 由版本信息与当前元数据构造「一键补全」补丁（与旧 `civitaiCompletePatch` 一致）。
pub fn civitai_complete_patch(meta: &Value, info: &CivitaiVersionInfo) -> CivitaiCompletePatch {
    let mut patch = Map::new();
    let meta_obj = meta.as_object();
    let has_trigger = meta_obj
        .and_then(|object| object.get("triggerWords"))
        .and_then(|value| value.as_str())
        .map(|text| !text.is_empty())
        .unwrap_or(false);
    if !has_trigger && !info.trained_words.is_empty() {
        let joined: String = info.trained_words.join(", ").chars().take(1000).collect();
        if !joined.trim().is_empty() {
            patch.insert("triggerWords".to_string(), Value::String(joined));
        }
    }
    let has_note = meta_obj
        .and_then(|object| object.get("note"))
        .and_then(|value| value.as_str())
        .map(|text| !text.is_empty())
        .unwrap_or(false);
    if !has_note && !info.description.is_empty() {
        let text: String = strip_html(&info.description).chars().take(2000).collect();
        if !text.is_empty() {
            patch.insert("note".to_string(), Value::String(text));
        }
    }
    let applied: Vec<String> = patch.keys().cloned().collect();
    CivitaiCompletePatch { patch, applied }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(trained: &[&str], description: &str) -> CivitaiVersionInfo {
        CivitaiVersionInfo {
            url: String::new(),
            model_name: String::new(),
            version_name: String::new(),
            base_model: String::new(),
            trained_words: trained.iter().map(|s| s.to_string()).collect(),
            description: description.to_string(),
            images: vec![],
            videos: vec![],
        }
    }

    #[test]
    fn strip_html_matches_legacy_examples() {
        assert_eq!(
            strip_html("<p>第一段</p><div>第二段<br/>换行</div>"),
            "第一段\n第二段\n换行"
        );
        assert_eq!(strip_html("<b>粗体</b> &amp; &lt;x&gt;"), "粗体 & <x>");
        // 单趟解码：&amp;lt; 只解一层为 &lt;，不会再变 <
        assert_eq!(strip_html("&amp;lt;"), "&lt;");
        // 连续 3 个以上换行折叠为 2 个
        assert_eq!(strip_html("<p>a</p>\n\n\n<p>b</p>"), "a\n\nb");
        assert_eq!(strip_html(""), "");
        assert_eq!(strip_html("plain text"), "plain text");
    }

    #[test]
    fn complete_patch_only_fills_empty_fields() {
        let info = info(&["hero", "style"], "<p>说明 &amp; 用法</p>");
        let result = civitai_complete_patch(&json!({}), &info);
        assert_eq!(result.patch["triggerWords"], "hero, style");
        assert_eq!(result.patch["note"], "说明 & 用法");
        assert_eq!(result.applied.len(), 2);

        let result = civitai_complete_patch(
            &json!({ "triggerWords": "用户词", "note": "用户备注" }),
            &info,
        );
        assert!(result.patch.is_empty());
        assert!(result.applied.is_empty());
    }

    #[test]
    fn complete_patch_truncates_and_skips_blank() {
        let long = "a".repeat(1200);
        let result = civitai_complete_patch(&json!({}), &info(&[&long], ""));
        let words = result.patch["triggerWords"].as_str().unwrap();
        assert_eq!(words.chars().count(), 1000);
        assert!(!result.patch.contains_key("note"));

        let result = civitai_complete_patch(&json!({}), &info(&[], "   "));
        assert!(result.patch.is_empty());
    }
}
