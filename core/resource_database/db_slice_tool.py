"""Database Task's owner-local material reader, slice plan and annotation table."""

from bisect import bisect_right
from pathlib import Path
import re
import threading

from core.yichen_llm_workbench.sidecar_protocol import SIDECAR_MAX_HOST_PAYLOAD_BYTES
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes, canonical_sha256

from .db_images import MAX_VISION_BYTES, image_attachment, image_metadata
from .db_material_common import uses_source_separators
from .storage import atomic_bytes, load_json


BUSINESS_KEY = "resource_database_slice"
MODULE_ID = "yichen.resource_manager.database"
TASK_TYPE_ID = "yichen.resource_database.slice"
DECLARATION_REF = "declaration:resource-database-slice:v1"
FEATURES = ("llm.task.submit", "llm.task.get", "llm.task.list", "llm.task.cancel",
            "llm.task.terminal_report.pull", "llm.task.terminal_report.ack")
OPERATIONS = frozenset(feature.replace("terminal_report", "terminal-report") for feature in FEATURES)
EXTERNAL = re.compile(r"database_slice_[0-9a-f]{32}\Z")

READ = "db_slice_read"
NOTES = "db_slice_notes"
PLAN = "db_slice_plan"
ANNOTATE = "db_slice_annotate"
_TOOL_RESULT_BYTES = 32 * 1024
_DRAFT_WRITE_BYTES = 8 * 1024 * 1024
_TOOL_TIMEOUT_MS = 8000
# Leave headroom for the existing Workbench tool-result projection envelope.
_WINDOW_BYTES = 28 * 1024
_WINDOW_ROWS = 192


def _profile(label, description, reading, fields):
    return {"label": label, "description": description, "reading": reading,
            "fields": [{"key": key, "label": label} for key, label in fields]}


METHODS = {
    "narrative_hierarchy": _profile(
        "文学文本", "适合小说、传记和按事件推进的叙事。",
        "识别材料自己的部、卷、章、节或场景，通常按章，长章可在明确场景处切开。按原作顺序阅读。"
        "顺序更新人物、关系、时地及未解线索。区分叙事确认的关系与人物自述、传闻、回忆或推测；"
        "把尚未证实的说法记作线索，不写成既定关系，也不要用后文倒填前文。",
        (("clues", "线索"), ("characters", "角色"), ("places", "地点"), ("time", "时间"), ("plot", "剧情概括"))),
    "argument_outline": _profile(
        "知识与论述", "适合论文、知识著作和分析文章。",
        "先用目录、导言和结语建立可更新的全文导读。依真实章、节或完整论证单元切片。"
        "一章有多个可独立检索的论点或案例时，提交前读实际转折，在完整论证单元之间分片。"
        "检查边界附近的页标或图题是否仍和它标注的正文在一起，不按页数机械拆分。"
        "顺序阅读时让全文导读带入卷、卷导读带入章，边读边更新，记录承接、对比和前提。没有卷就省略卷层。"
        "区分作者结论、引用或转述的观点、案例观察与推断，不把转述记成已证实的事实。",
        (("knowledge_points", "知识点"), ("context_links", "前后文联系"),
         ("questions", "有关问题"), ("keywords", "知识性关键词"))),
    "instructional_units": _profile(
        "结构说明", "适合手册、说明书、制度和规范。",
        "按功能、条款、问答或可以单独查阅的操作单元切片。不把一个完整操作的条件、步骤、警告或例外无故拆开。"
        "有依赖和跨节引用时记录在笔记中，并在相关切片中指明。",
        (("purpose", "用途"), ("prerequisites", "条件与前置"), ("steps", "步骤或条款"),
         ("warnings", "警告与例外"), ("references", "相关章节"))),
    "general": _profile(
        "通用文本", "适合结构不明确或混合体裁的材料。",
        "先识别材料是否有可用标题，优先沿真实标题和话题转折切片。没有标题时按完整的同主题段落组切片，"
        "不要凭固定字数截断句段。保留材料原序，短文也可以只切一片。",
        (("topics", "主题"), ("key_points", "关键信息"), ("context_links", "相关内容"))),
}


def _object(properties, required=()):
    return {"type": "object", "properties": properties, "required": list(required), "additionalProperties": False}


def _string(length):
    return {"type": "string", "maxLength": length}


def _array(items, count):
    return {"type": "array", "items": items, "maxItems": count}


def tool_declaration():
    attribute_value = {"anyOf": [_string(1800), {"type": "array", "items": _string(1800)}]}
    tools = (
        (READ, "读标准材料。outline 列有标题的真实单元及首块编号，units 列全部单元（含无标题页）；"
               "material 分窗返回原文和图位置，默认尽量装满，不省略正文。plan 查看起点草稿；"
               "slices 用提交回执的 next_cursor 读后页，或不传 cursor 从头核对已填状态。material 用 slice_id 限定到单片，"
               "或加 through_slice_id 继续到后面相邻片的结尾。用 include_note 取最新的跨片笔记。"
               "新范围不填 cursor，接续同一范围时传回 next_cursor。image 使用实际图片块号 image_block 查阅原图；"
               "索引含图切片前必须查看对应图片，不用图注代替。",
         _object({"mode": {"type": "string", "enum": ["outline", "units", "material", "plan", "slices", "image"]},
                  "cursor": _string(32), "slice_id": _string(24), "through_slice_id": _string(24),
                  "image_block": {"type": "integer", "minimum": 1},
                  "include_note": {"type": "boolean"}}, ("mode",))),
        (NOTES, "按 key 读取工作笔记；提供 text 即保存或更新同一 key。保留对后续阅读有用的简要线索或导读；"
                "每条笔记可在后续步骤重新读取，不进入数据库正式字段。",
         _object({"key": _string(100), "text": _string(3500)}, ("key",))),
        (PLAN, "按材料实际结构提交切片起点。start_block 用读工具给出的真实块号；第一片从块 1 开始。"
               "可分批提交 starts；同号在草稿阶段可更新。所有起点齐全时 commit=true，由宿主按原序执行切片。"
               "有字数上限时，宿主可在较长结构内继续分段；回执给出真实 slice_id、块及块内偏移、已填状态和 next_cursor。",
         _object({"strategy": _string(160), "starts": _array(_object({
             "start_block": {"type": "integer", "minimum": 1}, "title": _string(180),
             "hierarchy": _array(_string(100), 8),
         }, ("start_block", "title")), 32), "commit": {"type": "boolean"},
                  "replace_draft": {"type": "boolean"}})),
        (ANNOTATE, "为已切出的真实片段分批填写摘要、检索标签和任务给出的字段。"
                   "新设字段用 attributes 中的数组，一条写为一个数组元素；不要拆开原文中有意义的分号。"
                   "明确条数的字段不足时，在 shortfalls 中按字段 key 说明为什么原文依据不足；不要编造或凑数。"
                   "不限制条数的属性没有依据就省略，不要回填原文；未填写的片可通过 slices 查看。"
                   "需要给后文带入导读或线索时，同批可提供 continuation_note。",
         _object({"rows": {**_array(_object({"slice_id": _string(24), "summary": _string(1800),
                                             "tags": _array(_string(120), 24),
                                             "attributes": {"type": "object", "maxProperties": 24,
                                                            "additionalProperties": attribute_value},
                                             "shortfalls": {"type": "object", "maxProperties": 24,
                                                            "additionalProperties": _string(400)}},
                                            ("slice_id", "summary")), 12), "minItems": 1},
                  "continuation_note": _string(1600)}, ("rows",))),
    )
    return database_tool_package(tools, read=READ)


def database_tool_package(tools, *, read):
    return {"schema_version": "1.0", "packages": [{
        "package_id": MODULE_ID, "package_version": 1,
        "tools": [{"name": name, "version": "1", "handler_ref": name, "host_operation": "llm.workbench.task_draft.v1",
                   "description": description, "argument_schema": schema, "max_calls_per_step": 128,
                   "timeout_ms": _TOOL_TIMEOUT_MS, "max_result_bytes": _TOOL_RESULT_BYTES}
                  for name, description, schema in tools],
        "reservations": [{"handler_ref": name, "reservation": {
            "tool_cost_units": 1, "wall_time_ms": _TOOL_TIMEOUT_MS, "active_time_ms": _TOOL_TIMEOUT_MS,
            "model_projection_bytes": _TOOL_RESULT_BYTES,
            # Native task_draft meters arguments, result and the delivered image or committed draft.
            "step_working_set_bytes": SIDECAR_MAX_HOST_PAYLOAD_BYTES + _TOOL_RESULT_BYTES
                + (MAX_VISION_BYTES if name == read else _DRAFT_WRITE_BYTES),
            **({"database_write_bytes": _DRAFT_WRITE_BYTES} if name != read else {}),
        }} for name, _, _ in tools],
    }]}


class SliceInputError(ValueError):
    pass


def _save_draft(path, value):
    data = canonical_json_bytes(value)
    # A plan can accumulate starts across several calls. Reject before replacing the previous draft.
    if len(data) > _DRAFT_WRITE_BYTES:
        raise SliceInputError("本次切片草稿超过 8 MiB，未写入。请减少分段或精简内容后再提交。")
    return atomic_bytes(path, data)


class SliceVisualReadError(SliceInputError):
    pass


def _bounded_model_text(value, maximum):
    return (0 < len(value.encode("utf-8")) <= maximum
            and not any((ord(char) < 32 and char not in "\n\t") or 127 <= ord(char) < 160 for char in value))


class SliceWorksheet:
    """The model writes boundaries and semantic fields, never source blocks."""

    def __init__(self, material, manifest, run, *, profile=None):
        self.material = Path(material)
        self.run_root = Path(run)
        self.manifest = manifest
        self.fields = None if profile is None else {field["key"]: field for field in profile["fields"]}
        self.max_slice_chars = None if profile is None else profile["max_slice_chars"]
        self.separator = "" if uses_source_separators(manifest.get("source_format", ""),
                                                      manifest.get("reader_revision", 1)) else "\n\n"
        self.units = manifest["units"]
        self.starts = [1]
        self.headings = []
        for index, unit in enumerate(self.units):
            if unit.get("heading", "").strip():
                self.headings.append(index)
            self.starts.append(self.starts[-1] + unit["block_count"])
        if self.starts[-1] <= 1 or any(a >= b for a, b in zip(self.starts, self.starts[1:])):
            raise ValueError("standard material has no stable block ranges")
        self.end = self.starts[-1]
        self._load_progress()
        self._last_unit = None
        self._lock = threading.Lock()

    def _load_progress(self):
        self.plan = load_json(self.run_root / "plan.json", {"strategy": "", "starts": [], "committed": False})
        self.annotations = {}
        self.continuation_note = ""
        self._annotation_count = 0
        for path in sorted((self.run_root / "annotations").glob("*.json")):
            batch = load_json(path)
            rows = batch if isinstance(batch, list) else batch["rows"]
            if isinstance(batch, dict) and "continuation_note" in batch:
                self.continuation_note = batch["continuation_note"]
            self.annotations.update((row["slice_id"], row) for row in rows)
            self._annotation_count += 1

    def run(self, handler, arguments):
        with self._lock:
            result, written = {READ: self._read, NOTES: self._notes, PLAN: self._plan, ANNOTATE: self._annotate}[handler](
                arguments)
            return {**result, "operation": handler}, written

    def image(self, args):
        number = args.get("image_block")
        with self._lock:
            if (not args.keys() <= {"mode", "image_block", "slice_id"}
                    or type(number) is not int or not 1 <= number < self.end):
                raise SliceInputError("请使用标准材料的图片块号。")
            index, offset = self._position(number)
            block = self._unit_blocks(index)[offset]
            if block["type"] != "image":
                raise SliceInputError("该块不是图片。")
            if "slice_id" in args:
                row = next((row for row in self.plan.get("slices", ()) if row["slice_id"] == args["slice_id"]), None)
                if row is None or not self._range(row)[0] <= (number, 0) < self._range(row)[1]:
                    raise SliceInputError("该图片不在指定的切片内。")
            try:
                attachment = image_attachment(self.material, block, number)
            except (AttributeError, OSError, ValueError, KeyError, TypeError) as error:
                raise SliceVisualReadError("原图不可用、超限且没有可用的等比视觉副本，或格式不支持。不得用图注替代。") from error
            result = {"operation": READ, "mode": "image", "block": number, **self._locator(number),
                      "role": block.get("role", ""), "alt": block.get("alt", "")[:180],
                      "attachment_ref": attachment["attachment_ref"], "sha256": attachment["sha256"]}
            if "visual_rendition" in attachment:
                result["visual_rendition"] = attachment["visual_rendition"]
            return result, attachment

    def _unit_blocks(self, index):
        from .db_materials import read_units

        if self._last_unit is not None and self._last_unit[0] == index:
            return self._last_unit[1]
        unit, = read_units(self.material, start=index, limit=1, manifest=self.manifest)
        if unit["id"] != self.units[index]["id"] or len(unit["blocks"]) != self.units[index]["block_count"]:
            raise ValueError("standard material block map changed")
        self._last_unit = (index, unit["blocks"])
        return unit["blocks"]

    def _position(self, number):
        index = bisect_right(self.starts, number) - 1
        return index, number - self.starts[index]

    def _locator(self, number):
        if number == self.end:
            return None
        index, offset = self._position(number)
        unit = self.units[index]
        return {"unit_id": unit["id"], "source_label": unit.get("source_label", ""), "block_in_unit": offset + 1}

    def _blocks(self, start, stop):
        index, offset = self._position(start)
        while start < stop:
            blocks = self._unit_blocks(index)
            for i in range(offset, min(len(blocks), stop - self.starts[index])):
                yield self.starts[index] + i, index, blocks[i]
                start += 1
            index += 1
            offset = 0

    @staticmethod
    def _range(row):
        end = row.get("end_char_offset_exclusive")
        return ((row["start_block"], row.get("start_char_offset", 0)),
                (row["end_block_exclusive"], 0) if end is None else (row["end_block_exclusive"] - 1, end))

    def _range_blocks(self, start, stop):
        for number, index, block in self._blocks(start[0], stop[0] + bool(stop[1])):
            left = start[1] if number == start[0] else 0
            right = stop[1] if number == stop[0] else None
            yield number, index, block, left, right

    @staticmethod
    def _offset(cursor, default=1, *, partial=False):
        if not cursor:
            return default, 0
        if not re.fullmatch(r"[1-9][0-9]{0,11}(?::[0-9]{1,11})?" if partial else r"[1-9][0-9]{0,11}", cursor):
            raise SliceInputError("请使用读工具返回的 next_cursor，或有效的起始编号。")
        number, _, rest = cursor.partition(":")
        return int(number), int(rest or 0)

    def _read(self, args):
        mode = args["mode"]
        if mode == "image":
            raise SliceVisualReadError("当前工具未接入真实图片传输。")
        if mode == "material":
            return self._read_material(args), 0
        if mode in {"outline", "units"}:
            start, _ = self._offset(args.get("cursor"))
            indices = self.headings if mode == "outline" else range(len(self.units))
            rows = [self._outline_row(i) for i in indices[start - 1:start - 1 + _WINDOW_ROWS]]
            return self._window("units", rows, start, len(indices), mode=mode, total_units=len(self.units),
                                total_blocks=self.end - 1), 0
        if mode == "plan":
            start, _ = self._offset(args.get("cursor"))
            draft = self.plan["starts"]
            return self._window("starts", draft[start - 1:start - 1 + _WINDOW_ROWS], start, len(draft),
                                mode=mode, strategy=self.plan["strategy"], committed=self.plan["committed"]), 0
        if not self.plan["committed"]:
            raise SliceInputError("请先使用 db_slice_plan 提交切片计划。")
        start, _ = self._offset(args.get("cursor"))
        return self._slice_window(start), 0

    def _slice_window(self, start, **fields):
        slices = self.plan["slices"]
        rows = [{**row, "annotated": row["slice_id"] in self.annotations}
                for row in slices[start - 1:start - 1 + _WINDOW_ROWS]]
        return self._window("slices", rows, start, len(slices), mode="slices", annotated=len(self.annotations), **fields)

    def _outline_row(self, index):
        unit = self.units[index]
        row = {"unit_id": unit["id"], "unit_number": index + 1, "first_block": self.starts[index],
               "heading": unit.get("heading", "")[:180], "kind": unit.get("kind", ""),
               "source_label": unit.get("source_label", "")[:100]}
        if unit.get("heading_level") is not None:
            row["heading_level"] = unit["heading_level"]
        return row

    @staticmethod
    def _window(key, rows, start, total, **fields):
        if start > max(total, 1):
            raise SliceInputError("该编号超过此表的有效范围。")
        page = {key: rows, "total": total, **fields}
        used = len(canonical_json_bytes({**page, key: []})) + 64
        count = 0
        for row in rows:
            used += len(canonical_json_bytes(row)) + 1
            if used > _WINDOW_BYTES:
                break
            count += 1
        page[key] = rows[:count]
        page["next_cursor"] = str(start + count) if start + count <= total else None
        return page

    def _read_material(self, args):
        start, stop = (1, 0), (self.end, 0)
        slice_id = args.get("slice_id")
        through = args.get("through_slice_id")
        if slice_id or through:
            ranges = {row["slice_id"]: row for row in self.plan.get("slices", ())}
            if slice_id not in ranges or (through and through not in ranges):
                raise SliceInputError("请使用 slices 窗口给出的起始和末尾切片 ID。")
            start, _ = self._range(ranges[slice_id])
            last_start, stop = self._range(ranges[through or slice_id])
            if last_start < start:
                raise SliceInputError("末尾切片不能在起始切片前面。")
        cursor = args.get("cursor")
        position = self._offset(cursor, partial=True) if cursor else start
        if not start <= position < stop:
            raise SliceInputError("起始块不在本次读取范围内。")
        page = {"blocks": [], "mode": "material", "start_cursor": cursor or self._cursor(start),
                "next_cursor": None, "slice_id": slice_id, "through_slice_id": through}
        if args.get("include_note") and self.continuation_note:
            page["continuation_note"] = self.continuation_note
        remaining = _WINDOW_BYTES - len(canonical_json_bytes(page)) - 64
        for block_no, index, block, left, right in self._range_blocks(position, stop):
            unit = self.units[index]
            row = {"block": block_no, "unit_id": unit["id"], "type": block["type"],
                   "role": block.get("role", ""), "source_label": unit.get("source_label", "")[:100]}
            if block["type"] == "text":
                source = block["text"]
                if left and left >= len(source):
                    raise SliceInputError("文字偏移不在该块内。请使用返回的 next_cursor。")
                boundary = len(source) if right is None else right
                end = min(boundary, left + remaining)
                if left:
                    row["char_offset"] = left
                row["text"] = source[left:end]
                size = len(canonical_json_bytes(row)) + 1
                if size > remaining or end < boundary:
                    # Prefer a whole source block when it can start the next page.
                    if page["blocks"] and remaining < 2048:
                        page["next_cursor"] = self._cursor((block_no, left))
                        break
                    low, high = left, end
                    while low < high:
                        mid = (low + high + 1) // 2
                        row["text"] = source[left:mid]
                        if len(canonical_json_bytes(row)) + 1 <= remaining:
                            low = mid
                        else:
                            high = mid - 1
                    if low == left:
                        page["next_cursor"] = self._cursor((block_no, left))
                        break
                    row["text"] = source[left:low]
                    size = len(canonical_json_bytes(row)) + 1
                    if low < boundary:
                        page["blocks"].append(row)
                        page["next_cursor"] = f"{block_no}:{low}"
                        break
            else:
                if left:
                    raise SliceInputError("图片块没有文字偏移。")
                row["alt"] = block.get("alt", "")[:180]
                size = len(canonical_json_bytes(row)) + 1
                if size > remaining:
                    page["next_cursor"] = str(block_no)
                    break
            page["blocks"].append(row)
            remaining -= size
            if len(page["blocks"]) >= _WINDOW_ROWS:
                page["next_cursor"] = str(block_no + 1) if (block_no + 1, 0) < stop else None
                break
        return page

    @staticmethod
    def _cursor(position):
        number, offset = position
        return f"{number}:{offset}" if offset else str(number)

    def _notes(self, args):
        key = args["key"].strip()
        if not key:
            raise SliceInputError("请给这条工作笔记一个非空的名称。")
        path = self.run_root / "notes" / (canonical_sha256(key) + ".json")
        current = load_json(path, {"key": key, "text": ""})
        if "text" not in args:
            return {**current, "mode": "read"}, 0
        row = {"key": key, "text": args["text"]}
        return {"key": key, "mode": "write", "saved": True}, _save_draft(path, row) if row != current else 0

    def _plan(self, args):
        if self.plan["committed"]:
            return self._plan_receipt(), 0
        pending = {} if args.get("replace_draft") else {row["start_block"]: row for row in self.plan["starts"]}
        for row in args.get("starts", ()):
            start = row["start_block"]
            title = row["title"].strip()
            if not 1 <= start < self.end or not _bounded_model_text(title, 512):
                raise SliceInputError("每个起点必须是材料中的真实块，并附一个简短标题（最多 512 UTF-8 字节）。")
            pending[start] = {"start_block": start, "title": title, "hierarchy": row.get("hierarchy", [])}
        starts = [pending[number] for number in sorted(pending)]
        strategy = args.get("strategy", self.plan["strategy"]).strip()
        plan = {"strategy": strategy, "starts": starts, "committed": args.get("commit") is True}
        if plan["committed"]:
            if not starts or starts[0]["start_block"] != 1:
                raise SliceInputError("第一片从块 1 开始，即便只有封面或前言；这样不会遗失材料。")
            ends = [row["start_block"] for row in starts[1:]] + [self.end]
            slices = [part for row, stop in zip(starts, ends) for part in self._bounded_slices(row, stop)]
            plan["slices"] = [{**part, "slice_id": f"s{i}"} for i, part in enumerate(slices, 1)]
        written = _save_draft(self.run_root / "plan.json", plan) if plan != self.plan else 0
        self.plan = plan
        return self._plan_receipt(), written

    def _bounded_slices(self, row, stop_block):
        limit = self.max_slice_chars
        if limit is None:
            yield {**row, "end_block_exclusive": stop_block}
            return
        start = row["start_block"]
        cuts = list(self._width_cuts(start, stop_block, limit))
        begins = [(start, 0), *cuts]
        ends = [*cuts, (stop_block, 0)]
        for part, ((block, left), (stop, right)) in enumerate(zip(begins, ends), 1):
            span = {**row, "start_block": block, "end_block_exclusive": stop + bool(right)}
            if left:
                span["start_char_offset"] = left
            if right:
                span["end_char_offset_exclusive"] = right
            if cuts:
                span.update(part=part, parts=len(begins))
            yield span

    def _width_cuts(self, start, stop, limit):
        # Prefer native block boundaries; only oversized text blocks need internal cuts.
        used, have_text = 0, False
        for number, _, block in self._blocks(start, stop):
            if block["type"] != "text":
                continue
            text = block["text"]
            width = len(text)
            if have_text and used + len(self.separator) + width > limit:
                yield number, 0
                used, have_text = 0, False
            left = 0
            while width - left > limit:
                right = left + limit
                # A nearby existing paragraph/sentence boundary beats a hard split.
                near = left + max(0, 3 * limit // 4)
                end = max(text.rfind(mark, near, right) for mark in ("\n", "。", "！", "？", ". ", "! ", "? "))
                left = end + 1 if end >= near else right
                yield number, left
            used += (len(self.separator) if have_text else 0) + width - left
            have_text = True

    def _configured_attributes(self, row):
        values, reasons = row.get("attributes", {}), row.get("shortfalls", {})
        if self.fields is None:
            return {"attributes": values}
        if (values.keys() | reasons.keys()) - self.fields.keys():
            raise SliceInputError("属性或缺口说明包含当前方法未定义的字段。")
        attributes, shortfalls = {}, {}
        for key, field in self.fields.items():
            entries = values.get(key, [])
            label = field["label"]
            if not isinstance(entries, list) or any(not isinstance(entry, str) or not entry.strip() for entry in entries):
                raise SliceInputError(f"{label}：请使用非空文本数组，一条一个元素。")
            entries = [entry.strip() for entry in entries]
            identities = {entry.casefold() if field["kind"] == "tags" else entry for entry in entries}
            if len(identities) != len(entries):
                raise SliceInputError(f"{label}：每条应独立，请去除重复项。")
            if field["kind"] == "tags" and any(len(entry) > 120 for entry in entries):
                raise SliceInputError(f"{label}：请使用便于检索的简短标签（每条最多 120 字）。")
            count, reason = field["count"], reasons.get(key, "").strip()
            if count is not None and len(entries) != count:
                if len(entries) > count or not reason:
                    raise SliceInputError(f"{label}：应填写 {count} 条；有依据的条数不足时，请具体说明缺口。")
                shortfalls[key] = {"expected": count, "actual": len(entries), "reason": reason}
            elif key in reasons:
                raise SliceInputError(f"{label}：只有未达到明确条数时才需要填写缺口说明。")
            if entries:
                attributes[key] = entries
        return {"attributes": attributes} | ({"attribute_shortfalls": shortfalls} if shortfalls else {})

    def _plan_receipt(self):
        if self.plan["committed"]:
            return self._slice_window(1, committed=True, slice_count=len(self.plan["slices"]))
        return {"committed": False, "slice_count": len(self.plan["starts"])}

    def _annotate(self, args):
        if not self.plan["committed"]:
            raise SliceInputError("请先提交切片计划，再填写切片表。")
        available = {row["slice_id"] for row in self.plan["slices"]}
        updated = {}
        for row in args["rows"]:
            slice_id = row["slice_id"]
            summary = row["summary"].strip()
            if slice_id not in available or not _bounded_model_text(summary, 4096):
                raise SliceInputError("请为现有切片提交简短摘要（最多 4096 UTF-8 字节）。")
            tags = list(dict.fromkeys(tag.strip() for tag in row.get("tags", ()) if tag.strip()))
            if any(not _bounded_model_text(tag, 128) for tag in tags):
                raise SliceInputError("请使用简短检索词作为标签（每条最多 128 UTF-8 字节）。")
            updated[slice_id] = {"slice_id": slice_id, "summary": summary, "tags": tags,
                                 **self._configured_attributes(row)}
        changed = {key: row for key, row in updated.items() if self.annotations.get(key) != row}
        written = 0
        note = args.get("continuation_note", self.continuation_note).strip()
        if changed or note != self.continuation_note:
            path = self.run_root / "annotations" / f"{self._annotation_count + 1:08d}.json"
            batch = {"rows": list(changed.values())}
            if note != self.continuation_note:
                batch["continuation_note"] = note
            written = _save_draft(path, batch)
            self.annotations.update(changed)
            self.continuation_note = note
            self._annotation_count += 1
        shortfall_rows = [key for key, row in updated.items() if row.get("attribute_shortfalls")]
        return {"saved": list(updated), "remaining": len(available) - len(self.annotations)} | (
            {"shortfall_slices": shortfall_rows} if shortfall_rows else {}), written

    def result(self, delivered_images=frozenset()):
        with self._lock:
            # An observation resumed after a lost response has its own reader.
            # Read the original host's last committed writes after the Task ends.
            self._load_progress()
            slices = self.plan.get("slices", ())
            if not slices or len(slices) != len(self.annotations):
                raise SliceInputError("终报前未提交完整的切片计划及切片表。")
            result = []
            required_images = set()
            for row in slices:
                start, stop = self._range(row)
                text, images = [], []
                text_chars = 0
                for block_no, _, block, left, right in self._range_blocks(start, stop):
                    if block["type"] == "text":
                        if block.get("role") == "figure_reference":
                            raise SliceVisualReadError(f"块 {block_no} 只有图示引用，没有可供模型实际阅读的图片，未发布切片。")
                        piece = block["text"][left:right]
                        text_chars += len(piece) + (len(self.separator) if text else 0)
                        text.append(piece)
                    else:
                        digest, mime = image_metadata(block["path"])
                        try:
                            attachment = image_attachment(self.material, block, block_no)
                        except (AttributeError, OSError, ValueError, KeyError, TypeError) as error:
                            raise SliceVisualReadError(f"图片块 {block_no} 没有可供模型实际阅读的图像，未发布切片。") from error
                        required_images.add((attachment["attachment_ref"], attachment["sha256"]))
                        image = {"block": block_no, "after_text_parts": len(text), "path": block["path"],
                                 "alt": block.get("alt", ""), "role": block.get("role", ""),
                                 "text_char_offset": text_chars, **self._locator(block_no),
                                 "sha256": digest, "mime_type": mime, "size_bytes": block["size"]}
                        if "visual_rendition" in attachment:
                            image["model_rendition"] = attachment["visual_rendition"] | {
                                "sha256": attachment["sha256"], "mime_type": attachment["mime_type"],
                            }
                        images.append(image)
                if self.max_slice_chars is not None and text_chars > self.max_slice_chars:
                    raise SliceInputError("切片正文超过本任务保存的字数上限。")
                result.append({**row, **self.annotations[row["slice_id"]], "text": self.separator.join(text),
                               "images": images,
                               "unit_range": {"start": self._locator(start[0]),
                                              "end": self._locator(row["end_block_exclusive"] - 1)}})
            missing = required_images - delivered_images
            if missing:
                raise SliceVisualReadError(f"有 {len(missing)} 张原图缺少当前任务的模型图像读取证据；未发布切片。")
            return {"strategy": self.plan["strategy"], "slices": result,
                    "image_coverage": {"required": len(required_images), "delivered": len(required_images)}}
