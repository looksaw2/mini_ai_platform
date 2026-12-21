use crate::{PlacementStrategy, SchedulingPolicy, TieBreak};
use platform_domain::cluster::{NodeCapacity, NodeId};

impl SchedulingPolicy {
    /// A deterministic fallback order also lets concurrent schedulers skip locked nodes.
    pub fn candidates(self, nodes: &[NodeCapacity], gpu_count: u16) -> Vec<NodeId> {
        let mut eligible = eligible_nodes(nodes, gpu_count);
        eligible.sort_unstable_by(|a, b| {
            let score = match self.placement {
                PlacementStrategy::BestFit => a.free.cmp(&b.free),
                PlacementStrategy::WorstFit => b.free.cmp(&a.free),
                PlacementStrategy::FirstFit => std::cmp::Ordering::Equal,
            };
            score.then_with(|| match self.tie_break {
                TieBreak::NameAsc => a.id.cmp(&b.id),
                TieBreak::NameDesc => b.id.cmp(&a.id),
            })
        });
        eligible.into_iter().map(|node| node.id.clone()).collect()
    }
}

pub fn eligible_nodes(nodes: &[NodeCapacity], gpu_count: u16) -> Vec<&NodeCapacity> {
    nodes.iter().filter(|node| node.fits(gpu_count)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligible_nodes_rejects_fragmentation() {
        let nodes = [
            NodeCapacity {
                id: "node-a".parse().unwrap(),
                total: 4,
                allocated: 2,
                free: 2,
                location: None,
            },
            NodeCapacity {
                id: "node-b".parse().unwrap(),
                total: 2,
                allocated: 0,
                free: 2,
                location: None,
            },
        ];
        assert!(eligible_nodes(&nodes, 4).is_empty());
    }

    #[test]
    fn eligible_nodes_exact_fit() {
        let nodes = [
            NodeCapacity {
                id: "node-a".parse().unwrap(),
                total: 4,
                allocated: 3,
                free: 1,
                location: None,
            },
            NodeCapacity {
                id: "node-b".parse().unwrap(),
                total: 2,
                allocated: 0,
                free: 2,
                location: None,
            },
        ];
        assert_eq!(eligible_nodes(&nodes, 2), vec![&nodes[1]]);
    }
}

pub fn best_fit(nodes: &[NodeCapacity], gpu_count: u16) -> Option<NodeId> {
    SchedulingPolicy::default()
        .candidates(nodes, gpu_count)
        .into_iter()
        .next()
}

#[cfg(test)]
mod scoring_tests {
    use super::*;

    fn empty_a() -> NodeCapacity {
        NodeCapacity {
            id: "node-a".parse().unwrap(),
            total: 4,
            allocated: 0,
            free: 4,
            location: None,
        }
    }
    fn empty_b() -> NodeCapacity {
        NodeCapacity {
            id: "node-b".parse().unwrap(),
            total: 2,
            allocated: 0,
            free: 2,
            location: None,
        }
    }

    #[test]
    fn best_fit_keeps_four_gpu_node() {
        assert_eq!(
            best_fit(&[empty_a(), empty_b()], 2),
            Some("node-b".parse().unwrap())
        );
        let occupied_b = NodeCapacity {
            allocated: 2,
            free: 0,
            ..empty_b()
        };
        assert_eq!(
            best_fit(&[empty_a(), occupied_b], 4),
            Some("node-a".parse().unwrap())
        );
    }

    #[test]
    fn best_fit_tie_by_node_name() {
        let partial_a = NodeCapacity {
            allocated: 2,
            free: 2,
            ..empty_a()
        };
        for nodes in [[empty_b(), partial_a.clone()], [partial_a, empty_b()]] {
            assert_eq!(best_fit(&nodes, 1), Some("node-a".parse().unwrap()));
        }
    }
}
