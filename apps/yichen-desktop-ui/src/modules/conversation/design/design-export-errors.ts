const messages = {
  incomplete: "设计文件内容不完整，未写入副本。",
  invalidReference: "设计包含无效或不完整的材料引用，未写入副本。",
  missingMaterial: "无法读取设计引用的材料，可能已过期或失去授权。未写入副本。",
  unsupportedMaterial: "该设计引用的材料格式不受支持，未写入副本。",
  invalidImage: "该设计引用的图片不是受支持的 PNG 文件，未写入副本。",
  invalidVideo: "该设计引用的视频不是受支持的 MP4 文件，未写入副本。",
  invalidSource: "无法确认设计材料的来源记录，未写入副本。",
  imageLimit: "单张设计图片超过 8 MiB，未写入副本。",
  videoLimit: "单个设计视频超过 16 MiB，未写入副本。",
  mediaLimit: "导出材料超过系统另存为的范围，未写入副本。",
  copyLimit: "导出副本超过系统另存为的范围。",
  slideLimit: "导出内容超过幻灯片数量上限，未写入副本。",
  chartAxes: "无法确认导出图表的坐标轴，未写入副本。",
  mediaPackage: "无法确认 Office 副本中的材料已完整内嵌，未写入副本。",
  saveUnknown: "未能确认副本已完整保存。",
} as const;

type FailureKind = keyof typeof messages;
const safeFailures = new WeakMap<Error, FailureKind>();

export function copyError(kind: FailureKind): Error {
  const error = new Error(messages[kind]);
  safeFailures.set(error, kind);
  return error;
}

export function designCopyFailure(error: unknown): string {
  const kind = error instanceof Error ? safeFailures.get(error) : undefined;
  return messages[kind ?? "saveUnknown"];
}
