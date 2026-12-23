#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueueWaitHistogram {
    /// Cumulative counts for the fixed millisecond bounds in `QUEUE_WAIT_BUCKETS_MS`.
    pub buckets: [u64; 10],
    pub count: u64,
    pub sum_ms: u64,
}

pub const QUEUE_WAIT_BUCKETS_MS: [u64; 10] = [
    10, 50, 100, 500, 1_000, 5_000, 10_000, 30_000, 60_000, 300_000,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuUsageMetric {
    pub resource_name: String,
    pub model: String,
    pub capacity: u64,
    pub allocated: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClusterMetrics {
    pub cluster_id: String,
    pub queued_tasks: u64,
    pub running_tasks: u64,
    pub gpu: Vec<GpuUsageMetric>,
    pub queue_wait: QueueWaitHistogram,
    pub reconciliation_backlog: u64,
    pub reconciliation_oldest_age_seconds: u64,
}

impl ClusterMetrics {
    pub fn empty(cluster_id: impl Into<String>) -> Self {
        Self {
            cluster_id: cluster_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlatformMetricsSnapshot {
    pub clusters: Vec<ClusterMetrics>,
}
