use crate::domain::cluster::NodeCapacity;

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
