use crate::{QueuePolicy, SchedulingPolicy};
use platform_domain::{
    cluster::{NodeCapacity, NodeId},
    task::{AcceleratorRequest, TaskId},
};
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedTask {
    pub id: TaskId,
    pub queue_seq: i64,
    pub gpu_count: u16,
    pub priority: i16,
    pub waited_ms: u64,
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub min_memory_mib: Option<u32>,
    pub required_labels: std::collections::BTreeMap<String, String>,
    pub runtime_estimate_ms: Option<u64>,
    pub transient_contention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub task_id: TaskId,
    pub node_id: NodeId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorPlacement {
    pub task_id: TaskId,
    pub node_id: NodeId,
    pub resource_name: String,
    pub model: String,
}

pub fn plan_queue(queue: &[QueuedTask], nodes: &[NodeCapacity]) -> Vec<Placement> {
    SchedulingPolicy::default().plan_queue(queue, nodes)
}

impl QueuePolicy {
    pub fn sort(self, queue: &mut [QueuedTask], aging_interval_ms: u64) {
        debug_assert!(aging_interval_ms > 0);
        queue.sort_unstable_by(|left, right| {
            let effective = |task: &QueuedTask| {
                i128::from(task.priority) + i128::from(task.waited_ms / aging_interval_ms)
            };
            effective(right)
                .cmp(&effective(left))
                .then_with(|| match self {
                    Self::SmallestFirst => left.gpu_count.cmp(&right.gpu_count),
                    Self::LargestFirst => right.gpu_count.cmp(&left.gpu_count),
                    Self::Backfill | Self::StrictFifo => Ordering::Equal,
                })
                .then_with(|| left.queue_seq.cmp(&right.queue_seq))
        });
    }
}

impl SchedulingPolicy {
    pub fn plan_queue(self, queue: &[QueuedTask], nodes: &[NodeCapacity]) -> Vec<Placement> {
        self.plan_queue_with_accelerators(queue, nodes)
            .into_iter()
            .map(|placement| Placement {
                task_id: placement.task_id,
                node_id: placement.node_id,
            })
            .collect()
    }

    pub fn plan_queue_with_accelerators(
        self,
        queue: &[QueuedTask],
        nodes: &[NodeCapacity],
    ) -> Vec<AcceleratorPlacement> {
        let mut order = queue.to_vec();
        self.queue.sort(&mut order, self.priority_aging_interval_ms);
        let mut capacity = nodes.to_vec();
        let mut placements = Vec::new();
        let mut reserved_pools = Vec::<(NodeId, String, String)>::new();

        for task in order {
            let request = AcceleratorRequest {
                resource_name: task.resource_name.clone(),
                model: task.model.clone(),
                min_memory_mib: task.min_memory_mib,
                required_labels: task.required_labels.clone(),
            };
            let unreserved = without_reserved_pools(&capacity, &reserved_pools);
            let Some(candidate) = self
                .candidates_for_request(&unreserved, task.gpu_count, &request)
                .into_iter()
                .next()
            else {
                if self.queue == QueuePolicy::StrictFifo {
                    break;
                }
                if task.waited_ms >= self.max_backfill_wait_ms {
                    let potential = unreserved.iter().map(full_capacity).collect::<Vec<_>>();
                    if let Some(node_id) = self
                        .candidates_for_request(&potential, task.gpu_count, &request)
                        .into_iter()
                        .next()
                    {
                        reserved_pools.push((
                            node_id.node_id,
                            node_id.resource_name,
                            node_id.model,
                        ));
                    }
                }
                continue;
            };
            let node = capacity
                .iter_mut()
                .find(|node| node.id == candidate.node_id)
                .expect("candidates come from the same capacity view");
            let pool = node
                .accelerators
                .iter_mut()
                .find(|pool| {
                    pool.resource_name == candidate.resource_name && pool.model == candidate.model
                })
                .expect("candidate identifies a pool on its node");
            pool.allocated += task.gpu_count;
            pool.free -= task.gpu_count;
            node.allocated += task.gpu_count;
            node.free = node.total - node.allocated;
            placements.push(AcceleratorPlacement {
                task_id: task.id,
                node_id: candidate.node_id,
                resource_name: candidate.resource_name,
                model: candidate.model,
            });
        }

        placements
    }
}

fn without_reserved_pools(
    nodes: &[NodeCapacity],
    reserved: &[(NodeId, String, String)],
) -> Vec<NodeCapacity> {
    nodes
        .iter()
        .cloned()
        .map(|mut node| {
            node.accelerators.retain(|pool| {
                !reserved.iter().any(|(node_id, resource_name, model)| {
                    node.id == *node_id
                        && pool.resource_name == *resource_name
                        && pool.model == *model
                })
            });
            node
        })
        .collect()
}

fn full_capacity(node: &NodeCapacity) -> NodeCapacity {
    let mut full = node.clone();
    full.allocated = 0;
    full.free = full.total;
    for pool in &mut full.accelerators {
        pool.allocated = 0;
        pool.free = pool.total;
    }
    full
}

#[cfg(test)]
mod tests {
    use super::*;
    use platform_domain::cluster::AcceleratorCapacity;

    fn full_a() -> NodeCapacity {
        NodeCapacity {
            available: true,
            id: "node-a".parse().unwrap(),
            total: 4,
            allocated: 4,
            free: 0,
            labels: Default::default(),
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total: 4,
                allocated: 4,
                free: 0,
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

    fn item(queue_seq: i64, gpu_count: u16) -> QueuedTask {
        QueuedTask {
            id: TaskId::new(),
            queue_seq,
            gpu_count,
            priority: 0,
            waited_ms: 0,
            resource_name: None,
            model: None,
            min_memory_mib: None,
            required_labels: Default::default(),
            runtime_estimate_ms: None,
            transient_contention: false,
        }
    }

    #[test]
    fn every_policy_preserves_equal_size_arrival_order_and_single_node_limits() {
        use crate::{GpuOrder::*, PlacementStrategy::*, QueuePolicy::*, TieBreak::*};
        let first = item(1, 2);
        let second = item(2, 2);
        let third = item(3, 2);
        let fragmented = item(4, 3);
        let expected_ids = [first.id, second.id];
        let tasks = [third, fragmented, second, first];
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
            ..full_a()
        };
        for placement in [BestFit, FirstFit, WorstFit] {
            for queue in [Backfill, StrictFifo, SmallestFirst, LargestFirst] {
                for tie_break in [NameAsc, NameDesc] {
                    for gpu_order in [LowestFirst, HighestFirst] {
                        let policy = SchedulingPolicy {
                            placement,
                            queue,
                            tie_break,
                            gpu_order,
                            ..SchedulingPolicy::default()
                        };
                        let plan = policy.plan_queue(&tasks, &[empty_b(), partial_a.clone()]);
                        assert_eq!(
                            plan.iter().map(|p| p.task_id).collect::<Vec<_>>(),
                            expected_ids,
                            "{policy:?}"
                        );
                        assert_ne!(plan[0].node_id, plan[1].node_id);
                        assert_eq!(
                            plan[0].node_id.as_str(),
                            if tie_break == NameAsc {
                                "node-a"
                            } else {
                                "node-b"
                            }
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn queue_skips_blocked_head() {
        let large = item(5, 4);
        let small = item(7, 1);
        let small_id = small.id;
        let queue = [large, small];
        let nodes = [full_a(), empty_b()];
        assert_eq!(
            plan_queue(&queue, &nodes),
            vec![Placement {
                task_id: small_id,
                node_id: "node-b".parse().unwrap()
            }]
        );
        assert_eq!(queue[0].queue_seq, 5);
        assert_eq!(nodes[1].free, 2);
    }

    #[test]
    fn queue_prioritizes_oldest_feasible() {
        let earlier = item(6, 1);
        let later = item(9, 1);
        let earlier_id = earlier.id;
        let partial_b = NodeCapacity {
            available: true,
            allocated: 1,
            free: 1,
            accelerators: vec![AcceleratorCapacity {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                memory_mib: None,
                total: 2,
                allocated: 1,
                free: 1,
            }],
            ..empty_b()
        };
        assert_eq!(
            plan_queue(&[later, earlier], &[full_a(), partial_b]),
            vec![Placement {
                task_id: earlier_id,
                node_id: "node-b".parse().unwrap()
            }]
        );
    }

    #[test]
    fn queue_spends_each_node_capacity_once() {
        let earlier = item(6, 2);
        let later = item(9, 2);
        let earlier_id = earlier.id;
        assert_eq!(
            plan_queue(&[earlier, later], &[full_a(), empty_b()]),
            vec![Placement {
                task_id: earlier_id,
                node_id: "node-b".parse().unwrap()
            }]
        );
    }

    #[test]
    fn queue_backfills_every_fitting_task_in_one_pass() {
        let earlier = item(5, 1);
        let later = item(9, 1);
        let earlier_id = earlier.id;
        let later_id = later.id;
        assert_eq!(
            plan_queue(&[later, earlier], &[full_a(), empty_b()]),
            vec![
                Placement {
                    task_id: earlier_id,
                    node_id: "node-b".parse().unwrap()
                },
                Placement {
                    task_id: later_id,
                    node_id: "node-b".parse().unwrap()
                },
            ],
        );
    }

    #[test]
    fn aging_promotes_old_task_over_new_arrivals() {
        let mut old = item(1, 1);
        old.priority = -5;
        old.waited_ms = 360_000;
        let new = item(2, 1);
        let old_id = old.id;
        let new_id = new.id;
        let mut queue = [new, old];
        QueuePolicy::Backfill.sort(&mut queue, 60_000);
        assert_eq!(
            queue.iter().map(|task| task.id).collect::<Vec<_>>(),
            [old_id, new_id]
        );
    }

    #[test]
    fn priority_ties_keep_queue_sequence() {
        let mut later = item(8, 1);
        later.priority = 2;
        let mut earlier = item(3, 1);
        earlier.priority = 1;
        earlier.waited_ms = 60_000;
        let earlier_id = earlier.id;
        let later_id = later.id;
        let mut queue = [later, earlier];
        QueuePolicy::Backfill.sort(&mut queue, 60_000);
        assert_eq!(
            queue.iter().map(|task| task.id).collect::<Vec<_>>(),
            [earlier_id, later_id]
        );
    }

    #[test]
    fn strict_fifo_respects_priority_then_stops() {
        let blocked = item(1, 4);
        let mut first = item(2, 1);
        first.priority = 5;
        let first_id = first.id;
        let plan = SchedulingPolicy {
            queue: QueuePolicy::StrictFifo,
            ..SchedulingPolicy::default()
        }
        .plan_queue(&[blocked, first], &[empty_b()]);
        assert_eq!(
            plan.iter().map(|item| item.task_id).collect::<Vec<_>>(),
            [first_id]
        );
    }

    #[test]
    fn aged_backfill_reserves_one_node_without_blocking_other_nodes() {
        let mut aged = item(1, 4);
        aged.waited_ms = 300_000;
        let younger = item(2, 1);
        let younger_id = younger.id;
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
            ..full_a()
        };
        let plan =
            SchedulingPolicy::default().plan_queue(&[aged, younger], &[partial_a, empty_b()]);
        assert_eq!(
            plan,
            [Placement {
                task_id: younger_id,
                node_id: "node-b".parse().unwrap()
            }]
        );
    }
}
