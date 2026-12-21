use super::placement::best_fit;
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
    let mut order: Vec<_> = queue.iter().collect();
    order.sort_by_key(|task| task.queue_seq);
    let mut capacity = nodes.to_vec();
    let mut placements = Vec::new();

    for task in order {
        let Some(node_id) = best_fit(&capacity, task.gpu_count) else {
            continue;
        };
        let node = capacity
            .iter_mut()
            .find(|node| node.id == node_id)
            .expect("Best Fit selects from the same capacity view");
        node.allocated += task.gpu_count;
        node.free = node.total - node.allocated;
        placements.push(Placement {
            task_id: task.id,
            node_id,
        });
    }

    placements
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
