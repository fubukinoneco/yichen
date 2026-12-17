import { parseCombination } from "./combination-parser.js";
import {
  cloneTemplate,
  containsControlCharacter,
  type GenerationField,
  type RichDocument,
  sortFields,
  sortRowEntries,
  type TemplateDefinition,
  textDocument,
} from "./model.js";

export const TEMPLATE_LIMITS = {
  rows: 64,
  fields: 32,
  fieldValueLength: 8_000,
  richParts: 32,
  imageDataUrlCharacters: 220_000,
  workbenchResultCharacters: 16_384,
} as const;

const IDENTIFIER_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/u;
const IMAGE_DATA_URL_PATTERN =
  /^data:image\/(?:png|jpeg|webp|gif);base64,[A-Za-z0-9+/]+={0,2}$/u;

const field = (
  id: string,
  label: string,
  explanation: string,
  order: number,
  maxLength = 240,
): GenerationField => ({
  field_id: id,
  label,
  explanation: textDocument(explanation),
  required: true,
  max_length: maxLength,
  order,
});

const row = (
  id: string,
  label: string,
  description: string,
  order: number,
) => ({
  row_entry_id: id,
  label,
  description,
  order,
});

export const NOVEL_CHARACTER_TEMPLATE: TemplateDefinition = {
  schema_version: "1",
  template_id: "builtin.novel_people",
  template_revision: 1,
  name: "小说人物",
  task_instruction:
    "按每个行条目写一个能放进小说的人物。写清他是谁、想做什么、什么事拦住了他，以及他第一次出场在做什么。用具体的事，不要只写性格标签。没有指定故事背景时，给这些人物安排一个简单的共同背景。",
  row_axis: {
    axis_id: "story_role",
    label: "人物类型",
    entries: [
      row(
        "protagonist",
        "主角",
        "故事跟着这个人走，他需要做一个不好做的决定。",
        0,
      ),
      row("partner", "搭档", "和主角一起做事，但也有自己的打算。", 1),
      row("opponent", "对手", "目标和主角冲突，不一定是坏人。", 2),
      row(
        "supporting",
        "关键配角",
        "平时不在故事中心，却会改变主角的一个决定。",
        3,
      ),
    ],
  },
  fields: [
    field("character_name", "姓名", "取一个好认、符合故事背景的名字。", 0, 30),
    field("identity", "身份", "一句话写清他是谁，平时在做什么。", 1, 100),
    field("goal", "想做什么", "写他眼下最想做成的具体一件事。", 2, 100),
    field(
      "obstacle",
      "遇到的麻烦",
      "写什么事拦住了他；失败会失去什么。",
      3,
      140,
    ),
    field(
      "relationship",
      "重要的人",
      "写一个会影响他做决定的人，以及两人的关系。",
      4,
      120,
    ),
    field(
      "first_scene",
      "第一次出场",
      "写一个能直接放进小说的动作或事件。",
      5,
      160,
    ),
  ],
  combination_pattern: [
    "【{人物类型}】{姓名}",
    "身份：{身份}",
    "想做什么：{想做什么}",
    "遇到的麻烦：{遇到的麻烦}",
    "重要的人：{重要的人}",
    "第一次出场：{第一次出场}",
  ].join("\n"),
  built_in: true,
};

export const CLOTHING_DESIGN_TEMPLATE: TemplateDefinition = {
  schema_version: "1",
  template_id: "builtin.clothing_design",
  template_revision: 1,
  name: "衣服设计模板",
  task_instruction:
    "请为每种设计风格分别构思一套从头到脚完整、可穿着且有明确使用场景的服装。各区域要在轮廓、材质、配色和功能上互相呼应，避免只罗列单品。",
  row_axis: {
    axis_id: "design_style",
    label: "设计风格",
    entries: [
      row(
        "modern_chinese",
        "新中式轻礼装",
        "克制的东方结构与适合日常活动的轻礼仪感。",
        0,
      ),
      row(
        "future_utility",
        "未来都市机能",
        "城市通勤、模块化收纳与清晰的功能线。",
        1,
      ),
      row(
        "coastal_resort",
        "海岸度假",
        "轻盈透气、可应对日晒和海风的度假服装。",
        2,
      ),
      row("dark_romance", "暗黑浪漫", "戏剧性层次、暗色质感与柔硬对比。", 3),
      row(
        "vintage_academy",
        "复古学院",
        "有秩序的学院剪裁、旧书页色调与耐穿细节。",
        4,
      ),
      row(
        "minimal_commute",
        "极简通勤",
        "低噪声配色、清楚比例与高频穿着的实用性。",
        5,
      ),
    ],
  },
  fields: [
    field(
      "outfit_name",
      "套装名称",
      "为整套设计命名，名称应能暗示风格而不是堆砌形容词。",
      0,
      100,
    ),
    field(
      "overall_silhouette",
      "整体轮廓",
      "说明远看比例、松紧关系、长度和视觉重心。",
      1,
    ),
    field(
      "head_hair_accessory",
      "头部与发饰",
      "说明发型、帽饰、头巾或其他靠近头部的视觉起点。",
      2,
    ),
    field(
      "neck_shoulder",
      "颈肩区域",
      "描述领口、肩线、围巾、胸针或肩部结构。",
      3,
    ),
    field(
      "upper_body",
      "上身主体",
      "说明上衣、胸衣、马甲或连衣结构的主要构造。",
      4,
    ),
    field(
      "sleeves_hands",
      "袖部与手部",
      "描述袖型、手套、袖口和动作时的体积变化。",
      5,
    ),
    field(
      "waist_structure",
      "腰部结构",
      "说明腰线、束带、腰封或可调节结构。",
      6,
    ),
    field("lower_body", "下装", "描述裙、裤或裙裤的版型、长度和行走动态。", 7),
    field("legs_socks", "腿部与袜类", "说明袜子、绑带、腿套或裸露比例。", 8),
    field("footwear", "鞋履", "给出鞋型、鞋底、材质和适配场景。", 9),
    field("outer_layer", "外搭", "描述外套、披肩、斗篷或可拆卸层。", 10),
    field(
      "accessories_bag",
      "配饰与包袋",
      "说明首饰、眼镜、腰包或手袋如何服务整体主题。",
      11,
    ),
    field(
      "fabric_touch",
      "面料与触感",
      "从触感、垂坠、透气性和耐磨性说明材质组合。",
      12,
    ),
    field(
      "color_palette",
      "主辅配色",
      "给出主色、辅助色和一点强调色，并说明比例。",
      13,
    ),
    field(
      "pattern_craft",
      "纹样与工艺",
      "说明印花、刺绣、拼接、压褶或表面处理。",
      14,
    ),
    field(
      "function_scene",
      "功能与穿着场景",
      "说明穿着者在什么场合穿、如何活动和如何收纳。",
      15,
    ),
  ],
  combination_pattern: [
    "{套装名称}｜{设计风格}",
    "整体轮廓：{整体轮廓}",
    "头部与颈肩：{头部与发饰}；{颈肩区域}",
    "上身与袖部：{上身主体}；{袖部与手部}",
    "腰部与下装：{腰部结构}；{下装}",
    "腿部与鞋履：{腿部与袜类}；{鞋履}",
    "外搭与配饰：{外搭}；{配饰与包袋}",
    "面料与配色：{面料与触感}；{主辅配色}",
    "纹样与工艺：{纹样与工艺}",
    "功能与场景：{功能与穿着场景}",
  ].join("\n"),
  built_in: true,
};

export const BUILT_IN_TEMPLATES: TemplateDefinition[] = [
  NOVEL_CHARACTER_TEMPLATE,
  CLOTHING_DESIGN_TEMPLATE,
];

export const DEFAULT_INSPIRATION_TEMPLATE: TemplateDefinition =
  NOVEL_CHARACTER_TEMPLATE;

export function createEmptyTemplate(): TemplateDefinition {
  return {
    schema_version: "1",
    template_id: `user.template.${Date.now().toString(36)}`,
    template_revision: 1,
    name: "未命名模板",
    task_instruction: "",
    row_axis: {
      axis_id: "row_axis",
      label: "行主题",
      entries: [],
    },
    fields: [],
    combination_pattern: "",
    built_in: false,
  };
}

export function normalizeTemplate(
  template: TemplateDefinition,
): TemplateDefinition {
  const normalized = cloneTemplate(template);
  normalized.row_axis.entries = sortRowEntries(normalized.row_axis).map(
    (entry, index) => ({
      ...entry,
      order: index,
    }),
  );
  normalized.fields = sortFields(normalized.fields).map((field, index) => ({
    ...field,
    order: index,
  }));
  return normalized;
}

export function validateTemplate(template: TemplateDefinition): string[] {
  const errors: string[] = [];
  if (template.schema_version !== "1") errors.push("模板 schema 版本无效。");
  if (!IDENTIFIER_PATTERN.test(template.template_id))
    errors.push("模板 ID 格式无效。");
  if (
    !Number.isSafeInteger(template.template_revision) ||
    template.template_revision < 1
  )
    errors.push("模板修订号无效。");
  if (
    !template.name.trim() ||
    template.name.length > 120 ||
    containsControlCharacter(template.name)
  )
    errors.push("模板名称必须为 1 至 120 个有效字符。");
  if (
    !template.task_instruction.trim() ||
    template.task_instruction.length > 12_000 ||
    containsControlCharacter(template.task_instruction)
  )
    errors.push("生成要求必须为 1 至 12000 个有效字符。");
  if (!IDENTIFIER_PATTERN.test(template.row_axis.axis_id))
    errors.push("行轴 ID 格式无效。");
  if (
    !template.row_axis.label.trim() ||
    template.row_axis.label.length > 120 ||
    containsControlCharacter(template.row_axis.label)
  )
    errors.push("行轴名称必须为 1 至 120 个有效字符。");
  if (template.row_axis.entries.length === 0)
    errors.push("至少添加一个行条目。");
  if (template.row_axis.entries.length > TEMPLATE_LIMITS.rows)
    errors.push(`行条目不能超过 ${TEMPLATE_LIMITS.rows} 个。`);
  if (template.fields.length === 0) errors.push("至少添加一个生成字段。");
  if (template.fields.length > TEMPLATE_LIMITS.fields)
    errors.push(`生成字段不能超过 ${TEMPLATE_LIMITS.fields} 个。`);

  const rowIds = new Set<string>();
  const rowLabels = new Set<string>();
  const rowOrders = new Set<number>();
  for (const entry of template.row_axis.entries) {
    if (
      !IDENTIFIER_PATTERN.test(entry.row_entry_id) ||
      rowIds.has(entry.row_entry_id)
    )
      errors.push("行条目 ID 必须格式有效且唯一。");
    if (
      !entry.label.trim() ||
      entry.label.length > 160 ||
      containsControlCharacter(entry.label) ||
      rowLabels.has(entry.label.trim())
    )
      errors.push("行条目名称必须为 1 至 160 个有效字符且唯一。");
    if (
      entry.description.length > 2_000 ||
      containsControlCharacter(entry.description)
    )
      errors.push(`行条目“${entry.label}”的解释无效或过长。`);
    if (
      !Number.isSafeInteger(entry.order) ||
      entry.order < 0 ||
      rowOrders.has(entry.order)
    )
      errors.push("行条目顺序必须是唯一的非负整数。");
    rowIds.add(entry.row_entry_id);
    rowLabels.add(entry.label.trim());
    rowOrders.add(entry.order);
  }

  const fieldIds = new Set<string>();
  const fieldLabels = new Set<string>();
  const fieldOrders = new Set<number>();
  for (const item of template.fields) {
    if (!IDENTIFIER_PATTERN.test(item.field_id) || fieldIds.has(item.field_id))
      errors.push("字段 ID 必须格式有效且唯一。");
    if (
      !item.label.trim() ||
      item.label.length > 160 ||
      containsControlCharacter(item.label) ||
      fieldLabels.has(item.label.trim())
    )
      errors.push("字段名称必须为 1 至 160 个有效字符且唯一。");
    if (
      !Number.isSafeInteger(item.max_length) ||
      item.max_length < 1 ||
      item.max_length > TEMPLATE_LIMITS.fieldValueLength
    )
      errors.push(
        `字段“${item.label}”的建议字数必须在 1 至 ${TEMPLATE_LIMITS.fieldValueLength} 之间。`,
      );
    if (
      !Number.isSafeInteger(item.order) ||
      item.order < 0 ||
      fieldOrders.has(item.order)
    )
      errors.push("字段顺序必须是唯一的非负整数。");
    errors.push(
      ...validateRichDocument(item.explanation, `字段“${item.label}”的解释`),
    );
    fieldIds.add(item.field_id);
    fieldLabels.add(item.label.trim());
    fieldOrders.add(item.order);
  }
  // Count the smallest table that could fit the Workbench wire format, not a content target.
  const minimumResultCharacters = JSON.stringify({
    schema_version: "1",
    generation_session_id: "",
    round_id: "",
    round_index: 1,
    rows: template.row_axis.entries.map((entry) => ({
      row_entry_id: entry.row_entry_id,
      values: Object.fromEntries(
        template.fields.map((item) => [item.field_id, ""]),
      ),
    })),
  }).length;
  if (minimumResultCharacters > TEMPLATE_LIMITS.workbenchResultCharacters) {
    errors.push("模板的最小合法结果也会超过工作台上限；请减少行或字段。");
  }
  if (fieldLabels.has(template.row_axis.label.trim()))
    errors.push("行轴名称不能与字段名称重复，否则组合占位符会产生歧义。");
  if (!template.combination_pattern.trim()) errors.push("组合规则不能为空。");
  else if (template.combination_pattern.length > 32_000)
    errors.push("组合规则不能超过 32000 个字符。");
  else {
    const combination = parseCombination(
      template.combination_pattern,
      template,
    );
    if (!combination.ok)
      errors.push(...combination.errors.map((error) => error.message));
  }
  return errors;
}

export function validateRichDocument(
  richDocument: RichDocument,
  label = "富文本内容",
): string[] {
  const errors: string[] = [];
  if (
    !richDocument ||
    !Array.isArray(richDocument.parts) ||
    richDocument.parts.length > TEMPLATE_LIMITS.richParts
  ) {
    return [`${label}的内容块不能超过 ${TEMPLATE_LIMITS.richParts} 个。`];
  }
  for (const part of richDocument.parts) {
    if (part.kind === "text") {
      if (
        typeof part.text !== "string" ||
        part.text.length > 12_000 ||
        containsControlCharacter(part.text)
      )
        errors.push(`${label}含无效或过长文字。`);
      continue;
    }
    if (part.kind !== "image") {
      errors.push(`${label}含未知内容块。`);
      continue;
    }
    if ("dataUrl" in part) {
      if (
        typeof part.dataUrl !== "string" ||
        part.dataUrl.length > TEMPLATE_LIMITS.imageDataUrlCharacters ||
        !IMAGE_DATA_URL_PATTERN.test(part.dataUrl) ||
        typeof part.alt !== "string" ||
        part.alt.length > 200 ||
        containsControlCharacter(part.alt)
      ) {
        errors.push(`${label}含无效的旧版内嵌图片。`);
      }
      continue;
    }
    const binding = part.binding;
    if (
      !IDENTIFIER_PATTERN.test(part.asset_ref) ||
      binding.asset_id !== part.asset_ref ||
      binding.handle.kind !== "image" ||
      !IDENTIFIER_PATTERN.test(binding.handle.handle_id) ||
      !binding.handle.mime_type.startsWith("image/") ||
      binding.handle.display_name.length === 0 ||
      binding.handle.display_name.length > 255 ||
      !Number.isSafeInteger(binding.handle.size_bytes) ||
      binding.handle.size_bytes < 1 ||
      !/^[a-f0-9]{64}$/u.test(binding.handle.sha256) ||
      !Number.isSafeInteger(binding.handle.expires_at_unix_ms) ||
      typeof part.alt !== "string" ||
      part.alt.length > 200 ||
      containsControlCharacter(part.alt)
    ) {
      errors.push(`${label}含无效的工作台图片资产引用。`);
    }
  }
  return errors;
}

export function validateRichDocumentForSubmission(
  richDocument: RichDocument,
  label = "富文本内容",
  nowUnixMs = Date.now(),
): string[] {
  const errors = validateRichDocument(richDocument, label);
  errors.push(
    ...validateRichDocumentAssetAvailability(richDocument, label, nowUnixMs),
  );
  return errors;
}

function validateRichDocumentAssetAvailability(
  richDocument: RichDocument,
  label: string,
  nowUnixMs: number,
): string[] {
  const errors: string[] = [];
  for (const part of richDocument.parts) {
    if (part.kind !== "image") continue;
    if ("dataUrl" in part) {
      errors.push(`${label}含旧版图片，请重新附加后再提交。`);
      continue;
    }
    if (part.binding.handle.expires_at_unix_ms <= nowUnixMs) {
      errors.push(`${label}含已过期图片，请重新附加后再提交。`);
    }
  }
  return errors;
}

export function validateTemplateForSubmission(
  template: TemplateDefinition,
  nowUnixMs = Date.now(),
): string[] {
  const errors = validateTemplate(template);
  for (const field of template.fields) {
    errors.push(
      ...validateRichDocumentAssetAvailability(
        field.explanation,
        `字段“${field.label}”的解释`,
        nowUnixMs,
      ),
    );
  }
  return errors;
}

export function templateForUse(
  template: TemplateDefinition,
): TemplateDefinition {
  return normalizeTemplate(cloneTemplate(template));
}

export function clearRichTextImages(richDocument: RichDocument) {
  return richDocument.parts.filter((part) => part.kind === "text");
}
