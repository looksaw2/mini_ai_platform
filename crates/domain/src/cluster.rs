use std::{borrow::Cow, fmt, str::FromStr};

use super::task::{InvariantError, Task};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(Cow<'static, str>);

impl NodeId {
    #[cfg(test)]
    pub const A: Self = Self(Cow::Borrowed("node-a"));
    #[cfg(test)]
    pub const B: Self = Self(Cow::Borrowed("node-b"));

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownNode;

impl FromStr for NodeId {
    type Err = UnknownNode;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty()
            || value.len() > 63
            || value.starts_with('-')
            || value.ends_with('-')
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(UnknownNode);
        }
        Ok(Self(Cow::Owned(value.into())))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeLocation {
    pub label: String,
    pub region: Option<String>,
    pub zone: Option<String>,
    pub latitude_microdegrees: Option<i32>,
    pub longitude_microdegrees: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSpec {
    pub id: NodeId,
    pub capacity: u16,
    pub location: Option<NodeLocation>,
}

#[cfg(test)]
const FIXED_NODES: [NodeSpec; 2] = [
    NodeSpec {
        id: NodeId::A,
        capacity: 4,
        location: None,
    },
    NodeSpec {
        id: NodeId::B,
        capacity: 2,
        location: None,
    },
];

#[cfg(test)]
fn max_node_capacity(specs: &[NodeSpec]) -> u16 {
    specs.iter().map(|spec| spec.capacity).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_cluster_inventory() {
        let inventory: Vec<_> = FIXED_NODES
            .iter()
            .map(|node| (node.id.as_str(), node.capacity))
            .collect();
        assert_eq!(inventory.as_slice(), [("node-a", 4), ("node-b", 2)]);
        assert_eq!(FIXED_NODES.iter().map(|node| node.capacity).sum::<u16>(), 6);
        assert_eq!(max_node_capacity(&FIXED_NODES), 4);
        assert_eq!("node-b".parse(), Ok(NodeId::B));
        assert!("node-c".parse::<NodeId>().is_ok());
        assert!("node/c".parse::<NodeId>().is_err());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCapacity {
    pub id: NodeId,
    pub total: u16,
    pub allocated: u16,
    pub free: u16,
    pub location: Option<NodeLocation>,
}

pub fn node_capacities(
    nodes: &[NodeSpec],
    tasks: &[Task],
) -> Result<Vec<NodeCapacity>, InvariantError> {
    let mut capacities: Vec<_> = nodes
        .iter()
        .map(|node| NodeCapacity {
            id: node.id.clone(),
            total: node.capacity,
            allocated: 0,
            free: node.capacity,
            location: node.location.clone(),
        })
        .collect();
    capacities.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    for task in tasks {
        task.validate_assignment()?;
        let Some(allocation) = task.active_allocation() else {
            continue;
        };
        let node = capacities
            .iter_mut()
            .find(|node| node.id == allocation.node_id)
            .ok_or(InvariantError::UnknownNode(allocation.node_id))?;
        node.free = node
            .free
            .checked_sub(allocation.gpu_count)
            .ok_or(InvariantError::CapacityExceeded(node.id.clone()))?;
        node.allocated = node.total - node.free;
    }
    Ok(capacities)
}

#[cfg(test)]
mod capacity_tests {
    use super::*;
    use crate::task::{TaskId, TaskStatus};

    fn task(status: TaskStatus, node: Option<NodeId>, gpu_count: u16) -> Task {
        Task {
            id: TaskId::new(),
            name: "任务".into(),
            gpu_count,
            priority: 0,
            queue_seq: 1,
            status,
            assigned_node_id: node,
        }
    }

    #[test]
    fn resource_view_counts_only_running() {
        use TaskStatus::{Canceled, Completed, Queued, Running};
        let tasks = [
            task(Running, Some(NodeId::A), 1),
            task(Completed, Some(NodeId::A), 3),
            task(Canceled, Some(NodeId::B), 2),
            task(Queued, None, 2),
        ];
        assert_eq!(
            node_capacities(&FIXED_NODES, &tasks),
            Ok(vec![
                NodeCapacity {
                    id: NodeId::A,
                    total: 4,
                    allocated: 1,
                    free: 3,
                    location: None,
                },
                NodeCapacity {
                    id: NodeId::B,
                    total: 2,
                    allocated: 0,
                    free: 2,
                    location: None,
                },
            ])
        );
    }

    #[test]
    fn resource_view_empty() {
        assert_eq!(
            node_capacities(&FIXED_NODES, &[]),
            Ok(vec![
                NodeCapacity {
                    id: NodeId::A,
                    total: 4,
                    allocated: 0,
                    free: 4,
                    location: None,
                },
                NodeCapacity {
                    id: NodeId::B,
                    total: 2,
                    allocated: 0,
                    free: 2,
                    location: None,
                },
            ])
        );
    }

    #[test]
    fn invalid_allocation_fails_on_total_overflow() {
        let tasks = [
            task(TaskStatus::Running, Some(NodeId::A), 3),
            task(TaskStatus::Running, Some(NodeId::A), 2),
        ];
        assert_eq!(
            node_capacities(&FIXED_NODES, &tasks),
            Err(InvariantError::CapacityExceeded(NodeId::A))
        );
    }

    #[test]
    fn resource_view_rejects_unknown_node() {
        let tasks = [task(TaskStatus::Running, Some(NodeId::B), 1)];
        assert_eq!(
            node_capacities(&FIXED_NODES[..1], &tasks),
            Err(InvariantError::UnknownNode(NodeId::B))
        );
    }

    #[test]
    fn resource_view_keeps_node_location_with_gpu_capacity() {
        let location = NodeLocation {
            label: "London".into(),
            region: Some("eu-west".into()),
            zone: Some("eu-west-2a".into()),
            latitude_microdegrees: Some(51_500_000),
            longitude_microdegrees: Some(-120_000),
        };
        let nodes = [NodeSpec {
            id: NodeId::A,
            capacity: 4,
            location: Some(location.clone()),
        }];
        let result = node_capacities(&nodes, &[]).unwrap();
        assert_eq!(result[0].location, Some(location));
    }
}

impl NodeCapacity {
    pub fn fits(&self, gpu_count: u16) -> bool {
        gpu_count > 0 && gpu_count <= self.free
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    fn fragmented_nodes() -> [NodeCapacity; 2] {
        [
            NodeCapacity {
                id: NodeId::A,
                total: 4,
                allocated: 2,
                free: 2,
                location: None,
            },
            NodeCapacity {
                id: NodeId::B,
                total: 2,
                allocated: 0,
                free: 2,
                location: None,
            },
        ]
    }

    #[test]
    fn no_cross_node_fit() {
        for node in fragmented_nodes() {
            assert!(!node.fits(4));
        }
    }

    #[test]
    fn fit_uses_node_boundary() {
        for node in fragmented_nodes() {
            assert!(node.fits(2));
            assert!(!node.fits(3));
            assert!(!node.fits(0));
        }
    }
}
