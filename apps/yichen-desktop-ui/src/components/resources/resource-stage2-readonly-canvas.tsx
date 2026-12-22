import { useId, useMemo, useRef, useState } from "react";
import { layoutResourceDag } from "./resource-dag-layout.js";
import "./resource-stage2-readonly-canvas.css";

type Stage2OverviewNode = Readonly<{
  node_id: string;
  label: string;
}>;

const NODE_WIDTH = 184;
const NODE_HEIGHT = 72;

export const RESOURCE_STAGE2_OVERVIEW_NODES: readonly Stage2OverviewNode[] = [
  { node_id: "read_stage1", label: "读取第一阶段正式索引" },
  { node_id: "freeze_route", label: "冻结分类与管道" },
  { node_id: "classification_pipeline", label: "分类处理流程" },
  { node_id: "mechanical_check", label: "机械终检" },
  { node_id: "pending_review", label: "待人工审查" },
  { node_id: "publish", label: "索引文件与统一索引表发布" },
] as const;

export const RESOURCE_STAGE2_OVERVIEW_EDGES =
  RESOURCE_STAGE2_OVERVIEW_NODES.slice(0, -1).map((node, index) => ({
    from_node: node.node_id,
    to_node: RESOURCE_STAGE2_OVERVIEW_NODES[index + 1]?.node_id ?? "",
  }));

export function stage2OverviewZoomAtCursor(
  currentZoom: number,
  currentOffset: Readonly<{ x: number; y: number }>,
  cursor: Readonly<{ x: number; y: number }>,
  deltaY: number,
) {
  const nextZoom = Math.min(1.7, Math.max(0.55, currentZoom - deltaY * 0.001));
  if (nextZoom === currentZoom) {
    return { zoom: currentZoom, offset: currentOffset };
  }
  const scale = nextZoom / currentZoom;
  return {
    zoom: nextZoom,
    offset: {
      x: cursor.x - (cursor.x - currentOffset.x) * scale,
      y: cursor.y - (cursor.y - currentOffset.y) * scale,
    },
  };
}

export function ResourceStage2ReadonlyCanvas() {
  const markerId = `resource-stage2-overview-arrow-${useId().replaceAll(":", "")}`;
  const [zoom, setZoom] = useState(1);
  const [offset, setOffset] = useState({ x: 0, y: 0 });
  const drag = useRef<Readonly<{
    pointerId: number;
    startX: number;
    startY: number;
    originX: number;
    originY: number;
  }> | null>(null);
  const layout = useMemo(
    () =>
      layoutResourceDag(
        RESOURCE_STAGE2_OVERVIEW_NODES,
        RESOURCE_STAGE2_OVERVIEW_EDGES,
        ["read_stage1"],
        {
          nodeWidth: NODE_WIDTH,
          nodeHeight: NODE_HEIGHT,
          columnGap: 42,
          rowGap: 20,
          padding: 24,
        },
      ),
    [],
  );

  return (
    <section
      className="resource-stage2-overview"
      aria-label="第二阶段只读流程图"
      data-readonly="true"
    >
      <div
        className="resource-stage2-overview__viewport"
        onWheel={(event) => {
          event.preventDefault();
          const bounds = event.currentTarget.getBoundingClientRect();
          const next = stage2OverviewZoomAtCursor(
            zoom,
            offset,
            { x: event.clientX - bounds.left, y: event.clientY - bounds.top },
            event.deltaY,
          );
          setZoom(next.zoom);
          setOffset(next.offset);
        }}
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          drag.current = {
            pointerId: event.pointerId,
            startX: event.clientX,
            startY: event.clientY,
            originX: offset.x,
            originY: offset.y,
          };
          event.currentTarget.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          const current = drag.current;
          if (current === null || current.pointerId !== event.pointerId) return;
          setOffset({
            x: current.originX + event.clientX - current.startX,
            y: current.originY + event.clientY - current.startY,
          });
        }}
        onPointerUp={(event) => {
          if (drag.current?.pointerId !== event.pointerId) return;
          drag.current = null;
          if (event.currentTarget.hasPointerCapture(event.pointerId)) {
            event.currentTarget.releasePointerCapture(event.pointerId);
          }
        }}
        onPointerCancel={() => {
          drag.current = null;
        }}
      >
        <div
          className="resource-stage2-overview__track"
          style={{
            width: layout.width,
            height: layout.height,
            transform: `translate(${offset.x}px, ${offset.y}px) scale(${zoom})`,
          }}
        >
          <svg
            className="resource-stage2-overview__edges"
            width={layout.width}
            height={layout.height}
            aria-hidden="true"
          >
            <defs>
              <marker
                id={markerId}
                markerWidth="7"
                markerHeight="7"
                refX="6"
                refY="3.5"
                orient="auto"
              >
                <path d="M 0 0 L 7 3.5 L 0 7 z" />
              </marker>
            </defs>
            {RESOURCE_STAGE2_OVERVIEW_EDGES.map((edge) => {
              const from = layout.positions.get(edge.from_node);
              const to = layout.positions.get(edge.to_node);
              if (from === undefined || to === undefined) return null;
              const x1 = from.x + NODE_WIDTH;
              const y1 = from.y + NODE_HEIGHT / 2;
              const x2 = to.x;
              const y2 = to.y + NODE_HEIGHT / 2;
              const bend = Math.max(18, (x2 - x1) / 2);
              return (
                <path
                  key={`${edge.from_node}:${edge.to_node}`}
                  d={`M ${x1} ${y1} C ${x1 + bend} ${y1}, ${x2 - bend} ${y2}, ${x2} ${y2}`}
                  markerEnd={`url(#${markerId})`}
                />
              );
            })}
          </svg>
          {layout.nodes.map(({ node, x, y }) => (
            <article
              key={node.node_id}
              className="resource-stage2-overview__node"
              data-node-id={node.node_id}
              style={{ left: x, top: y }}
            >
              <strong>{node.label}</strong>
            </article>
          ))}
        </div>
      </div>
    </section>
  );
}
