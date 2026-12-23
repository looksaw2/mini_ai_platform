use crate::{QueuePolicy, SchedulingPolicy};
use platform_domain::{
    cluster::{NodeCapacity, NodeId},
    task::TaskId,
};
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedTask {
    pub id: TaskId,
    pub queue_seq: i64,
    pub gpu_count: u16,
    pub priority: i16,
    pub waited_ms: u64,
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
        let mut order = queue.to_vec();
        self.queue.sort(&mut order, self.priority_aging_interval_ms);
        let mut capacity = nodes.to_vec();
        let mut placements = Vec::new();
        let mut reserved_nodes = Vec::<NodeId>::new();

        for task in order {
            let unreserved = capacity
                .iter()
                .filter(|node| !reserved_nodes.contains(&node.id))
                .cloned()
                .collect::<Vec<_>>();
            let Some(node_id) = self
                .candidates(&unreserved, task.gpu_count)
                .into_iter()
                .next()
            else {
                if self.queue == QueuePolicy::StrictFifo {
                    break;
                }
                if task.waited_ms >= self.max_backfill_wait_ms {
                    let potential = unreserved
                        .iter()
                        .map(|node| NodeCapacity {
                            allocated: 0,
                            free: node.total,
                            ..node.clone()
                        })
                        .collect::<Vec<_>>();
                    if let Some(node_id) = self
                        .candidates(&potential, task.gpu_count)
                        .into_iter()
                        .next()
                    {
                        reserved_nodes.push(node_id);
                    }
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
            priority: 0,
            waited_ms: 0,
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
                            ..SchedulingPolicy::default()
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

    #[test]
    fn aging_promotes_old_task_over_new_arrivals() {
        let mut old = item(1, 1);
        old.priority = -5;
        old.waited_ms = 360_000;
        let new = item(2, 1);
        let mut queue = [new, old];
        QueuePolicy::Backfill.sort(&mut queue, 60_000);
        assert_eq!(
            queue.iter().map(|task| task.id).collect::<Vec<_>>(),
            [old.id, new.id]
        );
    }

    #[test]
    fn priority_ties_keep_queue_sequence() {
        let mut later = item(8, 1);
        later.priority = 2;
        let mut earlier = item(3, 1);
        earlier.priority = 1;
        earlier.waited_ms = 60_000;
        let mut queue = [later, earlier];
        QueuePolicy::Backfill.sort(&mut queue, 60_000);
        assert_eq!(
            queue.iter().map(|task| task.id).collect::<Vec<_>>(),
            [earlier.id, later.id]
        );
    }

    #[test]
    fn strict_fifo_respects_priority_then_stops() {
        let blocked = item(1, 4);
        let mut first = item(2, 1);
        first.priority = 5;
        let plan = SchedulingPolicy {
            queue: QueuePolicy::StrictFifo,
            ..SchedulingPolicy::default()
        }
        .plan_queue(&[blocked, first], &[empty_b()]);
        assert_eq!(
            plan.iter().map(|item| item.task_id).collect::<Vec<_>>(),
            [first.id]
        );
    }

    #[test]
    fn aged_backfill_reserves_one_node_without_blocking_other_nodes() {
        let mut aged = item(1, 4);
        aged.waited_ms = 300_000;
        let younger = item(2, 1);
        let partial_a = NodeCapacity {
            allocated: 2,
            free: 2,
            ..full_a()
        };
        let plan =
            SchedulingPolicy::default().plan_queue(&[aged, younger], &[partial_a, empty_b()]);
        assert_eq!(
            plan,
            [Placement {
                task_id: younger.id,
                node_id: "node-b".parse().unwrap()
            }]
        );
    }
}
