import type {
  ResourceStage2PipelineField,
  ResourceStage2PipelineNode,
  ResourceStage2PipelineVersion,
} from "../src/components/resources/resource-stage2-pipeline-editor.js";

export const createResourceStage2FieldFixture = (
  fieldId = "tags",
): ResourceStage2PipelineField => ({
  field_id: fieldId,
  display_name: fieldId === "tags" ? "标签" : "百科说明",
  explanation:
    fieldId === "tags" ? "用于检索和筛选的标签。" : "资源的百科说明。",
  filling_requirement: fieldId === "tags" ? "至少填写一个标签。" : "可选。",
  minimum_values: fieldId === "tags" ? 1 : 0,
  evidence_requirement: fieldId === "tags" ? "none" : "optional",
});

const node = (
  value: Omit<ResourceStage2PipelineNode, "required_features" | "note"> &
    Partial<Pick<ResourceStage2PipelineNode, "required_features" | "note">>,
): ResourceStage2PipelineNode => ({
  ...value,
  required_features: value.required_features ?? [],
  note: value.note ?? "",
});

export const createResourceStage2PipelineDraftFixture = (
  classificationId = "resource.document",
): ResourceStage2PipelineVersion => ({
  version: 3,
  display_name: "文档信息索引管道",
  description: "按节点分别填写文档的第二阶段索引。",
  prompts: [
    {
      prompt_entry_id: "prompt-tags",
      goal: "这是文档资源。根据当前资源生成简短、去重的标签；使用 submit_stage2_node_result 填写 tags，找不到可靠标签时提交空值；提交前复查标签确实属于当前资源。",
      method_guidance: "",
      extra_requirements: "",
    },
    {
      prompt_entry_id: "prompt-encyclopedia",
      goal: "这是文档资源。先查询百度百科候选与详情 API，再查询 MediaWiki Search 与 Action API；综合实际命中内容填写 encyclopedia 和来源，均无词条时才自行编写；使用 submit_stage2_node_result 提交，最后复查对象与来源。",
      method_guidance: "",
      extra_requirements: "",
    },
    {
      prompt_entry_id: "prompt-final",
      goal: "旧的整行核查任务。",
      method_guidance: "",
      extra_requirements: "",
    },
  ],
  nodes: [
    node({
      node_id: "input",
      kind: "script",
      title: "读取标准身份",
      description: "读取原名、作者或责任主体和版本。",
      config: { kind: "fixed_input" },
      output_field_ids: [],
    }),
    node({
      node_id: "tags",
      kind: "llm",
      title: "填写标签",
      description: "只完成当前资源的标签。",
      config: { kind: "prompt_step", prompt_entry_id: "prompt-tags" },
      output_field_ids: ["tags"],
    }),
    node({
      node_id: "encyclopedia",
      kind: "llm",
      title: "填写百科说明",
      description: "按百度百科、维基百科顺序检索并填写百科。",
      config: {
        kind: "prompt_step",
        prompt_entry_id: "prompt-encyclopedia",
      },
      output_field_ids: ["encyclopedia"],
      required_features: ["web_search"],
      note: "百度候选 GET /v2/baike/lemma/get_list_by_title；百度详情 GET /v2/baike/lemma/get_content；随后使用 MediaWiki Action API 的 search/page 能力。API 不可用时不得伪装成无词条。",
    }),
    node({
      node_id: "final-verification",
      kind: "llm",
      title: "旧最终核查",
      description: "旧流程节点。",
      config: {
        kind: "final_verification",
        prompt_entry_id: "prompt-final",
      },
      output_field_ids: [],
    }),
    node({
      node_id: "complete",
      kind: "commit",
      title: "写入审查表",
      description: "脚本将节点结果写入第二阶段审查表。",
      config: { kind: "completion" },
      output_field_ids: [],
    }),
  ],
  output_manifest: {
    field_definitions: [
      createResourceStage2FieldFixture("tags"),
      createResourceStage2FieldFixture("encyclopedia"),
    ],
    classification_definitions: [
      {
        classification_id: classificationId,
        display_name: "文档",
        explanation: "以文字内容为主体的资源。",
      },
    ],
  },
});
