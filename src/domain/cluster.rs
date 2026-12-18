use std::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeId {
    A,
    B,
}

impl NodeId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "node-a",
            Self::B => "node-b",
        }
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
        match value {
            "node-a" => Ok(Self::A),
            "node-b" => Ok(Self::B),
            _ => Err(UnknownNode),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeSpec {
    pub id: NodeId,
    pub capacity: u16,
}

pub const FIXED_NODES: [NodeSpec; 2] = [
    NodeSpec {
        id: NodeId::A,
        capacity: 4,
    },
    NodeSpec {
        id: NodeId::B,
        capacity: 2,
    },
];

pub fn max_node_capacity(specs: &[NodeSpec]) -> u16 {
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
        assert!("node-c".parse::<NodeId>().is_err());
    }
}
