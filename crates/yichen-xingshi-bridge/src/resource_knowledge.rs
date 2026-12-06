use std::collections::{BTreeMap, BTreeSet};

use postgres::{Row, Transaction};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(test)]
use yichen_contracts::XingshiKnowledgeSearchWeights;
use yichen_contracts::{
    XINGSHI_KNOWLEDGE_MATERIAL_MAX_ENTRIES, XingshiKnowledgeMaterialCompletion,
    XingshiKnowledgeMaterialCompletionProbe, XingshiKnowledgeMaterialEntryInput,
    XingshiKnowledgeMaterialEntryListRequest, XingshiKnowledgeMaterialEntryListResult,
    XingshiKnowledgeMaterialEntryRecord, XingshiKnowledgeMaterialIngestRequest,
    XingshiKnowledgeMaterialIngestResult, XingshiKnowledgeMaterialSourceKind,
    XingshiKnowledgeSearchHit, XingshiKnowledgeSearchMode, XingshiKnowledgeSearchRequest,
    XingshiKnowledgeSearchResult,
};

use crate::knowledge::{
    PostgresXingshiKnowledgeStore, XingshiKnowledgeError, XingshiKnowledgeErrorKind, error,
};

pub const XINGSHI_LOCAL_SEMANTIC_BACKEND: &str = "local_lexical_semantic_v1";
pub const XINGSHI_LOCAL_VECTOR_BACKEND: &str = "local_feature_hash_256_v1";

const FEATURE_VECTOR_DIMENSIONS: usize = 256;
const MAX_STORED_SEMANTIC_TERMS: usize = 4_096;

struct PreparedEntry<'a> {
    input: &'a XingshiKnowledgeMaterialEntryInput,
    search_text: String,
    semantic_terms: Vec<String>,
    feature_vector: Vec<f32>,
}

impl PostgresXingshiKnowledgeStore {
    /// Atomically replaces one resource's formal knowledge entries. It does not
    /// create or consume pending-review records.
    pub fn ingest_knowledge_material(
        &self,
        request: &XingshiKnowledgeMaterialIngestRequest,
    ) -> Result<XingshiKnowledgeMaterialIngestResult, XingshiKnowledgeError> {
        let prepared = prepare_ingest(request)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let result = ingest_in_transaction(&mut transaction, request, &prepared, false)?;
        transaction
            .commit()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    /// Upserts one package-authoritative database document without pruning
    /// sibling package sources. Execution uses this immediately after the YCR
    /// commit; the query facade later performs the complete manifest sync.
    pub fn upsert_resource_database_cache(
        &self,
        request: &XingshiKnowledgeMaterialIngestRequest,
    ) -> Result<XingshiKnowledgeMaterialIngestResult, XingshiKnowledgeError> {
        if !valid_resource_database_cache_request(&request.workspace_id, request) {
            return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
        }
        let prepared = prepare_ingest(request)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let result = ingest_in_transaction(&mut transaction, request, &prepared, true)?;
        transaction
            .commit()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    /// Rebuilds the disposable resource-database query cache from one complete
    /// package manifest. Upserts and stale-source removal share one transaction;
    /// Xingshi-native and external material rows are outside this boundary.
    pub fn sync_resource_database_cache(
        &self,
        workspace_id: &str,
        requests: &[XingshiKnowledgeMaterialIngestRequest],
    ) -> Result<Vec<XingshiKnowledgeMaterialIngestResult>, XingshiKnowledgeError> {
        validate_scope(workspace_id)?;
        let mut source_keys = BTreeSet::new();
        for request in requests {
            if !valid_resource_database_cache_request(workspace_id, request)
                || !source_keys.insert(request.source_key.clone())
            {
                return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
            }
            request
                .validate()
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        }

        let manifest = source_keys.into_iter().collect::<Vec<_>>();
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let mut results = Vec::with_capacity(requests.len());
        for request in requests {
            if let Some(row) = transaction
                .query_opt(
                    "SELECT source_kind,source_key,source_revision,resource_id,item_id,
                            credential_revision,knowledge_version,source_sha256,cleaned_copy_ref,
                            category,ingest_id,ingest_digest,entry_count,indexed_at_unix_ms
                     FROM yichen_xingshi.knowledge_material_heads
                     WHERE workspace_id=$1 AND source_key=$2
                     FOR UPDATE",
                    &[&workspace_id, &request.source_key],
                )
                .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            {
                let current = ingest_result_from_head(workspace_id, &row)?;
                if resource_database_cache_head_matches(&current, request) {
                    results.push(current);
                    continue;
                }
            }
            let entries = prepare_ingest(request)?;
            results.push(ingest_in_transaction(
                &mut transaction,
                request,
                &entries,
                true,
            )?);
        }
        transaction
            .execute(
                "DELETE FROM yichen_xingshi.knowledge_base
                 WHERE workspace_id=$1 AND material_source_kind='local_item'
                   AND material_source_key LIKE 'local:resource:%:item:%'
                   AND NOT (material_source_key=ANY($2))",
                &[&workspace_id, &manifest],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        transaction
            .execute(
                "DELETE FROM yichen_xingshi.knowledge_material_heads
                 WHERE workspace_id=$1 AND source_kind='local_item'
                   AND source_key LIKE 'local:resource:%:item:%'
                   AND NOT (source_key=ANY($2))",
                &[&workspace_id, &manifest],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        transaction
            .commit()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        Ok(results)
    }

    pub fn knowledge_material_head(
        &self,
        workspace_id: &str,
        source_key: &str,
    ) -> Result<Option<XingshiKnowledgeMaterialIngestResult>, XingshiKnowledgeError> {
        validate_scope(workspace_id)?;
        validate_identifier(source_key)?;
        self.client()?
            .query_opt(
                "SELECT source_kind,source_key,source_revision,resource_id,item_id,
                        credential_revision,knowledge_version,source_sha256,cleaned_copy_ref,
                        category,ingest_id,ingest_digest,entry_count,indexed_at_unix_ms
                 FROM yichen_xingshi.knowledge_material_heads
                 WHERE workspace_id=$1 AND source_key=$2",
                &[&workspace_id, &source_key],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            .map(|row| ingest_result_from_head(workspace_id, &row))
            .transpose()
    }

    /// Projects the single `whether knowledge exists` fact for the caller's
    /// current source revisions. Package completion is intentionally left to
    /// the host to aggregate from its eligible item set.
    pub fn knowledge_material_completion(
        &self,
        workspace_id: &str,
        probes: &[XingshiKnowledgeMaterialCompletionProbe],
    ) -> Result<Vec<XingshiKnowledgeMaterialCompletion>, XingshiKnowledgeError> {
        validate_scope(workspace_id)?;
        if probes.is_empty() || probes.len() > XINGSHI_KNOWLEDGE_MATERIAL_MAX_ENTRIES {
            return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
        }
        let mut keys = BTreeSet::new();
        for probe in probes {
            probe
                .validate()
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
            if !keys.insert(probe.source_key.clone()) {
                return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
            }
        }
        let source_keys = keys.into_iter().collect::<Vec<_>>();
        let rows = self
            .client()?
            .query(
                "SELECT source_key,source_revision,knowledge_version,indexed_at_unix_ms
                 FROM yichen_xingshi.knowledge_material_heads
                 WHERE workspace_id=$1 AND source_key=ANY($2)",
                &[&workspace_id, &source_keys],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let stored = rows
            .iter()
            .map(|row| {
                Ok((
                    row.get::<_, String>("source_key"),
                    (
                        row.get::<_, String>("source_revision"),
                        positive_u64(row.get("knowledge_version"))?,
                        positive_u64(row.get("indexed_at_unix_ms"))?,
                    ),
                ))
            })
            .collect::<Result<BTreeMap<_, _>, XingshiKnowledgeError>>()?;
        Ok(probes
            .iter()
            .map(|probe| {
                let stored_entry = stored.get(&probe.source_key);
                let knowledge_version = stored_entry
                    .filter(|(revision, _, _)| revision == &probe.source_revision)
                    .map(|(_, version, _)| *version);
                let indexed_at_unix_ms = stored_entry
                    .filter(|(revision, _, _)| revision == &probe.source_revision)
                    .map(|(_, _, indexed_at)| *indexed_at);
                XingshiKnowledgeMaterialCompletion {
                    source_key: probe.source_key.clone(),
                    source_revision: probe.source_revision.clone(),
                    completed: knowledge_version.is_some(),
                    knowledge_version,
                    indexed_at_unix_ms,
                }
            })
            .collect())
    }

    pub fn list_knowledge_material_entries(
        &self,
        request: &XingshiKnowledgeMaterialEntryListRequest,
    ) -> Result<XingshiKnowledgeMaterialEntryListResult, XingshiKnowledgeError> {
        request
            .validate()
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let source_key = request.source_key.as_deref();
        let resource_id = request.resource_id.map(positive_db).transpose()?;
        let query_limit = i64::from(request.limit) + 1;
        let rows = self
            .client()?
            .query(
                "SELECT k.knowledge_id,k.workspace_id,k.material_source_kind,
                        k.material_source_key,k.material_source_revision,k.resource_id,k.item_id,
                        k.knowledge_version,
                        k.stable_key,k.node_key,k.parent_node_key,k.ordinal,k.category,k.node_type,
                        k.title,k.content_text,k.summary,k.attributes::text AS attributes,
                        k.tags::text AS tags,k.source_locator::text AS source_locator,
                        k.created_at_unix_ms
                 FROM yichen_xingshi.knowledge_base k
                 JOIN yichen_xingshi.knowledge_material_heads h
                   ON h.workspace_id=k.workspace_id AND h.source_key=k.material_source_key
                  AND h.knowledge_version=k.knowledge_version
                 WHERE k.workspace_id=$1
                   AND k.material_source_kind='local_item'
                   AND k.material_source_key LIKE 'local:resource:%:item:%'
                   AND ($2::text IS NULL OR k.material_source_key=$2)
                   AND ($3::bigint IS NULL OR k.resource_id=$3)
                 ORDER BY k.material_source_key,k.parent_node_key NULLS FIRST,k.ordinal,k.knowledge_id
                 OFFSET $4 LIMIT $5",
                &[
                    &request.workspace_id,
                    &source_key,
                    &resource_id,
                    &nonnegative_db(request.offset)?,
                    &query_limit,
                ],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let has_more = rows.len() > request.limit as usize;
        let entries = rows
            .iter()
            .take(request.limit as usize)
            .map(parse_resource_entry)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(XingshiKnowledgeMaterialEntryListResult {
            next_offset: has_more.then(|| request.offset + u64::from(request.limit)),
            entries,
        })
    }

    pub fn search_knowledge_entries(
        &self,
        request: &XingshiKnowledgeSearchRequest,
    ) -> Result<XingshiKnowledgeSearchResult, XingshiKnowledgeError> {
        request
            .validate()
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let resource_id = request.resource_id.map(positive_db).transpose()?;
        let source_key = request.source_key.as_deref();
        let query_text = normalize_text(&request.query);
        let query_terms = semantic_terms(&request.query);
        let query_vector = feature_vector(&request.query);
        let weights = request.weights.unwrap_or_default();
        let direct_weight = f64::from(weights.direct);
        let semantic_weight = f64::from(weights.semantic);
        let vector_weight = f64::from(weights.vector);
        let result_limit = i64::from(request.limit);
        let search_sql = knowledge_search_sql(request.mode);
        let rows = self
            .client()?
            .query(
                &search_sql,
                &[
                    &request.workspace_id,
                    &source_key,
                    &resource_id,
                    &query_text,
                    &query_terms,
                    &query_vector,
                    &direct_weight,
                    &semantic_weight,
                    &vector_weight,
                    &result_limit,
                ],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let hits = rows
            .iter()
            .map(|row| {
                Ok(XingshiKnowledgeSearchHit {
                    entry: parse_resource_entry(row)?,
                    score: parse_search_score(row.get("score"))?,
                    direct_score: parse_search_score(row.get("direct_score"))?,
                    semantic_score: parse_search_score(row.get("semantic_score"))?,
                    vector_score: parse_search_score(row.get("vector_score"))?,
                })
            })
            .collect::<Result<Vec<_>, XingshiKnowledgeError>>()?;
        Ok(XingshiKnowledgeSearchResult {
            hits,
            semantic_backend: XINGSHI_LOCAL_SEMANTIC_BACKEND.to_owned(),
            vector_backend: XINGSHI_LOCAL_VECTOR_BACKEND.to_owned(),
        })
    }
}

const SEARCH_TERM_OVERLAP_SQL: &str = r#"
CROSS JOIN LATERAL (
    SELECT COUNT(*)::double precision AS overlap_count
    FROM unnest(search_request.query_terms) AS requested(term)
    WHERE k.semantic_terms ? requested.term
) term_overlap
"#;

const SEARCH_LEXICAL_SCORES_SQL: &str = r#"
CROSS JOIN LATERAL (
    SELECT
        LEAST(
            1.0::double precision,
            term_overlap.overlap_count
                / GREATEST(cardinality(search_request.query_terms), 1)::double precision * 0.60
            + CASE
                WHEN search_request.query_text <> ''
                 AND POSITION(search_request.query_text IN k.search_text) > 0
                THEN 0.40::double precision
                ELSE 0.0::double precision
              END
        ) AS direct_score,
        LEAST(
            1.0::double precision,
            term_overlap.overlap_count
                / GREATEST(cardinality(search_request.query_terms), 1)::double precision * 0.85
            + term_overlap.overlap_count
                / GREATEST(jsonb_array_length(k.semantic_terms), 1)::double precision * 0.15
        ) AS semantic_score
) lexical_scores
"#;

const SEARCH_VECTOR_SCORE_SQL: &str = r#"
CROSS JOIN LATERAL (
    SELECT GREATEST(
        0.0::double precision,
        LEAST(
            1.0::double precision,
            COALESCE(
                SUM(
                    k.feature_vector[dimension.position]::double precision
                    * search_request.query_vector[dimension.position]::double precision
                ),
                0.0::double precision
            )
        )
    ) AS vector_score
    FROM generate_subscripts(k.feature_vector, 1) AS dimension(position)
) vector_score
"#;

fn knowledge_search_sql(mode: XingshiKnowledgeSearchMode) -> String {
    let (ranking_joins, ranking_score, ranking_filter) = match mode {
        XingshiKnowledgeSearchMode::Direct => (
            format!("{SEARCH_TERM_OVERLAP_SQL}{SEARCH_LEXICAL_SCORES_SQL}"),
            "lexical_scores.direct_score",
            "",
        ),
        XingshiKnowledgeSearchMode::Semantic => (
            format!("{SEARCH_TERM_OVERLAP_SQL}{SEARCH_LEXICAL_SCORES_SQL}"),
            "lexical_scores.semantic_score",
            "AND k.semantic_terms ?| search_request.query_terms",
        ),
        XingshiKnowledgeSearchMode::Vector => (
            SEARCH_VECTOR_SCORE_SQL.to_owned(),
            "vector_score.vector_score",
            "",
        ),
        XingshiKnowledgeSearchMode::Hybrid => (
            format!(
                "{SEARCH_TERM_OVERLAP_SQL}{SEARCH_LEXICAL_SCORES_SQL}{SEARCH_VECTOR_SCORE_SQL}"
            ),
            "(lexical_scores.direct_score * search_request.direct_weight
              + lexical_scores.semantic_score * search_request.semantic_weight
              + vector_score.vector_score * search_request.vector_weight)
             / search_request.total_weight",
            "",
        ),
    };
    format!(
        r#"
WITH search_request AS (
    SELECT
        $4::text AS query_text,
        $5::text[] AS query_terms,
        $6::real[] AS query_vector,
        $7::double precision AS direct_weight,
        $8::double precision AS semantic_weight,
        $9::double precision AS vector_weight,
        ($7::double precision + $8::double precision + $9::double precision) AS total_weight,
        $10::bigint AS result_limit
),
scored AS (
    SELECT
        k.knowledge_id,
        k.resource_id,
        k.ordinal,
        {ranking_score} AS score
    FROM yichen_xingshi.knowledge_base k
    JOIN yichen_xingshi.knowledge_material_heads h
      ON h.workspace_id = k.workspace_id
     AND h.source_key = k.material_source_key
     AND h.knowledge_version = k.knowledge_version
    CROSS JOIN search_request
    {ranking_joins}
    WHERE k.workspace_id = $1
      AND k.material_source_kind = 'local_item'
      AND k.material_source_key LIKE 'local:resource:%:item:%'
      AND ($2::text IS NULL OR k.material_source_key = $2)
      AND ($3::bigint IS NULL OR k.resource_id = $3)
      {ranking_filter}
),
ranked AS (
    SELECT knowledge_id, resource_id, ordinal, score
    FROM scored
    WHERE score > 0.0::double precision
    ORDER BY score DESC, resource_id ASC NULLS FIRST, ordinal ASC, knowledge_id ASC
    LIMIT (SELECT result_limit FROM search_request)
)
SELECT
    k.knowledge_id,k.workspace_id,k.material_source_kind,
    k.material_source_key,k.material_source_revision,k.resource_id,k.item_id,
    k.knowledge_version,
    k.stable_key,k.node_key,k.parent_node_key,k.ordinal,k.category,k.node_type,
    k.title,k.content_text,k.summary,k.attributes::text AS attributes,
    k.tags::text AS tags,k.source_locator::text AS source_locator,
    k.created_at_unix_ms,ranked.score,
    lexical_scores.direct_score,
    lexical_scores.semantic_score,
    vector_score.vector_score
FROM ranked
JOIN yichen_xingshi.knowledge_base k ON k.knowledge_id = ranked.knowledge_id
CROSS JOIN search_request
{SEARCH_TERM_OVERLAP_SQL}
{SEARCH_LEXICAL_SCORES_SQL}
{SEARCH_VECTOR_SCORE_SQL}
ORDER BY ranked.score DESC, ranked.resource_id ASC NULLS FIRST,
         ranked.ordinal ASC, ranked.knowledge_id ASC
"#
    )
}

fn prepare_ingest<'a>(
    request: &'a XingshiKnowledgeMaterialIngestRequest,
) -> Result<Vec<PreparedEntry<'a>>, XingshiKnowledgeError> {
    request
        .validate()
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    let mut prepared = request
        .entries
        .iter()
        .map(|entry| prepare_entry(request, entry))
        .collect::<Vec<_>>();
    prepared.sort_by(|left, right| left.input.node_key.cmp(&right.input.node_key));
    Ok(prepared)
}

fn valid_resource_database_cache_request(
    workspace_id: &str,
    request: &XingshiKnowledgeMaterialIngestRequest,
) -> bool {
    request.workspace_id == workspace_id
        && request.source_kind == XingshiKnowledgeMaterialSourceKind::LocalItem
        && request.source_key
            == format!(
                "local:resource:{}:item:{}",
                request.resource_id.unwrap_or_default(),
                request.item_id.as_deref().unwrap_or_default()
            )
}

fn resource_database_cache_head_matches(
    current: &XingshiKnowledgeMaterialIngestResult,
    request: &XingshiKnowledgeMaterialIngestRequest,
) -> bool {
    current.source_kind == request.source_kind
        && current.source_key == request.source_key
        && current.source_revision == request.source_revision
        && current.resource_id == request.resource_id
        && current.item_id == request.item_id
        && current.credential_revision == request.credential_revision
        && current.entry_count == request.entries.len() as u64
        && current.source_sha256 == request.source_sha256
        && current.cleaned_copy_ref == request.cleaned_copy_ref
        && current.category == request.category
        && current.ingest_id == request.ingest_id
        && current.indexed_at_unix_ms == request.indexed_at_unix_ms
}

fn ingest_in_transaction(
    transaction: &mut Transaction<'_>,
    request: &XingshiKnowledgeMaterialIngestRequest,
    prepared: &[PreparedEntry<'_>],
    authoritative: bool,
) -> Result<XingshiKnowledgeMaterialIngestResult, XingshiKnowledgeError> {
    let ingest_digest = ingest_digest(request, prepared)?;
    let workspace_id = request.workspace_id.as_str();
    let resource_id = request.resource_id.map(positive_db).transpose()?;
    let credential_revision = request.credential_revision.map(positive_db).transpose()?;
    let indexed_at = positive_db(request.indexed_at_unix_ms)?;
    let entry_count = positive_db(request.entries.len() as u64)?;

    if !authoritative
        && let (Some(resource_id), Some(credential_revision)) = (resource_id, credential_revision)
    {
        let persisted_revision = transaction
            .query_opt(
                "SELECT credential_revision
                 FROM yichen_xingshi.resource_index_entries
                 WHERE workspace_id=$1 AND resource_id=$2
                 FOR SHARE",
                &[&workspace_id, &resource_id],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(XingshiKnowledgeErrorKind::RevisionConflict))?
            .get::<_, i64>("credential_revision");
        if persisted_revision != credential_revision {
            return Err(error(XingshiKnowledgeErrorKind::RevisionConflict));
        }
    }

    let current = transaction
        .query_opt(
            "SELECT source_kind,source_key,source_revision,resource_id,item_id,
                    credential_revision,knowledge_version,source_sha256,cleaned_copy_ref,
                    category,ingest_id,ingest_digest,entry_count,indexed_at_unix_ms
             FROM yichen_xingshi.knowledge_material_heads
             WHERE workspace_id=$1 AND source_key=$2
             FOR UPDATE",
            &[&workspace_id, &request.source_key],
        )
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
    if let Some(row) = current.as_ref() {
        if row.get::<_, String>("ingest_id") == request.ingest_id {
            if row.get::<_, String>("ingest_digest") != ingest_digest {
                return Err(error(XingshiKnowledgeErrorKind::IdempotencyConflict));
            }
            return ingest_result_from_head(workspace_id, row);
        }
        if !authoritative && row.get::<_, i64>("indexed_at_unix_ms") >= indexed_at {
            return Err(error(XingshiKnowledgeErrorKind::RevisionConflict));
        }
    }
    let knowledge_version = current.as_ref().map_or(Ok(1_i64), |row| {
        row.get::<_, i64>("knowledge_version")
            .checked_add(1)
            .ok_or_else(|| error(XingshiKnowledgeErrorKind::StorageIntegrity))
    })?;

    for entry in prepared {
        insert_resource_entry(
            transaction,
            request,
            entry,
            resource_id,
            knowledge_version,
            indexed_at,
        )?;
    }
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.knowledge_material_heads
             (workspace_id,source_kind,source_key,source_revision,resource_id,item_id,
              credential_revision,knowledge_version,source_sha256,cleaned_copy_ref,category,
              ingest_id,ingest_digest,entry_count,indexed_at_unix_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)
             ON CONFLICT (workspace_id,source_key) DO UPDATE SET
                source_kind=EXCLUDED.source_kind,
                source_revision=EXCLUDED.source_revision,
                resource_id=EXCLUDED.resource_id,
                item_id=EXCLUDED.item_id,
                credential_revision=EXCLUDED.credential_revision,
                knowledge_version=EXCLUDED.knowledge_version,
                source_sha256=EXCLUDED.source_sha256,
                cleaned_copy_ref=EXCLUDED.cleaned_copy_ref,
                category=EXCLUDED.category,
                ingest_id=EXCLUDED.ingest_id,
                ingest_digest=EXCLUDED.ingest_digest,
                entry_count=EXCLUDED.entry_count,
                indexed_at_unix_ms=EXCLUDED.indexed_at_unix_ms",
            &[
                &workspace_id,
                &material_source_kind(request.source_kind),
                &request.source_key,
                &request.source_revision,
                &resource_id,
                &request.item_id,
                &credential_revision,
                &knowledge_version,
                &request.source_sha256,
                &request.cleaned_copy_ref,
                &request.category,
                &request.ingest_id,
                &ingest_digest,
                &entry_count,
                &indexed_at,
            ],
        )
        .map_err(|_| error(XingshiKnowledgeErrorKind::KnowledgeConflict))?;
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.knowledge_base
             WHERE workspace_id=$1 AND material_source_key=$2 AND knowledge_version<>$3",
            &[&workspace_id, &request.source_key, &knowledge_version],
        )
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;

    Ok(XingshiKnowledgeMaterialIngestResult {
        workspace_id: request.workspace_id.clone(),
        source_kind: request.source_kind,
        source_key: request.source_key.clone(),
        source_revision: request.source_revision.clone(),
        resource_id: request.resource_id,
        item_id: request.item_id.clone(),
        credential_revision: request.credential_revision,
        knowledge_version: positive_u64(knowledge_version)?,
        entry_count: request.entries.len() as u64,
        source_sha256: request.source_sha256.clone(),
        cleaned_copy_ref: request.cleaned_copy_ref.clone(),
        category: request.category.clone(),
        ingest_id: request.ingest_id.clone(),
        indexed_at_unix_ms: request.indexed_at_unix_ms,
    })
}

fn prepare_entry<'a>(
    request: &XingshiKnowledgeMaterialIngestRequest,
    entry: &'a XingshiKnowledgeMaterialEntryInput,
) -> PreparedEntry<'a> {
    let search_text = build_search_text(request, entry);
    PreparedEntry {
        input: entry,
        semantic_terms: semantic_terms(&search_text),
        feature_vector: feature_vector(&search_text),
        search_text: normalize_text(&search_text),
    }
}

fn insert_resource_entry(
    client: &mut impl postgres::GenericClient,
    request: &XingshiKnowledgeMaterialIngestRequest,
    entry: &PreparedEntry<'_>,
    resource_id: Option<i64>,
    knowledge_version: i64,
    indexed_at: i64,
) -> Result<(), XingshiKnowledgeError> {
    let stable_key = material_stable_key(
        &request.source_key,
        knowledge_version,
        &entry.input.node_key,
    );
    let source_refs = serde_json::to_string(&vec![
        format!("material-source-{}", short_sha256(&request.source_key)),
        format!("source-sha256-{}", request.source_sha256),
    ])
    .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    let tags = json_text(&entry.input.tags)?;
    let attributes = json_text(&entry.input.attributes)?;
    let source_locator = json_text(&entry.input.source_locator)?;
    let semantic_terms = json_text(&entry.semantic_terms)?;
    let content_payload = json_text(&json!({"kind": "knowledge_material_entry"}))?;
    let extensions = json_text(&json!({
        "knowledge_material": true,
        "source_key": request.source_key,
        "node_key": entry.input.node_key,
    }))?;
    let ordinal = nonnegative_db(entry.input.ordinal)?;
    client
        .execute(
            "INSERT INTO yichen_xingshi.knowledge_base
             (workspace_id,stable_key,title,content_text,content_payload,source_refs,tags,
              extensions,version,created_at_unix_ms,updated_at_unix_ms,revision,
              material_source_kind,material_source_key,material_source_revision,resource_id,item_id,
              knowledge_version,node_key,parent_node_key,ordinal,category,node_type,
              summary,attributes,source_locator,search_text,semantic_terms,feature_vector,vector_basis)
             VALUES ($1,$2,$3,$4,($5::text)::jsonb,($6::text)::jsonb,($7::text)::jsonb,
                     ($8::text)::jsonb,$9,$10,$10,1,$11,$12,$13,$14,$15,$16,$17,$18,$19,
                     $20,$21,$22,($23::text)::jsonb,($24::text)::jsonb,$25,
                     ($26::text)::jsonb,$27,$28)",
            &[
                &request.workspace_id,
                &stable_key,
                &entry.input.title,
                &entry.input.content_text,
                &content_payload,
                &source_refs,
                &tags,
                &extensions,
                &knowledge_version,
                &indexed_at,
                &material_source_kind(request.source_kind),
                &request.source_key,
                &request.source_revision,
                &resource_id,
                &request.item_id,
                &knowledge_version,
                &entry.input.node_key,
                &entry.input.parent_node_key,
                &ordinal,
                &request.category,
                &entry.input.node_type,
                &entry.input.summary,
                &attributes,
                &source_locator,
                &entry.search_text,
                &semantic_terms,
                &entry.feature_vector,
                &XINGSHI_LOCAL_VECTOR_BACKEND,
            ],
        )
        .map_err(|_| error(XingshiKnowledgeErrorKind::KnowledgeConflict))?;
    Ok(())
}

fn ingest_digest(
    request: &XingshiKnowledgeMaterialIngestRequest,
    entries: &[PreparedEntry<'_>],
) -> Result<String, XingshiKnowledgeError> {
    let mut digest = Sha256::new();
    digest_part(&mut digest, request.workspace_id.as_bytes());
    digest_part(
        &mut digest,
        material_source_kind(request.source_kind).as_bytes(),
    );
    digest_part(&mut digest, request.source_key.as_bytes());
    digest_part(&mut digest, request.source_revision.as_bytes());
    digest_part(
        &mut digest,
        request
            .resource_id
            .map_or_else(String::new, |value| value.to_string())
            .as_bytes(),
    );
    digest_part(
        &mut digest,
        request.item_id.as_deref().unwrap_or("").as_bytes(),
    );
    digest_part(
        &mut digest,
        request
            .credential_revision
            .map_or_else(String::new, |value| value.to_string())
            .as_bytes(),
    );
    digest_part(&mut digest, request.source_sha256.as_bytes());
    digest_part(&mut digest, request.cleaned_copy_ref.as_bytes());
    digest_part(&mut digest, request.category.as_bytes());
    digest_part(
        &mut digest,
        request.indexed_at_unix_ms.to_string().as_bytes(),
    );
    for prepared in entries {
        let entry = prepared.input;
        digest_part(&mut digest, entry.node_key.as_bytes());
        digest_part(
            &mut digest,
            entry.parent_node_key.as_deref().unwrap_or("").as_bytes(),
        );
        digest_part(&mut digest, entry.ordinal.to_string().as_bytes());
        digest_part(&mut digest, entry.node_type.as_bytes());
        digest_part(&mut digest, entry.title.as_bytes());
        digest_part(&mut digest, entry.content_text.as_bytes());
        digest_part(
            &mut digest,
            entry.summary.as_deref().unwrap_or("").as_bytes(),
        );
        digest_part(
            &mut digest,
            &serde_json::to_vec(&entry.attributes)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
        );
        digest_part(
            &mut digest,
            &serde_json::to_vec(&entry.tags)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
        );
        digest_part(
            &mut digest,
            &serde_json::to_vec(&entry.source_locator)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
        );
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn digest_part(digest: &mut Sha256, value: &[u8]) {
    digest.update((value.len() as u64).to_le_bytes());
    digest.update(value);
}

fn build_search_text(
    request: &XingshiKnowledgeMaterialIngestRequest,
    entry: &XingshiKnowledgeMaterialEntryInput,
) -> String {
    let mut values = vec![
        material_source_kind(request.source_kind).to_owned(),
        request.source_key.clone(),
        request.source_revision.clone(),
        request.category.clone(),
        entry.node_type.clone(),
        entry.title.clone(),
        entry.content_text.clone(),
    ];
    if let Some(summary) = &entry.summary {
        values.push(summary.clone());
    }
    if let Some(resource_id) = request.resource_id {
        values.push(resource_id.to_string());
    }
    if let Some(item_id) = &request.item_id {
        values.push(item_id.clone());
    }
    values.extend(entry.tags.iter().cloned());
    flatten_json(&entry.attributes, &mut values);
    flatten_json(&entry.source_locator, &mut values);
    values.join("\n")
}

fn flatten_json(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::Null => {}
        Value::Bool(value) => output.push(value.to_string()),
        Value::Number(value) => output.push(value.to_string()),
        Value::String(value) => output.push(value.clone()),
        Value::Array(values) => values.iter().for_each(|value| flatten_json(value, output)),
        Value::Object(values) => {
            for (key, value) in values {
                output.push(key.clone());
                flatten_json(value, output);
            }
        }
    }
}

fn normalize_text(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut previous_space = true;
    for character in value.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            normalized.push(character);
            previous_space = false;
        } else if !previous_space {
            normalized.push(' ');
            previous_space = true;
        }
    }
    normalized.trim().to_owned()
}

fn token_features(value: &str) -> Vec<String> {
    let normalized = normalize_text(value);
    let mut features = Vec::new();
    for token in normalized.split_whitespace() {
        features.push(token.to_owned());
        let characters = token.chars().collect::<Vec<_>>();
        if characters.iter().any(|character| !character.is_ascii()) {
            features.extend(characters.iter().map(char::to_string));
            features.extend(
                characters
                    .windows(2)
                    .map(|pair| pair.iter().collect::<String>()),
            );
        }
    }
    features
}

fn semantic_terms(value: &str) -> Vec<String> {
    let mut frequencies = BTreeMap::<String, u32>::new();
    for term in token_features(value) {
        *frequencies.entry(term).or_default() += 1;
    }
    let mut ranked = frequencies.into_iter().collect::<Vec<_>>();
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    ranked.truncate(MAX_STORED_SEMANTIC_TERMS);
    let mut terms = ranked.into_iter().map(|(term, _)| term).collect::<Vec<_>>();
    terms.sort();
    terms
}

fn feature_vector(value: &str) -> Vec<f32> {
    let mut vector = vec![0.0_f32; FEATURE_VECTOR_DIMENSIONS];
    for term in token_features(value) {
        let hash = fnv1a(term.as_bytes());
        let index = (hash as usize) % FEATURE_VECTOR_DIMENSIONS;
        let sign = if hash & (1_u64 << 63) == 0 { 1.0 } else { -1.0 };
        vector[index] += sign;
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        vector.iter_mut().for_each(|value| *value /= norm);
    }
    vector
}

fn fnv1a(value: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
fn combined_score(
    mode: XingshiKnowledgeSearchMode,
    weights: XingshiKnowledgeSearchWeights,
    direct: f64,
    semantic: f64,
    vector: f64,
) -> f64 {
    match mode {
        XingshiKnowledgeSearchMode::Direct => direct,
        XingshiKnowledgeSearchMode::Semantic => semantic,
        XingshiKnowledgeSearchMode::Vector => vector,
        XingshiKnowledgeSearchMode::Hybrid => {
            let total =
                f64::from(weights.direct) + f64::from(weights.semantic) + f64::from(weights.vector);
            (direct * f64::from(weights.direct)
                + semantic * f64::from(weights.semantic)
                + vector * f64::from(weights.vector))
                / total
        }
    }
}

fn parse_search_score(value: f64) -> Result<f64, XingshiKnowledgeError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(error(XingshiKnowledgeErrorKind::StorageIntegrity))
    }
}

fn parse_resource_entry(
    row: &Row,
) -> Result<XingshiKnowledgeMaterialEntryRecord, XingshiKnowledgeError> {
    let record = XingshiKnowledgeMaterialEntryRecord {
        knowledge_id: positive_u64(row.get("knowledge_id"))?,
        workspace_id: row.get("workspace_id"),
        source_kind: parse_material_source_kind(&row.get::<_, String>("material_source_kind"))?,
        source_key: row.get("material_source_key"),
        source_revision: row.get("material_source_revision"),
        resource_id: row
            .get::<_, Option<i64>>("resource_id")
            .map(positive_u64)
            .transpose()?,
        item_id: row.get("item_id"),
        knowledge_version: positive_u64(row.get("knowledge_version"))?,
        stable_key: row.get("stable_key"),
        node_key: row.get("node_key"),
        parent_node_key: row.get("parent_node_key"),
        ordinal: nonnegative_u64(row.get("ordinal"))?,
        category: row.get("category"),
        node_type: row.get("node_type"),
        title: row.get("title"),
        content_text: row.get("content_text"),
        summary: row.get("summary"),
        attributes: parse_json(row.get("attributes"))?,
        tags: parse_json(row.get("tags"))?,
        source_locator: parse_json(row.get("source_locator"))?,
        created_at_unix_ms: positive_u64(row.get("created_at_unix_ms"))?,
    };
    record
        .validate()
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?;
    Ok(record)
}

fn ingest_result_from_head(
    workspace_id: &str,
    row: &Row,
) -> Result<XingshiKnowledgeMaterialIngestResult, XingshiKnowledgeError> {
    Ok(XingshiKnowledgeMaterialIngestResult {
        workspace_id: workspace_id.to_owned(),
        source_kind: parse_material_source_kind(&row.get::<_, String>("source_kind"))?,
        source_key: row.get("source_key"),
        source_revision: row.get("source_revision"),
        resource_id: row
            .get::<_, Option<i64>>("resource_id")
            .map(positive_u64)
            .transpose()?,
        item_id: row.get("item_id"),
        credential_revision: row
            .get::<_, Option<i64>>("credential_revision")
            .map(positive_u64)
            .transpose()?,
        knowledge_version: positive_u64(row.get("knowledge_version"))?,
        entry_count: positive_u64(row.get("entry_count"))?,
        source_sha256: row.get("source_sha256"),
        cleaned_copy_ref: row.get("cleaned_copy_ref"),
        category: row.get("category"),
        ingest_id: row.get("ingest_id"),
        indexed_at_unix_ms: positive_u64(row.get("indexed_at_unix_ms"))?,
    })
}

fn validate_scope(workspace_id: &str) -> Result<(), XingshiKnowledgeError> {
    if workspace_id.is_empty()
        || workspace_id.len() > 256
        || !workspace_id.is_ascii()
        || workspace_id.chars().any(char::is_whitespace)
    {
        return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_identifier(value: &str) -> Result<(), XingshiKnowledgeError> {
    if value.is_empty()
        || value.len() > 256
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
    }
    Ok(())
}

const fn material_source_kind(kind: XingshiKnowledgeMaterialSourceKind) -> &'static str {
    match kind {
        XingshiKnowledgeMaterialSourceKind::LocalResource => "local_resource",
        XingshiKnowledgeMaterialSourceKind::LocalItem => "local_item",
        XingshiKnowledgeMaterialSourceKind::ExternalItem => "external_item",
    }
}

fn parse_material_source_kind(
    value: &str,
) -> Result<XingshiKnowledgeMaterialSourceKind, XingshiKnowledgeError> {
    match value {
        "local_resource" => Ok(XingshiKnowledgeMaterialSourceKind::LocalResource),
        "local_item" => Ok(XingshiKnowledgeMaterialSourceKind::LocalItem),
        "external_item" => Ok(XingshiKnowledgeMaterialSourceKind::ExternalItem),
        _ => Err(error(XingshiKnowledgeErrorKind::StorageIntegrity)),
    }
}

fn material_stable_key(source_key: &str, version: i64, node_key: &str) -> String {
    format!(
        "material-{}-v{}-{}",
        short_sha256(source_key),
        version,
        short_sha256(node_key)
    )
}

fn short_sha256(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))[..24].to_owned()
}

fn json_text<T: serde::Serialize>(value: &T) -> Result<String, XingshiKnowledgeError> {
    serde_json::to_string(value).map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))
}

fn parse_json<T: serde::de::DeserializeOwned>(value: String) -> Result<T, XingshiKnowledgeError> {
    serde_json::from_str(&value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))
}

fn positive_db(value: u64) -> Result<i64, XingshiKnowledgeError> {
    if value == 0 {
        return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
    }
    i64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))
}

fn nonnegative_db(value: u64) -> Result<i64, XingshiKnowledgeError> {
    i64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))
}

fn positive_u64(value: i64) -> Result<u64, XingshiKnowledgeError> {
    let value =
        u64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?;
    if value == 0 {
        return Err(error(XingshiKnowledgeErrorKind::StorageIntegrity));
    }
    Ok(value)
}

fn nonnegative_u64(value: i64) -> Result<u64, XingshiKnowledgeError> {
    u64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_material_includes_nested_attributes_and_tags() {
        let entry = XingshiKnowledgeMaterialEntryInput {
            node_key: "chapter-1".to_owned(),
            parent_node_key: None,
            ordinal: 0,
            node_type: "chapter".to_owned(),
            title: "Opening".to_owned(),
            content_text: "A quiet beginning.".to_owned(),
            summary: Some("The first event begins.".to_owned()),
            attributes: json!({"characters": [{"name": "Lin Qiu"}]}),
            tags: vec!["arrival".to_owned()],
            source_locator: json!({"chapter": "one"}),
        };
        let request = XingshiKnowledgeMaterialIngestRequest {
            workspace_id: "workspace-main".to_owned(),
            source_kind: XingshiKnowledgeMaterialSourceKind::ExternalItem,
            source_key: "external:library:item-1".to_owned(),
            source_revision: "revision-1".to_owned(),
            resource_id: None,
            item_id: None,
            credential_revision: None,
            source_sha256: "a".repeat(64),
            cleaned_copy_ref: "external-item-1-cleaned.txt".to_owned(),
            category: "narrative".to_owned(),
            ingest_id: "ingest-1".to_owned(),
            entries: vec![entry.clone()],
            indexed_at_unix_ms: 1,
        };
        let text = build_search_text(&request, &entry);
        assert!(text.contains("Lin Qiu"));
        assert!(text.contains("arrival"));
        assert!(text.contains("chapter"));
        assert!(text.contains("external:library:item-1"));
    }

    #[test]
    fn database_cache_manifest_uses_only_exact_local_item_identities() {
        let request = XingshiKnowledgeMaterialIngestRequest {
            workspace_id: "workspace-main".to_owned(),
            source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
            source_key: "local:resource:7:item:chapter-1".to_owned(),
            source_revision: format!("content-{}", "a".repeat(64)),
            resource_id: Some(7),
            item_id: Some("chapter-1".to_owned()),
            credential_revision: Some(3),
            source_sha256: "a".repeat(64),
            cleaned_copy_ref: "易辰数据/资源副本/chapter-1.txt".to_owned(),
            category: "narrative".to_owned(),
            ingest_id: format!("database-cache-{}", "b".repeat(64)),
            entries: vec![XingshiKnowledgeMaterialEntryInput {
                node_key: "root".to_owned(),
                parent_node_key: None,
                ordinal: 0,
                node_type: "text".to_owned(),
                title: "Chapter".to_owned(),
                content_text: "Body".to_owned(),
                summary: None,
                attributes: json!({}),
                tags: Vec::new(),
                source_locator: json!({}),
            }],
            indexed_at_unix_ms: 10,
        };
        assert!(valid_resource_database_cache_request(
            "workspace-main",
            &request
        ));

        let mut external = request.clone();
        external.source_kind = XingshiKnowledgeMaterialSourceKind::ExternalItem;
        external.resource_id = None;
        external.item_id = None;
        external.credential_revision = None;
        assert!(!valid_resource_database_cache_request(
            "workspace-main",
            &external
        ));

        let mut alias = request;
        alias.source_key = "local:resource:7:item:other".to_owned();
        assert!(!valid_resource_database_cache_request(
            "workspace-main",
            &alias
        ));
    }

    #[test]
    fn local_feature_vectors_are_deterministic_and_normalized() {
        let first = feature_vector("量子材料 quantum material");
        let second = feature_vector("量子材料 quantum material");
        assert_eq!(first, second);
        let norm = first.iter().map(|value| value * value).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.0001);
        assert_eq!(first.len(), FEATURE_VECTOR_DIMENSIONS);
    }

    #[test]
    fn hybrid_weights_change_the_selected_signal_without_claiming_embeddings() {
        let direct_heavy = combined_score(
            XingshiKnowledgeSearchMode::Hybrid,
            XingshiKnowledgeSearchWeights {
                direct: 900,
                semantic: 100,
                vector: 0,
            },
            1.0,
            0.2,
            0.9,
        );
        let semantic_heavy = combined_score(
            XingshiKnowledgeSearchMode::Hybrid,
            XingshiKnowledgeSearchWeights {
                direct: 100,
                semantic: 900,
                vector: 0,
            },
            1.0,
            0.2,
            0.9,
        );
        assert!(direct_heavy > semantic_heavy);
        assert_eq!(XINGSHI_LOCAL_VECTOR_BACKEND, "local_feature_hash_256_v1");
    }

    #[test]
    fn search_sql_ranks_the_complete_active_corpus_before_applying_the_result_limit() {
        let sql = knowledge_search_sql(XingshiKnowledgeSearchMode::Hybrid);
        let ranking = sql.find("ORDER BY score DESC").expect("ranking clause");
        let limit = sql
            .find("LIMIT (SELECT result_limit FROM search_request)")
            .expect("bounded result limit");

        assert!(ranking < limit);
        assert_eq!(sql.matches("LIMIT").count(), 1);
        assert!(!sql.contains("10001"));
        assert!(!sql.contains("MAX_SEARCH_CANDIDATES"));
        assert!(sql.contains("JOIN yichen_xingshi.knowledge_material_heads h"));
        assert!(sql.contains("h.knowledge_version = k.knowledge_version"));
        assert!(sql.contains("k.material_source_kind = 'local_item'"));
        assert!(sql.contains("k.material_source_key LIKE 'local:resource:%:item:%'"));
    }

    #[test]
    fn complete_corpus_ranking_keeps_a_relevant_entry_after_ten_thousand_rows() {
        let query_terms = semantic_terms("late relevant target");
        let mut corpus = (0..10_005)
            .map(|index| {
                let terms = if index == 10_004 {
                    query_terms.clone()
                } else {
                    vec![format!("irrelevant-{index}")]
                };
                (index, terms)
            })
            .collect::<Vec<_>>();
        corpus.sort_by(|left, right| {
            sql_semantic_score_reference(&query_terms, &right.1)
                .total_cmp(&sql_semantic_score_reference(&query_terms, &left.1))
                .then_with(|| left.0.cmp(&right.0))
        });

        assert_eq!(corpus[0].0, 10_004);
        assert!(
            knowledge_search_sql(XingshiKnowledgeSearchMode::Semantic)
                .contains("ORDER BY score DESC")
        );
    }

    #[test]
    fn search_sql_only_computes_the_requested_signals_before_top_k() {
        let direct = ranking_sql_section(XingshiKnowledgeSearchMode::Direct);
        assert!(direct.contains("lexical_scores.direct_score"));
        assert!(!direct.contains("generate_subscripts"));

        let semantic = ranking_sql_section(XingshiKnowledgeSearchMode::Semantic);
        assert!(semantic.contains("lexical_scores.semantic_score"));
        assert!(semantic.contains("k.semantic_terms ?| search_request.query_terms"));
        assert!(!semantic.contains("generate_subscripts"));

        let vector = ranking_sql_section(XingshiKnowledgeSearchMode::Vector);
        assert!(vector.contains("generate_subscripts"));
        assert!(!vector.contains("jsonb_array_length"));

        let hybrid = ranking_sql_section(XingshiKnowledgeSearchMode::Hybrid);
        assert!(hybrid.contains("lexical_scores.direct_score"));
        assert!(hybrid.contains("lexical_scores.semantic_score"));
        assert!(hybrid.contains("generate_subscripts"));
        assert!(hybrid.contains("search_request.direct_weight"));
        assert!(hybrid.contains("search_request.semantic_weight"));
        assert!(hybrid.contains("search_request.vector_weight"));
    }

    #[test]
    fn database_scores_must_remain_finite_unit_values() {
        assert_eq!(parse_search_score(0.0).expect("zero"), 0.0);
        assert_eq!(parse_search_score(1.0).expect("one"), 1.0);
        assert!(parse_search_score(-0.01).is_err());
        assert!(parse_search_score(1.01).is_err());
        assert!(parse_search_score(f64::NAN).is_err());
    }

    #[test]
    fn chinese_semantic_terms_include_local_character_bigrams() {
        let terms = semantic_terms("量子材料研究");
        assert!(terms.contains(&"量子".to_owned()));
        assert!(terms.contains(&"材料".to_owned()));
        assert!(terms.contains(&"研究".to_owned()));
    }

    #[test]
    fn formal_material_schema_and_its_search_index_have_ordered_migrations() {
        let migrations = crate::xingshi_knowledge_migration_set()
            .expect("knowledge migrations")
            .migrations()
            .to_vec();
        assert_eq!(migrations.len(), 5);
        assert_eq!(migrations[2].version(), 3);
        assert_eq!(migrations[3].version(), 4);
        assert_eq!(migrations[4].version(), 5);
    }

    fn ranking_sql_section(mode: XingshiKnowledgeSearchMode) -> String {
        let sql = knowledge_search_sql(mode);
        let start = sql.find("scored AS (").expect("scored CTE");
        let end = sql.find("ranked AS (").expect("ranked CTE");
        sql[start..end].to_owned()
    }

    fn sql_semantic_score_reference(query_terms: &[String], entry_terms: &[String]) -> f64 {
        let overlap = query_terms
            .iter()
            .filter(|term| entry_terms.contains(term))
            .count() as f64;
        (overlap / query_terms.len().max(1) as f64 * 0.85
            + overlap / entry_terms.len().max(1) as f64 * 0.15)
            .min(1.0)
    }
}
