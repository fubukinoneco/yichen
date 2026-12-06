export type ResourceDagNode = Readonly<{
  node_id: string;
}>;

export type ResourceDagEdge = Readonly<{
  from_node: string;
  to_node: string;
}>;

export type ResourceDagLayoutOptions = Readonly<{
  nodeWidth: number;
  nodeHeight: number;
  columnGap: number;
  rowGap: number;
  padding: number;
}>;

export type ResourceDagPositionedNode<TNode extends ResourceDagNode> =
  Readonly<{
    node: TNode;
    stage: number;
    x: number;
    y: number;
  }>;

export type ResourceDagLayout<TNode extends ResourceDagNode> = Readonly<{
  width: number;
  height: number;
  nodes: readonly ResourceDagPositionedNode<TNode>[];
  positions: ReadonlyMap<string, ResourceDagPositionedNode<TNode>>;
}>;

const DEFAULT_OPTIONS: ResourceDagLayoutOptions = {
  nodeWidth: 240,
  nodeHeight: 144,
  columnGap: 88,
  rowGap: 32,
  padding: 36,
};

/**
 * Shared, deterministic layout for read-only resource workflow DAGs.
 * Invalid/cyclic edges are tolerated here because the owning contract is the
 * validation authority; unknown nodes simply never receive a position.
 */
export function layoutResourceDag<TNode extends ResourceDagNode>(
  nodes: readonly TNode[],
  edges: readonly ResourceDagEdge[],
  entryNodeIds: readonly string[],
  partialOptions: Partial<ResourceDagLayoutOptions> = {},
): ResourceDagLayout<TNode> {
  const options = { ...DEFAULT_OPTIONS, ...partialOptions };
  const nodesById = new Map(nodes.map((node) => [node.node_id, node]));
  const indegree = new Map(nodes.map((node) => [node.node_id, 0]));
  const outgoing = new Map(nodes.map((node) => [node.node_id, [] as string[]]));

  for (const edge of edges) {
    if (!nodesById.has(edge.from_node) || !nodesById.has(edge.to_node)) {
      continue;
    }
    outgoing.get(edge.from_node)?.push(edge.to_node);
    indegree.set(edge.to_node, (indegree.get(edge.to_node) ?? 0) + 1);
  }

  const depth = new Map<string, number>();
  for (const nodeId of entryNodeIds) {
    if (nodesById.has(nodeId)) depth.set(nodeId, 0);
  }
  const queue = [...nodesById.keys()]
    .filter((nodeId) => (indegree.get(nodeId) ?? 0) === 0)
    .sort((left, right) => left.localeCompare(right));
  for (const nodeId of queue) {
    if (!depth.has(nodeId)) depth.set(nodeId, 0);
  }

  for (let offset = 0; offset < queue.length; offset += 1) {
    const nodeId = queue[offset];
    if (nodeId === undefined) continue;
    const nodeDepth = depth.get(nodeId) ?? 0;
    for (const nextId of outgoing.get(nodeId) ?? []) {
      depth.set(nextId, Math.max(depth.get(nextId) ?? 0, nodeDepth + 1));
      const remaining = (indegree.get(nextId) ?? 1) - 1;
      indegree.set(nextId, remaining);
      if (remaining === 0) {
        queue.push(nextId);
      }
    }
  }

  // A malformed cycle cannot make the settings page unusable. The backend
  // contract rejects it before execution, while the canvas keeps it visible.
  for (const nodeId of nodesById.keys()) {
    if (!depth.has(nodeId)) depth.set(nodeId, 0);
  }

  const columns = new Map<number, TNode[]>();
  for (const node of nodes) {
    const column = depth.get(node.node_id) ?? 0;
    const values = columns.get(column) ?? [];
    values.push(node);
    columns.set(column, values);
  }
  const maximumRows = Math.max(
    1,
    ...[...columns.values()].map((items) => items.length),
  );
  const maximumColumn = Math.max(0, ...[...columns.keys()]);
  const contentHeight =
    maximumRows * options.nodeHeight + (maximumRows - 1) * options.rowGap;
  const positioned: ResourceDagPositionedNode<TNode>[] = [];

  for (const [column, values] of [...columns.entries()].sort(
    ([left], [right]) => left - right,
  )) {
    values.sort((left, right) => left.node_id.localeCompare(right.node_id));
    const columnHeight =
      values.length * options.nodeHeight + (values.length - 1) * options.rowGap;
    const startY = options.padding + (contentHeight - columnHeight) / 2;
    values.forEach((node, row) => {
      positioned.push({
        node,
        stage: column + 1,
        x: options.padding + column * (options.nodeWidth + options.columnGap),
        y: startY + row * (options.nodeHeight + options.rowGap),
      });
    });
  }

  return {
    width:
      options.padding * 2 +
      (maximumColumn + 1) * options.nodeWidth +
      maximumColumn * options.columnGap,
    height: options.padding * 2 + contentHeight,
    nodes: positioned,
    positions: new Map(
      positioned.map((position) => [position.node.node_id, position]),
    ),
  };
}
