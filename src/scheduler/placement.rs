use crate::domain::cluster::{NodeCapacity, NodeId};

pub fn eligible_nodes(nodes: &[NodeCapacity], gpu_count: u16) -> Vec<&NodeCapacity> {
    nodes.iter().filter(|node| node.fits(gpu_count)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::cluster::NodeId;

    #[test]
    fn eligible_nodes_rejects_fragmentation() {
        let nodes = [
            NodeCapacity {
                id: NodeId::A,
                total: 4,
                allocated: 2,
                free: 2,
            },
            NodeCapacity {
                id: NodeId::B,
                total: 2,
                allocated: 0,
                free: 2,
            },
        ];
        assert!(eligible_nodes(&nodes, 4).is_empty());
    }

    #[test]
    fn eligible_nodes_exact_fit() {
        let nodes = [
            NodeCapacity {
                id: NodeId::A,
                total: 4,
                allocated: 3,
                free: 1,
            },
            NodeCapacity {
                id: NodeId::B,
                total: 2,
                allocated: 0,
                free: 2,
            },
        ];
        assert_eq!(eligible_nodes(&nodes, 2), vec![&nodes[1]]);
    }
}

pub fn best_fit(nodes: &[NodeCapacity], gpu_count: u16) -> Option<NodeId> {
    eligible_nodes(nodes, gpu_count)
        .into_iter()
        .min_by_key(|node| (node.free - gpu_count, node.id.as_str()))
        .map(|node| node.id.clone())
}

#[cfg(test)]
mod scoring_tests {
    use super::*;

    const EMPTY_A: NodeCapacity = NodeCapacity {
        id: NodeId::A,
        total: 4,
        allocated: 0,
        free: 4,
    };
    const EMPTY_B: NodeCapacity = NodeCapacity {
        id: NodeId::B,
        total: 2,
        allocated: 0,
        free: 2,
    };

    #[test]
    fn best_fit_keeps_four_gpu_node() {
        assert_eq!(best_fit(&[EMPTY_A, EMPTY_B], 2), Some(NodeId::B));
        let occupied_b = NodeCapacity {
            allocated: 2,
            free: 0,
            ..EMPTY_B
        };
        assert_eq!(best_fit(&[EMPTY_A, occupied_b], 4), Some(NodeId::A));
    }

    #[test]
    fn best_fit_tie_by_node_name() {
        let partial_a = NodeCapacity {
            allocated: 2,
            free: 2,
            ..EMPTY_A
        };
        for nodes in [[EMPTY_B, partial_a.clone()], [partial_a, EMPTY_B]] {
            assert_eq!(best_fit(&nodes, 1), Some(NodeId::A));
        }
    }
}
