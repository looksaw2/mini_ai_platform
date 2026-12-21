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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulingPolicy {
    pub placement: PlacementStrategy,
    pub tie_break: TieBreak,
    pub queue: QueuePolicy,
    pub gpu_order: GpuOrder,
}
