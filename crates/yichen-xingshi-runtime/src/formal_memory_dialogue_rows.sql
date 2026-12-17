SELECT memory.*
FROM yichen_xingshi.formal_memory_records_logical AS memory
JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
  ON watermark.workspace_id = memory.workspace_id
 AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
JOIN yichen_xingshi.formal_memory_identity_registry AS identity
  ON identity.workspace_id = memory.workspace_id
 AND identity.canonical_memory_id = memory.canonical_memory_id
 AND identity.identity_kind = 'current'
JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
  ON receipt.workspace_id = memory.workspace_id
 AND receipt.canonical_memory_id = memory.canonical_memory_id
JOIN yichen_xingshi.formal_memory_revisions AS revision
  ON revision.workspace_id = memory.workspace_id
 AND revision.canonical_memory_id = memory.canonical_memory_id
 AND revision.revision = memory.revision
JOIN yichen_xingshi.formal_memory_organizer_inputs AS input
  ON input.workspace_id = revision.workspace_id
 AND input.canonical_memory_id = revision.canonical_memory_id
 AND input.input_revision = revision.organizer_input_revision
WHERE memory.workspace_id = $1
  AND memory.zone_schema_version = 1
  AND memory.history_generation = COALESCE((
      SELECT history.active_generation
      FROM yichen_xingshi.formal_memory_history_heads AS history
      WHERE history.workspace_id = memory.workspace_id
  ), 0)
  AND memory.memory_type ~ '^(inbound|outbound|internal)\.(human_message|beichen_expression|interaction_response)$'
  AND NOT EXISTS (
      SELECT 1 FROM yichen_xingshi.restore_row_errors AS restore_error
      WHERE restore_error.workspace_id = memory.workspace_id
        AND restore_error.table_name = 'formal_memory_records'
        AND restore_error.target_key_json ->> 'memory_id' IN
            (memory.memory_id, memory.canonical_memory_id)
  )
  AND EXISTS (
      SELECT 1 FROM jsonb_array_elements(
          CASE WHEN jsonb_typeof(memory.body_parts_json) = 'array'
               THEN memory.body_parts_json ELSE '[]'::jsonb END
      ) AS part
      WHERE (part ->> 'kind' = 'text' AND btrim(COALESCE(part ->> 'text', '')) <> '')
         OR (part ->> 'kind' = 'attachment' AND btrim(COALESCE(part ->> 'durable_reference', '')) <> '')
         OR (part ->> 'kind' = 'mention' AND btrim(COALESCE(part ->> 'channel_account_id', '')) <> '')
         OR (part ->> 'kind' = 'reference' AND btrim(COALESCE(part ->> 'reference_id', '')) <> '')
         OR (part ->> 'kind' = 'structured' AND part ->> 'content_type' = 'emoji'
             AND btrim(COALESCE(part #>> '{data,content}', '')) <> '')
  )
  AND ($2::text IS NULL OR memory.content ILIKE '%' || $2 || '%'
       OR memory.memory_kind ILIKE '%' || $2 || '%'
       OR memory.context_json::text ILIKE '%' || $2 || '%')
