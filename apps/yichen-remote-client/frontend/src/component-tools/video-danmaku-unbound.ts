export function fetchVideoDanmakuPayload(_cid: number): Promise<unknown> {
  return Promise.reject(Object.assign(new Error("component.standard_tool_feature_unavailable"), {
    code: "component.standard_tool_feature_unavailable",
  }));
}
