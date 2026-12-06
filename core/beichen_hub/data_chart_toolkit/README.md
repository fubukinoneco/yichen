# Beichen Data Chart Tools

The tool package `beichen.tools.data_chart` owns two fixed operations:

- `beichen.data_chart.design_stage`: disclose and advance the existing `navigate -> select -> submit` design session, or explicitly `exit` without drawing.
- `beichen.data_chart.render`: independently render a validated registration through the same fixed renderer.

`beichen.data_chart.design` organizes the task. Its fixed TOOL node uses the current catalog and normal execution policy. Use the ability's request contract at its existing sequence entry; do not separately call the same stage. When calling the tool directly, only read a missing definition with `beichen_describe_capability` using `name=beichen.data_chart.design_stage` and `target_kind=tool`. Reading the ability does not disclose or authorize a direct tool call. Generic sequence guidance does not duplicate this ability's forms.

## Source And Delivery

The ability's own description and navigation live in `../sequence_protocol/data_chart_design/protocol.json` and `entry.json`. Its exact forms are in `forms-v2/`; `schema.py` supplies the tool contract. Renderer code is in `assets/`. These are release-owned program materials, not user-authored protocol heads. Official updates refresh this definition and its declared materials while preserving independent user IDs, immutable candidates and settings; see [sequence update ownership](../../../00_project_guidance/modules/sequence_protocol.md#61-官方内置与用户自建).

The original fourteen diagram contracts remain unchanged. The `text_custom`, `reading`, and `table` forms below are implemented in source but are not part of the delivered `0.1.1/20261103-a09` package. Source tests and local renderer evidence do not prove a new sealed package, real model workflow, attachment delivery or human visual acceptance.

## Text And Table Forms

Use the exact selected leaf ID, respectively `text_custom.general.v2`, `reading.general.v2`, or `table.general.v2`. Submit only `{id,data}` for these forms. Do not add the old diagram registration's `note`, `semantics`, `title`, `prototype`, `purpose`, or `limits` fields. The selected type and branch remain fixed by the session.

For both text forms, provide the source once as `data.source.paragraphs=[{id,text,position?}]`. Layout references use `{paragraph_id,start?,end?}`; offsets are Unicode codepoint half-open intervals, not UTF-16 or UTF-8 byte offsets. The complete source must be covered exactly once in order, without invented headings, rewritten text, omissions, duplicated ranges or a second summary posing as source.

| Form | Data And Layout |
| --- | --- |
| `text_custom` | `data.layout` contains logical `width`, `height`, and `blocks=[{id,order,role,ref,x,y,width,height}]`. Block IDs are unique, order starts at 1 and agrees with source/array order, coordinates are integers, and blocks must fit without overlap or text overflow. Roles are `heading/subheading/body/quote/list_item`. Font size, line height, paragraph gap, alignment and accent use only the selected form's bounded fields. |
| `reading` | Optional `layout.width` and ordered `layout.refs`; otherwise retain all original paragraphs in order. Natural height, white background, 24 logical-pixel body text. One position column: `position_axis=paragraph` uses stable original paragraph numbers; `position_axis=media` requires each paragraph's actual media-time `position`, never a guessed timestamp. |
| `table` | `columns=[{id,label,unit?,key?}]`, `rows=[{id,cells:[string|finite number|null]}]`, optional `layout.width`. At most 12 columns and 4096 rows; cell counts match columns and IDs are unique. Preserve numbers, units and nulls without aggregation, rounding or zero-filling. Supply strings to preserve `1.20`, percent signs or values beyond JSON precision. Natural height, 22 logical-pixel body text; repeated page headers preserve units and key-column markers. |

Each manuscript or table prefers one PNG and permits at most two ordered pages of the same content. Pagination is not a new multi-diagram claim and does not require pairwise rationale. Logical width is 1280..3200 and height is bounded by 12000; fixed 2x rendering must also fit the intersecting final limits of 32 MiB, 16384 pixels per side and 64 Mi pixels. These limits are not independent allowances. Unsafe pagination, excess length or text overflow fails explicitly while preserving the original text/table; do not crop, drop rows, shrink the font or enlarge the budget to force success.

## Runtime And Attachments

Rendering uses the pinned Node runtime, offline assets and the private native WebView2 helper under the project's shared runtime selection policy. It does not run an LLM, accept arbitrary scripts/HTML, network images, host paths or shell commands. The helper is an on-demand tool process, not a second application, account or service; the existing shared process owner must confirm the actual process tree has exited.

PNG generation is not delivery. Only verified images are handed to the original reply attachment path, with no additional render or send tool call. The original Run, attachment cache and connector own frozen attachment identity, preview and sending. Repeated handoff of the same confirmed operation reuses its original registration rather than drawing again or extending retention; a different legitimate operation is not merged by image bytes. Unknown effects are queried, not blindly replayed. Chart source retention uses the original source registry and Run/session/outbox/recovery responsibility checks; the default seven-day cleanup does not delete user-saved outputs or unknown/unregistered files. See [attachment ownership](../../../00_project_guidance/modules/yichen_ai_multimodal_transfer.md#31-图表生成物与格式).

Workbench's external Sequence admission does not use an ordinary Beichen Run or reply. It retains the conversation-scoped renderer sources across stages. The same Beichen maintenance removes only registered temporary source bytes after seven days without use and with no request in flight, result waiting to be offered, or image delivery awaiting confirmation. An authorized terminal no-image response offers the result for collection; it is not an end-to-end ACK. An image hold ends only on the exact ACK after the Workbench conversation attachment commit. Expiry of the short-lived response cache, restart, or missing ownership evidence does not confirm delivery. Older external sources without a lifecycle record remain protected. Once cleanup completes, a new navigation may create fresh renderer state; old stages and invocation receipts are not replayed. Conversation attachments and project files remain with their original owners.
