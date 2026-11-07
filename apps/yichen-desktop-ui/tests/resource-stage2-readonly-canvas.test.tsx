import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import {
  RESOURCE_STAGE2_OVERVIEW_EDGES,
  RESOURCE_STAGE2_OVERVIEW_NODES,
  ResourceStage2ReadonlyCanvas,
  stage2OverviewZoomAtCursor,
} from "../src/components/resources/resource-stage2-readonly-canvas.js";

test("stage2 overview exposes the fixed collapsed workflow without controls", () => {
  const html = renderToStaticMarkup(<ResourceStage2ReadonlyCanvas />);

  assert.equal(RESOURCE_STAGE2_OVERVIEW_NODES.length, 6);
  assert.equal(RESOURCE_STAGE2_OVERVIEW_EDGES.length, 5);
  assert.match(html, /aria-label="第二阶段只读流程图"/);
  assert.match(html, /data-readonly="true"/);
  assert.match(html, />读取第一阶段正式索引</);
  assert.match(html, />分类管道</);
  assert.match(html, />索引文件与统一索引表发布</);
  assert.equal(
    (html.match(/data-node-id="classification_pipeline"/g) ?? []).length,
    1,
  );
  assert.doesNotMatch(html, /<button/);
  assert.doesNotMatch(html, /节点详情|展开|执行|暂停|重试/);
});

test("stage2 overview zoom keeps the cursor anchored and remains bounded", () => {
  const zoomed = stage2OverviewZoomAtCursor(
    1,
    { x: 10, y: 20 },
    { x: 110, y: 120 },
    -200,
  );
  assert.equal(zoomed.zoom, 1.2);
  assert.deepEqual(zoomed.offset, { x: -10, y: 0 });
  assert.equal(
    stage2OverviewZoomAtCursor(1.7, { x: 0, y: 0 }, { x: 2, y: 2 }, -500).zoom,
    1.7,
  );
  assert.equal(
    stage2OverviewZoomAtCursor(0.55, { x: 0, y: 0 }, { x: 2, y: 2 }, 500).zoom,
    0.55,
  );
});
