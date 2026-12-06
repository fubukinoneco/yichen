export type XingshiFormalGraphNode = Readonly<{
  node_id: string;
  node_type: string;
  title: string;
  description: string;
  position: Readonly<{ x: number; y: number }>;
  size: Readonly<{ width: number; height: number }>;
  executor: string;
  operation: string;
  step_kind: string | null;
  runtime_ready: boolean;
}>;

export type XingshiFormalGraphEdge = Readonly<{
  edge_id: string;
  from_node: string;
  from_port: string;
  to_node: string;
  to_port: string;
  data_type: string;
  label: string | null;
}>;

export type XingshiFormalGraphProjection = Readonly<{
  state: "available" | "unavailable";
  reason: string | null;
  binding_profile_id: string | null;
  graph_id: string | null;
  graph_hash: string | null;
  binding_version: number | null;
  output_contract_version: number | null;
  runtime_ready: boolean;
  title: string | null;
  published_at: string | null;
  nodes: ReadonlyArray<XingshiFormalGraphNode>;
  edges: ReadonlyArray<XingshiFormalGraphEdge>;
}>;
