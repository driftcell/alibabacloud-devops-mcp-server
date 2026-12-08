use askama::Template;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::RenderMarkdown;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamSearchArgs {
    /// BM25 query over upstream tool names and descriptions.
    #[serde(default)]
    pub query: Option<String>,
    /// Exact upstream tool name. When present, declarations are returned by default.
    #[serde(default)]
    pub name: Option<String>,
    /// Maximum matches, from 1 to 20. Defaults to 5.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Include TypeScript declarations for matched tools.
    #[serde(default)]
    pub include_declarations: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamSearchResults {
    pub catalog_version: String,
    pub total_tools: usize,
    pub matches: Vec<UpstreamSearchMatch>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamSearchMatch {
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    #[serde(skip)]
    #[schemars(skip)]
    pub declaration: Option<String>,
}

impl RenderMarkdown for UpstreamSearchResults {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        UpstreamSearchTemplate { results: self }.render()
    }
}

#[derive(Template)]
#[template(path = "upstream/search.md")]
struct UpstreamSearchTemplate<'a> {
    results: &'a UpstreamSearchResults,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_share_one_code_block_without_duplicate_descriptions() {
        let results = UpstreamSearchResults {
            catalog_version: "catalog".into(),
            total_tools: 203,
            matches: vec![
                UpstreamSearchMatch {
                    name: "tool_a".into(),
                    description: "Description A".into(),
                    score: None,
                    declaration: Some(
                        "  /** Description A */\n  \"tool_a\"(): Promise<unknown>;".into(),
                    ),
                },
                UpstreamSearchMatch {
                    name: "tool_b".into(),
                    description: "Description B".into(),
                    score: None,
                    declaration: None,
                },
            ],
        };
        let markdown = results.render_markdown().expect("render");

        assert_eq!(markdown.matches("```ts").count(), 1);
        assert_eq!(markdown.matches("declare const tools").count(), 1);
        assert_eq!(markdown.matches("Description A").count(), 1);
        assert!(markdown.contains("// tool: tool_b — Description B"));
        assert!(markdown.contains("// tool: tool_b"));
        assert!(!markdown.contains("### `tool_a`"));
    }
}
