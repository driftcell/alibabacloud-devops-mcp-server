pub trait RenderMarkdown {
    fn render_markdown(&self) -> Result<String, askama::Error>;
}
