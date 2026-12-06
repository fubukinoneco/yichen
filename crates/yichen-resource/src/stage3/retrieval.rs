use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use yichen_contracts::{
    RESOURCE_STAGE3_MAX_QUERY_TOP_K, ResourceStage3NodeKind, ResourceStage3QueryHit,
    ResourceStage3QueryResult, ResourceStage3SourceLocator,
};

use super::Stage3DomainError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3LexicalDocument {
    pub corpus_id: String,
    pub corpus_version: u64,
    pub node_id: String,
    pub node_kind: ResourceStage3NodeKind,
    pub text: String,
    pub source_locator: ResourceStage3SourceLocator,
    pub body_sha256: String,
    pub analysis_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3LexicalMatch {
    pub corpus_id: String,
    pub corpus_version: u64,
    pub node_id: String,
    pub node_kind: ResourceStage3NodeKind,
    pub score: f64,
    pub preview: String,
    pub source_locator: ResourceStage3SourceLocator,
    pub body_sha256: String,
    pub analysis_revision: Option<u64>,
}

pub fn retain_stage3_query_hits_for_active_corpora(
    result: &mut ResourceStage3QueryResult,
    active: &[(String, u64)],
) {
    result.hits.retain(|hit| {
        active.iter().any(|(corpus_id, corpus_version)| {
            corpus_id == &hit.corpus_id && *corpus_version == hit.corpus_version
        })
    });
}

impl Stage3LexicalMatch {
    #[must_use]
    pub fn into_query_hit(self) -> ResourceStage3QueryHit {
        ResourceStage3QueryHit {
            corpus_id: self.corpus_id,
            corpus_version: self.corpus_version,
            node_id: self.node_id,
            node_kind: self.node_kind,
            score: self.score,
            preview: self.preview,
            source_locator: self.source_locator,
            body_sha256: self.body_sha256,
            analysis_revision: self.analysis_revision,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Stage3LexicalIndex {
    documents: Vec<Stage3LexicalDocument>,
    term_counts: Vec<BTreeMap<String, u32>>,
    document_lengths: Vec<u32>,
    document_frequency: BTreeMap<String, u32>,
    average_document_length: f64,
}

impl Stage3LexicalIndex {
    pub fn build(documents: Vec<Stage3LexicalDocument>) -> Result<Self, Stage3DomainError> {
        if documents.is_empty() {
            return Err(Stage3DomainError::validation(
                "lexical index requires at least one retrievable document",
            ));
        }
        let mut identities = BTreeSet::new();
        let mut term_counts = Vec::with_capacity(documents.len());
        let mut document_lengths = Vec::with_capacity(documents.len());
        let mut document_frequency = BTreeMap::<String, u32>::new();
        for document in &documents {
            if document.corpus_id.trim().is_empty()
                || document.corpus_version == 0
                || document.node_id.trim().is_empty()
                || document.text.trim().is_empty()
                || document.body_sha256.len() != 64
                || document.analysis_revision == Some(0)
                || !identities.insert((document.corpus_id.as_str(), document.node_id.as_str()))
            {
                return Err(Stage3DomainError::validation(
                    "lexical documents require unique identity, text, digest and positive versions",
                ));
            }
            document
                .source_locator
                .validate()
                .map_err(|error| Stage3DomainError::validation(error.to_string()))?;
            let tokens = tokenize(&document.text);
            if tokens.is_empty() {
                return Err(Stage3DomainError::validation(
                    "lexical documents must contain at least one searchable token",
                ));
            }
            let mut counts = BTreeMap::<String, u32>::new();
            for token in tokens {
                *counts.entry(token).or_default() += 1;
            }
            for term in counts.keys() {
                *document_frequency.entry(term.clone()).or_default() += 1;
            }
            let length = counts.values().copied().sum::<u32>();
            document_lengths.push(length);
            term_counts.push(counts);
        }
        let average_document_length =
            f64::from(document_lengths.iter().sum::<u32>()) / documents.len() as f64;
        Ok(Self {
            documents,
            term_counts,
            document_lengths,
            document_frequency,
            average_document_length,
        })
    }

    pub fn search(
        &self,
        query: &str,
        top_k: u16,
    ) -> Result<Vec<Stage3LexicalMatch>, Stage3DomainError> {
        if top_k == 0 || top_k > RESOURCE_STAGE3_MAX_QUERY_TOP_K {
            return Err(Stage3DomainError::validation(
                "lexical top_k is outside the supported range",
            ));
        }
        let query_tokens = stage3_lexical_query_tokens(query)?;
        let mut query_counts = BTreeMap::<String, u32>::new();
        for token in query_tokens {
            *query_counts.entry(token).or_default() += 1;
        }

        let document_count = self.documents.len() as f64;
        let mut matches = Vec::new();
        for (index, document) in self.documents.iter().enumerate() {
            let counts = &self.term_counts[index];
            let document_length = f64::from(self.document_lengths[index]);
            let mut score = 0.0;
            for (term, query_frequency) in &query_counts {
                let Some(term_frequency) = counts.get(term).copied() else {
                    continue;
                };
                let document_frequency =
                    f64::from(self.document_frequency.get(term).copied().unwrap_or(0));
                let inverse_document_frequency = ((document_count - document_frequency + 0.5)
                    / (document_frequency + 0.5)
                    + 1.0)
                    .ln();
                let term_frequency = f64::from(term_frequency);
                let length_normalization =
                    1.2 * (0.25 + 0.75 * document_length / self.average_document_length.max(1.0));
                score += inverse_document_frequency
                    * (term_frequency * 2.2 / (term_frequency + length_normalization))
                    * f64::from(*query_frequency);
            }
            if score <= 0.0 {
                continue;
            }
            if document
                .text
                .to_lowercase()
                .contains(&query.trim().to_lowercase())
            {
                score += 1.0;
            }
            matches.push(Stage3LexicalMatch {
                corpus_id: document.corpus_id.clone(),
                corpus_version: document.corpus_version,
                node_id: document.node_id.clone(),
                node_kind: document.node_kind,
                score,
                preview: preview(&document.text, query, 320),
                source_locator: document.source_locator.clone(),
                body_sha256: document.body_sha256.clone(),
                analysis_revision: document.analysis_revision,
            });
        }
        matches.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    left.source_locator
                        .normalized_start_byte
                        .cmp(&right.source_locator.normalized_start_byte)
                })
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        matches.truncate(usize::from(top_k));
        Ok(matches)
    }
}

pub(crate) fn stage3_lexical_query_tokens(query: &str) -> Result<Vec<String>, Stage3DomainError> {
    if query.trim().is_empty() {
        return Err(Stage3DomainError::validation(
            "lexical query must not be empty",
        ));
    }
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return Err(Stage3DomainError::validation(
            "lexical query contains no searchable tokens",
        ));
    }
    Ok(tokens)
}

fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk_run = Vec::<char>::new();
    let flush_word = |word: &mut String, tokens: &mut Vec<String>| {
        if !word.is_empty() {
            tokens.push(std::mem::take(word));
        }
    };
    let flush_cjk = |run: &mut Vec<char>, tokens: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        tokens.extend(run.iter().map(char::to_string));
        tokens.extend(run.windows(2).map(|pair| pair.iter().collect::<String>()));
        run.clear();
    };
    for character in text.chars() {
        if is_cjk(character) {
            flush_word(&mut word, &mut tokens);
            cjk_run.push(character);
        } else if character.is_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut tokens);
            word.extend(character.to_lowercase());
        } else {
            flush_word(&mut word, &mut tokens);
            flush_cjk(&mut cjk_run, &mut tokens);
        }
    }
    flush_word(&mut word, &mut tokens);
    flush_cjk(&mut cjk_run, &mut tokens);
    tokens
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xf900..=0xfaff
            | 0x3040..=0x30ff
            | 0xac00..=0xd7af
    )
}

fn preview(text: &str, query: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    // ASCII case folding preserves byte offsets; non-ASCII scripts are matched
    // verbatim so preview slicing can never use offsets from a resized string.
    let lower_text = text.to_ascii_lowercase();
    let lower_query = query.trim().to_ascii_lowercase();
    let match_start = lower_text.find(&lower_query).unwrap_or(0);
    let mut start = match_start.saturating_sub(max_bytes / 3);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + max_bytes).min(text.len());
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[start..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(id: &str, start: u64, text: &str) -> Stage3LexicalDocument {
        Stage3LexicalDocument {
            corpus_id: "corpus-1".to_owned(),
            corpus_version: 1,
            node_id: id.to_owned(),
            node_kind: ResourceStage3NodeKind::Segment,
            text: text.to_owned(),
            source_locator: ResourceStage3SourceLocator {
                normalized_start_byte: start,
                normalized_end_byte: start + text.len() as u64,
                start_line: start + 1,
                end_line: start + 1,
                original_start_byte: Some(start),
                original_end_byte: Some(start + text.len() as u64),
            },
            body_sha256: "a".repeat(64),
            analysis_revision: Some(1),
        }
    }

    #[test]
    fn source_fence_batch_late_change_removes_sql_window_hits() {
        let hit = |corpus_id: &str, corpus_version: u64| ResourceStage3QueryHit {
            corpus_id: corpus_id.to_owned(),
            corpus_version,
            node_id: format!("node-{corpus_version}"),
            node_kind: ResourceStage3NodeKind::Retrieval,
            score: 1.0,
            preview: "match".to_owned(),
            source_locator: ResourceStage3SourceLocator {
                normalized_start_byte: 0,
                normalized_end_byte: 5,
                start_line: 1,
                end_line: 1,
                original_start_byte: Some(0),
                original_end_byte: Some(5),
            },
            body_sha256: "a".repeat(64),
            analysis_revision: None,
        };
        let mut result = ResourceStage3QueryResult {
            query: "match".to_owned(),
            projection_id: "stage3.lexical.v1".to_owned(),
            hits: vec![hit("corpus-current", 2), hit("corpus-late-stale", 1)],
            executed_at_unix_ms: 10,
        };

        retain_stage3_query_hits_for_active_corpora(
            &mut result,
            &[("corpus-current".to_owned(), 2)],
        );

        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].corpus_id, "corpus-current");
        assert_eq!(result.hits[0].corpus_version, 2);
    }

    #[test]
    fn chinese_bigrams_and_english_case_fold_rank_relevant_nodes() {
        let index = Stage3LexicalIndex::build(vec![
            document("node-1", 0, "苏格拉底讨论正义与城邦秩序。"),
            document("node-2", 100, "A republic asks what Justice means."),
            document("node-3", 200, "无关的旅行记录。"),
        ])
        .expect("index");
        let chinese = index.search("正义", 2).expect("search");
        assert_eq!(chinese[0].node_id, "node-1");
        let english = index.search("JUSTICE", 2).expect("search");
        assert_eq!(english[0].node_id, "node-2");
        english[0]
            .clone()
            .into_query_hit()
            .validate()
            .expect("query hit contract");
    }

    #[test]
    fn sql_candidate_tokens_share_the_exact_bm25_tokenizer() {
        assert_eq!(
            stage3_lexical_query_tokens("Justice 城邦").expect("tokens"),
            vec!["justice", "城", "邦", "城邦"]
        );
        assert!(stage3_lexical_query_tokens("---").is_err());
    }

    #[test]
    fn ties_are_stable_by_source_order_and_node_id() {
        let index = Stage3LexicalIndex::build(vec![
            document("node-b", 100, "same term"),
            document("node-a", 0, "same term"),
        ])
        .expect("index");
        let matches = index.search("term", 2).expect("search");
        assert_eq!(
            matches
                .iter()
                .map(|item| item.node_id.as_str())
                .collect::<Vec<_>>(),
            vec!["node-a", "node-b"]
        );
    }

    #[test]
    fn empty_queries_and_out_of_range_top_k_are_rejected() {
        let index = Stage3LexicalIndex::build(vec![document("node-1", 0, "text")]).expect("index");
        assert!(index.search(" ", 1).is_err());
        assert!(index.search("text", 0).is_err());
        assert!(
            index
                .search("text", RESOURCE_STAGE3_MAX_QUERY_TOP_K + 1)
                .is_err()
        );
    }
}
