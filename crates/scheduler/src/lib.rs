pub mod estimator;
pub mod placement;
pub mod queue;

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementStrategy {
    #[default]
    BestFit,
    FirstFit,
    WorstFit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TieBreak {
    #[default]
    NameAsc,
    NameDesc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePolicy {
    #[default]
    Backfill,
    StrictFifo,
    SmallestFirst,
    LargestFirst,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuOrder {
    #[default]
    LowestFirst,
    HighestFirst,
}

pub const DEFAULT_PRIORITY_AGING_INTERVAL_MS: u64 = 60_000;
pub const DEFAULT_MAX_BACKFILL_WAIT_MS: u64 = 300_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulingPolicy {
    pub placement: PlacementStrategy,
    pub tie_break: TieBreak,
    pub queue: QueuePolicy,
    pub gpu_order: GpuOrder,
    pub priority_aging_interval_ms: u64,
    pub max_backfill_wait_ms: u64,
}

impl Default for SchedulingPolicy {
    fn default() -> Self {
        Self {
            placement: PlacementStrategy::default(),
            tie_break: TieBreak::default(),
            queue: QueuePolicy::default(),
            gpu_order: GpuOrder::default(),
            priority_aging_interval_ms: DEFAULT_PRIORITY_AGING_INTERVAL_MS,
            max_backfill_wait_ms: DEFAULT_MAX_BACKFILL_WAIT_MS,
        }
    }
}
