use std::collections::BTreeMap;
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
pub struct AcceleratorSpec {
    pub resource_name: String,
    pub model: String,
    pub count: u16,
    pub memory_mib: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSpec {
    pub id: NodeId,
    pub labels: BTreeMap<String, String>,
    pub accelerators: Vec<AcceleratorSpec>,
    pub location: Option<NodeLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorCapacity {
    pub resource_name: String,
    pub model: String,
    pub memory_mib: Option<u32>,
    pub total: u16,
    pub allocated: u16,
    pub free: u16,
}

#[cfg(test)]
fn fixed_nodes() -> [NodeSpec; 2] {
    [
        NodeSpec {
            id: NodeId::A,
            labels: BTreeMap::new(),
            accelerators: vec![AcceleratorSpec {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                count: 4,
                memory_mib: None,
            }],
            location: None,
        },
        NodeSpec {
            id: NodeId::B,
            labels: BTreeMap::new(),
            accelerators: vec![AcceleratorSpec {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                count: 2,
                memory_mib: None,
            }],
            location: None,
        },
    ]
}

#[cfg(test)]
fn max_node_capacity(specs: &[NodeSpec]) -> u16 {
    specs
        .iter()
        .map(|spec| spec.accelerators.iter().map(|pool| pool.count).sum())
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_cluster_inventory() {
        let nodes = fixed_nodes();
        let inventory: Vec<_> = nodes
            .iter()
            .map(|node| {
                (
                    node.id.as_str(),
                    node.accelerators.iter().map(|pool| pool.count).sum::<u16>(),
                )
            })
            .collect();
        assert_eq!(inventory.as_slice(), [("node-a", 4), ("node-b", 2)]);
        assert_eq!(
            nodes
                .iter()
                .flat_map(|node| &node.accelerators)
                .map(|pool| pool.count)
                .sum::<u16>(),
            6
        );
        assert_eq!(max_node_capacity(&nodes), 4);
        assert_eq!("node-b".parse(), Ok(NodeId::B));
        assert!("node-c".parse::<NodeId>().is_ok());
        assert!("node/c".parse::<NodeId>().is_err());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCapacity {
    pub id: NodeId,
    pub available: bool,
    pub total: u16,
    pub allocated: u16,
    pub free: u16,
    pub labels: BTreeMap<String, String>,
    pub accelerators: Vec<AcceleratorCapacity>,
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
            available: true,
            total: node.accelerators.iter().map(|pool| pool.count).sum(),
            allocated: 0,
            free: node.accelerators.iter().map(|pool| pool.count).sum(),
            labels: node.labels.clone(),
            accelerators: node
                .accelerators
                .iter()
                .map(|pool| AcceleratorCapacity {
                    resource_name: pool.resource_name.clone(),
                    model: pool.model.clone(),
                    memory_mib: pool.memory_mib,
                    total: pool.count,
                    allocated: 0,
                    free: pool.count,
                })
                .collect(),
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
        let pool = node
            .accelerators
            .iter_mut()
            .find(|pool| {
                task.accelerator
                    .resource_name
                    .as_ref()
                    .is_none_or(|resource| resource == &pool.resource_name)
                    && task
                        .accelerator
                        .model
                        .as_ref()
                        .is_none_or(|model| model == &pool.model)
                    && pool.free >= allocation.gpu_count
            })
            .ok_or(InvariantError::CapacityExceeded(node.id.clone()))?;
        pool.free -= allocation.gpu_count;
        pool.allocated += allocation.gpu_count;
    }
    Ok(capacities)
}

#[cfg(test)]
mod capacity_tests {
    use super::*;
    use crate::task::{AcceleratorRequest, TaskId, TaskStatus};

    fn task(status: TaskStatus, node: Option<NodeId>, gpu_count: u16) -> Task {
        Task {
            id: TaskId::new(),
            name: "任务".into(),
            gpu_count,
            priority: 0,
            accelerator: AcceleratorRequest::default(),
            queue_seq: 1,
            status,
            assigned_node_id: node,
            retry_on_node_failure: false,
            attempt_count: 0,
            failure_reason: None,
            runtime_estimate_ms: None,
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
            node_capacities(&fixed_nodes(), &tasks),
            Ok(vec![
                NodeCapacity {
                    available: true,
                    id: NodeId::A,
                    total: 4,
                    allocated: 1,
                    free: 3,
                    labels: BTreeMap::new(),
                    accelerators: vec![AcceleratorCapacity {
                        resource_name: "nvidia.com/gpu".into(),
                        model: "unspecified".into(),
                        memory_mib: None,
                        total: 4,
                        allocated: 1,
                        free: 3,
                    }],
                    location: None,
                },
                NodeCapacity {
                    available: true,
                    id: NodeId::B,
                    total: 2,
                    allocated: 0,
                    free: 2,
                    labels: BTreeMap::new(),
                    accelerators: vec![AcceleratorCapacity {
                        resource_name: "nvidia.com/gpu".into(),
                        model: "unspecified".into(),
                        memory_mib: None,
                        total: 2,
                        allocated: 0,
                        free: 2,
                    }],
                    location: None,
                },
            ])
        );
    }

    #[test]
    fn resource_view_empty() {
        assert_eq!(
            node_capacities(&fixed_nodes(), &[]),
            Ok(vec![
                NodeCapacity {
                    available: true,
                    id: NodeId::A,
                    total: 4,
                    allocated: 0,
                    free: 4,
                    labels: BTreeMap::new(),
                    accelerators: vec![AcceleratorCapacity {
                        resource_name: "nvidia.com/gpu".into(),
                        model: "unspecified".into(),
                        memory_mib: None,
                        total: 4,
                        allocated: 0,
                        free: 4,
                    }],
                    location: None,
                },
                NodeCapacity {
                    available: true,
                    id: NodeId::B,
                    total: 2,
                    allocated: 0,
                    free: 2,
                    labels: BTreeMap::new(),
                    accelerators: vec![AcceleratorCapacity {
                        resource_name: "nvidia.com/gpu".into(),
                        model: "unspecified".into(),
                        memory_mib: None,
                        total: 2,
                        allocated: 0,
                        free: 2,
                    }],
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
            node_capacities(&fixed_nodes(), &tasks),
            Err(InvariantError::CapacityExceeded(NodeId::A))
        );
    }

    #[test]
    fn resource_view_rejects_unknown_node() {
        let tasks = [task(TaskStatus::Running, Some(NodeId::B), 1)];
        assert_eq!(
            node_capacities(&fixed_nodes()[..1], &tasks),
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
            labels: BTreeMap::new(),
            accelerators: vec![AcceleratorSpec {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                count: 4,
                memory_mib: None,
            }],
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
                available: true,
                id: NodeId::A,
                total: 4,
                allocated: 2,
                free: 2,
                labels: BTreeMap::new(),
                accelerators: vec![AcceleratorCapacity {
                    resource_name: "nvidia.com/gpu".into(),
                    model: "unspecified".into(),
                    memory_mib: None,
                    total: 4,
                    allocated: 2,
                    free: 2,
                }],
                location: None,
            },
            NodeCapacity {
                available: true,
                id: NodeId::B,
                total: 2,
                allocated: 0,
                free: 2,
                labels: BTreeMap::new(),
                accelerators: vec![AcceleratorCapacity {
                    resource_name: "nvidia.com/gpu".into(),
                    model: "unspecified".into(),
                    memory_mib: None,
                    total: 2,
                    allocated: 0,
                    free: 2,
                }],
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
