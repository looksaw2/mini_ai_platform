use crate::{PlacementStrategy, SchedulingPolicy, TieBreak};
use platform_domain::{
    cluster::{NodeCapacity, NodeId},
    task::AcceleratorRequest,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementCandidate {
    pub node_id: NodeId,
    pub resource_name: String,
    pub model: String,
    pub total: u16,
    pub free: u16,
}

impl SchedulingPolicy {
    /// A deterministic fallback order also lets concurrent schedulers skip locked nodes.
    pub fn candidates(self, nodes: &[NodeCapacity], gpu_count: u16) -> Vec<NodeId> {
        self.candidates_for_request(nodes, gpu_count, &AcceleratorRequest::default())
            .into_iter()
            .map(|candidate| candidate.node_id)
            .collect()
    }

    pub fn candidates_for_request(
        self,
        nodes: &[NodeCapacity],
        gpu_count: u16,
        request: &AcceleratorRequest,
    ) -> Vec<PlacementCandidate> {
        let mut eligible = nodes
            .iter()
            .filter(|node| {
                request
                    .required_labels
                    .iter()
                    .all(|(key, value)| node.labels.get(key) == Some(value))
            })
            .flat_map(|node| {
                node.accelerators
                    .iter()
                    .filter(|pool| {
                        request
                            .resource_name
                            .as_ref()
                            .is_none_or(|resource| resource == &pool.resource_name)
                            && request
                                .model
                                .as_ref()
                                .is_none_or(|model| model == &pool.model)
                            && request.min_memory_mib.is_none_or(|minimum| {
                                pool.memory_mib.is_some_and(|memory| memory >= minimum)
                            })
                            && gpu_count > 0
                            && gpu_count <= pool.free
                    })
                    .map(move |pool| PlacementCandidate {
                        node_id: node.id.clone(),
                        resource_name: pool.resource_name.clone(),
                        model: pool.model.clone(),
                        total: pool.total,
                        free: pool.free,
                    })
            })
            .collect::<Vec<_>>();
        eligible.sort_unstable_by(|a, b| {
            let score = match self.placement {
                PlacementStrategy::BestFit => a.free.cmp(&b.free),
                PlacementStrategy::WorstFit => b.free.cmp(&a.free),
                PlacementStrategy::FirstFit => std::cmp::Ordering::Equal,
            };
            score
                .then_with(|| match self.tie_break {
                    TieBreak::NameAsc => a.node_id.cmp(&b.node_id),
                    TieBreak::NameDesc => b.node_id.cmp(&a.node_id),
                })
                .then_with(|| a.resource_name.cmp(&b.resource_name))
                .then_with(|| a.model.cmp(&b.model))
        });
        eligible
    }
}

pub fn eligible_nodes(nodes: &[NodeCapacity], gpu_count: u16) -> Vec<&NodeCapacity> {
    nodes.iter().filter(|node| node.fits(gpu_count)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::QueuedTask;
    use platform_domain::cluster::AcceleratorCapacity;
    use platform_domain::task::TaskId;
    use std::collections::BTreeMap;

    fn generic_node(name: &str, total: u16, allocated: u16, free: u16) -> NodeCapacity {
        NodeCapacity {
            available: true,
            id: name.parse().unwrap(),
            total,
            allocated,
            free,
            labels: BTreeMap::new(),
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total,
                allocated,
                free,
            }],
            location: None,
        }
    }

    #[test]
    fn eligible_nodes_rejects_fragmentation() {
        let nodes = [
            generic_node("node-a", 4, 2, 2),
            generic_node("node-b", 2, 0, 2),
        ];
        assert!(eligible_nodes(&nodes, 4).is_empty());
    }

    #[test]
    fn eligible_nodes_exact_fit() {
        let nodes = [
            generic_node("node-a", 4, 3, 1),
            generic_node("node-b", 2, 0, 2),
        ];
        assert_eq!(eligible_nodes(&nodes, 2), vec![&nodes[1]]);
    }

    fn pool(
        resource_name: &str,
        model: &str,
        count: u16,
        memory_mib: Option<u32>,
    ) -> AcceleratorCapacity {
        AcceleratorCapacity {
            resource_name: resource_name.into(),
            model: model.into(),
            memory_mib,
            total: count,
            allocated: 0,
            free: count,
        }
    }

    fn node(name: &str, zone: &str, pools: Vec<AcceleratorCapacity>) -> NodeCapacity {
        let total = pools.iter().map(|pool| pool.total).sum();
        NodeCapacity {
            available: true,
            id: name.parse().unwrap(),
            total,
            allocated: 0,
            free: total,
            location: None,
            labels: BTreeMap::from([("zone".into(), zone.into())]),
            accelerators: pools,
        }
    }

    fn constrained_task(gpu_count: u16) -> QueuedTask {
        QueuedTask {
            id: TaskId::new(),
            queue_seq: 1,
            gpu_count,
            priority: 0,
            waited_ms: 0,
            resource_name: Some("vendor.test/gpu".into()),
            model: Some("A100".into()),
            min_memory_mib: None,
            required_labels: BTreeMap::new(),
            runtime_estimate_ms: None,
            transient_contention: false,
        }
    }

    #[test]
    fn task_requires_one_model_on_one_node() {
        let task = constrained_task(3);
        let nodes = [
            node(
                "node-a",
                "west",
                vec![pool("vendor.test/gpu", "A100", 2, Some(80_000))],
            ),
            node(
                "node-b",
                "east",
                vec![pool("vendor.test/gpu", "A100", 2, Some(80_000))],
            ),
        ];

        let placements = SchedulingPolicy::default().plan_queue(&[task], &nodes);

        assert!(
            placements.is_empty(),
            "two nodes cannot combine their A100 cards"
        );
    }

    #[test]
    fn hard_node_labels_exclude_nonmatching_nodes() {
        let mut task = constrained_task(1);
        task.required_labels = BTreeMap::from([("zone".into(), "east".into())]);
        let nodes = [
            node(
                "node-a",
                "west",
                vec![pool("vendor.test/gpu", "A100", 2, Some(80_000))],
            ),
            node(
                "node-b",
                "east",
                vec![pool("vendor.test/gpu", "A100", 2, Some(80_000))],
            ),
        ];

        let placements = SchedulingPolicy::default().plan_queue(&[task], &nodes);

        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].node_id.as_str(), "node-b");
    }

    #[test]
    fn minimum_memory_filters_nodes() {
        let mut task = constrained_task(1);
        task.min_memory_mib = Some(64_000);
        let nodes = [
            node(
                "node-a",
                "west",
                vec![pool("vendor.test/gpu", "A100", 2, Some(40_000))],
            ),
            node(
                "node-b",
                "east",
                vec![pool("vendor.test/gpu", "A100", 2, Some(80_000))],
            ),
        ];

        let placements = SchedulingPolicy::default().plan_queue(&[task], &nodes);

        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].node_id.as_str(), "node-b");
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
    use platform_domain::cluster::AcceleratorCapacity;

    fn empty_a() -> NodeCapacity {
        NodeCapacity {
            available: true,
            id: "node-a".parse().unwrap(),
            total: 4,
            allocated: 0,
            free: 4,
            labels: Default::default(),
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total: 4,
                allocated: 0,
                free: 4,
            }],
            location: None,
        }
    }
    fn empty_b() -> NodeCapacity {
        NodeCapacity {
            available: true,
            id: "node-b".parse().unwrap(),
            total: 2,
            allocated: 0,
            free: 2,
            labels: Default::default(),
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total: 2,
                allocated: 0,
                free: 2,
            }],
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
            available: true,
            allocated: 2,
            free: 0,
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total: 2,
                allocated: 2,
                free: 0,
            }],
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
            available: true,
            allocated: 2,
            free: 2,
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total: 4,
                allocated: 2,
                free: 2,
            }],
            ..empty_a()
        };
        for nodes in [[empty_b(), partial_a.clone()], [partial_a, empty_b()]] {
            assert_eq!(best_fit(&nodes, 1), Some("node-a".parse().unwrap()));
        }
    }
}
