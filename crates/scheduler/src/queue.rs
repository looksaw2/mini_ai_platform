use crate::{QueuePolicy, SchedulingPolicy};
use platform_domain::{
    cluster::{NodeCapacity, NodeId},
    task::TaskId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedTask {
    pub id: TaskId,
    pub queue_seq: i64,
    pub gpu_count: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub task_id: TaskId,
    pub node_id: NodeId,
}

pub fn plan_queue(queue: &[QueuedTask], nodes: &[NodeCapacity]) -> Vec<Placement> {
    SchedulingPolicy::default().plan_queue(queue, nodes)
}

impl QueuePolicy {
    pub fn sort(self, queue: &mut [QueuedTask]) {
        queue.sort_unstable_by_key(|task| {
            let priority = match self {
                Self::StrictFifo | Self::Backfill => 0,
                Self::SmallestFirst => task.gpu_count,
                Self::LargestFirst => u16::MAX - task.gpu_count,
            };
            (priority, task.queue_seq)
        });
    }
}

impl SchedulingPolicy {
    pub fn plan_queue(self, queue: &[QueuedTask], nodes: &[NodeCapacity]) -> Vec<Placement> {
        let mut order = queue.to_vec();
        self.queue.sort(&mut order);
        let mut capacity = nodes.to_vec();
        let mut placements = Vec::new();

        for task in order {
            let Some(node_id) = self
                .candidates(&capacity, task.gpu_count)
                .into_iter()
                .next()
            else {
                if self.queue == QueuePolicy::StrictFifo {
                    break;
                }
                continue;
            };
            let node = capacity
                .iter_mut()
                .find(|node| node.id == node_id)
                .expect("candidates come from the same capacity view");
            node.allocated += task.gpu_count;
            node.free = node.total - node.allocated;
            placements.push(Placement {
                task_id: task.id,
                node_id,
            });
        }

        placements
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_a() -> NodeCapacity {
        NodeCapacity {
            id: "node-a".parse().unwrap(),
            total: 4,
            allocated: 4,
            free: 0,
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

    fn item(queue_seq: i64, gpu_count: u16) -> QueuedTask {
        QueuedTask {
            id: TaskId::new(),
            queue_seq,
            gpu_count,
        }
    }

    #[test]
    fn every_policy_preserves_equal_size_arrival_order_and_single_node_limits() {
        use crate::{GpuOrder::*, PlacementStrategy::*, QueuePolicy::*, TieBreak::*};
        let first = item(1, 2);
        let second = item(2, 2);
        let third = item(3, 2);
        let fragmented = item(4, 3);
        let partial_a = NodeCapacity {
            allocated: 2,
            free: 2,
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
                        };
                        let plan = policy.plan_queue(
                            &[third, fragmented, second, first],
                            &[empty_b(), partial_a.clone()],
                        );
                        assert_eq!(
                            plan.iter().map(|p| p.task_id).collect::<Vec<_>>(),
                            [first.id, second.id],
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
        let queue = [large, small];
        let nodes = [full_a(), empty_b()];
        assert_eq!(
            plan_queue(&queue, &nodes),
            vec![Placement {
                task_id: small.id,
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
        let partial_b = NodeCapacity {
            allocated: 1,
            free: 1,
            ..empty_b()
        };
        assert_eq!(
            plan_queue(&[later, earlier], &[full_a(), partial_b]),
            vec![Placement {
                task_id: earlier.id,
                node_id: "node-b".parse().unwrap()
            }]
        );
    }

    #[test]
    fn queue_spends_each_node_capacity_once() {
        let earlier = item(6, 2);
        let later = item(9, 2);
        assert_eq!(
            plan_queue(&[earlier, later], &[full_a(), empty_b()]),
            vec![Placement {
                task_id: earlier.id,
                node_id: "node-b".parse().unwrap()
            }]
        );
    }

    #[test]
    fn queue_backfills_every_fitting_task_in_one_pass() {
        let earlier = item(5, 1);
        let later = item(9, 1);
        assert_eq!(
            plan_queue(&[later, earlier], &[full_a(), empty_b()]),
            vec![
                Placement {
                    task_id: earlier.id,
                    node_id: "node-b".parse().unwrap()
                },
                Placement {
                    task_id: later.id,
                    node_id: "node-b".parse().unwrap()
                },
            ],
        );
    }
}
