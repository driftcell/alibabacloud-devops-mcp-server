use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use url::Url;
use yunxiao_client::WorkItemFile;

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    pub marker: String,
    pub ordinal: u32,
    pub alt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub is_image: bool,
}

impl MediaItem {
    fn pending(
        marker: String,
        ordinal: u32,
        alt: String,
        file_id: Option<String>,
        url: Option<String>,
    ) -> Self {
        Self {
            marker,
            ordinal,
            alt,
            file_id,
            name: None,
            suffix: None,
            size_bytes: None,
            mime_type: None,
            url,
            is_image: true,
        }
    }

    pub fn apply_file(&mut self, file: &WorkItemFile) {
        self.name = file.name.clone();
        self.suffix = file.suffix.clone();
        self.size_bytes = file.size;
        self.url = file.url.clone();
        self.mime_type = self.suffix.as_deref().and_then(mime_type_from_suffix).map(str::to_owned);
        self.is_image = self.mime_type.is_some();
    }

    pub fn from_attachment(
        id: String,
        file_id: Option<String>,
        name: Option<String>,
        size: Option<u64>,
        suffix: Option<String>,
        url: Option<String>,
    ) -> Self {
        let mime_type = suffix.as_deref().and_then(mime_type_from_suffix).map(str::to_owned);
        Self {
            marker: format!("[[media:attachment-{id}]]"),
            ordinal: 0,
            alt: name.clone().unwrap_or_else(|| "attachment".into()),
            file_id,
            name,
            suffix,
            size_bytes: size,
            mime_type: mime_type.clone(),
            url,
            is_image: mime_type.is_some(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RichTextView {
    pub format: Option<String>,
    pub text: String,
    pub media: Vec<MediaItem>,
}

pub fn parse_rich_text(raw: Option<&str>, format: Option<&str>, owner: &str) -> RichTextView {
    let mut renderer = RichTextRenderer { owner, media: Vec::new() };
    let mut text = raw.unwrap_or_default().to_owned();

    if let Some(raw) = raw
        && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(raw)
    {
        if let Some(json_ml) = object.get("jsonMLValue") {
            text = renderer.render_node(json_ml);
        } else if let Some(html) = object.get("htmlValue").and_then(Value::as_str) {
            text = renderer.append_media(html.to_owned());
        }
    } else if raw.is_some() {
        text = renderer.append_media(text);
    }

    RichTextView {
        format: format.map(str::to_owned),
        text: text.trim().to_owned(),
        media: renderer.media,
    }
}

struct RichTextRenderer<'a> {
    owner: &'a str,
    media: Vec<MediaItem>,
}

impl RichTextRenderer<'_> {
    fn render_node(&mut self, node: &Value) -> String {
        match node {
            Value::String(text) => text.clone(),
            Value::Array(parts) => {
                let Some(tag) = parts.first().and_then(Value::as_str) else {
                    return parts.iter().map(|part| self.render_node(part)).collect();
                };
                let attributes = parts.get(1).and_then(Value::as_object);
                if tag == "img" {
                    return self.render_image(attributes);
                }

                let children =
                    parts.iter().skip(2).map(|part| self.render_node(part)).collect::<String>();
                match tag {
                    "p" | "article" | "root" => format!("{children}\n\n"),
                    "br" => "\n".into(),
                    "strong" | "b" => format!("**{children}**"),
                    "em" | "i" => format!("*{children}*"),
                    "code" => format!("`{children}`"),
                    "pre" => format!("```\n{children}\n```\n\n"),
                    "blockquote" => format!("> {children}\n\n"),
                    "li" => format!("- {children}\n"),
                    "a" => {
                        let href = attributes
                            .and_then(|attributes| attributes.get("href"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        format!("[{children}]({href})")
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = tag[1..].parse::<usize>().unwrap_or(2);
                        format!("{} {children}\n\n", "#".repeat(level))
                    }
                    _ => children,
                }
            }
            _ => String::new(),
        }
    }

    fn render_image(&mut self, attributes: Option<&serde_json::Map<String, Value>>) -> String {
        let src = attributes.and_then(|attributes| attributes.get("src")).and_then(Value::as_str);
        let file_id = src.and_then(file_id_from_url);
        let alt = attributes
            .and_then(|attributes| attributes.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("image")
            .to_owned();
        self.push_media(alt, file_id, src.map(str::to_owned))
    }

    fn append_media(&mut self, mut text: String) -> String {
        let file_ids = extract_file_ids(&text);
        for file_id in file_ids {
            let marker = self.push_media("image".into(), Some(file_id), None);
            text.push_str("\n\n");
            text.push_str(&marker);
        }
        text
    }

    fn push_media(&mut self, alt: String, file_id: Option<String>, url: Option<String>) -> String {
        let ordinal = self.media.len() as u32;
        let marker = format!("[[media:{}-{ordinal}]]", self.owner);
        self.media.push(MediaItem::pending(marker.clone(), ordinal, alt, file_id, url));
        marker
    }
}

pub fn finalize_text(text: &str, media: &[MediaItem]) -> Result<String, String> {
    let mut rendered = text.to_owned();
    for item in media {
        let url = item
            .url
            .as_deref()
            .ok_or_else(|| format!("{} has no downloadable URL", item.marker))?;
        let markdown = format!("![{}]({url})", item.alt);
        rendered = rendered.replace(&item.marker, &markdown);
    }
    Ok(rendered)
}

pub fn mime_type_from_suffix(suffix: &str) -> Option<&'static str> {
    match suffix.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn file_id_from_url(src: &str) -> Option<String> {
    Url::parse(src).ok()?.query_pairs().find_map(|(key, value)| {
        (key == "fileIdentifier" && !value.is_empty()).then(|| value.into_owned())
    })
}

fn extract_file_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for suffix in text.split("fileIdentifier=").skip(1) {
        let id: String = suffix.chars().take(26).collect();
        if id.len() == 26 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_jsonml_text_and_images_in_order() {
        let raw = r#"{
            "htmlValue":"ignored",
            "jsonMLValue":["root",{},
                ["p",{},"before"],
                ["img",{"name":"image.png","src":"https://devops.aliyun.com/projex/api/workitem/file/url?fileIdentifier=0123456789abcdef01234567"}],
                ["p",{},"after"]
            ]
        }"#;
        let view = parse_rich_text(Some(raw), Some("RICHTEXT"), "description");
        assert!(view.text.contains("before"));
        assert!(view.text.contains("[[media:description-0]]"));
        assert!(view.text.contains("after"));
        assert_eq!(view.media.len(), 1);
        assert_eq!(view.media[0].file_id.as_deref(), Some("0123456789abcdef01234567"));
    }

    #[test]
    fn plain_richtext_comments_do_not_require_json() {
        let view = parse_rich_text(Some("line 1\nline 2"), Some("RICHTEXT"), "comment-1");
        assert_eq!(view.text, "line 1\nline 2");
        assert!(view.media.is_empty());
    }

    #[test]
    fn finalize_text_embeds_oss_urls_for_all_images() {
        let raw = r#"{
            "jsonMLValue":["root",{},
                ["p",{},"before"],
                ["img",{"name":"image.png","src":"https://devops.aliyun.com/projex/api/workitem/file/url?fileIdentifier=0123456789abcdef01234567"}]
            ]
        }"#;
        let mut view = parse_rich_text(Some(raw), Some("RICHTEXT"), "description");
        assert_eq!(view.media.len(), 1);
        view.media[0].url =
            Some("https://example.oss-cn-hangzhou.aliyuncs.com/a.png?Signature=x".into());
        let rendered = finalize_text(&view.text, &view.media).expect("rendered");
        assert!(rendered.contains(
            "![image.png](https://example.oss-cn-hangzhou.aliyuncs.com/a.png?Signature=x)"
        ));
        assert!(!rendered.contains("[[media:"));
    }

    #[test]
    fn suffixes_are_normalized_for_images() {
        assert_eq!(mime_type_from_suffix(".PNG"), Some("image/png"));
        assert_eq!(mime_type_from_suffix("jpeg"), Some("image/jpeg"));
        assert_eq!(mime_type_from_suffix("svg"), None);
    }
}
