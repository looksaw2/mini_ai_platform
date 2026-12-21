import type { NodeView } from "../api-types";

export function NodeUsage({ nodes }: { nodes: NodeView[] }) {
  if (nodes.length === 0) return <p>暂无可用 GPU 节点。</p>;
  return (
    <ul className="nodes">
      {nodes.map((node) => (
        <li className="node" key={node.name}>
          <div className="node-heading"><h3>{node.name}</h3><span>{node.total} GPU</span></div>
          {node.allocated === undefined ? <p>Kubernetes 可分配容量</p> : <>
          <div className="node-count"><strong>{node.allocated}</strong> <span>/ {node.total} 已分配</span></div>
          <meter min={0} max={node.total} value={node.allocated} aria-label={`${node.name} GPU 占用`} />
          <p>空闲 {node.free} 卡</p>
          </>}
        </li>
      ))}
    </ul>
  );
}
