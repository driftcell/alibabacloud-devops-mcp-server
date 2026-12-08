mod dts;
mod tokenizer;

use std::{collections::HashMap, sync::Arc};

use tantivy::{
    Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term,
    collector::TopDocs,
    query::{
        BooleanQuery, BoostQuery, ConstScoreQuery, Occur, PhrasePrefixQuery, Query, TermQuery,
    },
    schema::{
        Field, IndexRecordOption, NumericOptions, Schema, TextFieldIndexing, TextOptions,
        Value as _,
    },
    tokenizer::{LowerCaser, RawTokenizer, TextAnalyzer},
};
use thiserror::Error;
use tokio::sync::RwLock;
use yunxiao_upstream::{Catalog, ToolMeta};

pub use dts::{declaration, declaration_body};
use tokenizer::{MixedTokenizer, tokenize};

#[derive(Clone, Default)]
pub struct SearchIndex {
    snapshot: Arc<RwLock<Option<Arc<Snapshot>>>>,
}

impl SearchIndex {
    pub async fn search(
        &self,
        catalog: Arc<Catalog>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, SearchError> {
        let snapshot = self.snapshot(catalog).await?;
        snapshot.search(query, limit)
    }

    pub async fn exact(
        &self,
        catalog: Arc<Catalog>,
        name: &str,
    ) -> Result<Option<ToolMeta>, SearchError> {
        Ok(self.snapshot(catalog).await?.exact(name))
    }

    async fn snapshot(&self, catalog: Arc<Catalog>) -> Result<Arc<Snapshot>, SearchError> {
        {
            let snapshot = self.snapshot.read().await;
            if let Some(snapshot) = snapshot.as_ref()
                && snapshot.catalog.version == catalog.version
            {
                return Ok(snapshot.clone());
            }
        }
        let next = tokio::task::spawn_blocking(move || Snapshot::build(catalog))
            .await
            .map_err(|_| SearchError::BuildTask)??;
        let next = Arc::new(next);
        *self.snapshot.write().await = Some(next.clone());
        Ok(next)
    }
}

pub struct Snapshot {
    catalog: Arc<Catalog>,
    reader: IndexReader,
    fields: Fields,
    by_name: HashMap<String, usize>,
}

impl Snapshot {
    fn build(catalog: Arc<Catalog>) -> Result<Self, SearchError> {
        let mut builder = Schema::builder();
        let name = builder.add_text_field(
            "name",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default().set_index_option(IndexRecordOption::WithFreqs),
            ),
        );
        let name_exact = builder.add_text_field(
            "name_exact",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("raw_lower")
                    .set_index_option(IndexRecordOption::Basic),
            ),
        );
        let description = builder.add_text_field(
            "description",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("mixed")
                    .set_index_option(IndexRecordOption::WithFreqs),
            ),
        );
        let ord = builder.add_u64_field("ord", NumericOptions::default().set_stored());
        let schema = builder.build();
        let index = Index::create_in_ram(schema);
        index.tokenizers().register(
            "raw_lower",
            TextAnalyzer::builder(RawTokenizer::default()).filter(LowerCaser).build(),
        );
        index
            .tokenizers()
            .register("mixed", TextAnalyzer::builder(MixedTokenizer).filter(LowerCaser).build());

        let mut writer: IndexWriter<TantivyDocument> =
            index.writer_with_num_threads(1, 15_000_000)?;
        for (ordinal, tool) in catalog.tools.iter().enumerate() {
            let mut document = TantivyDocument::default();
            document.add_text(name, &tool.name);
            document.add_text(name_exact, &tool.name);
            document.add_text(description, &tool.description);
            document.add_u64(ord, ordinal as u64);
            writer.add_document(document)?;
        }
        writer.commit()?;
        drop(writer);
        let reader = index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?;
        let by_name =
            catalog.tools.iter().enumerate().map(|(ord, tool)| (tool.name.clone(), ord)).collect();
        Ok(Self { catalog, reader, fields: Fields { name, name_exact, description, ord }, by_name })
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, SearchError> {
        let normalized = query.trim().to_lowercase();
        if normalized.is_empty() {
            return Err(SearchError::EmptyQuery);
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if is_tool_name(&normalized) {
            clauses.push((
                Occur::Should,
                Box::new(ConstScoreQuery::new(
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.fields.name_exact, &normalized),
                        IndexRecordOption::Basic,
                    )),
                    1_000.0,
                )),
            ));
            clauses.push((
                Occur::Should,
                Box::new(ConstScoreQuery::new(
                    Box::new(PhrasePrefixQuery::new(vec![Term::from_field_text(
                        self.fields.name_exact,
                        &normalized,
                    )])),
                    100.0,
                )),
            ));
        }
        for token in tokenize(&normalized) {
            clauses.push((
                Occur::Should,
                Box::new(BoostQuery::new(
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.fields.name, &token.text),
                        IndexRecordOption::WithFreqs,
                    )),
                    5.0,
                )),
            ));
            clauses.push((
                Occur::Should,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.description, &token.text),
                    IndexRecordOption::WithFreqs,
                )),
            ));
        }
        if clauses.is_empty() {
            return Err(SearchError::EmptyQuery);
        }

        let query = BooleanQuery::new(clauses);
        let collector = TopDocs::with_limit(limit.clamp(1, 20)).order_by_score();
        let searcher = self.reader.searcher();
        let matches = searcher.search(&query, &collector)?;
        let mut hits = Vec::with_capacity(matches.len());
        for (score, address) in matches {
            let document = searcher.doc::<TantivyDocument>(address)?;
            let ord = document
                .get_first(self.fields.ord)
                .and_then(|value| value.as_u64())
                .ok_or(SearchError::MissingOrdinal)? as usize;
            let tool = self.catalog.tools.get(ord).ok_or(SearchError::MissingOrdinal)?.clone();
            hits.push(SearchHit { tool, score });
        }
        Ok(hits)
    }

    pub fn exact(&self, name: &str) -> Option<ToolMeta> {
        self.by_name.get(name).and_then(|ord| self.catalog.tools.get(*ord)).cloned()
    }
}

struct Fields {
    name: Field,
    name_exact: Field,
    description: Field,
    ord: Field,
}

#[derive(Clone)]
pub struct SearchHit {
    pub tool: ToolMeta,
    pub score: f32,
}

#[derive(Debug, Error)]
pub enum SearchError {
    #[error("tantivy operation failed")]
    Tantivy(#[from] tantivy::TantivyError),
    #[error("search query must not be empty")]
    EmptyQuery,
    #[error("search index build task failed")]
    BuildTask,
    #[error("search result is missing its catalog ordinal")]
    MissingOrdinal,
}

fn is_tool_name(query: &str) -> bool {
    !query.is_empty()
        && query.len() <= 128
        && query
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::json;

    use super::*;

    fn catalog() -> Arc<Catalog> {
        Arc::new(Catalog {
            version: "test".into(),
            fetched_at: Instant::now(),
            tools: vec![
                ToolMeta {
                    name: "get_work_item".into(),
                    description: "获取工作项详情，包括评论和附件".into(),
                    input_schema: json!({}),
                },
                ToolMeta {
                    name: "search_projects".into(),
                    description: "Search Yunxiao projects".into(),
                    input_schema: json!({}),
                },
            ],
            connection: Default::default(),
        })
    }

    #[tokio::test]
    async fn exact_and_chinese_queries_return_expected_tools() {
        let index = SearchIndex::default();
        let exact = index.search(catalog(), "get_work_item", 5).await.unwrap();
        assert_eq!(exact[0].tool.name, "get_work_item");

        let chinese = index.search(catalog(), "工作项", 5).await.unwrap();
        assert_eq!(chinese[0].tool.name, "get_work_item");
    }
}
