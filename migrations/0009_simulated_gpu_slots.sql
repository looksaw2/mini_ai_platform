CREATE TABLE simulated_gpus (
    node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    gpu_index SMALLINT NOT NULL CHECK (gpu_index >= 0),
    task_id UUID REFERENCES tasks(id) ON DELETE SET NULL,
    PRIMARY KEY (node_id, gpu_index)
);

CREATE INDEX simulated_gpus_task_idx ON simulated_gpus (task_id)
    WHERE task_id IS NOT NULL;
CREATE INDEX simulated_gpus_free_idx ON simulated_gpus (node_id, gpu_index)
    WHERE task_id IS NULL;

WITH running AS (
    SELECT id, assigned_node_id, gpu_count,
           COALESCE(
               sum(gpu_count) OVER (
                   PARTITION BY assigned_node_id ORDER BY queue_seq
                   ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
               ),
               0
           )::INTEGER AS first_gpu
    FROM tasks
    WHERE status = 'RUNNING'
)
INSERT INTO simulated_gpus (node_id, gpu_index, task_id)
SELECT nodes.id, slots.gpu_index::SMALLINT, running.id
FROM nodes
CROSS JOIN LATERAL generate_series(0, nodes.capacity::INTEGER - 1) AS slots(gpu_index)
LEFT JOIN running
    ON running.assigned_node_id = nodes.id
   AND slots.gpu_index >= running.first_gpu
   AND slots.gpu_index < running.first_gpu + running.gpu_count;
