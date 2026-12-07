use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const DEFAULT_PAGE: u32 = 1;
pub const DEFAULT_PER_PAGE: u32 = 10;

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Pagination {
    /// 1-based page number. Defaults to 1.
    #[serde(default = "default_page")]
    pub page: u32,

    /// Number of items per page, from 1 to 200. Defaults to 10.
    /// Detailed project overviews are limited to 10 items per page.
    #[serde(default = "default_per_page")]
    pub per_page: u32,
}

impl Default for Pagination {
    fn default() -> Self {
        Self { page: DEFAULT_PAGE, per_page: DEFAULT_PER_PAGE }
    }
}

const fn default_page() -> u32 {
    DEFAULT_PAGE
}

const fn default_per_page() -> u32 {
    DEFAULT_PER_PAGE
}

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ResponseFormat {
    /// Return only the project list and pagination metadata.
    #[default]
    Concise,
    /// Include the total project count, current-user details, and per-project statistics.
    Detailed,
}

impl ResponseFormat {
    pub fn is_detailed(self) -> bool {
        matches!(self, Self::Detailed)
    }
}

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ImageMode {
    /// Embed pre-signed OSS URLs in Markdown without downloading image bytes.
    #[default]
    Url,
    /// Download image bytes and return native MCP image content blocks.
    Mcp,
}
